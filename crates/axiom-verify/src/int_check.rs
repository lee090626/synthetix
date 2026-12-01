//! A fast first try for unsigned bit-vector queries: the same question in
//! integer arithmetic, where Z3 handles `*` and `/` together far better.
//!
//! Sound: each top-level conjunct `A` becomes `exact(A) -> A_int`, where
//! `exact(A)` says no operation in `A` wraps or divides by 0. A bit-vector
//! model makes every such implication true (if its operations are exact, the
//! integer values equal the bit-vector values), so integer UNSAT means
//! bit-vector UNSAT. Any other answer falls back to the bit-vector solver.

use std::collections::HashMap;

use z3::{
    DeclKind, Params, SatResult, Solver,
    ast::{Ast, Bool, Dynamic, Int},
};

/// 2^width as an integer; 2^64 does not fit in a u64.
fn pow2(width: u32) -> Int {
    (1u128 << width)
        .to_string()
        .parse()
        .expect("a decimal number is a valid Z3 integer")
}

/// Bounds the integer try; nonlinear integer problems can run without end.
const TIMEOUT_MS: u32 = 1000;

pub(crate) fn proves_unsat(solver: &Solver) -> bool {
    let mut conjuncts = Vec::new();
    for assertion in solver.get_assertions() {
        flatten_and(Dynamic::from_ast(&assertion), &mut conjuncts);
    }
    let mut lowering = Lowering::default();
    let mut implications = Vec::new();
    for conjunct in &conjuncts {
        lowering.exact.clear();
        lowering.memo.clear();
        let Some(Lowered::Bool(int)) = lowering.lower(conjunct) else {
            return false;
        };
        let exact = Bool::and(&lowering.exact);
        implications.push(exact.implies(&int));
    }
    let int_solver = Solver::new();
    let mut params = Params::new();
    params.set_u32("timeout", TIMEOUT_MS);
    int_solver.set_params(&params);
    for range in &lowering.ranges {
        int_solver.assert(range);
    }
    for implication in &implications {
        int_solver.assert(implication);
    }
    int_solver.check() == SatResult::Unsat
}

fn flatten_and(expr: Dynamic, out: &mut Vec<Dynamic>) {
    if expr.is_app() && expr.decl().kind() == DeclKind::And {
        for child in expr.children() {
            flatten_and(child, out);
        }
    } else {
        out.push(expr);
    }
}

#[derive(Clone)]
enum Lowered {
    Bool(Bool),
    /// An unsigned bit-vector value as an integer.
    Int(Int),
}

#[derive(Default)]
struct Lowering {
    /// Bit-vector constants as integers, by name.
    vars: HashMap<String, Int>,
    /// `0 <= var < 2^width` for each variable.
    ranges: Vec<Bool>,
    /// Exactness conditions of the conjunct being lowered.
    exact: Vec<Bool>,
    memo: HashMap<Dynamic, Lowered>,
}

impl Lowering {
    fn lower(&mut self, expr: &Dynamic) -> Option<Lowered> {
        if let Some(done) = self.memo.get(expr) {
            return Some(done.clone());
        }
        let lowered = self.lower_new(expr)?;
        self.memo.insert(expr.clone(), lowered.clone());
        Some(lowered)
    }

