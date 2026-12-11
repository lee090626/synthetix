//! A `fn` return expression as an AMI expression, read from the typed tree.
//!
//! Each node lowers to its value and `defined`: the condition under which the
//! value is computed without a trap. The expressions produced here have the
//! shapes of the previous lowering, so every emitter built on the AMI is
//! unchanged.

use crate::literal;
use axiom_ami::Expr;
use axiom_parser::typed::{self, Arith, Arr, Bool, Loop, Num, NumNode, Term};
use axiom_parser::{Contract, MAX_VERIFIED_RECURSION_DEPTH};

/// A boolean or a number: its expression and the condition it is defined under.
#[derive(Clone)]
struct Sc {
    expr: Expr,
    defined: Expr,
}

/// A fixed array: its words and the condition it is defined under.
#[derive(Clone)]
struct Ar {
    elements: Vec<Expr>,
    defined: Expr,
}

/// Any lowered value, so loops and `let`s can hold one of either kind.
trait Lowered: Clone {
    fn defined(&self) -> &Expr;
    fn with_defined(self, additional: Expr) -> Self;
}

impl Lowered for Sc {
    fn defined(&self) -> &Expr {
        &self.defined
    }
    fn with_defined(self, additional: Expr) -> Self {
        Sc {
            defined: and_expr(additional, self.defined),
            ..self
        }
    }
}

impl Lowered for Ar {
    fn defined(&self) -> &Expr {
        &self.defined
    }
    fn with_defined(self, additional: Expr) -> Self {
        Ar {
            defined: and_expr(additional, self.defined),
            ..self
        }
    }
}

struct Cx<'a> {
    /// Each parameter's first word and its width, in ABI order.
    layout: Vec<(usize, usize)>,
    /// The `fn` body, which a structural recursion lowers again.
    body: &'a Term,
    /// The measure of the recursive call being lowered: it replaces the first
    /// parameter, and is defined.
    measure: Option<Sc>,
    depth: u32,
    bools: Vec<Sc>,
    nums: Vec<Sc>,
    arrs: Vec<Ar>,
}

/// Lowers the root of a `fn` body. A `fn` returns a number or a boolean.
pub(crate) fn implementation(term: &Term, contract: &Contract) -> Result<Expr, String> {
    let (offsets, _) = axiom_parser::verified_abi_layout(&contract.params)?;
    let layout = contract
        .params
        .iter()
        .zip(offsets)
        .map(|(param, offset)| match &param.ty {
            axiom_parser::Type::FixedArray(_, length) => (offset, *length),
            _ => (offset, 1),
        })
        .collect();
    let mut cx = Cx {
        layout,
        body: term,
        measure: None,
        depth: 0,
        bools: Vec::new(),
        nums: Vec::new(),
        arrs: Vec::new(),
    };
    let root = scalar_term(term, &mut cx)?;
    match root.defined {
        Expr::Const(1) => Ok(root.expr),
        defined => Ok(Expr::Guard {
            condition: Box::new(defined),
            value: Box::new(root.expr),
        }),
    }
}

/// Stores `value` in `slot`. Slots are allocated in stack order, so a slot is
/// either in use already or is the next one.
fn set<T>(slots: &mut Vec<T>, slot: usize, value: T) {
    if slot < slots.len() {
        slots[slot] = value;
    } else {
        slots.push(value);
    }
}

fn bind_bool(cx: &mut Cx<'_>, slot: usize, value: Sc) {
    set(&mut cx.bools, slot, value);
}

fn bind_num(cx: &mut Cx<'_>, slot: usize, value: Sc) {
    set(&mut cx.nums, slot, value);
}

fn bind_arr(cx: &mut Cx<'_>, slot: usize, value: Ar) {
    set(&mut cx.arrs, slot, value);
}

fn constant(value: u64) -> Sc {
    Sc {
        expr: Expr::Const(value),
        defined: Expr::Const(1),
    }
}

fn arg_index(offset: usize) -> Result<u8, String> {
    u8::try_from(offset).map_err(|_| "verified ABI exceeds 256 flattened inputs".to_string())
}

