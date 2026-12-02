//! The checked form of a spec expression.
//!
//! [`elaborate`] type-checks an expression and builds its typed tree in one
//! pass, so the checker and the tree cannot disagree. Every node's sort is
//! fixed by its variant: a [`Bool`] is always a boolean, a [`Num`] always a
//! 32-bit number and an [`Arr`] always a fixed array. An evaluator that takes
//! one of them has no case left to reject.

use crate::ast::{BinaryOp, MAX_VERIFIED_LOOP_ITERATIONS, SpecExpr, Type};
use crate::{contains_for, numeric_type};

/// A checked expression of any sort.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    Bool(Bool),
    Num(Num),
    Arr(Arr),
}

/// A boolean. `Arg` indexes the contract's parameters; `Local` indexes the
/// boolean slots bound by enclosing `let`s and loops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bool {
    Lit(bool),
    Arg(usize),
    Result,
    Local(usize),
    /// `and` when `and` is set, otherwise `or`; the right side runs only when
    /// the left side does not decide the result.
    Logic {
        and: bool,
        lhs: Box<Bool>,
        rhs: Box<Bool>,
    },
    Compare {
        op: Cmp,
        lhs: Box<Num>,
        rhs: Box<Num>,
    },
    BoolEq {
        negate: bool,
        lhs: Box<Bool>,
        rhs: Box<Bool>,
    },
    ArrEq {
        negate: bool,
        lhs: Box<Arr>,
        rhs: Box<Arr>,
    },
    If(Box<Bool>, Box<Bool>, Box<Bool>),
    Let(Box<Let<Bool>>),
    For(Box<Loop<Bool>>),
    /// A self-call in a `fn` body (structural recursion); the argument is the measure.
    SelfCall(Box<Term>),
}

/// A 32-bit number. `signed` is the static type: `true` for `i32`, whose bits
/// compare and divide as signed values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Num {
    pub signed: bool,
    pub node: NumNode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NumNode {
    Lit(u64),
    Arg(usize),
    Result,
    Local(usize),
    Arith {
        op: Arith,
        lhs: Box<Num>,
        rhs: Box<Num>,
    },
    If(Box<Bool>, Box<Num>, Box<Num>),
    Index(Box<Arr>, Box<Num>),
    Length(Box<Arr>),
    Let(Box<Let<Num>>),
    For(Box<Loop<Num>>),
    /// A self-call in a `fn` body (structural recursion); the argument is the measure.
    SelfCall(Box<Term>),
}

/// A fixed array of `u32` words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arr {
    Arg(usize),
    Local(usize),
    Update {
        array: Box<Arr>,
        index: Box<Num>,
        value: Box<Num>,
    },
    If(Box<Bool>, Box<Arr>, Box<Arr>),
    Let(Box<Let<Arr>>),
    For(Box<Loop<Arr>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arith {
    Add,
    Sub,
    SubChecked,
    Mul,
    Div,
    Rem,
    Shl,
    And,
    Or,
    Xor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// `let`: `value` is stored in boolean/number/array slot `slot`, then `body`
/// runs with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Let<T> {
    pub value: Term,
    pub slot: usize,
    pub body: T,
}

/// A bounded loop over `start..end`. `index` is a number slot and `acc` a slot
/// of the body's sort.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loop<T> {
    pub index: usize,
    pub acc: usize,
    pub start: u32,
    pub end: u32,
    pub initial: T,
    pub invariant: Bool,
    pub body: T,
}

/// The result of checking an expression: its type, and its typed tree when
/// the type is a boolean, number or fixed array (`None` for text, lists and
/// records, which have no evaluation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Elaborated {
    pub ty: Type,
    pub term: Option<Term>,
}

/// Checks `expr` against the parameters (`name`, `type`, in ABI order) and,
/// when given, the return type that `result` has.
pub fn elaborate(
    expr: &SpecExpr,
    params: &[(String, Type)],
    result: Option<&Type>,
) -> Result<Elaborated, String> {
    let mut scope = Scope {
        params,
        result,
        locals: Vec::new(),
        depth: [0; 3],
        recursion: None,
    };
    elab(expr, &mut scope)
}

/// Checks the expression of a `fn` implementation. `function` is the `fn`s name:
/// a call to it is a structural recursion, and `result` is not in scope.
pub fn elaborate_implementation(
    expr: &SpecExpr,
    params: &[(String, Type)],
    return_type: &Type,
    function: &str,
) -> Result<Elaborated, String> {
    let mut scope = Scope {
        params,
        result: None,
        locals: Vec::new(),
        depth: [0; 3],
        recursion: Some((function, return_type)),
    };
    elab(expr, &mut scope)
}