    fn lower_new(&mut self, expr: &Dynamic) -> Option<Lowered> {
        if !expr.is_app() {
            return None;
        }
        let kind = expr.decl().kind();
        if let Some(bv) = expr.as_bv() {
            let width = bv.get_size();
            if width > 64 {
                return None;
            }
            if kind == DeclKind::Bnum {
                return Some(Lowered::Int(Int::from_u64(bv.as_u64()?)));
            }
            if kind == DeclKind::Uninterpreted && expr.num_children() == 0 {
                let name = expr.decl().name();
                let var = match self.vars.get(&name) {
                    Some(var) => var.clone(),
                    None => {
                        let var = Int::new_const(format!("int!{name}"));
                        self.ranges.push(var.ge(Int::from_u64(0)));
                        self.ranges.push(var.lt(pow2(width)));
                        self.vars.insert(name, var.clone());
                        var
                    }
                };
                return Some(Lowered::Int(var));
            }
            // `ite` takes a Bool condition, so it is lowered before the operands
            // are read as integers. Its exactness conditions come from the
            // branches, which is conservative: no implication is weakened.
            if kind == DeclKind::Ite {
                let condition = self.boolean(&expr.nth_child(0)?)?;
                let (Lowered::Int(then), Lowered::Int(other)) = (
                    self.lower(&expr.nth_child(1)?)?,
                    self.lower(&expr.nth_child(2)?)?,
                ) else {
                    return None;
                };
                return Some(Lowered::Int(condition.ite(&then, &other)));
            }
            let max = Int::sub(&[pow2(width), Int::from_u64(1)]);
            let args = self.ints(expr)?;
            let value = match kind {
                DeclKind::Badd => Int::add(&args),
                DeclKind::Bmul => Int::mul(&args),
                DeclKind::Bsub if args.len() == 2 => {
                    self.exact.push(args[0].ge(&args[1]));
                    return Some(Lowered::Int(Int::sub(&args)));
                }
                DeclKind::Budiv | DeclKind::BudivI if args.len() == 2 => {
                    self.exact.push(args[1].gt(Int::from_u64(0)));
                    return Some(Lowered::Int(args[0].div(&args[1])));
                }
                DeclKind::Burem | DeclKind::BuremI if args.len() == 2 => {
                    self.exact.push(args[1].gt(Int::from_u64(0)));
                    return Some(Lowered::Int(args[0].modulo(&args[1])));
                }
                _ => return None,
            };
            self.exact.push(value.le(&max));
            return Some(Lowered::Int(value));
        }
        let expr_bool = expr.as_bool()?;
        let lowered = match kind {
            DeclKind::True | DeclKind::False => expr_bool,
            DeclKind::Uninterpreted if expr.num_children() == 0 => expr_bool,
            DeclKind::Not => self.boolean(&expr.nth_child(0)?)?.not(),
            DeclKind::And | DeclKind::Or => {
                let parts = expr
                    .children()
                    .iter()
                    .map(|child| self.boolean(child))
                    .collect::<Option<Vec<_>>>()?;
                if kind == DeclKind::And {
                    Bool::and(&parts)
                } else {
                    Bool::or(&parts)
                }
            }
            DeclKind::Implies | DeclKind::Iff | DeclKind::Xor => {
                let left = self.boolean(&expr.nth_child(0)?)?;
                let right = self.boolean(&expr.nth_child(1)?)?;
                match kind {
                    DeclKind::Implies => left.implies(&right),
                    DeclKind::Iff => left.iff(&right),
                    _ => left.xor(&right),
                }
            }
            DeclKind::Ite => {
                let condition = self.boolean(&expr.nth_child(0)?)?;
                let then = self.boolean(&expr.nth_child(1)?)?;
                let other = self.boolean(&expr.nth_child(2)?)?;
                condition.ite(&then, &other)
            }
            DeclKind::Eq | DeclKind::Distinct if expr.num_children() == 2 => {
                let equal = match (
                    self.lower(&expr.nth_child(0)?)?,
                    self.lower(&expr.nth_child(1)?)?,
                ) {
                    (Lowered::Int(left), Lowered::Int(right)) => left.eq(&right),
                    (Lowered::Bool(left), Lowered::Bool(right)) => left.iff(&right),
                    _ => return None,
                };
                if kind == DeclKind::Eq {
                    equal
                } else {
                    equal.not()
                }
            }
            DeclKind::Uleq | DeclKind::Ugeq | DeclKind::Ult | DeclKind::Ugt => {
                let args = self.ints(expr)?;
                let [left, right] = args.as_slice() else {
                    return None;
                };
                match kind {
                    DeclKind::Uleq => left.le(right),
                    DeclKind::Ugeq => left.ge(right),
                    DeclKind::Ult => left.lt(right),
                    _ => left.gt(right),
                }
            }
            _ => return None,
        };
        Some(Lowered::Bool(lowered))
    }

    fn boolean(&mut self, expr: &Dynamic) -> Option<Bool> {
        match self.lower(expr)? {
            Lowered::Bool(value) => Some(value),
            Lowered::Int(_) => None,
        }
    }

