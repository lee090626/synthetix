//! Spec expressions in the synthesis search, read from the typed tree.
//!
//! The clauses are checked once, when the search starts. Evaluating one for a
//! candidate and a sample allocates nothing: the values are inline, and the
//! `let` and loop slots are fixed arrays. A node's sort is fixed by its type,
//! so nothing here checks that a condition is boolean or an index a number.

use super::{ArrayValue, SpecError};
use axiom_ami::Expr;
use axiom_parser::typed::{self, Arith, Arr, Bool, Cmp, Loop, Num, NumNode, Term};
use axiom_parser::{Contract, Type};

/// `let` and loop slots per sort. A deeper nesting is refused.
const SLOTS: usize = 16;

/// The contract's clauses, checked and typed.
pub(crate) struct Clauses {
    requires: Vec<Bool>,
    ensures: Vec<Bool>,
    /// Each parameter's first word and its width, in ABI order.
    layout: Vec<(usize, usize)>,
}

fn params_of(contract: &Contract) -> Vec<(String, Type)> {
    contract
        .params
        .iter()
        .map(|param| (param.name.clone(), param.ty.clone()))
        .collect()
}

impl Clauses {
    pub(crate) fn new(contract: &Contract) -> Result<Clauses, String> {
        let params = params_of(contract);
        let requires = contract
            .requires
            .iter()
            .map(|clause| typed::clause(clause, &params, Some(&contract.return_type), "requires"))
            .collect::<Result<Vec<_>, _>>()?;
        let ensures = contract
            .ensures
            .iter()
            .map(|clause| typed::clause(clause, &params, Some(&contract.return_type), "ensures"))
            .collect::<Result<Vec<_>, _>>()?;
        let (offsets, _) = axiom_parser::verified_abi_layout(&contract.params)?;
        let layout = contract
            .params
            .iter()
            .zip(offsets)
            .map(|(param, offset)| match &param.ty {
                Type::FixedArray(_, length) => (offset, *length),
                _ => (offset, 1),
            })
            .collect();
        Ok(Clauses {
            requires,
            ensures,
            layout,
        })
    }

    /// Whether every `requires` clause holds for `args`, with `result` as the
    /// candidate's answer.
    pub(crate) fn requires(&self) -> &[Bool] {
        &self.requires
    }

    /// Whether `clause` holds for `args`, with `result` as the candidate's answer.
    pub(crate) fn holds(&self, clause: &Bool, args: &[u32], result: u32) -> bool {
        let mut env = Env::new(args, &self.layout, result);
        matches!(bool_eval(clause, &mut env), Ok(true))
    }

    pub(crate) fn requires_hold(&self, args: &[u32], result: u32) -> bool {
        self.requires
            .iter()
            .all(|clause| self.holds(clause, args, result))
    }

    /// Whether every `ensures` clause holds for `args` and the candidate's answer.
    pub(crate) fn ensures_hold(&self, args: &[u32], result: u32) -> bool {
        self.ensures
            .iter()
            .all(|clause| self.holds(clause, args, result))
    }

    /// The `requires` clauses on `args`, reporting the first that does not
    /// evaluate.
    pub(crate) fn check_requires(&self, args: &[u32]) -> Result<(), String> {
        let mut env = Env::new(args, &self.layout, 0);
        for clause in &self.requires {
            if !bool_eval(clause, &mut env).map_err(|error| error.to_string())? {
                return Err("input violates a requires clause".to_string());
            }
        }
        Ok(())
    }
}

/// The inputs, the answer, and the slots bound so far.
struct Env<'a> {
    args: &'a [u32],
    layout: &'a [(usize, usize)],
    result: u32,
    bools: [bool; SLOTS],
    nums: [u32; SLOTS],
    arrs: [ArrayValue; SLOTS],
}

impl<'a> Env<'a> {
    fn new(args: &'a [u32], layout: &'a [(usize, usize)], result: u32) -> Self {
        Env {
            args,
            layout,
            result,
            bools: [false; SLOTS],
            nums: [0; SLOTS],
            arrs: [ArrayValue::EMPTY; SLOTS],
        }
    }
}

