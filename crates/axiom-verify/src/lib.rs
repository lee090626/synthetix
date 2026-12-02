//! SMT verification for the initial u32 contract subset.

use std::{collections::HashMap, time::Instant};
mod lower;
mod symbolic;

use axiom_ami::Expr;
use axiom_parser::{Contract, Span, SpecExpr, Type};
use z3::{
    SatResult, Solver,
    ast::{BV, Bool},
};

mod int_check;
pub mod lean;

thread_local! {
    /// Word width of the contract being checked on this thread: 32, or 64
    /// for `Contract::wide`. Z3 contexts are per thread too.
    static BITS: std::cell::Cell<u32> = const { std::cell::Cell::new(32) };
}

pub(crate) fn bits() -> u32 {
    BITS.with(std::cell::Cell::get)
}

/// A written number, rejected when it does not fit the contract's words.
pub(crate) fn literal(value: u64) -> Result<u64, String> {
    if value > mask() {
        return Err(format!(
            "{value} is above {}; add `with big numbers` to the name line",
            mask()
        ));
    }
    Ok(value)
}

pub(crate) fn mask() -> u64 {
    u64::MAX >> (64 - bits())
}

/// Sets the word width for one contract; restores the previous one on drop,
/// so nested checks of other contracts keep their own width.
pub(crate) struct Width(u32);

impl Width {
    pub(crate) fn of(contract: &Contract) -> Self {
        Width(BITS.with(|cell| cell.replace(if contract.wide { 64 } else { 32 })))
    }
}

impl Drop for Width {
    fn drop(&mut self) {
        BITS.with(|cell| cell.set(self.0));
    }
}
pub mod reference;
pub mod uniqueness;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProofResult {
    Verified,
    /// Inputs that break the contract, as words of the contract's width.
    Counterexample(Vec<u64>),
    SolverUnknown,
}

/// Compatibility name for callers that still use the pre-v4.2 API.
pub type VerificationResult = ProofResult;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractCheck {
    Valid,
    Invalid(String),
    UnsatisfiablePrecondition,
    UnsatisfiablePostcondition,
}