fn param_scalar(cx: &Cx<'_>, index: usize) -> Result<Sc, String> {
    if index == 0 {
        if let Some(measure) = &cx.measure {
            return Ok(measure.clone());
        }
    }
    let (offset, _) = cx.layout[index];
    Ok(Sc {
        expr: Expr::Arg(arg_index(offset)?),
        defined: Expr::Const(1),
    })
}

fn param_array(cx: &Cx<'_>, index: usize) -> Result<Ar, String> {
    let (offset, width) = cx.layout[index];
    let elements = (0..width)
        .map(|element| arg_index(offset + element).map(Expr::Arg))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Ar {
        elements,
        defined: Expr::Const(1),
    })
}

fn scalar_term(term: &Term, cx: &mut Cx<'_>) -> Result<Sc, String> {
    match term {
        Term::Bool(term) => bool_lower(term, cx),
        Term::Num(term) => num_lower(term, cx),
        Term::Arr(_) => Err("fn return expression must be scalar".to_string()),
    }
}

/// Binds the value of `term` to `slot`, in the bank of its sort, and returns
/// its definedness.
fn bind_term(term: &Term, slot: usize, cx: &mut Cx<'_>) -> Result<Expr, String> {
    Ok(match term {
        Term::Bool(term) => {
            let value = bool_lower(term, cx)?;
            let defined = value.defined.clone();
            bind_bool(cx, slot, value);
            defined
        }
        Term::Num(term) => {
            let value = num_lower(term, cx)?;
            let defined = value.defined.clone();
            bind_num(cx, slot, value);
            defined
        }
        Term::Arr(term) => {
            let value = arr_lower(term, cx)?;
            let defined = value.defined.clone();
            bind_arr(cx, slot, value);
            defined
        }
    })
}

fn bool_lower(expr: &Bool, cx: &mut Cx<'_>) -> Result<Sc, String> {
    Ok(match expr {
        Bool::Lit(value) => constant(u64::from(*value)),
        Bool::Arg(index) => param_scalar(cx, *index)?,
        Bool::Result => return Err(RESULT_IN_FN.to_string()),
        Bool::Local(slot) => cx.bools[*slot].clone(),
        Bool::Logic { and, lhs, rhs } => {
            let lhs = bool_lower(lhs, cx)?;
            let rhs = bool_lower(rhs, cx)?;
            if *and {
                let defined = and_expr(
                    lhs.defined,
                    Expr::Select {
                        condition: Box::new(lhs.expr.clone()),
                        then_branch: Box::new(rhs.defined),
                        else_branch: Box::new(Expr::Const(1)),
                    },
                );
                Sc {
                    expr: Expr::And(Box::new(lhs.expr), Box::new(rhs.expr)),
                    defined,
                }
            } else {
                let defined = and_expr(
                    lhs.defined,
                    Expr::Select {
                        condition: Box::new(lhs.expr.clone()),
                        then_branch: Box::new(Expr::Const(1)),
                        else_branch: Box::new(rhs.defined),
                    },
                );
                Sc {
                    expr: Expr::Or(Box::new(lhs.expr), Box::new(rhs.expr)),
                    defined,
                }
            }
        }
        Bool::Compare { op, lhs, rhs } => {
            let signed = lhs.signed || rhs.signed;
            let lhs = num_lower(lhs, cx)?;
            let rhs = num_lower(rhs, cx)?;
            let expr = compare_expr(op, signed, lhs.expr, rhs.expr);
            Sc {
                expr,
                defined: and_expr(lhs.defined, rhs.defined),
            }
        }
        Bool::BoolEq { negate, lhs, rhs } => {
            let lhs = bool_lower(lhs, cx)?;
            let rhs = bool_lower(rhs, cx)?;
            let expr = if *negate {
                Expr::Ne(Box::new(lhs.expr), Box::new(rhs.expr))
            } else {
                Expr::Eq(Box::new(lhs.expr), Box::new(rhs.expr))
            };
            Sc {
                expr,
                defined: and_expr(lhs.defined, rhs.defined),
            }
        }
        Bool::ArrEq { negate, lhs, rhs } => {
            let lhs = arr_lower(lhs, cx)?;
            let rhs = arr_lower(rhs, cx)?;
            let defined = and_expr(lhs.defined, rhs.defined);
            let mut comparisons = lhs
                .elements
                .into_iter()
                .zip(rhs.elements)
                .map(|(lhs, rhs)| {
                    if *negate {
                        Expr::Ne(Box::new(lhs), Box::new(rhs))
                    } else {
                        Expr::Eq(Box::new(lhs), Box::new(rhs))
                    }
                });
            let first = comparisons
                .next()
                .ok_or_else(|| "fixed arrays cannot be empty".to_string())?;
            let expr = comparisons.fold(first, |combined, next| {
                if *negate {
                    or_expr(combined, next)
                } else {
                    and_expr(combined, next)
                }
            });
            Sc { expr, defined }
        }
        Bool::If(condition, then_branch, else_branch) => {
            let condition = bool_lower(condition, cx)?;
            let then_branch = bool_lower(then_branch, cx)?;
            let else_branch = bool_lower(else_branch, cx)?;
            let defined = Expr::And(
                Box::new(condition.defined),
                Box::new(Expr::Select {
                    condition: Box::new(condition.expr.clone()),
                    then_branch: Box::new(then_branch.defined),
                    else_branch: Box::new(else_branch.defined),
                }),
            );
            Sc {
                expr: Expr::Select {
                    condition: Box::new(condition.expr),
                    then_branch: Box::new(then_branch.expr),
                    else_branch: Box::new(else_branch.expr),
                },
                defined,
            }
        }
        Bool::Let(let_) => {
            let defined = bind_term(&let_.value, let_.slot, cx)?;
            bool_lower(&let_.body, cx)?.with_defined(defined)
        }
        Bool::For(loop_) => lower_loop(loop_, cx, bool_lower, bind_bool)?,
        Bool::SelfCall(term) => self_call(term, cx)?,
    })
}