fn slot_in_range(slot: usize) -> Result<usize, SpecError> {
    if slot < SLOTS {
        Ok(slot)
    } else {
        Err(SpecError::Message(
            "expressions nest too deeply to evaluate",
        ))
    }
}

fn bool_eval(expr: &Bool, env: &mut Env<'_>) -> Result<bool, SpecError> {
    Ok(match expr {
        Bool::Lit(value) => *value,
        Bool::Arg(index) => env.args[env.layout[*index].0] != 0,
        Bool::Result => env.result != 0,
        Bool::Local(slot) => env.bools[slot_in_range(*slot)?],
        Bool::Logic { and, lhs, rhs } => {
            let lhs = bool_eval(lhs, env)?;
            // The right side runs only when the left side does not decide it.
            if lhs == *and {
                bool_eval(rhs, env)?
            } else {
                lhs
            }
        }
        Bool::Compare { op, lhs, rhs } => {
            let signed = lhs.signed || rhs.signed;
            let lhs = num_eval(lhs, env)?;
            let rhs = num_eval(rhs, env)?;
            compare(*op, signed, lhs, rhs)
        }
        Bool::BoolEq { negate, lhs, rhs } => {
            let lhs = bool_eval(lhs, env)?;
            let rhs = bool_eval(rhs, env)?;
            (lhs == rhs) != *negate
        }
        Bool::ArrEq { negate, lhs, rhs } => {
            let lhs = arr_eval(lhs, env)?;
            let rhs = arr_eval(rhs, env)?;
            (lhs == rhs) != *negate
        }
        Bool::If(condition, then_branch, else_branch) => {
            if bool_eval(condition, env)? {
                bool_eval(then_branch, env)?
            } else {
                bool_eval(else_branch, env)?
            }
        }
        Bool::Let(let_) => {
            bind(&let_.value, let_.slot, env)?;
            bool_eval(&let_.body, env)?
        }
        Bool::For(loop_) => run_loop(loop_, env, bool_eval, bind_bool)?,
        Bool::SelfCall(_) => return Err(SpecError::Message(NOT_IN_CLAUSE)),
    })
}

const NOT_IN_CLAUSE: &str =
    "bounded loops and self-calls are only allowed in fn implementation expressions";

fn num_eval(expr: &Num, env: &mut Env<'_>) -> Result<u32, SpecError> {
    Ok(match &expr.node {
        NumNode::Lit(value) => *value as u32,
        NumNode::Arg(index) => env.args[env.layout[*index].0],
        NumNode::Result => env.result,
        NumNode::Local(slot) => env.nums[slot_in_range(*slot)?],
        NumNode::Arith { op, lhs, rhs } => {
            let lhs = num_eval(lhs, env)?;
            let rhs = num_eval(rhs, env)?;
            arith(*op, expr.signed, lhs, rhs)?
        }
        NumNode::If(condition, then_branch, else_branch) => {
            if bool_eval(condition, env)? {
                num_eval(then_branch, env)?
            } else {
                num_eval(else_branch, env)?
            }
        }
        NumNode::Index(array, index) => {
            let elements = arr_eval(array, env)?;
            let index_bits = num_eval(index, env)?;
            let at = checked_index(index_bits, index.signed, elements.len())?;
            elements[at]
        }
        NumNode::Length(array) => arr_eval(array, env)?.len() as u32,
        NumNode::Let(let_) => {
            bind(&let_.value, let_.slot, env)?;
            num_eval(&let_.body, env)?
        }
        NumNode::For(loop_) => run_loop(loop_, env, num_eval, bind_num)?,
        NumNode::SelfCall(_) => return Err(SpecError::Message(NOT_IN_CLAUSE)),
    })
}

