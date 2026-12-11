//! `axiom build --emit python`: the emitted module matches the AMI evaluator
//! on 32-bit list rules and `settle`, and on 64-bit (`with big numbers`)
//! invoice rules, including `need` rejections and signed division.

use axiom_parser::parse_module;

mod support;
use support::{
    PYTHON_NUMBERS, big_number_cases, build_rules, case_lines, run_python, settle_lines,
};

#[test]
fn python_lists_and_settle_match_the_evaluator() {
    let rules = support::example("group-settle") + "\nuse settle for 4\n";
    let dir = build_rules("py-settle", &rules, "python");

    let fixed = r#"
import sys
sys.path.insert(0, sys.argv[1])
import contracts as c
p = c.part([1, 1, 1, 0], [1, 1, 2, 1])
print(p, c.share(10000, p, [0] * 4, 100))
try:
    c.share(1, [0] * 4, [0] * 4, 1)
except c.AxiomError as e:
    print(e)
for line in sys.stdin:
    print(c.settle([int(v) for v in line.split()]))
"#;
    let (input, sends) = settle_lines(", ");
    let mut expected = vec![
        "[1, 1, 2, 0] [2500, 2500, 5000, 0]".to_string(),
        "share_1: input violates a requires clause".to_string(),
    ];
    expected.extend(sends);
    assert_eq!(run_python(&dir, fixed, &input), expected);
}

#[test]
fn python_big_number_rules_match_the_evaluator() {
    let rules = include_str!("../../../examples/invoice/rules.ax");
    let dir = build_rules("py-invoice", rules, "python");
    let module = parse_module(rules).unwrap();
    let (_, cases) = big_number_cases(&module.contracts);
    let (input, expected) = case_lines(&cases);
    assert_eq!(run_python(&dir, PYTHON_NUMBERS, &input), expected);
}