/// Checks that a `requires` or `ensures` clause is boolean. `what` names the
/// clause kind in the error.
pub fn check_clause(
    expr: &SpecExpr,
    params: &[(String, Type)],
    result: Option<&Type>,
    what: &str,
) -> Result<(), String> {
    if elaborate(expr, params, result)?.ty == Type::Bool {
        Ok(())
    } else {
        Err(format!("{what} clause must be boolean"))
    }
}

/// Checks an `if` condition, which must be boolean.
pub fn condition(
    expr: &SpecExpr,
    params: &[(String, Type)],
    result: Option<&Type>,
) -> Result<Bool, String> {
    let elaborated = elaborate(expr, params, result)?;
    if elaborated.ty != Type::Bool {
        return Err("if condition must be boolean".to_string());
    }
    match elaborated.term {
        Some(Term::Bool(term)) => Ok(term),
        _ => Err("non-scalar expressions cannot be evaluated as contracts".to_string()),
    }
}

/// A clause as a typed boolean, for evaluation. A boolean with no evaluation
/// (such as a comparison of text) passes [`check_clause`] but is an error here.
pub fn clause(
    expr: &SpecExpr,
    params: &[(String, Type)],
    result: Option<&Type>,
    what: &str,
) -> Result<Bool, String> {
    let elaborated = elaborate(expr, params, result)?;
    if elaborated.ty != Type::Bool {
        return Err(format!("{what} clause must be boolean"));
    }
    match elaborated.term {
        Some(Term::Bool(term)) => Ok(term),
        _ => Err("non-scalar expressions cannot be evaluated as contracts".to_string()),
    }
}

/// A name in scope: a parameter, or a `let`/loop variable with its slot.
struct Local {
    name: String,
    slot: Option<usize>,
    ty: Type,
    sort: Option<usize>,
}

struct Scope<'a> {
    params: &'a [(String, Type)],
    result: Option<&'a Type>,
    locals: Vec<Local>,
    /// Slots in use per sort: booleans, numbers, arrays.
    depth: [usize; 3],
    /// The `fn` being elaborated and its return type, when a self-call is allowed.
    recursion: Option<(&'a str, &'a Type)>,
}

impl Scope<'_> {
    /// Binds `name` to the next slot of its sort and returns that slot.
    fn push_local(&mut self, name: &str, ty: Type) -> Option<usize> {
        let sort = sort_of(&ty);
        let slot = sort.map(|sort| {
            let slot = self.depth[sort];
            self.depth[sort] += 1;
            slot
        });
        self.locals.push(Local {
            name: name.to_string(),
            slot,
            ty,
            sort,
        });
        slot
    }

    fn pop_local(&mut self) {
        if let Some(Local {
            sort: Some(sort), ..
        }) = self.locals.pop()
        {
            self.depth[sort] -= 1;
        }
    }
}

fn sort_of(ty: &Type) -> Option<usize> {
    match ty {
        Type::Bool => Some(0),
        Type::U32 | Type::I32 => Some(1),
        Type::FixedArray(_, _) => Some(2),
        _ => None,
    }
}

/// Where a leaf reads its value from.
enum Leaf {
    Arg(usize),
    Result,
    Local(usize),
}

fn leaf(ty: &Type, leaf: Leaf) -> Option<Term> {
    match (ty, leaf) {
        (Type::Bool, Leaf::Arg(index)) => Some(Term::Bool(Bool::Arg(index))),
        (Type::Bool, Leaf::Result) => Some(Term::Bool(Bool::Result)),
        (Type::Bool, Leaf::Local(slot)) => Some(Term::Bool(Bool::Local(slot))),
        (Type::U32 | Type::I32, leaf) => Some(Term::Num(Num {
            signed: *ty == Type::I32,
            node: match leaf {
                Leaf::Arg(index) => NumNode::Arg(index),
                Leaf::Result => NumNode::Result,
                Leaf::Local(slot) => NumNode::Local(slot),
            },
        })),
        (Type::FixedArray(_, _), Leaf::Arg(index)) => Some(Term::Arr(Arr::Arg(index))),
        (Type::FixedArray(_, _), Leaf::Local(slot)) => Some(Term::Arr(Arr::Local(slot))),
        _ => None,
    }
}

fn bool_of(term: Option<Term>) -> Option<Bool> {
    match term? {
        Term::Bool(term) => Some(term),
        _ => None,
    }
}

