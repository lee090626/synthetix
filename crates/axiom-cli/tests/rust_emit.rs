//! `axiom build --emit rust`: the emitted module compiles with rustc, list
//! rules take arrays, and `settle` matches the AMI evaluator on random balances.

mod support;
use support::{build_rules, run_rust, settle_lines};

const MAIN: &str = r#"mod contracts;
use contracts::*;
use std::io::BufRead;
fn main() {
    let p = part([1, 1, 1, 0], [1, 1, 2, 1]).unwrap();
    println!("{:?} {:?} {:?}", p, share(10000, p, [0; 4], 100), share(1, [0; 4], [0; 4], 1));
    for line in std::io::stdin().lock().lines() {
        let owe: Vec<i32> = line.unwrap().split(' ').map(|v| v.parse().unwrap()).collect();
        println!("{:?}", settle(&owe).unwrap());
    }
}
"#;

#[test]
fn rust_module_matches_the_evaluator() {
    let rules = support::example("group-settle") + "\nuse settle for 4\n";
    let dir = build_rules("rust-emit", &rules, "rust");
    let (input, sends) = settle_lines(", ");
    let mut expected = vec![
        "[1, 1, 2, 0] Ok([2500, 2500, 5000, 0]) Err(AxiomError(\"share_1: input violates a requires clause\"))".to_string(),
    ];
    expected.extend(sends);
    assert_eq!(run_rust(&dir, MAIN, &["-O"], &input), expected);
}
