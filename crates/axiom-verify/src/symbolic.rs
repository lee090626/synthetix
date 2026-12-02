//! Spec expressions as Z3 terms, read from the typed tree the parser builds.
//!
//! Every node yields its value and `defined`: the condition under which
//! computing it does not trap (a division by zero, an index out of bounds, a
//! `-!` below zero). A node's sort is fixed by its type, so nothing here checks
//! that a condition is boolean or an index is a number.

use crate::{bits, literal, signed_overflow};
use axiom_parser::typed::{self, Arith, Arr, Bool, Cmp, Num, NumNode, Term};
use axiom_parser::{SpecExpr, Type};
use z3::ast::{BV, Bool as ZBool};

/// The symbols a spec expression reads: the contract's parameters (and, for a
/// compositional proof, the results of the calls made so far), with their
/// Z3 words in `flat`, in ABI order.
pub(crate) struct Inputs {
    pub(crate) params: Vec<(String, Type)>,
    flat: Vec<BV>,
    /// Each parameter's first word and its width (its length for an array).
    layout: Vec<(usize, usize)>,
    result: BV,
}

impl Inputs {
    pub(crate) fn new(params: Vec<(String, Type)>, flat: Vec<BV>, result: BV) -> Self {
        let mut layout = Vec::with_capacity(params.len());
        let mut offset = 0;
        for (_, ty) in &params {
            let width = match ty {
                Type::FixedArray(_, length) => *length,
                _ => 1,
            };
            layout.push((offset, width));
            offset += width;
        }
        Inputs {
            params,
            flat,
            layout,
            result,
        }
    }

    /// These inputs with one more scalar symbol, `name`, holding `word`.
    pub(crate) fn with_symbol(&self, name: String, ty: Type, word: BV) -> Self {
        let mut params = self.params.clone();
        params.push((name, ty));
        let mut flat = self.flat.clone();
        flat.push(word);
        Inputs::new(params, flat, self.result.clone())
    }
}

/// A value and the condition under which computing it is defined.
#[derive(Clone)]
pub(crate) struct Eval<T> {
    pub(crate) value: T,
    pub(crate) defined: ZBool,
}

/// A value of any sort, as a compositional call takes its arguments.
#[derive(Clone)]
pub(crate) enum Val {
    Bool(ZBool),
    Num(BV),
    Arr(Vec<BV>),
}

/// A `requires` or `ensures` clause, checked by the parser, as a Z3 boolean.
/// `result` is the return type, when `result` is in scope.
pub(crate) fn clause(
    expr: &SpecExpr,
    inputs: &Inputs,
    result: Option<&Type>,
    what: &str,
) -> Result<Eval<ZBool>, String> {
    let term = typed::clause(expr, &inputs.params, result, what)?;
    bool_eval(&term, &mut Cx::new(inputs))
}

/// An `if` condition, as a Z3 boolean.
pub(crate) fn condition(
    expr: &SpecExpr,
    inputs: &Inputs,
    result: Option<&Type>,
) -> Result<Eval<ZBool>, String> {
    let term = typed::condition(expr, &inputs.params, result)?;
    bool_eval(&term, &mut Cx::new(inputs))
}

/// Any spec expression, as a value of its own sort (the arguments of a call).
pub(crate) fn value(
    expr: &SpecExpr,
    inputs: &Inputs,
    result: Option<&Type>,
) -> Result<Eval<Val>, String> {
    let term = typed::elaborate(expr, &inputs.params, result)?
        .term
        .ok_or_else(|| "non-scalar expressions cannot be verified as contracts".to_string())?;
    term_eval(&term, &mut Cx::new(inputs))
}

/// The condition under which evaluating `expr` is defined, for any sort.
pub(crate) fn definedness(
    expr: &SpecExpr,
    inputs: &Inputs,
    result: Option<&Type>,
) -> Result<ZBool, String> {
    Ok(value(expr, inputs, result)?.defined)
}

/// The words of a value, for a call argument. Booleans count as 0 or 1.
pub(crate) fn as_word(value: &Val) -> Result<BV, String> {
    match value {
        Val::Num(word) => Ok(word.clone()),
        Val::Bool(flag) => Ok(flag.ite(&BV::from_u64(1, bits()), &BV::from_u64(0, bits()))),
        Val::Arr(_) => Err("compositional calls cannot pass fixed arrays yet".to_string()),
    }
}