fn num_of(term: Option<Term>) -> Option<Num> {
    match term? {
        Term::Num(term) => Some(term),
        _ => None,
    }
}

fn arr_of(term: Option<Term>) -> Option<Arr> {
    match term? {
        Term::Arr(term) => Some(term),
        _ => None,
    }
}

fn is_index(ty: &Type) -> bool {
    matches!(ty, Type::U32 | Type::I32)
}

fn arith_of(op: &BinaryOp) -> Option<Arith> {
    Some(match op {
        BinaryOp::AddWrap => Arith::Add,
        BinaryOp::SubWrap => Arith::Sub,
        BinaryOp::SubChecked => Arith::SubChecked,
        BinaryOp::MulWrap => Arith::Mul,
        BinaryOp::Div => Arith::Div,
        BinaryOp::Rem => Arith::Rem,
        BinaryOp::Shl => Arith::Shl,
        BinaryOp::BitAnd => Arith::And,
        BinaryOp::BitOr => Arith::Or,
        BinaryOp::BitXor => Arith::Xor,
        _ => return None,
    })
}

fn cmp_of(op: &BinaryOp) -> Option<Cmp> {
    Some(match op {
        BinaryOp::Eq => Cmp::Eq,
        BinaryOp::Ne => Cmp::Ne,
        BinaryOp::Lt => Cmp::Lt,
        BinaryOp::Le => Cmp::Le,
        BinaryOp::Gt => Cmp::Gt,
        BinaryOp::Ge => Cmp::Ge,
        _ => return None,
    })
}

/// Parts of a bounded loop, each `None` when its sub-expression has no term.
struct LoopParts {
    index: Option<usize>,
    acc: Option<usize>,
    start: u32,
    end: u32,
    initial: Option<Term>,
    invariant: Option<Term>,
    body: Option<Term>,
}

fn for_term(ty: &Type, parts: LoopParts) -> Option<Term> {
    let index = parts.index?;
    let acc = parts.acc?;
    let (start, end) = (parts.start, parts.end);
    let invariant = bool_of(parts.invariant)?;
    match ty {
        Type::Bool => Some(Term::Bool(Bool::For(Box::new(Loop {
            index,
            acc,
            start,
            end,
            initial: bool_of(parts.initial)?,
            invariant,
            body: bool_of(parts.body)?,
        })))),
        Type::U32 | Type::I32 => Some(Term::Num(Num {
            signed: *ty == Type::I32,
            node: NumNode::For(Box::new(Loop {
                index,
                acc,
                start,
                end,
                initial: num_of(parts.initial)?,
                invariant,
                body: num_of(parts.body)?,
            })),
        })),
        Type::FixedArray(_, _) => Some(Term::Arr(Arr::For(Box::new(Loop {
            index,
            acc,
            start,
            end,
            initial: arr_of(parts.initial)?,
            invariant,
            body: arr_of(parts.body)?,
        })))),
        _ => None,
    }
}

fn let_term(value: Option<Term>, slot: Option<usize>, body: Option<Term>) -> Option<Term> {
    let value = value?;
    let slot = slot?;
    Some(match body? {
        Term::Bool(body) => Term::Bool(Bool::Let(Box::new(Let { value, slot, body }))),
        Term::Num(body) => {
            let signed = body.signed;
            Term::Num(Num {
                signed,
                node: NumNode::Let(Box::new(Let { value, slot, body })),
            })
        }
        Term::Arr(body) => Term::Arr(Arr::Let(Box::new(Let { value, slot, body }))),
    })
}

fn if_term(
    ty: &Type,
    condition: Option<Term>,
    then: Option<Term>,
    otherwise: Option<Term>,
) -> Option<Term> {
    let condition = Box::new(bool_of(condition)?);
    match (then?, otherwise?) {
        (Term::Bool(then), Term::Bool(otherwise)) => Some(Term::Bool(Bool::If(
            condition,
            Box::new(then),
            Box::new(otherwise),
        ))),
        (Term::Num(then), Term::Num(otherwise)) => Some(Term::Num(Num {
            signed: *ty == Type::I32,
            node: NumNode::If(condition, Box::new(then), Box::new(otherwise)),
        })),
        (Term::Arr(then), Term::Arr(otherwise)) => Some(Term::Arr(Arr::If(
            condition,
            Box::new(then),
            Box::new(otherwise),
        ))),
        _ => None,
    }
}