fn num_lower(expr: &Num, cx: &mut Cx<'_>) -> Result<Sc, String> {
    Ok(match &expr.node {
        NumNode::Lit(value) => constant(literal(*value)?),
        NumNode::Arg(index) => param_scalar(cx, *index)?,
        NumNode::Result => return Err(RESULT_IN_FN.to_string()),
        NumNode::Local(slot) => cx.nums[*slot].clone(),
        NumNode::Arith { op, lhs, rhs } => {
            let signed = expr.signed;
            let lhs = num_lower(lhs, cx)?;
            let rhs = num_lower(rhs, cx)?;
            arith_lower(op, signed, lhs, rhs)
        }
        NumNode::If(condition, then_branch, else_branch) => {
            let condition = bool_lower(condition, cx)?;
            let then_branch = num_lower(then_branch, cx)?;
            let else_branch = num_lower(else_branch, cx)?;
            let defined = Expr::And(
                Box::new(condition.defined),
                Box::new(Expr::Select {
                    condition: Box::new(condition.expr.clone()),
                    then_branch: Box::new(then_branch.defined),
                    else_branch: Box::new(else_branch.defined),
                }),
            );
            Sc {
                expr: Expr::Select {
                    condition: Box::new(condition.expr),
                    then_branch: Box::new(then_branch.expr),
                    else_branch: Box::new(else_branch.expr),
                },
                defined,
            }
        }
        NumNode::Index(array, index) => {
            let array = arr_lower(array, cx)?;
            let index = num_lower(index, cx)?;
            let in_bounds = Expr::Lt(
                Box::new(index.expr.clone()),
                Box::new(Expr::Const(array.elements.len() as u64)),
            );
            Sc {
                expr: Expr::ArrayGet {
                    elements: array.elements,
                    index: Box::new(index.expr),
                },
                defined: and_expr(and_expr(array.defined, index.defined), in_bounds),
            }
        }
        NumNode::Length(array) => {
            let array = arr_lower(array, cx)?;
            Sc {
                expr: Expr::Const(array.elements.len() as u64),
                defined: array.defined,
            }
        }
        NumNode::Let(let_) => {
            let defined = bind_term(&let_.value, let_.slot, cx)?;
            num_lower(&let_.body, cx)?.with_defined(defined)
        }
        NumNode::For(loop_) => lower_loop(loop_, cx, num_lower, bind_num)?,
        NumNode::SelfCall(term) => self_call(term, cx)?,
    })
}