impl ContractCheck {
    pub fn status_name(&self) -> &'static str {
        match self {
            Self::Valid => "VALID",
            Self::Invalid(_) => "INVALID",
            Self::UnsatisfiablePrecondition => "UNSATISFIABLE_PRECONDITION",
            Self::UnsatisfiablePostcondition => "UNSATISFIABLE_POSTCONDITION",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Diagnostic {
    AmbiguousCandidates,
    CallPreconditionViolation { callee: String, span: Option<Span> },
}

impl Diagnostic {
    pub fn status_name(&self) -> &'static str {
        match self {
            Self::AmbiguousCandidates => "AMBIGUOUS_CANDIDATES",
            Self::CallPreconditionViolation { .. } => "CALL_PRECONDITION_VIOLATION",
        }
    }
}

impl ProofResult {
    pub fn status_name(&self) -> &'static str {
        match self {
            Self::Verified => "VERIFIED",
            Self::Counterexample(_) => "COUNTEREXAMPLE",
            Self::SolverUnknown => "SOLVER_UNKNOWN",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreconditionResult {
    Satisfiable,
    UnsatisfiablePrecondition,
    SolverUnknown,
}

/// Optional timing and call-count data for benchmark runs. Normal verifier APIs
/// do not collect it, so production verification does not pay the timing cost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VerificationMetrics {
    pub precondition_check_invocations: usize,
    pub precondition_translation_time_ns: u128,
    pub solver_invocations: usize,
    pub solver_time_ns: u128,
}

fn solver_check(solver: &Solver, metrics: &mut Option<&mut VerificationMetrics>) -> SatResult {
    let check = || {
        if int_check::proves_unsat(solver) {
            SatResult::Unsat
        } else {
            solver.check()
        }
    };
    let Some(metrics) = metrics.as_deref_mut() else {
        return check();
    };
    let started = Instant::now();
    let result = check();
    metrics.solver_invocations += 1;
    metrics.solver_time_ns += started.elapsed().as_nanos();
    result
}

/// Checks whether the conjunction of all `requires` clauses has at least one
/// valid scalar input.
pub fn check_preconditions(contract: &Contract) -> Result<PreconditionResult, String> {
    check_preconditions_inner(contract, &mut None)
}

pub fn check_preconditions_with_metrics(
    contract: &Contract,
) -> Result<(PreconditionResult, VerificationMetrics), String> {
    let mut metrics = VerificationMetrics::default();
    let result = check_preconditions_inner(contract, &mut Some(&mut metrics))?;
    Ok((result, metrics))
}

fn check_preconditions_inner(
    contract: &Contract,
    metrics: &mut Option<&mut VerificationMetrics>,
) -> Result<PreconditionResult, String> {
    let _width = Width::of(contract);
    if let Some(metrics) = metrics.as_deref_mut() {
        metrics.precondition_check_invocations += 1;
    }
    let setup_started = metrics.as_ref().is_some().then(Instant::now);
    let args = symbolic_args(contract)?;
    let result = BV::new_const("__axiom_result", bits());
    if let (Some(metrics), Some(started)) = (metrics.as_deref_mut(), setup_started) {
        metrics.precondition_translation_time_ns += started.elapsed().as_nanos();
    }
    for clause in &contract.requires {
        let translation_started = metrics.as_ref().is_some().then(Instant::now);
        let defined_result =
            symbolic::definedness(clause, &contract_inputs(contract, &args, &result), None);
        if let (Some(metrics), Some(started)) = (metrics.as_deref_mut(), translation_started) {
            metrics.precondition_translation_time_ns += started.elapsed().as_nanos();
        }
        let defined = defined_result?;
        require_defined_when(
            contract,
            &args,
            &Bool::from_bool(true),
            &defined,
            &[],
            metrics,
            "requires clause",
        )?;
    }
    let translation_started = metrics.as_ref().is_some().then(Instant::now);
    let requires_result = preconditions_to_bool(contract, &args, &result);
    if let (Some(metrics), Some(started)) = (metrics.as_deref_mut(), translation_started) {
        metrics.precondition_translation_time_ns += started.elapsed().as_nanos();
    }
    let requires = requires_result?;
    let solver = Solver::new();
    constrain_bool_parameters(&solver, contract, &args);
    solver.assert(&requires);

    match solver_check(&solver, metrics) {
        SatResult::Sat => Ok(PreconditionResult::Satisfiable),
        SatResult::Unsat => Ok(PreconditionResult::UnsatisfiablePrecondition),
        SatResult::Unknown => Ok(PreconditionResult::SolverUnknown),
    }
}

/// Finds rules in a `result == (if c1 { .. } else { if c2 { .. } else { .. } })`
/// chain that no valid input can reach. Returns 1-based rule numbers; the
/// final default is rule `n + 1`. Returns nothing when the chain uses calls or
/// cannot be checked in isolation.
pub fn unreachable_rules(contract: &Contract) -> Vec<usize> {
    if contract.wide {
        // shortcut: the reference evaluator is 32-bit; no examples for 64-bit rules yet.
        return Vec::new();
    }
    use axiom_parser::{BinaryOp, SpecExpr};
    let Some(chain) = contract.ensures.iter().find_map(|clause| match clause {
        SpecExpr::Binary(BinaryOp::Eq, left, right)
            if matches!(left.as_ref(), SpecExpr::Ident(name) if name == "result") =>
        {
            Some(right.as_ref())
        }
        _ => None,
    }) else {
        return Vec::new();
    };
    let mut conditions = Vec::new();
    let mut node = chain;
    while let SpecExpr::If(condition, _, otherwise) = node {
        conditions.push(condition.as_ref().clone());
        node = otherwise;
    }
    if conditions.is_empty() {
        return Vec::new();
    }
    let mut unreachable = Vec::new();
    for rule in 0..=conditions.len() {
        let mut probe = contract.clone();
        probe.ensures.clear();
        for earlier in &conditions[..rule] {
            probe.requires.push(SpecExpr::Binary(
                BinaryOp::Eq,
                Box::new(earlier.clone()),
                Box::new(SpecExpr::Bool(false)),
            ));
        }
        if let Some(condition) = conditions.get(rule) {
            probe.requires.push(condition.clone());
        }
        match check_preconditions(&probe) {
            Ok(PreconditionResult::UnsatisfiablePrecondition) => unreachable.push(rule + 1),
            Ok(_) => {}
            Err(_) => return Vec::new(),
        }
    }
    unreachable
}

/// One sample input per reachable rule of a `result == (if ..)` chain, with
/// the answer, for people to compare against their intent. Inputs are drawn
/// deterministically from small values and the numbers in the rule (and their
/// neighbours), so boundaries show up. Returns `(rule, inputs, answer)`.
pub fn rule_examples(contract: &Contract) -> Vec<(usize, Vec<u32>, u32)> {
    if contract.wide {
        // shortcut: the reference evaluator is 32-bit; no examples for 64-bit rules yet.
        return Vec::new();
    }
    use axiom_parser::{BinaryOp, SpecExpr};
    let Some(chain) = contract.ensures.iter().find_map(|clause| match clause {
        SpecExpr::Binary(BinaryOp::Eq, left, right)
            if matches!(left.as_ref(), SpecExpr::Ident(name) if name == "result") =>
        {
            Some(right.as_ref())
        }
        _ => None,
    }) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    let mut node = chain;
    while let SpecExpr::If(condition, value, otherwise) = node {
        rules.push((Some(condition.as_ref()), value.as_ref()));
        node = otherwise;
    }
    rules.push((None, node));

    let mut pool = vec![0u32, 1, 2, 3, 5, 10, 20, 50, 80, 100];
    fn numbers(expr: &SpecExpr, out: &mut Vec<u32>) {
        match expr {
            SpecExpr::Number(n) => {
                let n = *n as u32;
                out.extend([n.saturating_sub(1), n, n.saturating_add(1)])
            }
            SpecExpr::Binary(_, l, r) => {
                numbers(l, out);
                numbers(r, out);
            }
            SpecExpr::If(c, t, e) => {
                numbers(c, out);
                numbers(t, out);
                numbers(e, out);
            }
            _ => {}
        }
    }
    for clause in contract.requires.iter().chain(&contract.ensures) {
        numbers(clause, &mut pool);
    }
    if contract.params.iter().any(|param| param.ty == Type::I32) {
        let negatives: Vec<u32> = pool
            .iter()
            .map(|n| (*n as i32).wrapping_neg() as u32)
            .collect();
        pool.extend(negatives);
    }
    pool.sort_unstable();
    pool.dedup();

    let truthy = |expr: &SpecExpr, args: &[u32]| {
        reference::eval_spec(expr, contract, args, 0) == Ok(reference::Value::Bool(true))
    };
    let mut found: Vec<Option<(Vec<u32>, u32)>> = vec![None; rules.len()];
    let mut seed: u64 = 0x9e37_79b9;
    for _ in 0..20_000 {
        if found.iter().all(Option::is_some) {
            break;
        }
        let args: Vec<u32> = contract
            .params
            .iter()
            .map(|_| {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                pool[((seed >> 33) as usize) % pool.len()]
            })
            .collect();
        if !contract.requires.iter().all(|clause| truthy(clause, &args)) {
            continue;
        }
        let Some(rule) = rules
            .iter()
            .position(|(condition, _)| condition.is_none_or(|c| truthy(c, &args)))
        else {
            continue;
        };
        if found[rule].is_some() {
            continue;
        }
        match reference::eval_spec(rules[rule].1, contract, &args, 0) {
            Ok(reference::Value::U32(answer)) => found[rule] = Some((args, answer)),
            Ok(reference::Value::I32(answer)) => found[rule] = Some((args, answer as u32)),
            _ => {}
        }
    }
    found
        .into_iter()
        .enumerate()
        .filter_map(|(rule, example)| example.map(|(args, answer)| (rule + 1, args, answer)))
        .collect()
}

/// Checks syntax/type validity and whether the contract has any model.
pub fn check_contract(contract: &Contract) -> Result<ContractCheck, String> {
    check_contract_inner(contract, &mut None)
}

pub fn check_contract_with_metrics(
    contract: &Contract,
) -> Result<(ContractCheck, VerificationMetrics), String> {
    let mut metrics = VerificationMetrics::default();
    let result = check_contract_inner(contract, &mut Some(&mut metrics))?;
    Ok((result, metrics))
}

fn check_contract_inner(
    contract: &Contract,
    metrics: &mut Option<&mut VerificationMetrics>,
) -> Result<ContractCheck, String> {
    let _width = Width::of(contract);
    if let Err(error) = axiom_parser::validate(contract) {
        return Ok(ContractCheck::Invalid(error));
    }

    if contract.kind == axiom_parser::DeclarationKind::Extern {
        return Ok(ContractCheck::Valid);
    }

    match check_preconditions_inner(contract, metrics) {
        Err(error) => return Ok(ContractCheck::Invalid(error)),
        Ok(PreconditionResult::Satisfiable) => {}
        Ok(PreconditionResult::UnsatisfiablePrecondition) => {
            return Ok(ContractCheck::UnsatisfiablePrecondition);
        }
        Ok(PreconditionResult::SolverUnknown) => {
            return Err("contract precondition satisfiability is unknown".to_string());
        }
    }

    let args = symbolic_args(contract)?;
    let result = BV::new_const("__axiom_result", bits());
    let requires = preconditions_to_bool(contract, &args, &result)?;
    let ensures_defined = contract
        .ensures
        .iter()
        .map(|clause| {
            symbolic::definedness(
                clause,
                &contract_inputs(contract, &args, &result),
                Some(&contract.return_type),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let ensures_defined = Bool::and(&ensures_defined.iter().collect::<Vec<_>>());
    if let Err(error) = require_defined_when(
        contract,
        &args,
        &requires,
        &ensures_defined,
        &[],
        metrics,
        "ensures clause",
    ) {
        return Ok(ContractCheck::Invalid(error));
    }
    let ensures = ensures_to_bool(contract, &args, &result)?;
    let solver = Solver::new();
    constrain_bool_parameters(&solver, contract, &args);
    solver.assert(Bool::and(&[&requires, &ensures]));

    match solver_check(&solver, metrics) {
        SatResult::Sat if contract.kind == axiom_parser::DeclarationKind::Function => {
            let candidate = match implementation_to_ami(contract) {
                Ok(candidate) => candidate,
                Err(error) => return Ok(ContractCheck::Invalid(error)),
            };
            let proof = match verify_inner(contract, &candidate, metrics) {
                Ok(proof) => proof,
                Err(error) => return Ok(ContractCheck::Invalid(error)),
            };
            match proof {
                ProofResult::Verified => Ok(ContractCheck::Valid),
                ProofResult::Counterexample(values) => Ok(ContractCheck::Invalid(format!(
                    "fn implementation violates its contract at {values:?}"
                ))),
                ProofResult::SolverUnknown => Err("fn implementation proof is unknown".to_string()),
            }
        }
        SatResult::Sat => Ok(ContractCheck::Valid),
        SatResult::Unsat => Ok(ContractCheck::UnsatisfiablePostcondition),
        SatResult::Unknown => Err("contract postcondition satisfiability is unknown".to_string()),
    }
}

/// Lowers a `fn` return expression into the AMI shared by verification and WASM.
/// Structurally recursive self-calls are statically unrolled to the depth bound.
/// Lowers a `fn` return expression into the AMI shared by verification and WASM.
/// Structurally recursive self-calls are statically unrolled to the depth bound.
pub fn implementation_to_ami(contract: &Contract) -> Result<Expr, String> {
    let _width = Width::of(contract);
    if contract.kind != axiom_parser::DeclarationKind::Function {
        return Err("only fn declarations have a local implementation".to_string());
    }
    axiom_parser::validate(contract)?;
    let implementation = contract
        .implementation
        .as_ref()
        .ok_or_else(|| "fn declaration has no return expression".to_string())?;
    let params = contract
        .params
        .iter()
        .map(|param| (param.name.clone(), param.ty.clone()))
        .collect::<Vec<_>>();
    let term = axiom_parser::typed::elaborate_implementation(
        implementation,
        &params,
        &contract.return_type,
        &contract.name,
    )?
    .term
    .ok_or_else(|| "fn return expression must be scalar".to_string())?;
    lower::implementation(&term, contract)
}

/// Proves that `candidate` satisfies every `ensures` clause under `requires`.
pub fn verify(contract: &Contract, candidate: &Expr) -> Result<ProofResult, String> {
    verify_inner(contract, candidate, &mut None)
}

pub fn verify_with_metrics(
    contract: &Contract,
    candidate: &Expr,
) -> Result<(ProofResult, VerificationMetrics), String> {
    let mut metrics = VerificationMetrics::default();
    let result = verify_inner(contract, candidate, &mut Some(&mut metrics))?;
    Ok((result, metrics))
}

fn verify_inner(
    contract: &Contract,
    candidate: &Expr,
    metrics: &mut Option<&mut VerificationMetrics>,
) -> Result<ProofResult, String> {
    let _width = Width::of(contract);
    match check_preconditions_inner(contract, metrics)? {
        PreconditionResult::Satisfiable => {}
        PreconditionResult::UnsatisfiablePrecondition => {
            return Err(
                "UNSATISFIABLE_PRECONDITION: requires clauses are contradictory".to_string(),
            );
        }
        PreconditionResult::SolverUnknown => {
            return Err("precondition satisfiability is unknown".to_string());
        }
    }

    if !matches!(contract.return_type, Type::U32 | Type::I32 | Type::Bool) {
        return Err("unsupported contract return type".to_string());
    }

    let args = symbolic_args(contract)?;

    let candidate_ast = expr_to_bv(candidate, &args)?;
    let requires = preconditions_to_bool(contract, &args, &candidate_ast)?;
    let candidate_defined = ami_definedness(candidate, &args)?;
    require_defined_when(
        contract,
        &args,
        &requires,
        &candidate_defined,
        &[],
        metrics,
        "candidate",
    )?;

    if contract.ensures.is_empty() {
        return Err("contract must have at least one ensures clause".to_string());
    }

    let inputs = contract_inputs(contract, &args, &candidate_ast);
    let mut ensures_defined = Vec::new();
    let mut ensures = Vec::new();
    for clause in &contract.ensures {
        let checked = symbolic::clause(clause, &inputs, Some(&contract.return_type), "ensures")?;
        ensures_defined.push(checked.defined);
        ensures.push(checked.value);
    }
    let ensures_defined = Bool::and(&ensures_defined.iter().collect::<Vec<_>>());
    require_defined_when(
        contract,
        &args,
        &requires,
        &ensures_defined,
        &[],
        metrics,
        "ensures clause",
    )?;

    let refs: Vec<&Bool> = ensures.iter().collect();
    let violation = requires & Bool::and(&refs).not();

    let solver = Solver::new();
    constrain_bool_parameters(&solver, contract, &args);
    solver.assert(&violation);
    match solver_check(&solver, metrics) {
        SatResult::Unsat => Ok(ProofResult::Verified),
        SatResult::Unknown => Ok(ProofResult::SolverUnknown),
        SatResult::Sat => {
            let model = solver
                .get_model()
                .ok_or_else(|| "Z3 returned SAT without a model".to_string())?;
            let values = args
                .iter()
                .map(|arg| {
                    model
                        .eval(arg, true)
                        .and_then(|value| value.as_u64())
                        .ok_or_else(|| "Z3 model did not contain an argument value".to_string())
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(ProofResult::Counterexample(values))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompositionalProof {
    /// No proof result is produced when a call-site precondition fails. That
    /// diagnostic is an obligation failure, not a counterexample to ensures.
    pub proof: Option<ProofResult>,
    pub diagnostic: Option<Diagnostic>,
}

struct CallObligation {
    callee: String,
    violation: Bool,
    span: Option<Span>,
}

struct CallContext {
    /// The results of the calls so far, as symbols: name, return type, word.
    symbols: Vec<(String, Type, BV)>,
    constraints: Vec<Bool>,
    obligations: Vec<CallObligation>,
    next_id: usize,
    source_span: Option<Span>,
    /// Definedness of the arguments of the calls in the clause being prepared.
    argument_defined: Vec<Bool>,
}

/// The contract's inputs: its parameters, and `result` as the candidate's word.
pub(crate) fn contract_inputs(contract: &Contract, args: &[BV], result: &BV) -> symbolic::Inputs {
    symbolic::Inputs::new(
        contract
            .params
            .iter()
            .map(|param| (param.name.clone(), param.ty.clone()))
            .collect(),
        args.to_vec(),
        result.clone(),
    )
}

/// The contract's inputs, with the results of the calls made so far.
fn calls_inputs(
    contract: &Contract,
    args: &[BV],
    result: &BV,
    calls: &CallContext,
) -> symbolic::Inputs {
    calls.symbols.iter().fold(
        contract_inputs(contract, args, result),
        |inputs, (name, ty, word)| inputs.with_symbol(name.clone(), ty.clone(), word.clone()),
    )
}

/// Verifies a caller against callee summaries without expanding callee bodies.
/// The caller must prove each active callee precondition; only the callee
/// postcondition is assumed at the call boundary.
pub fn verify_compositional(
    contract: &Contract,
    candidate: &Expr,
    callees: &HashMap<String, Contract>,
) -> Result<CompositionalProof, String> {
    verify_compositional_inner(contract, candidate, callees, &mut None)
}

pub fn verify_compositional_with_metrics(
    contract: &Contract,
    candidate: &Expr,
    callees: &HashMap<String, Contract>,
) -> Result<(CompositionalProof, VerificationMetrics), String> {
    let mut metrics = VerificationMetrics::default();
    let proof = verify_compositional_inner(contract, candidate, callees, &mut Some(&mut metrics))?;
    Ok((proof, metrics))
}

fn verify_compositional_inner(
    contract: &Contract,
    candidate: &Expr,
    callees: &HashMap<String, Contract>,
    metrics: &mut Option<&mut VerificationMetrics>,
) -> Result<CompositionalProof, String> {
    let _width = Width::of(contract);
    if contract.ensures.is_empty() {
        return Err("contract must have at least one ensures clause".to_string());
    }
    let args = symbolic_args(contract)?;
    let result = expr_to_bv(candidate, &args)?;
    let true_path = Bool::from_bool(true);
    let mut calls = CallContext {
        symbols: Vec::new(),
        constraints: Vec::new(),
        obligations: Vec::new(),
        next_id: 0,
        source_span: None,
        argument_defined: Vec::new(),
    };

    let mut requires_values = Vec::new();
    for (index, clause) in contract.requires.iter().enumerate() {
        calls.source_span = contract.requires_spans.get(index).copied();
        calls.argument_defined.clear();
        let prepared = prepare_calls(
            clause, contract, &args, &result, &true_path, callees, &mut calls, None,
        )?;
        let inputs = calls_inputs(contract, &args, &result, &calls);
        let checked = symbolic::clause(&prepared, &inputs, None, "requires")?;
        // The clause is defined when its own parts and its calls' arguments are.
        let mut defined = vec![checked.defined];
        defined.append(&mut calls.argument_defined);
        require_defined_when(
            contract,
            &args,
            &true_path,
            &Bool::and(&defined.iter().collect::<Vec<_>>()),
            &[],
            metrics,
            "requires clause",
        )?;
        requires_values.push(checked.value);
    }
    let requires_refs: Vec<&Bool> = requires_values.iter().collect();
    let requires = Bool::and(&requires_refs);
    let candidate_defined = ami_definedness(candidate, &args)?;
    require_defined_when(
        contract,
        &args,
        &requires,
        &candidate_defined,
        &calls.constraints,
        metrics,
        "candidate",
    )?;
    let caller_solver = solver_with_calls(contract, &args, &calls.constraints);
    caller_solver.assert(&requires);
    match solver_check(&caller_solver, metrics) {
        SatResult::Unsat => {
            return Err(
                "UNSATISFIABLE_PRECONDITION: requires clauses are contradictory".to_string(),
            );
        }
        SatResult::Unknown => {
            return Ok(CompositionalProof {
                proof: Some(ProofResult::SolverUnknown),
                diagnostic: None,
            });
        }
        SatResult::Sat => {}
    }

    let mut ensures_values = Vec::new();
    for (index, clause) in contract.ensures.iter().enumerate() {
        calls.source_span = contract.ensures_spans.get(index).copied();
        let prepared = prepare_calls(
            clause,
            contract,
            &args,
            &result,
            &true_path,
            callees,
            &mut calls,
            Some(&contract.return_type),
        )?;
        let inputs = calls_inputs(contract, &args, &result, &calls);
        let checked = symbolic::clause(&prepared, &inputs, Some(&contract.return_type), "ensures")?;
        require_defined_when(
            contract,
            &args,
            &requires,
            &checked.defined,
            &calls.constraints,
            metrics,
            "ensures clause",
        )?;
        ensures_values.push(checked.value);
    }
    let ensures_refs: Vec<&Bool> = ensures_values.iter().collect();
    let ensures = Bool::and(&ensures_refs);

    for obligation in &calls.obligations {
        let solver = solver_with_calls(contract, &args, &calls.constraints);
        solver.assert(&requires);
        solver.assert(&obligation.violation);
        match solver_check(&solver, metrics) {
            SatResult::Sat => {
                return Ok(CompositionalProof {
                    proof: None,
                    diagnostic: Some(Diagnostic::CallPreconditionViolation {
                        callee: obligation.callee.clone(),
                        span: obligation.span,
                    }),
                });
            }
            SatResult::Unknown => {
                return Ok(CompositionalProof {
                    proof: Some(ProofResult::SolverUnknown),
                    diagnostic: None,
                });
            }
            SatResult::Unsat => {}
        }
    }

    let solver = solver_with_calls(contract, &args, &calls.constraints);
    solver.assert(requires & ensures.not());
    match solver_check(&solver, metrics) {
        SatResult::Unsat => Ok(CompositionalProof {
            proof: Some(ProofResult::Verified),
            diagnostic: None,
        }),
        SatResult::Unknown => Ok(CompositionalProof {
            proof: Some(ProofResult::SolverUnknown),
            diagnostic: None,
        }),
        SatResult::Sat => Ok(CompositionalProof {
            proof: Some(ProofResult::Counterexample(model_inputs(&solver, &args)?)),
            diagnostic: None,
        }),
    }
}

fn solver_with_calls(contract: &Contract, args: &[BV], constraints: &[Bool]) -> Solver {
    let solver = Solver::new();
    constrain_bool_parameters(&solver, contract, args);
    for constraint in constraints {
        solver.assert(constraint);
    }
    solver
}

fn model_inputs(solver: &Solver, args: &[BV]) -> Result<Vec<u64>, String> {
    let model = solver
        .get_model()
        .ok_or_else(|| "Z3 returned SAT without a model".to_string())?;
    args.iter()
        .map(|arg| {
            model
                .eval(arg, true)
                .and_then(|value| value.as_u64())
                .ok_or_else(|| "Z3 model did not contain an argument value".to_string())
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn prepare_calls(
    expr: &SpecExpr,
    contract: &Contract,
    args: &[BV],
    result: &BV,
    path: &Bool,
    callees: &HashMap<String, Contract>,
    calls: &mut CallContext,
    result_type: Option<&Type>,
) -> Result<SpecExpr, String> {
    match expr {
        SpecExpr::Call(name, call_args) => {
            let callee = callees
                .get(name)
                .ok_or_else(|| format!("unknown callee: {name}"))?;
            if callee.kind == axiom_parser::DeclarationKind::Extern {
                return Err(format!(
                    "extern callee {name} requires a runtime adapter, not proof composition"
                ));
            }
            if callee.params.len() != call_args.len() {
                return Err(format!(
                    "callee {name} expects {} arguments, got {}",
                    callee.params.len(),
                    call_args.len()
                ));
            }
            let prepared_args = call_args
                .iter()
                .map(|arg| {
                    prepare_calls(
                        arg,
                        contract,
                        args,
                        result,
                        path,
                        callees,
                        calls,
                        result_type,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut callee_args = Vec::with_capacity(prepared_args.len());
            for arg in &prepared_args {
                let inputs = calls_inputs(contract, args, result, calls);
                let evaluated = symbolic::value(arg, &inputs, result_type)?;
                calls.argument_defined.push(evaluated.defined);
                callee_args.push(symbolic::as_word(&evaluated.value)?);
            }
            let call_result = BV::new_const(format!("__axiom_call_{}", calls.next_id), bits());
            calls.next_id += 1;
            let callee_requires = preconditions_to_bool(callee, &callee_args, &call_result)?;
            let callee_ensures = ensures_to_bool(callee, &callee_args, &call_result)?;
            let active = Bool::and(&[path, &callee_requires]);
            calls
                .constraints
                .push(Bool::or(&[&active.not(), &callee_ensures]));
            calls.obligations.push(CallObligation {
                callee: name.clone(),
                violation: Bool::and(&[path, &callee_requires.not()]),
                span: calls.source_span,
            });
            if !matches!(callee.return_type, Type::Bool | Type::I32 | Type::U32) {
                return Err(format!("callee {name} has a non-scalar return type"));
            }
            let symbol = format!("__axiom_call_value_{}", calls.next_id);
            calls
                .symbols
                .push((symbol.clone(), callee.return_type.clone(), call_result));
            Ok(SpecExpr::Ident(symbol))
        }
        SpecExpr::Let(name, value, body) => Ok(SpecExpr::Let(
            name.clone(),
            Box::new(prepare_calls(
                value,
                contract,
                args,
                result,
                path,
                callees,
                calls,
                result_type,
            )?),
            Box::new(prepare_calls(
                body,
                contract,
                args,
                result,
                path,
                callees,
                calls,
                result_type,
            )?),
        )),
        SpecExpr::If(condition, then_branch, else_branch) => {
            let prepared_condition = prepare_calls(
                condition,
                contract,
                args,
                result,
                path,
                callees,
                calls,
                result_type,
            )?;
            let inputs = calls_inputs(contract, args, result, calls);
            let condition = symbolic::condition(&prepared_condition, &inputs, result_type)?.value;
            let then_path = Bool::and(&[path, &condition]);
            let else_path = Bool::and(&[path, &condition.not()]);
            Ok(SpecExpr::If(
                Box::new(prepared_condition),
                Box::new(prepare_calls(
                    then_branch,
                    contract,
                    args,
                    result,
                    &then_path,
                    callees,
                    calls,
                    result_type,
                )?),
                Box::new(prepare_calls(
                    else_branch,
                    contract,
                    args,
                    result,
                    &else_path,
                    callees,
                    calls,
                    result_type,
                )?),
            ))
        }
        SpecExpr::Binary(op, lhs, rhs) => Ok(SpecExpr::Binary(
            op.clone(),
            Box::new(prepare_calls(
                lhs,
                contract,
                args,
                result,
                path,
                callees,
                calls,
                result_type,
            )?),
            Box::new(prepare_calls(
                rhs,
                contract,
                args,
                result,
                path,
                callees,
                calls,
                result_type,
            )?),
        )),
        SpecExpr::List(values) => Ok(SpecExpr::List(
            values
                .iter()
                .map(|value| {
                    prepare_calls(
                        value,
                        contract,
                        args,
                        result,
                        path,
                        callees,
                        calls,
                        result_type,
                    )
                })
                .collect::<Result<_, _>>()?,
        )),
        SpecExpr::Record { name, fields } => Ok(SpecExpr::Record {
            name: name.clone(),
            fields: fields
                .iter()
                .map(|(field, value)| {
                    Ok((
                        field.clone(),
                        prepare_calls(
                            value,
                            contract,
                            args,
                            result,
                            path,
                            callees,
                            calls,
                            result_type,
                        )?,
                    ))
                })
                .collect::<Result<_, String>>()?,
        }),
        SpecExpr::Field(value, field) => Ok(SpecExpr::Field(
            Box::new(prepare_calls(
                value,
                contract,
                args,
                result,
                path,
                callees,
                calls,
                result_type,
            )?),
            field.clone(),
        )),
        SpecExpr::Index(array, index) => Ok(SpecExpr::Index(
            Box::new(prepare_calls(
                array,
                contract,
                args,
                result,
                path,
                callees,
                calls,
                result_type,
            )?),
            Box::new(prepare_calls(
                index,
                contract,
                args,
                result,
                path,
                callees,
                calls,
                result_type,
            )?),
        )),
        SpecExpr::ArrayUpdate(array, index, value) => Ok(SpecExpr::ArrayUpdate(
            Box::new(prepare_calls(
                array,
                contract,
                args,
                result,
                path,
                callees,
                calls,
                result_type,
            )?),
            Box::new(prepare_calls(
                index,
                contract,
                args,
                result,
                path,
                callees,
                calls,
                result_type,
            )?),
            Box::new(prepare_calls(
                value,
                contract,
                args,
                result,
                path,
                callees,
                calls,
                result_type,
            )?),
        )),
        SpecExpr::For { .. } => {
            Err("bounded loops are only allowed in fn implementation expressions".to_string())
        }
        SpecExpr::Ident(_) | SpecExpr::Number(_) | SpecExpr::Bool(_) | SpecExpr::Text(_) => {
            Ok(expr.clone())
        }
    }
}

fn symbolic_args(contract: &Contract) -> Result<Vec<BV>, String> {
    let mut args = Vec::new();
    for param in &contract.params {
        match &param.ty {
            Type::U32 | Type::I32 | Type::Bool => {
                args.push(BV::new_const(param.name.as_str(), bits()));
            }
            Type::FixedArray(element, length) if **element == Type::U32 => {
                for index in 0..*length {
                    args.push(BV::new_const(format!("{}_{}", param.name, index), bits()));
                }
            }
            _ => return Err(format!("unsupported parameter type: {}", param.name)),
        }
    }
    Ok(args)
}

fn constrain_bool_parameters(solver: &Solver, contract: &Contract, args: &[BV]) {
    let mut offset = 0;
    for param in &contract.params {
        if param.ty == Type::Bool {
            let zero = args[offset].eq(BV::from_u64(0, bits()));
            let one = args[offset].eq(BV::from_u64(1, bits()));
            solver.assert(Bool::or(&[&zero, &one]));
        }
        offset += match param.ty {
            Type::FixedArray(_, length) => length,
            _ => 1,
        };
    }
}

fn preconditions_to_bool(contract: &Contract, args: &[BV], result: &BV) -> Result<Bool, String> {
    let inputs = contract_inputs(contract, args, result);
    let values = contract
        .requires
        .iter()
        .map(|clause| symbolic::clause(clause, &inputs, None, "requires").map(|c| c.value))
        .collect::<Result<Vec<_>, _>>()?;
    let refs: Vec<&Bool> = values.iter().collect();
    Ok(Bool::and(&refs))
}

fn ensures_to_bool(contract: &Contract, args: &[BV], result: &BV) -> Result<Bool, String> {
    if contract.ensures.is_empty() {
        return Err("contract must have at least one ensures clause".to_string());
    }
    let inputs = contract_inputs(contract, args, result);
    let values = contract
        .ensures
        .iter()
        .map(|clause| {
            symbolic::clause(clause, &inputs, Some(&contract.return_type), "ensures")
                .map(|c| c.value)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let refs: Vec<&Bool> = values.iter().collect();
    Ok(Bool::and(&refs))
}

fn expr_to_bv(expr: &Expr, args: &[BV]) -> Result<BV, String> {
    match expr {
        Expr::Arg(index) => args
            .get(*index as usize)
            .cloned()
            .ok_or_else(|| format!("candidate references missing argument {}", index)),
        Expr::Const(value) => Ok(BV::from_u64(*value, bits())),
        Expr::Add(lhs, rhs) => Ok(&expr_to_bv(lhs, args)? + &expr_to_bv(rhs, args)?),
        Expr::Sub(lhs, rhs) => Ok(&expr_to_bv(lhs, args)? - &expr_to_bv(rhs, args)?),
        Expr::Mul(lhs, rhs) => Ok(&expr_to_bv(lhs, args)? * &expr_to_bv(rhs, args)?),
        Expr::Div(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvudiv(&expr_to_bv(rhs, args)?)),
        Expr::Rem(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvurem(&expr_to_bv(rhs, args)?)),
        Expr::SDiv(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvsdiv(&expr_to_bv(rhs, args)?)),
        Expr::SRem(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvsrem(&expr_to_bv(rhs, args)?)),
        Expr::Shl(lhs, rhs) => {
            let lhs = expr_to_bv(lhs, args)?;
            let rhs = expr_to_bv(rhs, args)?;
            Ok(lhs.bvshl(rhs.bvand(BV::from_u64(u64::from(bits() - 1), bits()))))
        }
        Expr::BitAnd(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvand(expr_to_bv(rhs, args)?)),
        Expr::BitOr(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvor(expr_to_bv(rhs, args)?)),
        Expr::BitXor(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvxor(expr_to_bv(rhs, args)?)),
        Expr::Eq(_, _)
        | Expr::Ne(_, _)
        | Expr::Lt(_, _)
        | Expr::Le(_, _)
        | Expr::Gt(_, _)
        | Expr::Ge(_, _)
        | Expr::SLt(_, _)
        | Expr::SLe(_, _)
        | Expr::SGt(_, _)
        | Expr::SGe(_, _)
        | Expr::And(_, _)
        | Expr::Or(_, _) => Ok(bool_to_bv(expr_to_bool(expr, args)?)),
        Expr::Select {
            condition,
            then_branch,
            else_branch,
        } => {
            let condition = expr_to_bool(condition, args)?;
            let then_branch = expr_to_bv(then_branch, args)?;
            let else_branch = expr_to_bv(else_branch, args)?;
            Ok(condition.ite(&then_branch, &else_branch))
        }
        Expr::ArrayGet { elements, index } => {
            let index = expr_to_bv(index, args)?;
            let mut selected = BV::from_u64(0, bits());
            for (position, element) in elements.iter().enumerate().rev() {
                let matches = index.eq(BV::from_u64(position as u64, bits()));
                selected = matches.ite(&expr_to_bv(element, args)?, &selected);
            }
            Ok(selected)
        }
        Expr::Guard { value, .. } => expr_to_bv(value, args),
    }
}

fn expr_to_bool(expr: &Expr, args: &[BV]) -> Result<Bool, String> {
    match expr {
        Expr::Eq(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.eq(expr_to_bv(rhs, args)?)),
        Expr::Ne(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.ne(expr_to_bv(rhs, args)?)),
        Expr::Lt(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvult(&expr_to_bv(rhs, args)?)),
        Expr::Le(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvule(&expr_to_bv(rhs, args)?)),
        Expr::Gt(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvugt(&expr_to_bv(rhs, args)?)),
        Expr::Ge(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvuge(&expr_to_bv(rhs, args)?)),
        Expr::SLt(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvslt(&expr_to_bv(rhs, args)?)),
        Expr::SLe(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvsle(&expr_to_bv(rhs, args)?)),
        Expr::SGt(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvsgt(&expr_to_bv(rhs, args)?)),
        Expr::SGe(lhs, rhs) => Ok(expr_to_bv(lhs, args)?.bvsge(&expr_to_bv(rhs, args)?)),
        Expr::And(lhs, rhs) => Ok(&expr_to_bool(lhs, args)? & &expr_to_bool(rhs, args)?),
        Expr::Or(lhs, rhs) => Ok(&expr_to_bool(lhs, args)? | &expr_to_bool(rhs, args)?),
        _ => Ok(expr_to_bv(expr, args)?.ne(BV::from_u64(0, bits()))),
    }
}

fn bool_to_bv(value: Bool) -> BV {
    value.ite(&BV::from_u64(1, bits()), &BV::from_u64(0, bits()))
}

fn require_defined_when(
    contract: &Contract,
    args: &[BV],
    assumption: &Bool,
    defined: &Bool,
    constraints: &[Bool],
    metrics: &mut Option<&mut VerificationMetrics>,
    subject: &str,
) -> Result<(), String> {
    let solver = Solver::new();
    constrain_bool_parameters(&solver, contract, args);
    for constraint in constraints {
        solver.assert(constraint);
    }
    let violation = Bool::and(&[assumption, &defined.not()]);
    solver.assert(&violation);
    match solver_check(&solver, metrics) {
        SatResult::Unsat => Ok(()),
        SatResult::Sat => Err(format!(
            "{subject} is not defined for inputs {:?}: a `-` may go below 0, a `/` may divide by 0, or an unproven bounds, loop-invariant, or recursion-depth guard fails; add `need` lines or a condition",
            model_inputs(&solver, args)?
        )),
        SatResult::Unknown => Err(format!(
            "{subject} fixed-array bounds check is solver-unknown"
        )),
    }
}

/// `i32::MIN / -1` does not fit in i32 (and traps in WebAssembly).
pub(crate) fn signed_overflow(dividend: &BV, divisor: &BV) -> Bool {
    Bool::and(&[
        &dividend.eq(BV::from_u64(1 << (bits() - 1), bits())),
        &divisor.eq(BV::from_u64(mask(), bits())),
    ])
}

fn ami_definedness(expr: &Expr, args: &[BV]) -> Result<Bool, String> {
    let and = |values: Vec<Bool>| Bool::and(&values.iter().collect::<Vec<_>>());
    match expr {
        Expr::Arg(_) | Expr::Const(_) => Ok(Bool::from_bool(true)),
        Expr::SDiv(lhs, rhs) | Expr::SRem(lhs, rhs) => {
            let dividend = expr_to_bv(lhs, args)?;
            let divisor = expr_to_bv(rhs, args)?;
            Ok(and(vec![
                ami_definedness(lhs, args)?,
                ami_definedness(rhs, args)?,
                divisor.ne(BV::from_u64(0, bits())),
                signed_overflow(&dividend, &divisor).not(),
            ]))
        }
        Expr::Div(lhs, rhs) | Expr::Rem(lhs, rhs) => Ok(and(vec![
            ami_definedness(lhs, args)?,
            ami_definedness(rhs, args)?,
            expr_to_bv(rhs, args)?.ne(BV::from_u64(0, bits())),
        ])),
        Expr::ArrayGet { elements, index } => {
            let index_value = expr_to_bv(index, args)?;
            let index_defined = ami_definedness(index, args)?;
            let mut selected_defined = Vec::with_capacity(elements.len());
            for (position, element) in elements.iter().enumerate() {
                let is_selected = index_value.eq(BV::from_u64(position as u64, bits()));
                let element_defined = ami_definedness(element, args)?;
                selected_defined.push(Bool::or(&[&is_selected.not(), &element_defined]));
            }
            Ok(and(vec![
                index_defined,
                index_value.bvult(BV::from_u64(elements.len() as u64, bits())),
                and(selected_defined),
            ]))
        }
        Expr::Guard { condition, value } => {
            let condition_value = expr_to_bv(condition, args)?;
            let value_defined = ami_definedness(value, args)?;
            Ok(and(vec![
                ami_definedness(condition, args)?,
                condition_value.ne(BV::from_u64(0, bits())),
                value_defined,
            ]))
        }
        Expr::Select {
            condition,
            then_branch,
            else_branch,
        } => {
            let condition_value = expr_to_bool(condition, args)?;
            let then_defined = ami_definedness(then_branch, args)?;
            let else_defined = ami_definedness(else_branch, args)?;
            Ok(and(vec![
                ami_definedness(condition, args)?,
                condition_value.ite(&then_defined, &else_defined),
            ]))
        }
        Expr::And(lhs, rhs) | Expr::Or(lhs, rhs) => {
            let lhs_value = expr_to_bool(lhs, args)?;
            let rhs_defined = ami_definedness(rhs, args)?;
            let rhs_required = if matches!(expr, Expr::And(_, _)) {
                lhs_value
            } else {
                lhs_value.not()
            };
            Ok(and(vec![
                ami_definedness(lhs, args)?,
                Bool::or(&[&rhs_required.not(), &rhs_defined]),
            ]))
        }
        Expr::Add(lhs, rhs)
        | Expr::Sub(lhs, rhs)
        | Expr::Mul(lhs, rhs)
        | Expr::Shl(lhs, rhs)
        | Expr::BitAnd(lhs, rhs)
        | Expr::BitOr(lhs, rhs)
        | Expr::BitXor(lhs, rhs)
        | Expr::Eq(lhs, rhs)
        | Expr::Ne(lhs, rhs)
        | Expr::Lt(lhs, rhs)
        | Expr::Le(lhs, rhs)
        | Expr::Gt(lhs, rhs)
        | Expr::Ge(lhs, rhs)
        | Expr::SLt(lhs, rhs)
        | Expr::SLe(lhs, rhs)
        | Expr::SGt(lhs, rhs)
        | Expr::SGe(lhs, rhs) => Ok(and(vec![
            ami_definedness(lhs, args)?,
            ami_definedness(rhs, args)?,
        ])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axiom_parser::parse;

    #[test]
    fn proves_mul8_shift_candidate() {
        let contract = parse(include_str!("../../../tests/legacy/basics/mul8.ax")).unwrap();
        let candidate = Expr::Shl(Box::new(Expr::Arg(0)), Box::new(Expr::Const(3)));

        assert_eq!(
            verify(&contract, &candidate).unwrap(),
            VerificationResult::Verified
        );
    }

    #[test]
    fn returns_counterexample_for_wrong_candidate() {
        let contract = parse(include_str!("../../../tests/legacy/basics/mul8.ax")).unwrap();
        let candidate = Expr::Arg(0);

        match verify(&contract, &candidate).unwrap() {
            VerificationResult::Counterexample(values) => assert_eq!(values.len(), 1),
            other => panic!("expected counterexample, got {other:?}"),
        }
    }

    #[test]
    fn detects_unsatisfiable_preconditions_before_proof() {
        let contract = parse(include_str!(
            "../../../tests/legacy/errors/unsat_precondition.ax"
        ))
        .unwrap();

        assert_eq!(
            check_preconditions(&contract).unwrap(),
            PreconditionResult::UnsatisfiablePrecondition
        );
        let error = verify(&contract, &Expr::Arg(0)).unwrap_err();
        assert!(error.starts_with("UNSATISFIABLE_PRECONDITION"));
    }

    #[test]
    fn accepts_a_satisfiable_precondition() {
        let contract = parse(
            "contract guarded(x: u32) -> u32 { \
             requires x > 10; \
             ensures result == x; }",
        )
        .unwrap();

        assert_eq!(
            check_preconditions(&contract).unwrap(),
            PreconditionResult::Satisfiable
        );
    }

    #[test]
    fn precondition_metrics_separate_translation_from_solver_checks() {
        let contract =
            parse("contract guarded(x: u32) -> u32 { requires x > 0; ensures result == x; }")
                .unwrap();

        let (result, metrics) = check_preconditions_with_metrics(&contract).unwrap();

        assert_eq!(result, PreconditionResult::Satisfiable);
        assert_eq!(metrics.precondition_check_invocations, 1);
        assert!(metrics.solver_invocations > metrics.precondition_check_invocations);
        assert!(metrics.precondition_translation_time_ns > 0);
        assert!(metrics.solver_time_ns > 0);
    }

    #[test]
    fn classifies_contract_validity_and_unsatisfiable_postconditions() {
        let valid = parse(include_str!("../../../tests/legacy/basics/mul8.ax")).unwrap();
        assert_eq!(check_contract(&valid).unwrap(), ContractCheck::Valid);

        let impossible = parse(include_str!(
            "../../../tests/legacy/errors/unsat_postcondition.ax"
        ))
        .unwrap();
        assert_eq!(
            check_contract(&impossible).unwrap(),
            ContractCheck::UnsatisfiablePostcondition
        );

        let invalid = Contract {
            kind: axiom_parser::DeclarationKind::Contract,
            exported: false,
            name: "invalid".to_string(),
            params: Vec::new(),
            return_type: Type::Text,
            implementation: None,
            requires: Vec::new(),
            ensures: vec![SpecExpr::Bool(true)],
            requires_spans: Vec::new(),
            ensures_spans: Vec::new(),
            decimals: 0,
            labels: Vec::new(),
            wide: false,
            list: None,
            hints: Vec::new(),
            repeat: None,
            choices: Vec::new(),
            answer_choice: None,
            record_answer: None,
        };
        assert!(matches!(
            check_contract(&invalid).unwrap(),
            ContractCheck::Invalid(_)
        ));
    }

    #[test]
    fn verifies_fn_implementation_and_accepts_extern_boundary() {
        let function = parse(
            "fn increment(value: u32) -> u32 { \
             return value +% 1; \
             ensures result == value +% 1; }",
        )
        .unwrap();
        assert_eq!(check_contract(&function).unwrap(), ContractCheck::Valid);
        let candidate = implementation_to_ami(&function).unwrap();
        assert_eq!(candidate.eval(&[u32::MAX]), 0);
        assert_eq!(
            verify(&function, &candidate).unwrap(),
            ProofResult::Verified
        );

        let external = parse("extern fn read_count(key: u32) -> u32;").unwrap();
        assert_eq!(check_contract(&external).unwrap(), ContractCheck::Valid);
        assert!(implementation_to_ami(&external).is_err());
    }

    #[test]
    fn structural_recursion_is_proved_bounded_and_traps_over_the_depth_limit() {
        let function = parse(
            "fn sum_to(n: u32) -> u32 { \
             requires n <= 16; \
             return if n == 0 { 0 } else { 1 +% sum_to(n -% 1) }; \
             ensures result == n; }",
        )
        .unwrap();
        assert_eq!(check_contract(&function).unwrap(), ContractCheck::Valid);
        let candidate = implementation_to_ami(&function).unwrap();
        assert_eq!(
            verify(&function, &candidate).unwrap(),
            ProofResult::Verified
        );
        let module = axiom_wasm::emit(&candidate, 1).unwrap();

        for n in [0, 1, axiom_parser::MAX_VERIFIED_RECURSION_DEPTH] {
            let args = [n];
            assert_eq!(candidate.try_eval(&args).unwrap(), n);
            assert_eq!(reference::eval_ami(&candidate, &args).unwrap(), n);
            assert_eq!(axiom_wasm::run_with_args(&module, &args).unwrap(), n);
            assert!(reference::contract_holds(&function, &candidate, &args).unwrap());
        }
        assert!(
            candidate
                .try_eval(&[axiom_parser::MAX_VERIFIED_RECURSION_DEPTH + 1])
                .is_err()
        );
        assert!(
            axiom_wasm::run_with_args(&module, &[axiom_parser::MAX_VERIFIED_RECURSION_DEPTH + 1])
                .is_err()
        );

        let unbounded = parse(
            "fn unbounded(n: u32) -> u32 { \
             return if n == 0 { 0 } else { 1 +% unbounded(n -% 1) }; \
             ensures result == n; }",
        )
        .unwrap();
        assert!(matches!(
            check_contract(&unbounded).unwrap(),
            ContractCheck::Invalid(message) if message.contains("recursion-depth")
        ));
    }

    #[test]
    fn rejects_fn_implementation_that_breaks_its_contract() {
        let function = parse(
            "fn broken(value: u32) -> u32 { \
             return value; \
             ensures result == value +% 1; }",
        )
        .unwrap();

        assert!(matches!(
            check_contract(&function).unwrap(),
            ContractCheck::Invalid(_)
        ));
    }

    #[test]
    fn verifies_calls_from_callee_summaries_without_inlining() {
        let callee =
            parse("contract add_one(value: u32) -> u32 { ensures result == value +% 1; }").unwrap();
        let caller_module = axiom_parser::parse_module(
            "contract total(value: u32) -> u32 { ensures result == add_one(value); }",
        )
        .unwrap();
        let caller = &caller_module.contracts[0];
        let candidate = Expr::Add(Box::new(Expr::Arg(0)), Box::new(Expr::Const(1)));
        let callees = HashMap::from([(callee.name.clone(), callee)]);

        let result = verify_compositional(caller, &candidate, &callees).unwrap();
        assert_eq!(result.proof, Some(ProofResult::Verified));
        assert_eq!(result.diagnostic, None);
    }

    #[test]
    fn reports_call_site_precondition_separately() {
        let callee = parse(
            "contract positive(value: u32) -> u32 { \
             requires value > 0; \
             ensures result == value; }",
        )
        .unwrap();
        let caller_module = axiom_parser::parse_module(
            "contract total(value: u32) -> u32 { ensures result == positive(value); }",
        )
        .unwrap();
        let caller = &caller_module.contracts[0];
        let callees = HashMap::from([(callee.name.clone(), callee)]);

        let result = verify_compositional(caller, &Expr::Arg(0), &callees).unwrap();
        assert_eq!(result.proof, None);
        assert!(matches!(
            result.diagnostic,
            Some(Diagnostic::CallPreconditionViolation { callee, span: Some(span) })
                if callee == "positive" && span.line == 1 && span.column > 0
        ));
    }

    #[test]
    fn reports_only_postcondition_models_as_counterexamples() {
        let caller_module = axiom_parser::parse_module(
            "contract total(value: u32) -> u32 { ensures result == value +% 1; }",
        )
        .unwrap();
        let caller = &caller_module.contracts[0];
        let result = verify_compositional(caller, &Expr::Arg(0), &HashMap::new()).unwrap();

        assert!(matches!(result.proof, Some(ProofResult::Counterexample(_))));
        assert_eq!(result.diagnostic, None);
    }

    #[test]
    fn proves_conditional_specification_for_all_inputs() {
        let contract = parse(include_str!("../../../tests/legacy/friendly/easy_min.ax")).unwrap();
        let candidate = Expr::Select {
            condition: Box::new(Expr::Lt(Box::new(Expr::Arg(0)), Box::new(Expr::Arg(1)))),
            then_branch: Box::new(Expr::Arg(0)),
            else_branch: Box::new(Expr::Arg(1)),
        };

        assert_eq!(
            verify(&contract, &candidate).unwrap(),
            VerificationResult::Verified
        );
    }

    #[test]
    fn proves_bool_result_contract() {
        let contract =
            parse("program is_ready(value: number) -> bool { gives answer equals value > 0; }")
                .unwrap();
        let candidate = Expr::Gt(Box::new(Expr::Arg(0)), Box::new(Expr::Const(0)));

        assert_eq!(
            verify(&contract, &candidate).unwrap(),
            VerificationResult::Verified
        );
    }

    #[test]
    fn proves_signed_conditional_specification() {
        let contract = parse(include_str!("../../../tests/legacy/basics/signed_min.ax")).unwrap();
        let candidate = Expr::Select {
            condition: Box::new(Expr::SLt(Box::new(Expr::Arg(0)), Box::new(Expr::Arg(1)))),
            then_branch: Box::new(Expr::Arg(0)),
            else_branch: Box::new(Expr::Arg(1)),
        };

        assert_eq!(
            verify(&contract, &candidate).unwrap(),
            VerificationResult::Verified
        );
    }

    #[test]
    fn proves_scalar_bitwise_and_subtraction() {
        let contract = parse(
            "contract mask(value: u32, bits: u32) -> u32 { ensures result == (value & bits) ^ (value -% 1); }",
        )
        .unwrap();
        let candidate = Expr::BitXor(
            Box::new(Expr::BitAnd(Box::new(Expr::Arg(0)), Box::new(Expr::Arg(1)))),
            Box::new(Expr::Sub(Box::new(Expr::Arg(0)), Box::new(Expr::Const(1)))),
        );

        assert_eq!(
            verify(&contract, &candidate).unwrap(),
            VerificationResult::Verified
        );
    }

    #[test]
    fn fixed_array_reads_match_reference_z3_and_wasm_at_boundaries() {
        let contract = parse(
            "fn read(values: [u32; 3], index: u32) -> u32 { \
             requires index < values.length; \
             return values[index]; \
             ensures result == values[index]; }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&contract).unwrap();
        assert_eq!(check_contract(&contract).unwrap(), ContractCheck::Valid);
        assert_eq!(
            verify(&contract, &candidate).unwrap(),
            ProofResult::Verified
        );

        let module = axiom_wasm::emit(&candidate, 4).unwrap();
        for (index, expected) in [(0, 11), (2, 33)] {
            let args = [11, 22, 33, index];
            assert_eq!(candidate.try_eval(&args).unwrap(), expected);
            assert_eq!(reference::eval_ami(&candidate, &args).unwrap(), expected);
            assert_eq!(axiom_wasm::run_with_args(&module, &args).unwrap(), expected);
            assert!(reference::contract_holds(&contract, &candidate, &args).unwrap());
        }

        let out_of_bounds = [11, 22, 33, 3];
        assert!(candidate.try_eval(&out_of_bounds).is_err());
        assert!(axiom_wasm::run_with_args(&module, &out_of_bounds).is_err());
        assert!(reference::contract_holds(&contract, &candidate, &out_of_bounds).unwrap());

        let length_contract = parse(
            "fn length(values: [u32; 3]) -> u32 { return values.length; ensures result == 3; }",
        )
        .unwrap();
        let length_candidate = implementation_to_ami(&length_contract).unwrap();
        assert_eq!(
            verify(&length_contract, &length_candidate).unwrap(),
            ProofResult::Verified
        );
        assert_eq!(length_candidate.try_eval(&[11, 22, 33]).unwrap(), 3);
    }

    #[test]
    fn fixed_array_updates_copy_and_preserve_unchanged_elements() {
        let contract = parse(
            "fn update(values: [u32; 3], index: u32, replacement: u32) -> u32 { \
             requires index < values.length; \
             return array_update(values, index, replacement)[index]; \
             ensures result == replacement && array_update(values, index, replacement)[0] == if index == 0 { replacement } else { values[0] }; }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&contract).unwrap();
        assert_eq!(check_contract(&contract).unwrap(), ContractCheck::Valid);

        let args = [11, 22, 33, 2, 99];
        assert_eq!(candidate.try_eval(&args).unwrap(), 99);
        assert!(reference::contract_holds(&contract, &candidate, &args).unwrap());
        let module = axiom_wasm::emit(&candidate, 5).unwrap();
        assert_eq!(axiom_wasm::run_with_args(&module, &args).unwrap(), 99);

        let update = &contract.ensures[0];
        assert_eq!(
            reference::eval_spec(update, &contract, &args, 99).unwrap(),
            reference::Value::Bool(true)
        );
    }

    #[test]
    fn literal_left_operations_on_i32_are_signed() {
        let compare = parse(
            "fn lit_lt(x: i32) -> u32 { \
             return if 5 < x { 1 } else { 0 }; \
             ensures result == if 5 < x { 1 } else { 0 }; }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&compare).unwrap();
        assert_eq!(candidate.try_eval(&[u32::MAX]).unwrap(), 0);
        assert_eq!(verify(&compare, &candidate).unwrap(), ProofResult::Verified);

        let divide = parse(
            "fn lit_div(x: i32) -> i32 { \
             requires x < 0; \
             return 10 / x; \
             ensures result == 10 / x; }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&divide).unwrap();
        assert_eq!(
            candidate.try_eval(&[(-2i32) as u32]).unwrap(),
            (-5i32) as u32
        );
        assert_eq!(verify(&divide, &candidate).unwrap(), ProofResult::Verified);
    }

    #[test]
    fn signed_negative_and_out_of_bounds_indices_are_rejected() {
        let contract = parse(
            "fn read(values: [u32; 2], index: i32) -> u32 { \
             requires index >= 0; \
             requires index < 2; \
             return values[index]; \
             ensures result == values[index]; }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&contract).unwrap();
        assert_eq!(check_contract(&contract).unwrap(), ContractCheck::Valid);
        assert_eq!(
            verify(&contract, &candidate).unwrap(),
            ProofResult::Verified
        );
        assert!(candidate.try_eval(&[7, 8, u32::MAX]).is_err());
        assert!(candidate.try_eval(&[7, 8, 2]).is_err());

        let unsafe_contract = parse(
            "fn unsafe_read(values: [u32; 2], index: u32) -> u32 { \
             return values[index]; \
             ensures result == 0; }",
        )
        .unwrap();
        assert!(matches!(
            check_contract(&unsafe_contract).unwrap(),
            ContractCheck::Invalid(message) if message.contains("unproven")
        ));

        let unsafe_update = parse(
            "fn unsafe_update(values: [u32; 2], index: u32) -> u32 { \
             return array_update(values, index, 0)[0]; \
             ensures result == 0; }",
        )
        .unwrap();
        assert!(matches!(
            check_contract(&unsafe_update).unwrap(),
            ContractCheck::Invalid(message) if message.contains("unproven")
        ));

        let unsafe_requires = parse(
            "contract unsafe_requires(values: [u32; 2], index: u32) -> u32 { \
             requires values[index] == 0; \
             ensures result == 0; }",
        )
        .unwrap();
        assert!(matches!(
            check_contract(&unsafe_requires).unwrap(),
            ContractCheck::Invalid(message) if message.contains("requires clause")
        ));
    }

    #[test]
    fn short_circuit_conditions_guard_fixed_array_accesses() {
        for source in [
            "contract guarded_and(values: [u32; 2], index: u32) -> u32 { \
             requires index < values.length && values[index] == 0; \
             ensures result == 0; }",
            "contract guarded_or(values: [u32; 2], index: u32) -> u32 { \
             requires index >= values.length || values[index] == 0; \
             ensures result == 0; }",
        ] {
            let contract = parse(source).unwrap();
            assert_eq!(
                check_preconditions(&contract).unwrap(),
                PreconditionResult::Satisfiable
            );
            assert_eq!(check_contract(&contract).unwrap(), ContractCheck::Valid);
            for args in [[0, 1, 0], [0, 1, 2], [1, 1, 0]] {
                assert!(reference::contract_holds(&contract, &Expr::Const(0), &args).unwrap());
            }
        }

        let conditional = parse(
            "fn guarded_read(values: [u32; 2], index: u32) -> u32 { \
             return if index < values.length { values[index] } else { 0 }; \
             ensures result == if index < values.length { values[index] } else { 0 }; }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&conditional).unwrap();
        assert_eq!(check_contract(&conditional).unwrap(), ContractCheck::Valid);
        assert_eq!(candidate.try_eval(&[7, 8, 2]).unwrap(), 0);
        assert!(reference::contract_holds(&conditional, &candidate, &[7, 8, 2]).unwrap());

        let guarded_ensures = parse(
            "contract guarded_ensures(values: [u32; 2], index: u32) -> u32 { \
             ensures index >= values.length || result == values[index]; }",
        )
        .unwrap();
        assert_eq!(
            check_contract(&guarded_ensures).unwrap(),
            ContractCheck::Valid
        );
        assert!(reference::contract_holds(&guarded_ensures, &Expr::Const(0), &[7, 8, 2]).unwrap());
    }

    #[test]
    fn fixed_array_equality_matches_reference_z3_and_wasm() {
        let contract = parse(
            "fn equal(left: [u32; 2], right: [u32; 2]) -> bool { \
             return left == right; \
             ensures result == (left == right); }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&contract).unwrap();
        assert_eq!(check_contract(&contract).unwrap(), ContractCheck::Valid);
        assert_eq!(
            verify(&contract, &candidate).unwrap(),
            ProofResult::Verified
        );
        let module = axiom_wasm::emit(&candidate, 4).unwrap();

        for (args, expected) in [([4, 9, 4, 9], 1), ([4, 9, 9, 4], 0)] {
            assert_eq!(candidate.try_eval(&args).unwrap(), expected);
            assert_eq!(reference::eval_ami(&candidate, &args).unwrap(), expected);
            assert_eq!(axiom_wasm::run_with_args(&module, &args).unwrap(), expected);
            assert!(reference::contract_holds(&contract, &candidate, &args).unwrap());
        }
    }

    #[test]
    fn bounded_array_sum_proves_the_loop_and_matches_reference_and_wasm() {
        let function = parse(
            "fn sum(values: [u32; 4]) -> u32 { \
             return for i in 0..4 with acc = 0 invariant acc == acc { acc +% values[i] }; \
             ensures result == values[0] +% values[1] +% values[2] +% values[3]; }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&function).unwrap();
        assert_eq!(check_contract(&function).unwrap(), ContractCheck::Valid);
        assert_eq!(
            verify(&function, &candidate).unwrap(),
            ProofResult::Verified
        );
        let module = axiom_wasm::emit(&candidate, 4).unwrap();

        for (args, expected) in [([u32::MAX, 1, 2, 3], 5), ([3, 4, 5, 6], 18)] {
            assert_eq!(candidate.try_eval(&args).unwrap(), expected);
            assert_eq!(reference::eval_ami(&candidate, &args).unwrap(), expected);
            assert_eq!(
                reference::eval_spec(
                    function.implementation.as_ref().unwrap(),
                    &function,
                    &args,
                    expected
                )
                .unwrap(),
                reference::Value::U32(expected)
            );
            assert_eq!(axiom_wasm::run_with_args(&module, &args).unwrap(), expected);
            assert!(reference::contract_holds(&function, &candidate, &args).unwrap());
        }
    }

    #[test]
    fn bounded_array_loop_search_covers_found_and_not_found() {
        let function = parse(
            "fn contains(values: [u32; 4], needle: u32) -> bool { \
             return for i in 0..4 with acc = false invariant acc == acc { \
               acc || values[i] == needle }; \
             ensures result == (values[0] == needle || values[1] == needle || values[2] == needle || values[3] == needle); }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&function).unwrap();
        assert_eq!(check_contract(&function).unwrap(), ContractCheck::Valid);
        assert_eq!(
            verify(&function, &candidate).unwrap(),
            ProofResult::Verified
        );
        let module = axiom_wasm::emit(&candidate, 5).unwrap();

        for (args, expected) in [([3, 5, 8, 2, 8], 1), ([3, 5, 8, 2, 9], 0)] {
            assert_eq!(candidate.try_eval(&args).unwrap(), expected);
            assert_eq!(reference::eval_ami(&candidate, &args).unwrap(), expected);
            assert_eq!(
                reference::eval_spec(
                    function.implementation.as_ref().unwrap(),
                    &function,
                    &args,
                    expected
                )
                .unwrap(),
                reference::Value::Bool(expected != 0)
            );
            assert_eq!(axiom_wasm::run_with_args(&module, &args).unwrap(), expected);
            assert!(reference::contract_holds(&function, &candidate, &args).unwrap());
        }
    }

    #[test]
    fn bounded_loops_prove_max_min_validation_and_array_updates() {
        let maximum = parse(
            "fn maximum(values: [u32; 4]) -> u32 { \
             return for i in 1..4 with acc = values[0] invariant acc >= values[0] { \
               if acc >= values[i] { acc } else { values[i] } }; \
             ensures result >= values[0]; ensures result >= values[1]; \
             ensures result >= values[2]; ensures result >= values[3]; \
             ensures result == values[0] || result == values[1] || result == values[2] || result == values[3]; }",
        )
        .unwrap();
        let minimum = parse(
            "fn minimum(values: [u32; 4]) -> u32 { \
             return for i in 1..4 with acc = values[0] invariant acc <= values[0] { \
               if acc <= values[i] { acc } else { values[i] } }; \
             ensures result <= values[0]; ensures result <= values[1]; \
             ensures result <= values[2]; ensures result <= values[3]; \
             ensures result == values[0] || result == values[1] || result == values[2] || result == values[3]; }",
        )
        .unwrap();
        for (function, expected) in [(&maximum, 9), (&minimum, 2)] {
            let candidate = implementation_to_ami(function).unwrap();
            assert_eq!(check_contract(function).unwrap(), ContractCheck::Valid);
            assert_eq!(verify(function, &candidate).unwrap(), ProofResult::Verified);
            assert_eq!(candidate.try_eval(&[4, 2, 9, 3]).unwrap(), expected);
            let module = axiom_wasm::emit(&candidate, 4).unwrap();
            assert_eq!(
                axiom_wasm::run_with_args(&module, &[4, 2, 9, 3]).unwrap(),
                expected
            );
        }

        let validation = parse(
            "fn validate(values: [u32; 4]) -> bool { \
             return for i in 0..4 with acc = true invariant acc == true || acc == false { \
               acc && values[i] <= 100 }; \
             ensures result == (values[0] <= 100 && values[1] <= 100 && values[2] <= 100 && values[3] <= 100); }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&validation).unwrap();
        assert_eq!(check_contract(&validation).unwrap(), ContractCheck::Valid);
        assert_eq!(
            verify(&validation, &candidate).unwrap(),
            ProofResult::Verified
        );
        let module = axiom_wasm::emit(&candidate, 4).unwrap();
        assert_eq!(
            axiom_wasm::run_with_args(&module, &[0, 100, 99, 1]).unwrap(),
            1
        );
        assert_eq!(
            axiom_wasm::run_with_args(&module, &[0, 101, 99, 1]).unwrap(),
            0
        );

        let update = parse(
            "fn increment_first(values: [u32; 4]) -> u32 { \
             return (for i in 0..4 with acc = values invariant acc == acc { \
               if i == 0 { array_update(acc, i, acc[i] +% 1) } else { acc } })[0]; \
             ensures result == values[0] +% 1; }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&update).unwrap();
        assert_eq!(check_contract(&update).unwrap(), ContractCheck::Valid);
        assert_eq!(verify(&update, &candidate).unwrap(), ProofResult::Verified);
        assert_eq!(candidate.try_eval(&[7, 8, 9, 10]).unwrap(), 8);
        let module = axiom_wasm::emit(&candidate, 4).unwrap();
        assert_eq!(
            axiom_wasm::run_with_args(&module, &[7, 8, 9, 10]).unwrap(),
            8
        );
    }

    #[test]
    fn bounded_loops_cover_zero_one_and_maximum_iterations() {
        let zero = parse(
            "fn zero(values: [u32; 1]) -> u32 { \
             return for i in 1..1 with acc = 7 invariant acc == 7 { acc +% values[i] }; \
             ensures result == 7; }",
        )
        .unwrap();
        let zero_candidate = implementation_to_ami(&zero).unwrap();
        assert_eq!(check_contract(&zero).unwrap(), ContractCheck::Valid);
        assert_eq!(zero_candidate.try_eval(&[42]).unwrap(), 7);

        let one = parse(
            "fn one(values: [u32; 1]) -> u32 { \
             return for i in 0..1 with acc = 0 invariant acc == acc { acc +% values[i] }; \
             ensures result == values[0]; }",
        )
        .unwrap();
        let one_candidate = implementation_to_ami(&one).unwrap();
        assert_eq!(check_contract(&one).unwrap(), ContractCheck::Valid);
        assert_eq!(one_candidate.try_eval(&[42]).unwrap(), 42);

        let expected = (0..16)
            .map(|index| format!("values[{index}]"))
            .collect::<Vec<_>>()
            .join(" +% ");
        let source = format!(
            "fn sum16(values: [u32; 16]) -> u32 {{ \
             return for i in 0..16 with acc = 0 invariant acc == acc {{ acc +% values[i] }}; \
             ensures result == {expected}; }}"
        );
        let maximum = parse(&source).unwrap();
        let candidate = implementation_to_ami(&maximum).unwrap();
        assert_eq!(check_contract(&maximum).unwrap(), ContractCheck::Valid);
        assert_eq!(verify(&maximum, &candidate).unwrap(), ProofResult::Verified);
        let args: [u32; 16] = std::array::from_fn(|index| index as u32);
        assert_eq!(candidate.try_eval(&args).unwrap(), 120);
    }

    #[test]
    fn bounded_loop_invariant_failure_is_invalid_and_traps_at_runtime() {
        let function = parse(
            "fn broken(values: [u32; 2]) -> u32 { \
             return for i in 0..2 with acc = 0 invariant acc > 0 { acc +% values[i] }; \
             ensures result == values[0] +% values[1]; }",
        )
        .unwrap();
        let candidate = implementation_to_ami(&function).unwrap();
        assert!(matches!(
            check_contract(&function).unwrap(),
            ContractCheck::Invalid(message) if message.contains("loop-invariant")
        ));
        assert!(
            reference::eval_spec(
                function.implementation.as_ref().unwrap(),
                &function,
                &[2, 3],
                0
            )
            .is_err()
        );
        assert!(candidate.try_eval(&[2, 3]).is_err());
        let module = axiom_wasm::emit(&candidate, 2).unwrap();
        assert!(axiom_wasm::run_with_args(&module, &[2, 3]).is_err());
    }

    #[test]
    fn finds_rules_that_never_apply() {
        let shadowed = parse("f(x)\n  x > 5 -> 1\n  x > 10 -> 2\n  else -> 0\n").unwrap();
        assert_eq!(unreachable_rules(&shadowed), vec![2]);
        let covered = parse("g(x)\n  need x <= 3\n  x <= 3 -> 1\n  else -> 0\n").unwrap();
        assert_eq!(unreachable_rules(&covered), vec![2]);
        let fine = parse("h(x, m)\n  x > m -> m\n  else -> x\n").unwrap();
        assert!(unreachable_rules(&fine).is_empty());
    }

    #[test]
    fn gives_one_example_per_reachable_rule() {
        let contract =
            parse("fit(p, lo, hi)\n  need lo <= hi\n  p < lo -> lo\n  p > hi -> hi\n  else -> p\n")
                .unwrap();
        let examples = rule_examples(&contract);
        assert_eq!(
            examples.iter().map(|e| e.0).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        for (rule, args, answer) in examples {
            let (p, lo, hi) = (args[0], args[1], args[2]);
            assert!(lo <= hi);
            let expected = if p < lo {
                lo
            } else if p > hi {
                hi
            } else {
                p
            };
            assert_eq!(answer, expected, "rule {rule} {args:?}");
        }
    }

    #[test]
    fn checked_subtraction_and_division_are_proven_safe() {
        let valid = |source: &str| {
            matches!(
                check_contract(&parse(source).unwrap()).unwrap(),
                ContractCheck::Valid
            )
        };
        assert!(valid(
            "d(price, rate)\n  need price <= 1000000\n  need rate <= 100\n  always -> price - price * rate / 100\n"
        ));
        assert!(valid("g(a, b)\n  a > b -> a - b\n  else -> b - a\n"));
        assert!(!valid("f(a, b)\n  always -> a - b\n"));
        assert!(!valid("f(a, b)\n  a > b -> b - a\n  else -> 0\n"));
        assert!(!valid("f(a, b)\n  a > b or a > 3 -> a - b\n  else -> 0\n"));
    }
}
