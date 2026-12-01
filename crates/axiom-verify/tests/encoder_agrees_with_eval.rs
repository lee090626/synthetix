//! the Z3 encoding of an AMI candidate must agree with
//! `Expr::try_eval` at every input point, both on its value and on whether the
//! evaluation traps (its definedness condition).

use axiom_ami::Expr;
use axiom_verify::{ProofResult, verify};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const CONSTS: [u64; 13] = [
    0,
    1,
    2,
    3,
    5,
    7,
    31,
    32,
    33,
    0x7FFF_FFFF,
    0x8000_0000,
    0xFFFF_FFFE,
    0xFFFF_FFFF,
];

fn random_expr(rng: &mut Rng, depth: u32) -> Expr {
    if depth == 0 || rng.below(4) == 0 {
        return match rng.below(4) {
            0 => Expr::Arg(0),
            1 => Expr::Arg(1),
            _ => Expr::Const(CONSTS[rng.below(CONSTS.len() as u64) as usize]),
        };
    }
    let l = Box::new(random_expr(rng, depth - 1));
    let r = Box::new(random_expr(rng, depth - 1));
    match rng.below(25) {
        0 => Expr::Add(l, r),
        1 => Expr::Sub(l, r),
        2 => Expr::Mul(l, r),
        3 => Expr::Div(l, r),
        4 => Expr::Rem(l, r),
        5 => Expr::SDiv(l, r),
        6 => Expr::SRem(l, r),
        7 => Expr::Shl(l, r),
        8 => Expr::BitAnd(l, r),
        9 => Expr::BitOr(l, r),
        10 => Expr::BitXor(l, r),
        11 => Expr::Eq(l, r),
        12 => Expr::Ne(l, r),
        13 => Expr::Lt(l, r),
        14 => Expr::Le(l, r),
        15 => Expr::Gt(l, r),
        16 => Expr::SLt(l, r),
        17 => Expr::SGe(l, r),
        18 => Expr::And(l, r),
        19 => Expr::Or(l, r),
        20 => Expr::Select {
            condition: l,
            then_branch: r,
            else_branch: Box::new(random_expr(rng, depth - 1)),
        },
        21 => Expr::ArrayGet {
            elements: vec![
                random_expr(rng, depth - 1),
                random_expr(rng, depth - 1),
                random_expr(rng, depth - 1),
            ],
            index: l,
        },
        22 | 23 => Expr::Guard {
            condition: l,
            value: r,
        },
        _ => Expr::Div(l, Box::new(Expr::Arg(1))),
    }
}

/// A contract whose `requires` pins the inputs to one point.
fn pinned(a: u32, b: u32, ensures: &str) -> axiom_parser::Contract {
    let text = format!(
        "fn probe(a: u32, b: u32) -> u32 {{ requires a == {a} && b == {b}; return a; ensures {ensures}; }}"
    );
    axiom_parser::parse(&text).expect("probe contract parses")
}

#[test]
fn encoder_agrees_with_evaluator_at_random_points() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let points: Vec<(u32, u32)> = vec![
        (0, 0),
        (1, 0),
        (0, 1),
        (7, 3),
        (0xFFFF_FFFF, 1),
        (0x8000_0000, 0xFFFF_FFFF),
        (2, 0xFFFF_FFFF),
        (0xFFFF_FFFF, 0xFFFF_FFFF),
        (0x8000_0000, 1),
    ];
    let mut checked = 0usize;
    let mut trapped = 0usize;
    let mut failures = Vec::new();
    for case in 0..250 {
        let expr = random_expr(&mut rng, 3);
        for &(a, b) in points
            .iter()
            .chain([(rng.next() as u32, rng.next() as u32)].iter())
        {
            let runtime = expr.try_eval(&[a, b]);
            match runtime {
                Ok(value) => {
                    let holds = pinned(a, b, &format!("result == {value}"));
                    let proof = verify(&holds, &expr);
                    if !matches!(proof, Ok(ProofResult::Verified)) {
                        failures.push(format!(
                            "case {case} point ({a},{b}): value {value} not proved by Z3: {proof:?}\n  expr: {expr:?}"
                        ));
                    }
                    let other = value ^ 1;
                    let differs = pinned(a, b, &format!("result == {other}"));
                    match verify(&differs, &expr) {
                        Ok(ProofResult::Counterexample(_)) => {}
                        other_result => failures.push(format!(
                            "case {case} point ({a},{b}): wrong value {other} not refuted: {other_result:?}\n  expr: {expr:?}"
                        )),
                    }
                    checked += 1;
                }
                Err(message) => {
                    trapped += 1;
                    let contract = pinned(a, b, "result == result");
                    match verify(&contract, &expr) {
                        Err(error) if error.contains("is not defined") => {}
                        other => failures.push(format!(
                            "case {case} point ({a},{b}): evaluator trapped ({message}) but definedness said {other:?}\n  expr: {expr:?}"
                        )),
                    }
                }
            }
        }
    }
    eprintln!("checked {checked} defined points, {trapped} trapping points");
    assert!(
        failures.is_empty(),
        "{} disagreements, first:\n{}",
        failures.len(),
        failures
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