fn index_term(ty: &Type, array: Option<Term>, index: Option<Term>) -> Option<Term> {
    match ty {
        Type::U32 | Type::I32 => Some(Term::Num(Num {
            signed: *ty == Type::I32,
            node: NumNode::Index(Box::new(arr_of(array)?), Box::new(num_of(index)?)),
        })),
        _ => None,
    }
}

/// Checks a loop's invariant and body, in that order.
fn loop_parts(
    invariant: &SpecExpr,
    body: &SpecExpr,
    accumulator: &Type,
    s: &mut Scope<'_>,
) -> Result<(Elaborated, Elaborated), String> {
    let invariant = elab(invariant, s)?;
    if invariant.ty != Type::Bool {
        return Err("loop invariant must be boolean".to_string());
    }
    let body = elab(body, s)?;
    if body.ty != *accumulator {
        return Err("loop body must return the accumulator type".to_string());
    }
    Ok((invariant, body))
}

/// A self-call in a `fn` body. Its argument is the measure, which must have the
/// type of the first parameter, as the parameter it replaces does.
fn self_call(
    return_type: &Type,
    arguments: &[SpecExpr],
    s: &mut Scope<'_>,
) -> Result<Elaborated, String> {
    let [argument] = arguments else {
        return Err("structural recursion requires one argument".to_string());
    };
    let Some((_, parameter_type)) = s.params.first() else {
        return Err("structural recursion is missing its measure".to_string());
    };
    let measure = elab(argument, s)?;
    if measure.ty != *parameter_type {
        return Err("structural recursion requires a measure of the parameter's type".to_string());
    }
    let term = match measure.term {
        Some(term @ (Term::Bool(_) | Term::Num(_))) => Box::new(term),
        _ => return Err("structural recursion requires a scalar measure".to_string()),
    };
    let term = match return_type {
        Type::Bool => Some(Term::Bool(Bool::SelfCall(term))),
        Type::U32 | Type::I32 => Some(Term::Num(Num {
            signed: *return_type == Type::I32,
            node: NumNode::SelfCall(term),
        })),
        _ => None,
    };
    Ok(Elaborated {
        ty: return_type.clone(),
        term,
    })
}