    fn ints(&mut self, expr: &Dynamic) -> Option<Vec<Int>> {
        expr.children()
            .iter()
            .map(|child| match self.lower(child)? {
                Lowered::Int(value) => Some(value),
                Lowered::Bool(_) => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use z3::ast::BV;

    fn bv(name: &str) -> BV {
        BV::new_const(name, 32)
    }

    #[test]
    fn proves_bounded_nonlinear_facts() {
        // up(up(t / p) / 100) * 100 * p >= t, the query that took 40 seconds as bit-vectors.
        let (t, p) = (bv("t"), bv("p"));
        let one = BV::from_u64(1, 32);
        let hundred = BV::from_u64(100, 32);
        let each = t.bvadd(&p).bvsub(&one).bvudiv(&p);
        let rounded = each
            .bvadd(&hundred)
            .bvsub(&one)
            .bvudiv(&hundred)
            .bvmul(&hundred);
        let solver = Solver::new();
        solver.assert(t.bvule(BV::from_u64(10_000_000, 32)));
        solver.assert(p.bvuge(&one));
        solver.assert(p.bvule(BV::from_u64(50, 32)));
        solver.assert(rounded.bvmul(&p).bvult(&t));
        assert!(proves_unsat(&solver));
    }

    #[test]
    fn never_hides_a_wrapping_counterexample() {
        // x * 2 < x holds only when the product wraps; integers alone would call it impossible.
        let x = bv("x");
        let solver = Solver::new();
        solver.assert(x.bvmul(BV::from_u64(2, 32)).bvult(&x));
        assert!(!proves_unsat(&solver));
        assert_eq!(solver.check(), SatResult::Sat);

        // 0 - 1 wraps to the largest value.
        let solver = Solver::new();
        solver.assert(x.bvsub(BV::from_u64(1, 32)).bvugt(&x));
        assert!(!proves_unsat(&solver));

        // Division by 0 is all ones for bit-vectors.
        let y = bv("y");
        let solver = Solver::new();
        solver.assert(x.bvudiv(&y).bvugt(&x));
        assert!(!proves_unsat(&solver));
    }

    #[test]
    fn skips_operations_it_cannot_map() {
        let x = bv("x");
        let solver = Solver::new();
        solver.assert(x.bvslt(BV::from_u64(0, 32)));
        solver.assert(x.bvsgt(BV::from_u64(0, 32)));
        assert!(!proves_unsat(&solver));
    }

    #[test]
    fn proves_facts_through_ite() {
        // Both branches stay in range, so `if x > 500 then x - 1 else x` is never above x.
        let x = bv("x");
        let solver = Solver::new();
        solver.assert(x.bvuge(BV::from_u64(1, 32)));
        solver.assert(x.bvule(BV::from_u64(1000, 32)));
        let picked = x
            .bvugt(BV::from_u64(500, 32))
            .ite(&x.bvsub(BV::from_u64(1, 32)), &x);
        solver.assert(picked.bvugt(&x));
        assert!(proves_unsat(&solver));
    }

    #[test]
    fn never_hides_a_wrap_in_the_taken_branch() {
        // x = 15 takes `x - 20`, which wraps to a large value.
        let x = bv("x");
        let solver = Solver::new();
        let picked = x
            .bvugt(BV::from_u64(10, 32))
            .ite(&x.bvsub(BV::from_u64(20, 32)), &x);
        solver.assert(picked.bvugt(&x));
        assert!(!proves_unsat(&solver));
        assert_eq!(solver.check(), SatResult::Sat);
    }

    fn xorshift(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    fn random_term(state: &mut u64, vars: &[BV], depth: u32) -> BV {
        const CONSTANTS: [u64; 8] = [0, 1, 2, 3, 7, 100, 0x8000_0000, 0xFFFF_FFFF];
        if depth == 0 || xorshift(state) % 10 < 3 {
            return if xorshift(state).is_multiple_of(2) {
                vars[(xorshift(state) % 2) as usize].clone()
            } else {
                let value = CONSTANTS[(xorshift(state) % 8) as usize];
                BV::from_u64(value, 32)
            };
        }
        let left = random_term(state, vars, depth - 1);
        let right = random_term(state, vars, depth - 1);
        match xorshift(state) % 9 {
            0 => left.bvadd(&right),
            1 => left.bvsub(&right),
            2 => left.bvmul(&right),
            3 => left.bvudiv(&right),
            4 => left.bvurem(&right),
            5 => random_formula(state, vars, depth - 1).ite(&left, &right),
            6 => left.bvand(&right),
            7 => left.bvor(&right),
            _ => left.bvxor(&right),
        }
    }

    fn random_formula(state: &mut u64, vars: &[BV], depth: u32) -> Bool {
        let left = random_term(state, vars, depth);
        let right = random_term(state, vars, depth);
        match xorshift(state) % 7 {
            0 => left.bvult(&right),
            1 => left.bvule(&right),
            2 => left.bvugt(&right),
            3 => left.bvuge(&right),
            4 => left.eq(&right),
            5 => left.bvslt(&right),
            _ => left.bvsge(&right),
        }
    }

    #[test]
    fn never_overclaims_unsat_on_random_queries() {
        // Audit probe: every UNSAT claim made by the integer path must be a
        // real bit-vector UNSAT, checked here by the bit-vector solver itself.
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let (x, y) = (bv("x"), bv("y"));
        let vars = [x.clone(), y.clone()];
        let (mut claimed, mut satisfiable) = (0usize, 0usize);
        for case in 0..600 {
            let solver = Solver::new();
            if xorshift(&mut state).is_multiple_of(2) {
                let limit = xorshift(&mut state) % 5000;
                solver.assert(x.bvule(BV::from_u64(limit, 32)));
            }
            for _ in 0..(1 + xorshift(&mut state) % 3) {
                solver.assert(random_formula(&mut state, &vars, 3));
            }
            let direct = solver.check();
            if direct == SatResult::Sat {
                satisfiable += 1;
            }
            if proves_unsat(&solver) {
                claimed += 1;
                assert_eq!(
                    direct,
                    SatResult::Unsat,
                    "case {case}: integer path claimed UNSAT for a satisfiable query: {:?}",
                    solver.get_assertions()
                );
            }
        }
        eprintln!("int path claimed UNSAT {claimed} times; bit-vector SAT {satisfiable}/600");
    }

    #[test]
    fn never_overclaims_unsat_across_the_wrap() {
        // Each query: (bounds and facts, expected bit-vector answer).
        let (x, y) = (bv("x"), bv("y"));
        let c = |v: u64| BV::from_u64(v, 32);
        let cases: Vec<(Vec<Bool>, SatResult)> = vec![
            // exact products: integer answer equals bit-vector answer
            (
                vec![
                    x.bvule(c(1000)),
                    y.bvule(c(1000)),
                    x.bvmul(&y).bvugt(c(1_000_000)),
                ],
                SatResult::Unsat,
            ),
            (
                vec![x.bvule(c(100)), x.bvmul(&x).bvmul(&x).bvugt(c(1_000_000))],
                SatResult::Unsat,
            ),
            (
                vec![x.bvule(c(65535)), x.bvmul(&x).bvugt(c(4_294_967_295))],
                SatResult::Unsat,
            ),
            // one past the largest exact square: wraps to 0, so SAT
            (
                vec![x.bvule(c(65536)), x.bvuge(c(2)), x.bvmul(&x).bvult(&x)],
                SatResult::Sat,
            ),
            // division and remainder by a positive divisor
            (
                vec![x.bvule(c(100)), y.bvuge(c(1)), x.bvudiv(&y).bvugt(&x)],
                SatResult::Unsat,
            ),
            (
                vec![x.bvule(c(100)), y.bvuge(c(1)), x.bvurem(&y).bvugt(&x)],
                SatResult::Unsat,
            ),
            // division by 0 is all ones, so this is SAT
            (
                vec![x.bvule(c(100)), y.eq(c(0)), x.bvudiv(&y).bvugt(&x)],
                SatResult::Sat,
            ),
            // subtraction that may wrap
            (
                vec![x.bvule(c(10)), y.bvule(c(10)), x.bvsub(&y).bvugt(&x)],
                SatResult::Sat,
            ),
            (
                vec![
                    x.bvule(c(10)),
                    y.bvule(c(10)),
                    y.bvule(&x),
                    x.bvsub(&y).bvugt(&x),
                ],
                SatResult::Unsat,
            ),
        ];
        for (index, (facts, expected)) in cases.iter().enumerate() {
            let solver = Solver::new();
            for fact in facts {
                solver.assert(fact);
            }
            let direct = solver.check();
            assert_eq!(direct, *expected, "case {index}: bit-vector answer");
            if proves_unsat(&solver) {
                assert_eq!(
                    direct,
                    SatResult::Unsat,
                    "case {index}: integer path overclaims"
                );
            }
        }
    }
}