const NOT_IN_CLAUSE: &str =
    "bounded loops and self-calls are only allowed in fn implementation expressions";

struct Cx<'a> {
    inputs: &'a Inputs,
    bools: Vec<ZBool>,
    nums: Vec<BV>,
    arrs: Vec<Vec<BV>>,
}

impl<'a> Cx<'a> {
    fn new(inputs: &'a Inputs) -> Self {
        Cx {
            inputs,
            bools: Vec::new(),
            nums: Vec::new(),
            arrs: Vec::new(),
        }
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

fn certain<T>(value: T) -> Eval<T> {
    Eval {
        value,
        defined: ZBool::from_bool(true),
    }
}

fn and_all(facts: &[ZBool]) -> ZBool {
    let refs: Vec<&ZBool> = facts.iter().collect();
    ZBool::and(&refs)
}

fn zero() -> BV {
    BV::from_u64(0, bits())
}

fn bool_eval(expr: &Bool, cx: &mut Cx<'_>) -> Result<Eval<ZBool>, String> {
    Ok(match expr {
        Bool::Lit(value) => certain(ZBool::from_bool(*value)),
        Bool::Arg(index) => {
            let (offset, _) = cx.inputs.layout[*index];
            certain(cx.inputs.flat[offset].ne(zero()))
        }
        Bool::Result => certain(cx.inputs.result.ne(zero())),
        Bool::Local(slot) => certain(cx.bools[*slot].clone()),
        Bool::Logic { and, lhs, rhs } => {
            let lhs = bool_eval(lhs, cx)?;
            let rhs = bool_eval(rhs, cx)?;
            if *and {
                Eval {
                    value: &lhs.value & &rhs.value,
                    defined: and_all(&[lhs.defined, ZBool::or(&[&lhs.value.not(), &rhs.defined])]),
                }
            } else {
                Eval {
                    value: &lhs.value | &rhs.value,
                    defined: and_all(&[lhs.defined, ZBool::or(&[&lhs.value, &rhs.defined])]),
                }
            }
        }
        Bool::Compare { op, lhs, rhs } => {
            let signed = lhs.signed || rhs.signed;
            let lhs = num_eval(lhs, cx)?;
            let rhs = num_eval(rhs, cx)?;
            Eval {
                value: compare(*op, signed, &lhs.value, &rhs.value),
                defined: and_all(&[lhs.defined, rhs.defined]),
            }
        }
        Bool::BoolEq { negate, lhs, rhs } => {
            let lhs = bool_eval(lhs, cx)?;
            let rhs = bool_eval(rhs, cx)?;
            let equal = lhs.value.eq(&rhs.value);
            Eval {
                value: if *negate { equal.not() } else { equal },
                defined: and_all(&[lhs.defined, rhs.defined]),
            }
        }
        Bool::ArrEq { negate, lhs, rhs } => {
            let lhs = arr_eval(lhs, cx)?;
            let rhs = arr_eval(rhs, cx)?;
            let equalities: Vec<ZBool> = lhs
                .value
                .iter()
                .zip(&rhs.value)
                .map(|(lhs, rhs)| lhs.eq(rhs))
                .collect();
            let refs: Vec<&ZBool> = equalities.iter().collect();
            let equal = ZBool::and(&refs);
            Eval {
                value: if *negate { equal.not() } else { equal },
                defined: and_all(&[lhs.defined, rhs.defined]),
            }
        }
        Bool::If(condition, then_branch, else_branch) => {
            let condition = bool_eval(condition, cx)?;
            let then_branch = bool_eval(then_branch, cx)?;
            let else_branch = bool_eval(else_branch, cx)?;
            Eval {
                value: condition.value.ite(&then_branch.value, &else_branch.value),
                defined: and_all(&[
                    condition.defined.clone(),
                    condition
                        .value
                        .ite(&then_branch.defined, &else_branch.defined),
                ]),
            }
        }
        Bool::Let(let_) => {
            let bound = term_eval(&let_.value, cx)?;
            bind(bound.value, let_.slot, cx);
            let body = bool_eval(&let_.body, cx)?;
            Eval {
                value: body.value,
                defined: and_all(&[bound.defined, body.defined]),
            }
        }
        Bool::For(_) => return Err(NOT_IN_CLAUSE.to_string()),
        Bool::SelfCall(_) => return Err(NOT_IN_CLAUSE.to_string()),
    })
}

fn num_eval(expr: &Num, cx: &mut Cx<'_>) -> Result<Eval<BV>, String> {
    Ok(match &expr.node {
        NumNode::Lit(value) => certain(BV::from_u64(literal(*value)?, bits())),
        NumNode::Arg(index) => {
            let (offset, _) = cx.inputs.layout[*index];
            certain(cx.inputs.flat[offset].clone())
        }
        NumNode::Result => certain(cx.inputs.result.clone()),
        NumNode::Local(slot) => certain(cx.nums[*slot].clone()),
        NumNode::Arith { op, lhs, rhs } => {
            let lhs = num_eval(lhs, cx)?;
            let rhs = num_eval(rhs, cx)?;
            arith(*op, expr.signed, lhs, rhs)?
        }
        NumNode::If(condition, then_branch, else_branch) => {
            let condition = bool_eval(condition, cx)?;
            let then_branch = num_eval(then_branch, cx)?;
            let else_branch = num_eval(else_branch, cx)?;
            Eval {
                value: condition.value.ite(&then_branch.value, &else_branch.value),
                defined: and_all(&[
                    condition.defined.clone(),
                    condition
                        .value
                        .ite(&then_branch.defined, &else_branch.defined),
                ]),
            }
        }
        NumNode::Index(array, index) => {
            let array = arr_eval(array, cx)?;
            let index = num_eval(index, cx)?;
            let length = BV::from_u64(array.value.len() as u64, bits());
            let mut selected = zero();
            for (position, element) in array.value.iter().enumerate().rev() {
                let matches = index.value.eq(BV::from_u64(position as u64, bits()));
                selected = matches.ite(element, &selected);
            }
            Eval {
                value: selected,
                defined: and_all(&[array.defined, index.defined, index.value.bvult(&length)]),
            }
        }
        NumNode::Length(array) => {
            let array = arr_eval(array, cx)?;
            Eval {
                value: BV::from_u64(array.value.len() as u64, bits()),
                defined: array.defined,
            }
        }
        NumNode::Let(let_) => {
            let bound = term_eval(&let_.value, cx)?;
            bind(bound.value, let_.slot, cx);
            let body = num_eval(&let_.body, cx)?;
            Eval {
                value: body.value,
                defined: and_all(&[bound.defined, body.defined]),
            }
        }
        NumNode::For(_) => return Err(NOT_IN_CLAUSE.to_string()),
        NumNode::SelfCall(_) => return Err(NOT_IN_CLAUSE.to_string()),
    })
}

fn arr_eval(expr: &Arr, cx: &mut Cx<'_>) -> Result<Eval<Vec<BV>>, String> {
    Ok(match expr {
        Arr::Arg(index) => {
            let (offset, width) = cx.inputs.layout[*index];
            certain(cx.inputs.flat[offset..offset + width].to_vec())
        }
        Arr::Local(slot) => certain(cx.arrs[*slot].clone()),
        Arr::Update {
            array,
            index,
            value,
        } => {
            let array = arr_eval(array, cx)?;
            let index = num_eval(index, cx)?;
            let value = num_eval(value, cx)?;
            let length = BV::from_u64(array.value.len() as u64, bits());
            let elements = array
                .value
                .iter()
                .enumerate()
                .map(|(position, element)| {
                    index
                        .value
                        .eq(BV::from_u64(position as u64, bits()))
                        .ite(&value.value, element)
                })
                .collect();
            Eval {
                value: elements,
                defined: and_all(&[
                    array.defined,
                    index.defined.clone(),
                    value.defined,
                    index.value.bvult(&length),
                ]),
            }
        }
        Arr::If(condition, then_branch, else_branch) => {
            let condition = bool_eval(condition, cx)?;
            let then_branch = arr_eval(then_branch, cx)?;
            let else_branch = arr_eval(else_branch, cx)?;
            let elements = then_branch
                .value
                .iter()
                .zip(&else_branch.value)
                .map(|(then_word, else_word)| condition.value.ite(then_word, else_word))
                .collect();
            Eval {
                value: elements,
                defined: and_all(&[
                    condition.defined.clone(),
                    condition
                        .value
                        .ite(&then_branch.defined, &else_branch.defined),
                ]),
            }
        }
        Arr::Let(let_) => {
            let bound = term_eval(&let_.value, cx)?;
            bind(bound.value, let_.slot, cx);
            let body = arr_eval(&let_.body, cx)?;
            Eval {
                value: body.value,
                defined: and_all(&[bound.defined, body.defined]),
            }
        }
        Arr::For(_) => return Err(NOT_IN_CLAUSE.to_string()),
    })
}

fn term_eval(term: &Term, cx: &mut Cx<'_>) -> Result<Eval<Val>, String> {
    Ok(match term {
        Term::Bool(term) => {
            let eval = bool_eval(term, cx)?;
            Eval {
                value: Val::Bool(eval.value),
                defined: eval.defined,
            }
        }
        Term::Num(term) => {
            let eval = num_eval(term, cx)?;
            Eval {
                value: Val::Num(eval.value),
                defined: eval.defined,
            }
        }
        Term::Arr(term) => {
            let eval = arr_eval(term, cx)?;
            Eval {
                value: Val::Arr(eval.value),
                defined: eval.defined,
            }
        }
    })
}

fn bind(value: Val, slot: usize, cx: &mut Cx<'_>) {
    match value {
        Val::Bool(value) => set(&mut cx.bools, slot, value),
        Val::Num(value) => set(&mut cx.nums, slot, value),
        Val::Arr(value) => set(&mut cx.arrs, slot, value),
    }
}

fn compare(op: Cmp, signed: bool, lhs: &BV, rhs: &BV) -> ZBool {
    match (op, signed) {
        (Cmp::Eq, _) => lhs.eq(rhs),
        (Cmp::Ne, _) => lhs.ne(rhs),
        (Cmp::Lt, false) => lhs.bvult(rhs),
        (Cmp::Le, false) => lhs.bvule(rhs),
        (Cmp::Gt, false) => lhs.bvugt(rhs),
        (Cmp::Ge, false) => lhs.bvuge(rhs),
        (Cmp::Lt, true) => lhs.bvslt(rhs),
        (Cmp::Le, true) => lhs.bvsle(rhs),
        (Cmp::Gt, true) => lhs.bvsgt(rhs),
        (Cmp::Ge, true) => lhs.bvsge(rhs),
    }
}

/// An arithmetic node. Its definedness keeps the conditions the old
/// evaluator required: `-!` stays at or above 0, and `/` and `%` need a
/// non-zero divisor and, when signed, no `i32::MIN / -1`.
fn arith(op: Arith, signed: bool, lhs: Eval<BV>, rhs: Eval<BV>) -> Result<Eval<BV>, String> {
    let base = and_all(&[lhs.defined.clone(), rhs.defined.clone()]);
    let (left, right) = (lhs.value, rhs.value);
    Ok(match op {
        Arith::Add => Eval {
            value: &left + &right,
            defined: base,
        },
        Arith::Sub => Eval {
            value: &left - &right,
            defined: base,
        },
        Arith::SubChecked => {
            if signed {
                return Err("checked subtraction is only supported for u32".to_string());
            }
            Eval {
                value: &left - &right,
                defined: and_all(&[base, left.bvuge(&right)]),
            }
        }
        Arith::Mul => Eval {
            value: &left * &right,
            defined: base,
        },
        Arith::Div | Arith::Rem => {
            let value = match (op, signed) {
                (Arith::Div, true) => left.bvsdiv(&right),
                (Arith::Div, false) => left.bvudiv(&right),
                (_, true) => left.bvsrem(&right),
                (_, false) => left.bvurem(&right),
            };
            let mut facts = vec![base, right.eq(zero()).not()];
            if signed {
                facts.push(signed_overflow(&left, &right).not());
            }
            Eval {
                value,
                defined: and_all(&facts),
            }
        }
        Arith::Shl => Eval {
            value: left.bvshl(right.bvand(BV::from_u64(u64::from(bits() - 1), bits()))),
            defined: base,
        },
        Arith::And => Eval {
            value: left.bvand(&right),
            defined: base,
        },
        Arith::Or => Eval {
            value: left.bvor(&right),
            defined: base,
        },
        Arith::Xor => Eval {
            value: left.bvxor(&right),
            defined: base,
        },
    })
}