fn arr_eval(expr: &Arr, env: &mut Env<'_>) -> Result<ArrayValue, SpecError> {
    Ok(match expr {
        Arr::Arg(index) => {
            let (offset, width) = env.layout[*index];
            ArrayValue::from_words(&env.args[offset..offset + width]).ok_or(SpecError::Message(
                "verified array is longer than the verified limit",
            ))?
        }
        Arr::Local(slot) => env.arrs[slot_in_range(*slot)?],
        Arr::Update {
            array,
            index,
            value,
        } => {
            let mut elements = arr_eval(array, env)?;
            let index_bits = num_eval(index, env)?;
            let value = num_eval(value, env)?;
            let at = checked_index(index_bits, index.signed, elements.len())?;
            elements[at] = value;
            elements
        }
        Arr::If(condition, then_branch, else_branch) => {
            if bool_eval(condition, env)? {
                arr_eval(then_branch, env)?
            } else {
                arr_eval(else_branch, env)?
            }
        }
        Arr::Let(let_) => {
            bind(&let_.value, let_.slot, env)?;
            arr_eval(&let_.body, env)?
        }
        Arr::For(loop_) => run_loop(loop_, env, arr_eval, bind_arr)?,
    })
}

fn bind(term: &Term, slot: usize, env: &mut Env<'_>) -> Result<(), SpecError> {
    let slot = slot_in_range(slot)?;
    match term {
        Term::Bool(term) => {
            let value = bool_eval(term, env)?;
            env.bools[slot] = value;
        }
        Term::Num(term) => {
            let value = num_eval(term, env)?;
            env.nums[slot] = value;
        }
        Term::Arr(term) => {
            let value = arr_eval(term, env)?;
            env.arrs[slot] = value;
        }
    }
    Ok(())
}

fn bind_bool(env: &mut Env<'_>, slot: usize, value: bool) {
    env.bools[slot] = value;
}

fn bind_num(env: &mut Env<'_>, slot: usize, value: u32) {
    env.nums[slot] = value;
}

fn bind_arr(env: &mut Env<'_>, slot: usize, value: ArrayValue) {
    env.arrs[slot] = value;
}