fn elab(expr: &SpecExpr, s: &mut Scope<'_>) -> Result<Elaborated, String> {
    match expr {
        SpecExpr::Ident(name) if name == "result" => {
            let ty = s
                .result
                .cloned()
                .ok_or_else(|| "result is only available in ensures clauses".to_string())?;
            let term = leaf(&ty, Leaf::Result);
            Ok(Elaborated { ty, term })
        }
        SpecExpr::Ident(name) => {
            if let Some(local) = s.locals.iter().rev().find(|local| local.name == *name) {
                let term = local
                    .slot
                    .and_then(|slot| leaf(&local.ty, Leaf::Local(slot)));
                return Ok(Elaborated {
                    ty: local.ty.clone(),
                    term,
                });
            }
            let index = s
                .params
                .iter()
                .position(|(param, _)| param == name)
                .ok_or_else(|| format!("unknown identifier: {name}"))?;
            let ty = s.params[index].1.clone();
            let term = leaf(&ty, Leaf::Arg(index));
            Ok(Elaborated { ty, term })
        }
        SpecExpr::Number(value) => Ok(Elaborated {
            ty: Type::U32,
            term: Some(Term::Num(Num {
                signed: false,
                node: NumNode::Lit(*value),
            })),
        }),
        SpecExpr::Bool(value) => Ok(Elaborated {
            ty: Type::Bool,
            term: Some(Term::Bool(Bool::Lit(*value))),
        }),
        SpecExpr::Text(_) => Ok(Elaborated {
            ty: Type::Text,
            term: None,
        }),
        SpecExpr::List(values) => {
            let Some(first) = values.first() else {
                return Ok(Elaborated {
                    ty: Type::List(Box::new(Type::Unknown)),
                    term: None,
                });
            };
            let item_type = elab(first, s)?.ty;
            for value in &values[1..] {
                if elab(value, s)?.ty != item_type {
                    return Err("list values must have the same type".to_string());
                }
            }
            Ok(Elaborated {
                ty: Type::List(Box::new(item_type)),
                term: None,
            })
        }
        SpecExpr::Record { name, .. } => Ok(Elaborated {
            ty: Type::Record(name.clone()),
            term: None,
        }),
        SpecExpr::Field(value, field) => {
            let value = elab(value, s)?;
            if !matches!(value.ty, Type::FixedArray(_, _)) || field != "length" {
                return Err("field access requires a page record context".to_string());
            }
            let term = arr_of(value.term).map(|array| {
                Term::Num(Num {
                    signed: false,
                    node: NumNode::Length(Box::new(array)),
                })
            });
            Ok(Elaborated {
                ty: Type::U32,
                term,
            })
        }
        SpecExpr::Index(array_expr, index_expr) => {
            let array = elab(array_expr, s)?;
            let index = elab(index_expr, s)?;
            let Type::FixedArray(element, _) = &array.ty else {
                return Err("indexed reads require a fixed verified array".to_string());
            };
            if !is_index(&index.ty) {
                return Err("array index must be u32 or i32".to_string());
            }
            let ty = (**element).clone();
            let term = index_term(&ty, array.term, index.term);
            Ok(Elaborated { ty, term })
        }
        SpecExpr::ArrayUpdate(array_expr, index_expr, value_expr) => {
            let array = elab(array_expr, s)?;
            let index = elab(index_expr, s)?;
            let value = elab(value_expr, s)?;
            match &array.ty {
                Type::FixedArray(element, _) if is_index(&index.ty) && value.ty == **element => {
                    let ty = array.ty.clone();
                    let term = arr_of(array.term)
                        .zip(num_of(index.term))
                        .zip(num_of(value.term))
                        .map(|((array, index), value)| {
                            Term::Arr(Arr::Update {
                                array: Box::new(array),
                                index: Box::new(index),
                                value: Box::new(value),
                            })
                        });
                    Ok(Elaborated { ty, term })
                }
                Type::FixedArray(_, _) if !is_index(&index.ty) => {
                    Err("array index must be u32 or i32".to_string())
                }
                Type::FixedArray(_, _) => Err("array update value has the wrong type".to_string()),
                _ => Err("array_update requires a fixed verified array".to_string()),
            }
        }
        SpecExpr::For {
            index,
            start,
            end,
            accumulator,
            initial,
            invariant,
            body,
        } => {
            if end < start || end - start > MAX_VERIFIED_LOOP_ITERATIONS {
                return Err("bounded loop exceeds the verified iteration limit".to_string());
            }
            if index == accumulator {
                return Err("loop index and accumulator must have different names".to_string());
            }
            if [initial.as_ref(), invariant.as_ref(), body.as_ref()]
                .iter()
                .any(|expr| contains_for(expr))
            {
                return Err("nested bounded loops are not supported".to_string());
            }
            let initial = elab(initial, s)?;
            let index_slot = s.push_local(index, Type::U32);
            let acc_slot = s.push_local(accumulator, initial.ty.clone());
            let checked = loop_parts(invariant, body, &initial.ty, s);
            s.pop_local();
            s.pop_local();
            let (invariant, body) = checked?;
            let term = for_term(
                &initial.ty,
                LoopParts {
                    index: index_slot,
                    acc: acc_slot,
                    start: *start,
                    end: *end,
                    initial: initial.term,
                    invariant: invariant.term,
                    body: body.term,
                },
            );
            Ok(Elaborated {
                ty: initial.ty,
                term,
            })
        }
        SpecExpr::Let(name, value_expr, body_expr) => {
            let value = elab(value_expr, s)?;
            let slot = s.push_local(name, value.ty.clone());
            let body = elab(body_expr, s);
            s.pop_local();
            let body = body?;
            let term = let_term(value.term, slot, body.term);
            Ok(Elaborated { ty: body.ty, term })
        }
        SpecExpr::If(condition_expr, then_expr, else_expr) => {
            let condition = elab(condition_expr, s)?;
            if condition.ty != Type::Bool {
                return Err("if condition must be boolean".to_string());
            }
            let then_branch = elab(then_expr, s)?;
            let else_branch = elab(else_expr, s)?;
            let ty = if then_branch.ty == else_branch.ty {
                then_branch.ty.clone()
            } else {
                numeric_type(then_expr, &then_branch.ty, else_expr, &else_branch.ty)
                    .ok_or_else(|| "if branches must have the same type".to_string())?
            };
            let term = if_term(&ty, condition.term, then_branch.term, else_branch.term);
            Ok(Elaborated { ty, term })
        }
        SpecExpr::Call(name, arguments) => {
            if let Some((function, return_type)) = s.recursion {
                if function == name {
                    return self_call(return_type, arguments, s);
                }
            }
            Err(format!(
                "`{name}` is not defined in this file; if it comes from another file, run `axiom check` in the project folder"
            ))
        }
        SpecExpr::Binary(op, lhs_expr, rhs_expr) => {
            let lhs = elab(lhs_expr, s)?;
            let rhs = elab(rhs_expr, s)?;
            let numeric = numeric_type(lhs_expr, &lhs.ty, rhs_expr, &rhs.ty);
            if let (Some(ty), Some(arith)) = (numeric.clone(), arith_of(op)) {
                let term = num_of(lhs.term).zip(num_of(rhs.term)).map(|(lhs, rhs)| {
                    Term::Num(Num {
                        signed: ty == Type::I32,
                        node: NumNode::Arith {
                            op: arith,
                            lhs: Box::new(lhs),
                            rhs: Box::new(rhs),
                        },
                    })
                });
                return Ok(Elaborated { ty, term });
            }
            if let (Some(cmp), Some(_)) = (cmp_of(op), numeric) {
                let term = num_of(lhs.term).zip(num_of(rhs.term)).map(|(lhs, rhs)| {
                    Term::Bool(Bool::Compare {
                        op: cmp,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    })
                });
                return Ok(Elaborated {
                    ty: Type::Bool,
                    term,
                });
            }
            if matches!(op, BinaryOp::Eq | BinaryOp::Ne) && lhs.ty == rhs.ty {
                let negate = *op == BinaryOp::Ne;
                let term = match &lhs.ty {
                    Type::Bool => bool_of(lhs.term).zip(bool_of(rhs.term)).map(|(lhs, rhs)| {
                        Term::Bool(Bool::BoolEq {
                            negate,
                            lhs: Box::new(lhs),
                            rhs: Box::new(rhs),
                        })
                    }),
                    Type::FixedArray(_, _) => {
                        arr_of(lhs.term).zip(arr_of(rhs.term)).map(|(lhs, rhs)| {
                            Term::Bool(Bool::ArrEq {
                                negate,
                                lhs: Box::new(lhs),
                                rhs: Box::new(rhs),
                            })
                        })
                    }
                    _ => None,
                };
                return Ok(Elaborated {
                    ty: Type::Bool,
                    term,
                });
            }
            if matches!(op, BinaryOp::And | BinaryOp::Or)
                && lhs.ty == Type::Bool
                && rhs.ty == Type::Bool
            {
                let and = *op == BinaryOp::And;
                let term = bool_of(lhs.term).zip(bool_of(rhs.term)).map(|(lhs, rhs)| {
                    Term::Bool(Bool::Logic {
                        and,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    })
                });
                return Ok(Elaborated {
                    ty: Type::Bool,
                    term,
                });
            }
            Err(format!("operator {:?} has incompatible operands", op))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_eq() -> SpecExpr {
        SpecExpr::Binary(
            BinaryOp::Eq,
            Box::new(SpecExpr::Text("a".to_string())),
            Box::new(SpecExpr::Text("a".to_string())),
        )
    }

    #[test]
    fn a_boolean_without_evaluation_passes_the_check_but_not_evaluation() {
        // The checker accepted text comparisons in clauses before this module
        // existed; that must not change. Only evaluation needs a typed tree.
        assert_eq!(check_clause(&text_eq(), &[], None, "requires"), Ok(()));
        assert!(clause(&text_eq(), &[], None, "requires").is_err());
    }

    #[test]
    fn non_boolean_clauses_keep_the_checker_messages() {
        let number = SpecExpr::Number(1);
        assert_eq!(
            check_clause(&number, &[], None, "ensures"),
            Err("ensures clause must be boolean".to_string())
        );
        let condition = SpecExpr::If(
            Box::new(SpecExpr::Number(1)),
            Box::new(SpecExpr::Bool(true)),
            Box::new(SpecExpr::Bool(false)),
        );
        assert_eq!(
            elaborate(&condition, &[], None).map(|e| e.ty),
            Err("if condition must be boolean".to_string())
        );
    }

    #[test]
    fn signedness_follows_the_checked_type() {
        let params = [("x".to_string(), Type::I32)];
        let lt = SpecExpr::Binary(
            BinaryOp::Lt,
            Box::new(SpecExpr::Ident("x".to_string())),
            Box::new(SpecExpr::Number(5)),
        );
        let term = clause(&lt, &params, None, "requires").unwrap();
        assert_eq!(
            term,
            Bool::Compare {
                op: Cmp::Lt,
                lhs: Box::new(Num {
                    signed: true,
                    node: NumNode::Arg(0),
                }),
                rhs: Box::new(Num {
                    signed: false,
                    node: NumNode::Lit(5),
                }),
            }
        );
    }
}
