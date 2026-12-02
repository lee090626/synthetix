//! Small executable reference semantics for the supported Synthetix subset.
//!
//! This module deliberately does not call the AMI evaluator or Z3. It is the
//! independent comparison point for AMI, verification, and WASM tests.
//!
//! Specification expressions are evaluated from the typed tree the parser
//! builds ([`axiom_parser::typed`]), so a condition is a boolean and an index
//! a number by construction, not by a check here.

use axiom_ami::Expr;
use axiom_parser::typed::{self, Arith, Arr, Bool, Cmp, Loop, Num, NumNode, Term};
use axiom_parser::{Contract, SpecExpr, Type};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    U32(u32),
    I32(i32),
    Bool(bool),
    Array(Vec<u32>),
}

impl Value {
    pub fn bits(&self) -> u32 {
        match self {
            Self::U32(value) => *value,
            Self::I32(value) => *value as u32,
            Self::Bool(value) => u32::from(*value),
            Self::Array(_) => panic!("fixed arrays do not have scalar bits"),
        }
    }
}

/// Evaluates an AMI expression without using `Expr::eval`.
pub fn eval_ami(expr: &Expr, args: &[u32]) -> Result<u32, String> {
    match expr {
        Expr::Arg(index) => args
            .get(*index as usize)
            .copied()
            .ok_or_else(|| format!("candidate references missing argument {index}")),
        Expr::Const(value) => Ok(*value as u32),
        Expr::Add(lhs, rhs) => Ok(eval_ami(lhs, args)?.wrapping_add(eval_ami(rhs, args)?)),
        Expr::Sub(lhs, rhs) => Ok(eval_ami(lhs, args)?.wrapping_sub(eval_ami(rhs, args)?)),
        Expr::Mul(lhs, rhs) => Ok(eval_ami(lhs, args)?.wrapping_mul(eval_ami(rhs, args)?)),
        Expr::Div(lhs, rhs) => eval_ami(lhs, args)?
            .checked_div(eval_ami(rhs, args)?)
            .ok_or_else(|| "division by zero".to_string()),
        Expr::Rem(lhs, rhs) => eval_ami(lhs, args)?
            .checked_rem(eval_ami(rhs, args)?)
            .ok_or_else(|| "division by zero".to_string()),
        Expr::SDiv(lhs, rhs) => (eval_ami(lhs, args)? as i32)
            .checked_div(eval_ami(rhs, args)? as i32)
            .map(|value| value as u32)
            .ok_or_else(|| "division by zero or overflow".to_string()),
        Expr::SRem(lhs, rhs) => (eval_ami(lhs, args)? as i32)
            .checked_rem(eval_ami(rhs, args)? as i32)
            .map(|value| value as u32)
            .ok_or_else(|| "division by zero or overflow".to_string()),
        Expr::Shl(lhs, rhs) => Ok(eval_ami(lhs, args)?.wrapping_shl(eval_ami(rhs, args)? & 31)),
        Expr::BitAnd(lhs, rhs) => Ok(eval_ami(lhs, args)? & eval_ami(rhs, args)?),
        Expr::BitOr(lhs, rhs) => Ok(eval_ami(lhs, args)? | eval_ami(rhs, args)?),
        Expr::BitXor(lhs, rhs) => Ok(eval_ami(lhs, args)? ^ eval_ami(rhs, args)?),
        Expr::Eq(lhs, rhs) => Ok(u32::from(eval_ami(lhs, args)? == eval_ami(rhs, args)?)),
        Expr::Ne(lhs, rhs) => Ok(u32::from(eval_ami(lhs, args)? != eval_ami(rhs, args)?)),
        Expr::Lt(lhs, rhs) => Ok(u32::from(eval_ami(lhs, args)? < eval_ami(rhs, args)?)),
        Expr::Le(lhs, rhs) => Ok(u32::from(eval_ami(lhs, args)? <= eval_ami(rhs, args)?)),
        Expr::Gt(lhs, rhs) => Ok(u32::from(eval_ami(lhs, args)? > eval_ami(rhs, args)?)),
        Expr::Ge(lhs, rhs) => Ok(u32::from(eval_ami(lhs, args)? >= eval_ami(rhs, args)?)),
        Expr::SLt(lhs, rhs) => Ok(u32::from(
            (eval_ami(lhs, args)? as i32) < (eval_ami(rhs, args)? as i32),
        )),
        Expr::SLe(lhs, rhs) => Ok(u32::from(
            (eval_ami(lhs, args)? as i32) <= (eval_ami(rhs, args)? as i32),
        )),
        Expr::SGt(lhs, rhs) => Ok(u32::from(
            (eval_ami(lhs, args)? as i32) > (eval_ami(rhs, args)? as i32),
        )),
        Expr::SGe(lhs, rhs) => Ok(u32::from(
            (eval_ami(lhs, args)? as i32) >= (eval_ami(rhs, args)? as i32),
        )),
        Expr::And(lhs, rhs) => Ok(u32::from(
            eval_ami(lhs, args)? != 0 && eval_ami(rhs, args)? != 0,
        )),
        Expr::Or(lhs, rhs) => Ok(u32::from(
            eval_ami(lhs, args)? != 0 || eval_ami(rhs, args)? != 0,
        )),
        Expr::Select {
            condition,
            then_branch,
            else_branch,
        } => {
            if eval_ami(condition, args)? != 0 {
                eval_ami(then_branch, args)
            } else {
                eval_ami(else_branch, args)
            }
        }
        Expr::ArrayGet { elements, index } => {
            let index = eval_ami(index, args)? as usize;
            eval_ami(
                elements
                    .get(index)
                    .ok_or_else(|| format!("fixed array index {index} is out of bounds"))?,
                args,
            )
        }
        Expr::Guard { condition, value } => {
            if eval_ami(condition, args)? == 0 {
                Err("verified runtime guard failed".to_string())
            } else {
                eval_ami(value, args)
            }
        }
    }
}