fn arr_lower(expr: &Arr, cx: &mut Cx<'_>) -> Result<Ar, String> {
    Ok(match expr {
        Arr::Arg(index) => param_array(cx, *index)?,
        Arr::Local(slot) => cx.arrs[*slot].clone(),
        Arr::Update {
            array,
            index,
            value,
        } => {
            let array = arr_lower(array, cx)?;
            let index = num_lower(index, cx)?;
            let value = num_lower(value, cx)?;
            let in_bounds = Expr::Lt(
                Box::new(index.expr.clone()),
                Box::new(Expr::Const(array.elements.len() as u64)),
            );
            let elements = array
                .elements
                .into_iter()
                .enumerate()
                .map(|(position, element)| Expr::Select {
                    condition: Box::new(Expr::Eq(
                        Box::new(index.expr.clone()),
                        Box::new(Expr::Const(position as u64)),
                    )),
                    then_branch: Box::new(value.expr.clone()),
                    else_branch: Box::new(element),
                })
                .collect();
            Ar {
                elements,
                defined: and_expr(
                    and_expr(array.defined, index.defined),
                    and_expr(value.defined, in_bounds),
                ),
            }
        }
        Arr::If(condition, then_branch, else_branch) => {
            let condition = bool_lower(condition, cx)?;
            let then_branch = arr_lower(then_branch, cx)?;
            let else_branch = arr_lower(else_branch, cx)?;
            let defined = Expr::And(
                Box::new(condition.defined),
                Box::new(Expr::Select {
                    condition: Box::new(condition.expr.clone()),
                    then_branch: Box::new(then_branch.defined),
                    else_branch: Box::new(else_branch.defined),
                }),
            );
            let elements = then_branch
                .elements
                .into_iter()
                .zip(else_branch.elements)
                .map(|(then_word, else_word)| Expr::Select {
                    condition: Box::new(condition.expr.clone()),
                    then_branch: Box::new(then_word),
                    else_branch: Box::new(else_word),
                })
                .collect();
            Ar { elements, defined }
        }
        Arr::Let(let_) => {
            let defined = bind_term(&let_.value, let_.slot, cx)?;
            arr_lower(&let_.body, cx)?.with_defined(defined)
        }
        Arr::For(loop_) => lower_loop(loop_, cx, arr_lower, bind_arr)?,
    })
}

