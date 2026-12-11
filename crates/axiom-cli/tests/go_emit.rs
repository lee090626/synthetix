//! `axiom build --emit go`: the emitted package compiles with `go vet`, and
//! matches the AMI evaluator on 32-bit list rules and `settle`, and on 64-bit
//! (`with big numbers`) invoice rules, including `need` rejections.
//! Uses `$GO` when set, else `go` on the PATH.

use std::path::{Path, PathBuf};

use axiom_parser::{Contract, Type, parse_module};

mod support;
use support::{big_number_cases, build_rules, case_lines, go, go_module, run_lines, settle_lines};

/// Builds `rules` with `--emit go` and lays out a module `t` with the
/// package in `contracts/` and `main` in the root; `go vet` must pass.
fn app(name: &str, rules: &str, main: &str) -> PathBuf {
    let dir = build_rules(&format!("go-{name}"), rules, "go");
    let app = go_module(&dir, main);
    run_lines(&go(), &["vet", "./..."], &app, "");
    app
}

fn run(app: &Path, input: &str) -> Vec<String> {
    run_lines(&go(), &["run", "."], app, input)
}

const SETTLE_MAIN: &str = r#"package main

import (
	"bufio"
	"fmt"
	"os"
	"strconv"
	"strings"
	"t/contracts"
)

func main() {
	p, _ := contracts.Part([4]uint32{1, 1, 1, 0}, [4]uint32{1, 1, 2, 1})
	s, _ := contracts.Share(10000, p, [4]uint32{}, 100)
	_, err := contracts.Share(1, [4]uint32{}, [4]uint32{}, 1)
	fmt.Println(p, s, err)
	in := bufio.NewScanner(os.Stdin)
	for in.Scan() {
		var owe []int32
		for _, f := range strings.Fields(in.Text()) {
			v, _ := strconv.ParseInt(f, 10, 32)
			owe = append(owe, int32(v))
		}
		out, err := contracts.Settle(owe)
		if err != nil {
			panic(err)
		}
		fmt.Println(out)
	}
}
"#;

#[test]
fn go_lists_and_settle_match_the_evaluator() {
    let rules = support::example("group-settle") + "\nuse settle for 4\n";
    let app = app("settle", &rules, SETTLE_MAIN);

    let (input, sends) = settle_lines(" ");
    let mut expected =
        vec!["[1 1 2 0] [2500 2500 5000 0] share_1: input violates a requires clause".to_string()];
    expected.extend(sends);
    assert_eq!(run(&app, &input), expected);
}

/// `fee_first` -> `FeeFirst`, as the emitter names Go functions.
fn go_name(name: &str) -> String {
    name.split('_')
        .map(|p| p[..1].to_uppercase() + &p[1..])
        .collect()
}

/// A `main` that reads `name a b c` lines and prints the answer or `ERR`.
fn dispatch(contracts: &[&Contract]) -> String {
    let mut cases = String::new();
    for c in contracts {
        let args: Vec<String> = c
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| match p.ty {
                Type::I32 => format!("int64(a[{i}])"),
                _ => format!("uint64(a[{i}])"),
            })
            .collect();
        cases += &format!(
            "\t\tcase \"{}\":\n\t\t\tr, err := contracts.{}({})\n\t\t\tshow(r, err)\n",
            c.name,
            go_name(&c.name),
            args.join(", ")
        );
    }
    format!(
        r#"package main

import (
	"bufio"
	"fmt"
	"os"
	"strconv"
	"strings"
	"t/contracts"
)

func show[T any](r T, err error) {{
	if err != nil {{
		fmt.Println("ERR")
	}} else {{
		fmt.Println(r)
	}}
}}

func main() {{
	in := bufio.NewScanner(os.Stdin)
	for in.Scan() {{
		f := strings.Fields(in.Text())
		var a []int64
		for _, v := range f[1:] {{
			n, _ := strconv.ParseInt(v, 10, 64)
			a = append(a, n)
		}}
		switch f[0] {{
{cases}		}}
	}}
}}
"#
    )
}

#[test]
fn go_big_number_rules_match_the_evaluator() {
    let rules = include_str!("../../../examples/invoice/rules.ax");
    let module = parse_module(rules).unwrap();
    let (compared, cases) = big_number_cases(&module.contracts);
    let app = app("invoice", rules, &dispatch(&compared));
    let (input, expected) = case_lines(&cases);
    assert_eq!(run(&app, &input), expected);
}