/// Evaluates a scalar specification expression using the documented rules.
pub fn eval_spec(
    expr: &SpecExpr,
    contract: &Contract,
    args: &[u32],
    result: u32,
) -> Result<Value, String> {
    let (_, expected) = axiom_parser::verified_abi_layout(&contract.params)?;
    if args.len() != expected {
        return Err(format!(
            "expected {expected} flattened inputs, got {}",
            args.len()
        ));
    }
    let elaborated = typed::elaborate(expr, &params_of(contract), Some(&contract.return_type))?;
    let term = elaborated
        .term
        .ok_or_else(|| "non-scalar expressions cannot be evaluated as contracts".to_string())?;
    let mut cx = Cx::new(contract, args, result)?;
    term_value(&term, &mut cx)
}

/// Checks a concrete input using the contract implication
/// `requires -> ensures`.
pub fn contract_holds(contract: &Contract, candidate: &Expr, args: &[u32]) -> Result<bool, String> {
    let (_, expected) = axiom_parser::verified_abi_layout(&contract.params)?;
    if args.len() != expected {
        return Err(format!(
            "expected {expected} flattened inputs, got {}",
            args.len()
        ));
    }
    let (offsets, _) = axiom_parser::verified_abi_layout(&contract.params)?;
    for (index, param) in contract.params.iter().enumerate() {
        if param.ty == Type::Bool && args[offsets[index]] > 1 {
            return Err(format!("bool argument {} must be 0 or 1", param.name));
        }
    }

    let params = params_of(contract);
    let requires = contract
        .requires
        .iter()
        .map(|expr| typed::clause(expr, &params, None, "requires"))
        .collect::<Result<Vec<_>, _>>()?;
    let ensures = contract
        .ensures
        .iter()
        .map(|expr| typed::clause(expr, &params, Some(&contract.return_type), "ensures"))
        .collect::<Result<Vec<_>, _>>()?;

    let mut cx = Cx::new(contract, args, 0)?;
    for requirement in &requires {
        if !eval_bool(requirement, &mut cx)? {
            return Ok(true);
        }
    }
    cx.result = eval_ami(candidate, args)?;
    let mut holds = true;
    for clause in &ensures {
        let value = eval_bool(clause, &mut cx)?;
        holds = holds && value;
    }
    Ok(holds)
}

/// Clauses are never elaborated with self-calls (the checker rejects them), so
/// this is reached only by a fn body evaluated as a clause.
const SELF_CALL_IN_CLAUSE: &str = "self-calls are only evaluated in fn implementations";

fn params_of(contract: &Contract) -> Vec<(String, Type)> {
    contract
        .params
        .iter()
        .map(|param| (param.name.clone(), param.ty.clone()))
        .collect()
}

/// The inputs and the bound slots while an expression runs.
struct Cx<'a> {
    args: &'a [u32],
    result: u32,
    /// Each parameter's first flattened input and its width (its length for
    /// an array, 1 otherwise), in parameter order.
    layout: Vec<(usize, usize)>,
    bools: Vec<bool>,
    nums: Vec<u32>,
    arrs: Vec<Vec<u32>>,
}