/// A bounded loop: the invariant holds before every step and at the end, and
/// the loop is defined when each step is.
fn lower_loop<T, V: Lowered>(
    loop_: &Loop<T>,
    cx: &mut Cx<'_>,
    lower: fn(&T, &mut Cx<'_>) -> Result<V, String>,
    bind: fn(&mut Cx<'_>, usize, V),
) -> Result<V, String> {
    let mut current = lower(&loop_.initial, cx)?;
    let mut loop_defined = current.defined().clone();
    for iteration in loop_.start..loop_.end {
        bind_num(cx, loop_.index, constant(u64::from(iteration)));
        bind(cx, loop_.acc, current.clone());
        let invariant = bool_lower(&loop_.invariant, cx)?;
        loop_defined = and_expr(loop_defined, and_expr(invariant.defined, invariant.expr));
        current = lower(&loop_.body, cx)?;
        loop_defined = and_expr(loop_defined, current.defined().clone());
    }
    bind_num(cx, loop_.index, constant(u64::from(loop_.end)));
    bind(cx, loop_.acc, current.clone());
    let invariant = bool_lower(&loop_.invariant, cx)?;
    loop_defined = and_expr(loop_defined, and_expr(invariant.defined, invariant.expr));
    Ok(current.with_defined(loop_defined))
}

/// A structural recursion: its measure is the argument, and the body is
/// lowered again with that measure, up to the depth bound. Past the bound the
/// call is undefined.
fn self_call(term: &Term, cx: &mut Cx<'_>) -> Result<Sc, String> {
    if cx.depth >= MAX_VERIFIED_RECURSION_DEPTH {
        return Ok(Sc {
            expr: Expr::Const(0),
            defined: Expr::Const(0),
        });
    }
    let argument = scalar_term(term, cx)?;
    let argument_defined = argument.defined.clone();
    let mut recursive = Cx {
        layout: cx.layout.clone(),
        body: cx.body,
        measure: Some(Sc {
            expr: argument.expr,
            defined: Expr::Const(1),
        }),
        depth: cx.depth + 1,
        bools: Vec::new(),
        nums: Vec::new(),
        arrs: Vec::new(),
    };
    let body = cx.body;
    Ok(scalar_term(body, &mut recursive)?.with_defined(argument_defined))
}

const RESULT_IN_FN: &str = "result is not available in a fn return expression";

fn arith_lower(op: &Arith, signed: bool, lhs: Sc, rhs: Sc) -> Sc {
    let defined = match op {
        Arith::SubChecked => and_expr(
            and_expr(lhs.defined.clone(), rhs.defined.clone()),
            Expr::Ge(Box::new(lhs.expr.clone()), Box::new(rhs.expr.clone())),
        ),
        Arith::Div | Arith::Rem if signed => and_expr(
            and_expr(lhs.defined.clone(), rhs.defined.clone()),
            and_expr(
                Expr::Ne(Box::new(rhs.expr.clone()), Box::new(Expr::Const(0))),
                Expr::Select {
                    condition: Box::new(Expr::Eq(
                        Box::new(lhs.expr.clone()),
                        Box::new(Expr::Const(crate::signed_min())),
                    )),
                    then_branch: Box::new(Expr::Ne(
                        Box::new(rhs.expr.clone()),
                        Box::new(Expr::Const(crate::mask())),
                    )),
                    else_branch: Box::new(Expr::Const(1)),
                },
            ),
        ),
        Arith::Div | Arith::Rem => and_expr(
            and_expr(lhs.defined.clone(), rhs.defined.clone()),
            Expr::Ne(Box::new(rhs.expr.clone()), Box::new(Expr::Const(0))),
        ),
        _ => and_expr(lhs.defined.clone(), rhs.defined.clone()),
    };
    let (l, r) = (Box::new(lhs.expr), Box::new(rhs.expr));
    let expr = match op {
        Arith::Add => Expr::Add(l, r),
        Arith::Sub | Arith::SubChecked => Expr::Sub(l, r),
        Arith::Mul => Expr::Mul(l, r),
        Arith::Div if signed => Expr::SDiv(l, r),
        Arith::Div => Expr::Div(l, r),
        Arith::Rem if signed => Expr::SRem(l, r),
        Arith::Rem => Expr::Rem(l, r),
        Arith::Shl => Expr::Shl(l, r),
        Arith::And => Expr::BitAnd(l, r),
        Arith::Or => Expr::BitOr(l, r),
        Arith::Xor => Expr::BitXor(l, r),
    };
    Sc { expr, defined }
}

fn compare_expr(op: &typed::Cmp, signed: bool, lhs: Expr, rhs: Expr) -> Expr {
    let (l, r) = (Box::new(lhs), Box::new(rhs));
    match (op, signed) {
        (typed::Cmp::Eq, _) => Expr::Eq(l, r),
        (typed::Cmp::Ne, _) => Expr::Ne(l, r),
        (typed::Cmp::Lt, true) => Expr::SLt(l, r),
        (typed::Cmp::Le, true) => Expr::SLe(l, r),
        (typed::Cmp::Gt, true) => Expr::SGt(l, r),
        (typed::Cmp::Ge, true) => Expr::SGe(l, r),
        (typed::Cmp::Lt, false) => Expr::Lt(l, r),
        (typed::Cmp::Le, false) => Expr::Le(l, r),
        (typed::Cmp::Gt, false) => Expr::Gt(l, r),
        (typed::Cmp::Ge, false) => Expr::Ge(l, r),
    }
}

fn and_expr(lhs: Expr, rhs: Expr) -> Expr {
    match (lhs, rhs) {
        (Expr::Const(0), _) | (_, Expr::Const(0)) => Expr::Const(0),
        (Expr::Const(1), rhs) => rhs,
        (lhs, Expr::Const(1)) => lhs,
        (lhs, rhs) => Expr::And(Box::new(lhs), Box::new(rhs)),
    }
}

fn or_expr(lhs: Expr, rhs: Expr) -> Expr {
    match (lhs, rhs) {
        (Expr::Const(1), _) | (_, Expr::Const(1)) => Expr::Const(1),
        (Expr::Const(0), rhs) => rhs,
        (lhs, Expr::Const(0)) => lhs,
        (lhs, rhs) => Expr::Or(Box::new(lhs), Box::new(rhs)),
    }
}