/// A bounded loop: the invariant holds before every step and at the end.
fn run_loop<T, V: Copy>(
    loop_: &Loop<T>,
    env: &mut Env<'_>,
    eval: fn(&T, &mut Env<'_>) -> Result<V, SpecError>,
    bind_acc: fn(&mut Env<'_>, usize, V),
) -> Result<V, SpecError> {
    let index = slot_in_range(loop_.index)?;
    let acc = slot_in_range(loop_.acc)?;
    let mut current = eval(&loop_.initial, env)?;
    for iteration in loop_.start..loop_.end {
        bind_num(env, index, iteration);
        bind_acc(env, acc, current);
        if !bool_eval(&loop_.invariant, env)? {
            return Err(SpecError::Message("loop invariant failed"));
        }
        current = eval(&loop_.body, env)?;
    }
    bind_num(env, index, loop_.end);
    bind_acc(env, acc, current);
    if bool_eval(&loop_.invariant, env)? {
        Ok(current)
    } else {
        Err(SpecError::Message("loop invariant failed"))
    }
}

fn compare(op: Cmp, signed: bool, lhs: u32, rhs: u32) -> bool {
    let order = if signed {
        (lhs as i32).cmp(&(rhs as i32))
    } else {
        lhs.cmp(&rhs)
    };
    match op {
        Cmp::Eq => lhs == rhs,
        Cmp::Ne => lhs != rhs,
        Cmp::Lt => order.is_lt(),
        Cmp::Le => order.is_le(),
        Cmp::Gt => order.is_gt(),
        Cmp::Ge => order.is_ge(),
    }
}

fn arith(op: Arith, signed: bool, lhs: u32, rhs: u32) -> Result<u32, SpecError> {
    Ok(match op {
        Arith::Add => lhs.wrapping_add(rhs),
        Arith::Sub => lhs.wrapping_sub(rhs),
        Arith::SubChecked => {
            if signed {
                return Err(SpecError::Message(
                    "checked subtraction is only supported for u32",
                ));
            }
            lhs.checked_sub(rhs)
                .ok_or(SpecError::Message("subtraction below 0"))?
        }
        Arith::Mul => lhs.wrapping_mul(rhs),
        Arith::Div if signed => (lhs as i32)
            .checked_div(rhs as i32)
            .ok_or(SpecError::Message("division by zero or overflow"))?
            as u32,
        Arith::Div => lhs
            .checked_div(rhs)
            .ok_or(SpecError::Message("division by zero"))?,
        Arith::Rem if signed => (lhs as i32)
            .checked_rem(rhs as i32)
            .ok_or(SpecError::Message("division by zero or overflow"))?
            as u32,
        Arith::Rem => lhs
            .checked_rem(rhs)
            .ok_or(SpecError::Message("division by zero"))?,
        Arith::Shl => lhs.wrapping_shl(rhs & 31),
        Arith::And => lhs & rhs,
        Arith::Or => lhs | rhs,
        Arith::Xor => lhs ^ rhs,
    })
}

fn checked_index(bits: u32, signed: bool, length: usize) -> Result<usize, SpecError> {
    if signed && (bits as i32) < 0 {
        return Err(SpecError::Message("fixed array index is negative"));
    }
    let index = bits as usize;
    if index >= length {
        return Err(SpecError::IndexOutOfBounds(index));
    }
    Ok(index)
}

/// The AMI for a scalar expression. `lower_bool` and `lower_num` mirror the
/// shapes the candidate search has always produced.
struct Lowering {
    layout: Vec<(usize, usize)>,
    bools: Vec<Expr>,
    nums: Vec<Expr>,
}

const NON_SCALAR: &str = "non-scalar expressions cannot be lowered to WASM";

fn lowering_slot(slots: &mut Vec<Expr>, slot: usize, value: Expr) -> Result<(), String> {
    if slot >= SLOTS {
        return Err("expressions nest too deeply to lower".to_string());
    }
    if slot < slots.len() {
        slots[slot] = value;
    } else {
        slots.push(value);
    }
    Ok(())
}

impl Lowering {
    fn arg(&self, index: usize) -> Result<Expr, String> {
        let (offset, _) = self.layout[index];
        Ok(Expr::Arg(u8::try_from(offset).map_err(|_| {
            "verified ABI exceeds 256 flattened inputs".to_string()
        })?))
    }

    fn bool_expr(&mut self, expr: &Bool) -> Result<Expr, String> {
        Ok(match expr {
            Bool::Lit(value) => Expr::Const(u64::from(*value)),
            Bool::Arg(index) => self.arg(*index)?,
            Bool::Result => return Err("result is not available here".to_string()),
            Bool::Local(slot) => self.bools[*slot].clone(),
            Bool::Logic { and, lhs, rhs } => {
                let lhs = self.bool_expr(lhs)?;
                let rhs = self.bool_expr(rhs)?;
                if *and {
                    Expr::And(Box::new(lhs), Box::new(rhs))
                } else {
                    Expr::Or(Box::new(lhs), Box::new(rhs))
                }
            }
            Bool::Compare { op, lhs, rhs } => {
                let signed = lhs.signed || rhs.signed;
                let lhs = Box::new(self.num_expr(lhs)?);
                let rhs = Box::new(self.num_expr(rhs)?);
                match (op, signed) {
                    (Cmp::Eq, _) => Expr::Eq(lhs, rhs),
                    (Cmp::Ne, _) => Expr::Ne(lhs, rhs),
                    (Cmp::Lt, true) => Expr::SLt(lhs, rhs),
                    (Cmp::Le, true) => Expr::SLe(lhs, rhs),
                    (Cmp::Gt, true) => Expr::SGt(lhs, rhs),
                    (Cmp::Ge, true) => Expr::SGe(lhs, rhs),
                    (Cmp::Lt, false) => Expr::Lt(lhs, rhs),
                    (Cmp::Le, false) => Expr::Le(lhs, rhs),
                    (Cmp::Gt, false) => Expr::Gt(lhs, rhs),
                    (Cmp::Ge, false) => Expr::Ge(lhs, rhs),
                }
            }
            Bool::BoolEq { negate, lhs, rhs } => {
                let lhs = Box::new(self.bool_expr(lhs)?);
                let rhs = Box::new(self.bool_expr(rhs)?);
                if *negate {
                    Expr::Ne(lhs, rhs)
                } else {
                    Expr::Eq(lhs, rhs)
                }
            }
            Bool::ArrEq { .. } => return Err("fixed array requires an index".to_string()),
            Bool::If(condition, then_branch, else_branch) => Expr::Select {
                condition: Box::new(self.bool_expr(condition)?),
                then_branch: Box::new(self.bool_expr(then_branch)?),
                else_branch: Box::new(self.bool_expr(else_branch)?),
            },
            Bool::Let(let_) => {
                let value = self.term_expr(&let_.value)?;
                match value {
                    Lowered::Bool(value) => lowering_slot(&mut self.bools, let_.slot, value)?,
                    Lowered::Num(value) => lowering_slot(&mut self.nums, let_.slot, value)?,
                }
                self.bool_expr(&let_.body)?
            }
            Bool::For(_) => return Err(NON_SCALAR.to_string()),
            Bool::SelfCall(_) => return Err(NOT_IN_CLAUSE.to_string()),
        })
    }

    fn num_expr(&mut self, expr: &Num) -> Result<Expr, String> {
        Ok(match &expr.node {
            NumNode::Lit(value) => Expr::Const(*value),
            NumNode::Arg(index) => self.arg(*index)?,
            NumNode::Result => return Err("result is not available here".to_string()),
            NumNode::Local(slot) => self.nums[*slot].clone(),
            NumNode::Arith { op, lhs, rhs } => {
                let signed = expr.signed;
                let lhs = Box::new(self.num_expr(lhs)?);
                let rhs = Box::new(self.num_expr(rhs)?);
                match op {
                    Arith::Add => Expr::Add(lhs, rhs),
                    Arith::Sub | Arith::SubChecked => Expr::Sub(lhs, rhs),
                    Arith::Mul => Expr::Mul(lhs, rhs),
                    Arith::Div if signed => Expr::SDiv(lhs, rhs),
                    Arith::Div => Expr::Div(lhs, rhs),
                    Arith::Rem if signed => Expr::SRem(lhs, rhs),
                    Arith::Rem => Expr::Rem(lhs, rhs),
                    Arith::Shl => Expr::Shl(lhs, rhs),
                    Arith::And => Expr::BitAnd(lhs, rhs),
                    Arith::Or => Expr::BitOr(lhs, rhs),
                    Arith::Xor => Expr::BitXor(lhs, rhs),
                }
            }
            NumNode::If(condition, then_branch, else_branch) => Expr::Select {
                condition: Box::new(self.bool_expr(condition)?),
                then_branch: Box::new(self.num_expr(then_branch)?),
                else_branch: Box::new(self.num_expr(else_branch)?),
            },
            NumNode::Index(array, index) => {
                let (elements, array_defined) = self.arr_expr(array)?;
                let index = self.num_expr(index)?;
                let defined = and_expr(
                    array_defined,
                    Expr::Lt(
                        Box::new(index.clone()),
                        Box::new(Expr::Const(elements.len() as u64)),
                    ),
                );
                Expr::Guard {
                    condition: Box::new(defined),
                    value: Box::new(Expr::ArrayGet {
                        elements,
                        index: Box::new(index),
                    }),
                }
            }
            NumNode::Length(array) => {
                let (elements, defined) = self.arr_expr(array)?;
                Expr::Guard {
                    condition: Box::new(defined),
                    value: Box::new(Expr::Const(elements.len() as u64)),
                }
            }
            NumNode::Let(let_) => {
                let value = self.term_expr(&let_.value)?;
                match value {
                    Lowered::Bool(value) => lowering_slot(&mut self.bools, let_.slot, value)?,
                    Lowered::Num(value) => lowering_slot(&mut self.nums, let_.slot, value)?,
                }
                self.num_expr(&let_.body)?
            }
            NumNode::For(_) => return Err(NON_SCALAR.to_string()),
            NumNode::SelfCall(_) => return Err(NOT_IN_CLAUSE.to_string()),
        })
    }

    /// The words of an array and the condition under which they are defined.
    fn arr_expr(&mut self, expr: &Arr) -> Result<(Vec<Expr>, Expr), String> {
        Ok(match expr {
            Arr::Arg(index) => {
                let (offset, width) = self.layout[*index];
                let elements = (0..width)
                    .map(|element| {
                        u8::try_from(offset + element)
                            .map(Expr::Arg)
                            .map_err(|_| "verified ABI exceeds 256 flattened inputs".to_string())
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                (elements, Expr::Const(1))
            }
            Arr::Update {
                array,
                index,
                value,
            } => {
                let (elements, array_defined) = self.arr_expr(array)?;
                let index = self.num_expr(index)?;
                let value = self.num_expr(value)?;
                let in_bounds = Expr::Lt(
                    Box::new(index.clone()),
                    Box::new(Expr::Const(elements.len() as u64)),
                );
                let updated = elements
                    .into_iter()
                    .enumerate()
                    .map(|(position, element)| Expr::Select {
                        condition: Box::new(Expr::Eq(
                            Box::new(index.clone()),
                            Box::new(Expr::Const(position as u64)),
                        )),
                        then_branch: Box::new(value.clone()),
                        else_branch: Box::new(element),
                    })
                    .collect();
                (updated, and_expr(array_defined, in_bounds))
            }
            _ => return Err("expected a fixed verified array expression".to_string()),
        })
    }

    fn term_expr(&mut self, term: &Term) -> Result<Lowered, String> {
        Ok(match term {
            Term::Bool(term) => Lowered::Bool(self.bool_expr(term)?),
            Term::Num(term) => Lowered::Num(self.num_expr(term)?),
            Term::Arr(_) => return Err(NON_SCALAR.to_string()),
        })
    }
}

/// A lowered `let` value, by sort.
enum Lowered {
    Bool(Expr),
    Num(Expr),
}

fn and_expr(lhs: Expr, rhs: Expr) -> Expr {
    match (lhs, rhs) {
        (Expr::Const(0), _) | (_, Expr::Const(0)) => Expr::Const(0),
        (Expr::Const(1), rhs) => rhs,
        (lhs, Expr::Const(1)) => lhs,
        (lhs, rhs) => Expr::And(Box::new(lhs), Box::new(rhs)),
    }
}

/// The AMI for the conjunction of `requires` (`None` when there are none).
pub(crate) fn lower_requires(contract: &Contract) -> Result<Option<Expr>, String> {
    let params = params_of(contract);
    contract
        .requires
        .iter()
        .map(|clause| {
            let term = typed::clause(clause, &params, None, "requires")?;
            lowering(contract).bool_expr(&term)
        })
        .try_fold(None, |combined, condition| {
            Ok(Some(match combined {
                Some(previous) => Expr::And(Box::new(previous), Box::new(condition?)),
                None => condition?,
            }))
        })
}

fn lowering(contract: &Contract) -> Lowering {
    let (offsets, _) =
        axiom_parser::verified_abi_layout(&contract.params).unwrap_or_else(|_| (Vec::new(), 0));
    let layout = contract
        .params
        .iter()
        .zip(offsets)
        .map(|(param, offset)| match &param.ty {
            Type::FixedArray(_, length) => (offset, *length),
            _ => (offset, 1),
        })
        .collect();
    Lowering {
        layout,
        bools: Vec::new(),
        nums: Vec::new(),
    }
}

/// The candidate the contract's `ensures result == e` names, lowered.
pub(crate) fn candidate_from_contract(contract: &Contract) -> Result<Option<Expr>, String> {
    let params = params_of(contract);
    for clause in &contract.ensures {
        let term = typed::clause(clause, &params, Some(&contract.return_type), "ensures")?;
        let answer = match &term {
            Bool::Compare {
                op: Cmp::Eq,
                lhs,
                rhs,
            } if matches!(lhs.node, NumNode::Result) => Some(Side::Num(rhs.as_ref())),
            Bool::Compare {
                op: Cmp::Eq,
                lhs,
                rhs,
            } if matches!(rhs.node, NumNode::Result) => Some(Side::Num(lhs.as_ref())),
            Bool::BoolEq {
                negate: false,
                lhs,
                rhs,
            } if matches!(**lhs, Bool::Result) => Some(Side::Bool(rhs.as_ref())),
            Bool::BoolEq {
                negate: false,
                lhs,
                rhs,
            } if matches!(**rhs, Bool::Result) => Some(Side::Bool(lhs.as_ref())),
            _ => None,
        };
        if let Some(answer) = answer {
            let mut lowering = lowering(contract);
            return match answer {
                Side::Num(expr) => lowering.num_expr(expr),
                Side::Bool(expr) => lowering.bool_expr(expr),
            }
            .map(Some);
        }
    }
    Ok(None)
}

enum Side<'a> {
    Num(&'a Num),
    Bool(&'a Bool),
}