impl<'a> Cx<'a> {
    fn new(contract: &Contract, args: &'a [u32], result: u32) -> Result<Self, String> {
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
        Ok(Cx {
            args,
            result,
            layout,
            bools: Vec::new(),
            nums: Vec::new(),
            arrs: Vec::new(),
        })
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

fn bind_bool(cx: &mut Cx<'_>, slot: usize, value: bool) {
    set(&mut cx.bools, slot, value);
}

fn bind_num(cx: &mut Cx<'_>, slot: usize, value: u32) {
    set(&mut cx.nums, slot, value);
}

fn bind_arr(cx: &mut Cx<'_>, slot: usize, value: Vec<u32>) {
    set(&mut cx.arrs, slot, value);
}

/// Evaluates `term` and stores it in `slot`, where its body reads it.
fn bind(term: &Term, slot: usize, cx: &mut Cx<'_>) -> Result<(), String> {
    match term {
        Term::Bool(term) => {
            let value = eval_bool(term, cx)?;
            bind_bool(cx, slot, value);
        }
        Term::Num(term) => {
            let value = eval_num(term, cx)?;
            bind_num(cx, slot, value);
        }
        Term::Arr(term) => {
            let value = eval_arr(term, cx)?;
            bind_arr(cx, slot, value);
        }
    }
    Ok(())
}

fn term_value(term: &Term, cx: &mut Cx<'_>) -> Result<Value, String> {
    Ok(match term {
        Term::Bool(expr) => Value::Bool(eval_bool(expr, cx)?),
        Term::Num(expr) => {
            let bits = eval_num(expr, cx)?;
            if expr.signed {
                Value::I32(bits as i32)
            } else {
                Value::U32(bits)
            }
        }
        Term::Arr(expr) => Value::Array(eval_arr(expr, cx)?),
    })
}

/// Runs a bounded loop: `initial`, then `body` for each index, checking the
/// invariant before every step and once at the end.
fn run_loop<T, V: Clone>(
    loop_: &Loop<T>,
    cx: &mut Cx<'_>,
    eval: fn(&T, &mut Cx<'_>) -> Result<V, String>,
    bind_acc: fn(&mut Cx<'_>, usize, V),
) -> Result<V, String> {
    let mut current = eval(&loop_.initial, cx)?;
    for iteration in loop_.start..loop_.end {
        bind_num(cx, loop_.index, iteration);
        bind_acc(cx, loop_.acc, current.clone());
        if !eval_bool(&loop_.invariant, cx)? {
            return Err(format!("loop invariant failed at iteration {iteration}"));
        }
        current = eval(&loop_.body, cx)?;
    }
    bind_num(cx, loop_.index, loop_.end);
    bind_acc(cx, loop_.acc, current.clone());
    if eval_bool(&loop_.invariant, cx)? {
        Ok(current)
    } else {
        Err(format!("loop invariant failed at exit {}", loop_.end))
    }
}

fn eval_bool(expr: &Bool, cx: &mut Cx<'_>) -> Result<bool, String> {
    Ok(match expr {
        Bool::Lit(value) => *value,
        Bool::Arg(index) => cx.args[cx.layout[*index].0] != 0,
        Bool::Result => cx.result != 0,
        Bool::Local(slot) => cx.bools[*slot],
        Bool::Logic { and, lhs, rhs } => {
            let lhs = eval_bool(lhs, cx)?;
            // The right side runs only when the left side does not decide it.
            if lhs == *and {
                eval_bool(rhs, cx)?
            } else {
                lhs
            }
        }
        Bool::Compare { op, lhs, rhs } => {
            let signed = lhs.signed || rhs.signed;
            let lhs = eval_num(lhs, cx)?;
            let rhs = eval_num(rhs, cx)?;
            compare(*op, signed, lhs, rhs)
        }
        Bool::BoolEq { negate, lhs, rhs } => {
            let lhs = eval_bool(lhs, cx)?;
            let rhs = eval_bool(rhs, cx)?;
            (lhs == rhs) != *negate
        }
        Bool::ArrEq { negate, lhs, rhs } => {
            let lhs = eval_arr(lhs, cx)?;
            let rhs = eval_arr(rhs, cx)?;
            (lhs == rhs) != *negate
        }
        Bool::If(condition, then_branch, else_branch) => {
            if eval_bool(condition, cx)? {
                eval_bool(then_branch, cx)?
            } else {
                eval_bool(else_branch, cx)?
            }
        }
        Bool::Let(let_) => {
            bind(&let_.value, let_.slot, cx)?;
            eval_bool(&let_.body, cx)?
        }
        Bool::For(loop_) => run_loop(loop_, cx, eval_bool, bind_bool)?,
        Bool::SelfCall(_) => return Err(SELF_CALL_IN_CLAUSE.to_string()),
    })
}

fn eval_num(expr: &Num, cx: &mut Cx<'_>) -> Result<u32, String> {
    Ok(match &expr.node {
        NumNode::Lit(value) => *value as u32,
        NumNode::Arg(index) => cx.args[cx.layout[*index].0],
        NumNode::Result => cx.result,
        NumNode::Local(slot) => cx.nums[*slot],
        NumNode::Arith { op, lhs, rhs } => {
            let lhs = eval_num(lhs, cx)?;
            let rhs = eval_num(rhs, cx)?;
            arith(*op, expr.signed, lhs, rhs)?
        }
        NumNode::If(condition, then_branch, else_branch) => {
            if eval_bool(condition, cx)? {
                eval_num(then_branch, cx)?
            } else {
                eval_num(else_branch, cx)?
            }
        }
        NumNode::Index(array, index) => {
            let values = eval_arr(array, cx)?;
            let index_bits = eval_num(index, cx)?;
            values[checked_index(index_bits, index.signed, values.len())?]
        }
        NumNode::Length(array) => eval_arr(array, cx)?.len() as u32,
        NumNode::Let(let_) => {
            bind(&let_.value, let_.slot, cx)?;
            eval_num(&let_.body, cx)?
        }
        NumNode::For(loop_) => run_loop(loop_, cx, eval_num, bind_num)?,
        NumNode::SelfCall(_) => return Err(SELF_CALL_IN_CLAUSE.to_string()),
    })
}

fn eval_arr(expr: &Arr, cx: &mut Cx<'_>) -> Result<Vec<u32>, String> {
    Ok(match expr {
        Arr::Arg(index) => {
            let (offset, width) = cx.layout[*index];
            cx.args[offset..offset + width].to_vec()
        }
        Arr::Local(slot) => cx.arrs[*slot].clone(),
        Arr::Update {
            array,
            index,
            value,
        } => {
            let mut values = eval_arr(array, cx)?;
            let index_bits = eval_num(index, cx)?;
            let value = eval_num(value, cx)?;
            let at = checked_index(index_bits, index.signed, values.len())?;
            values[at] = value;
            values
        }
        Arr::If(condition, then_branch, else_branch) => {
            if eval_bool(condition, cx)? {
                eval_arr(then_branch, cx)?
            } else {
                eval_arr(else_branch, cx)?
            }
        }
        Arr::Let(let_) => {
            bind(&let_.value, let_.slot, cx)?;
            eval_arr(&let_.body, cx)?
        }
        Arr::For(loop_) => run_loop(loop_, cx, eval_arr, bind_arr)?,
    })
}

fn arith(op: Arith, signed: bool, lhs: u32, rhs: u32) -> Result<u32, String> {
    Ok(match op {
        Arith::Add => lhs.wrapping_add(rhs),
        Arith::Sub => lhs.wrapping_sub(rhs),
        Arith::SubChecked => {
            if signed {
                return Err("checked subtraction is only supported for u32".to_string());
            }
            lhs.checked_sub(rhs)
                .ok_or_else(|| "subtraction below 0".to_string())?
        }
        Arith::Mul => lhs.wrapping_mul(rhs),
        Arith::Div if signed => (lhs as i32)
            .checked_div(rhs as i32)
            .ok_or_else(|| "division by zero or overflow".to_string())?
            as u32,
        Arith::Div => lhs
            .checked_div(rhs)
            .ok_or_else(|| "division by zero".to_string())?,
        Arith::Rem if signed => (lhs as i32)
            .checked_rem(rhs as i32)
            .ok_or_else(|| "division by zero or overflow".to_string())?
            as u32,
        Arith::Rem => lhs
            .checked_rem(rhs)
            .ok_or_else(|| "division by zero".to_string())?,
        Arith::Shl => lhs.wrapping_shl(rhs & 31),
        Arith::And => lhs & rhs,
        Arith::Or => lhs | rhs,
        Arith::Xor => lhs ^ rhs,
    })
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

fn checked_index(bits: u32, signed: bool, length: usize) -> Result<usize, String> {
    if signed && (bits as i32) < 0 {
        return Err("fixed array index is negative".to_string());
    }
    let index = bits as usize;
    if index >= length {
        return Err(format!("fixed array index {index} is out of bounds"));
    }
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axiom_parser::parse;

    #[test]
    fn evaluates_wrapping_and_signed_boundaries() {
        let expression = Expr::Sub(Box::new(Expr::Const(0)), Box::new(Expr::Const(1)));
        assert_eq!(eval_ami(&expression, &[]).unwrap(), u32::MAX);

        let expression = Expr::SLt(Box::new(Expr::Arg(0)), Box::new(Expr::Arg(1)));
        assert_eq!(eval_ami(&expression, &[u32::MAX, 1]).unwrap(), 1);
    }

    #[test]
    fn evaluates_specification_values() {
        let contract = parse("contract f(x: i32) -> i32 { ensures result == x +% 1; }").unwrap();
        let expr = &contract.ensures[0];
        assert_eq!(
            eval_spec(expr, &contract, &[u32::MAX], 1).unwrap(),
            Value::Bool(false)
        );
        assert_eq!(
            eval_spec(expr, &contract, &[u32::MAX], 0).unwrap(),
            Value::Bool(true)
        );
    }
}
