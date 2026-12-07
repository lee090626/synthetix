//! `repeat` rules (issue #214): the code emitted for JS, Python, Go and Rust
//! and `axiom run` give the answers of a loop written here by hand.

mod support;
use support::{
    JS_NUMBERS, PYTHON_NUMBERS, axiom_output, build_example, run_go, run_js, run_python, run_rust,
    temp_project,
};

fn example() -> String {
    support::example("repeat")
}

fn build(emit: &str) -> std::path::PathBuf {
    build_example("repeat", "repeat", emit)
}

fn savings(principal: u64, rate: u64, years: u64) -> String {
    if years > 100 || principal > 100_000_000 || rate > 20 {
        return "ERR".into();
    }
    let mut value = principal;
    for _ in 0..years {
        value = if value * rate / 100 > 100_000_000 - value {
            100_000_000
        } else {
            value + value * rate / 100
        };
    }
    value.to_string()
}

fn balance(loan: u64, interest: u64, payment: u64, months: u64) -> String {
    if months > 600
        || loan > 1_000_000_000
        || interest > 1_000_000
        || payment < interest
        || payment > 1_000_000_000
    {
        return "ERR".into();
    }
    let mut value = loan;
    for _ in 0..months {
        value = (value + interest).saturating_sub(payment);
    }
    value.to_string()
}

/// `name a b c` lines and the answers expected for them.
fn cases() -> (String, Vec<String>) {
    let mut input = String::new();
    let mut answers = Vec::new();
    for (p, r, y) in [
        (1000, 10, 2),
        (90_000_000, 20, 5),
        (5, 0, 100),
        (100_000_000, 20, 100),
        (1, 1, 101),
        (0, 20, 30),
        (777, 7, 0),
    ] {
        input += &format!("savings {p} {r} {y}\n");
        answers.push(savings(p, r, y));
    }
    for (l, i, p, m) in [
        (1000, 10, 300, 3),
        (100, 5, 200, 2),
        (1_000_000_000, 1_000_000, 1_000_000, 600),
        (500, 50, 40, 1),
        (10, 0, 0, 601),
    ] {
        input += &format!("balance {l} {i} {p} {m}\n");
        answers.push(balance(l, i, p, m));
    }
    assert!(answers.iter().any(|a| a == "ERR"));
    assert!(answers.iter().any(|a| a == "100000000"));
    (input, answers)
}

#[test]
fn js_matches_the_loop() {
    let (input, answers) = cases();
    let dir = build("js");
    assert_eq!(run_js(&dir, JS_NUMBERS, &[], &input), answers);
}

#[test]
fn python_matches_the_loop() {
    let (input, answers) = cases();
    let dir = build("python");
    assert_eq!(run_python(&dir, PYTHON_NUMBERS, &input), answers);
}

#[test]
fn rust_matches_the_loop() {
    let (input, answers) = cases();
    let dir = build("rust");
    let main = "mod contracts;\nuse contracts::*;\nuse std::io::BufRead;\nfn show(r: Result<u32, AxiomError>) {\n    match r { Ok(v) => println!(\"{v}\"), Err(_) => println!(\"ERR\") }\n}\nfn main() {\n    for line in std::io::stdin().lock().lines() {\n        let line = line.unwrap();\n        let f: Vec<u32> = line.split(' ').skip(1).map(|v| v.parse().unwrap()).collect();\n        if line.starts_with(\"savings\") { show(savings(f[0], f[1], f[2])) } else { show(balance(f[0], f[1], f[2], f[3])) }\n    }\n}\n";
    assert_eq!(run_rust(&dir, &main, &[], &input), answers);
}

#[test]
fn go_matches_the_loop() {
    let (input, answers) = cases();
    let dir = build("go");
    let main = "package main\n\nimport (\n\t\"bufio\"\n\t\"fmt\"\n\t\"os\"\n\t\"strconv\"\n\t\"strings\"\n\t\"t/contracts\"\n)\n\nfunc main() {\n\tin := bufio.NewScanner(os.Stdin)\n\tfor in.Scan() {\n\t\tf := strings.Fields(in.Text())\n\t\tv := []uint32{}\n\t\tfor _, s := range f[1:] {\n\t\t\tn, _ := strconv.ParseUint(s, 10, 32)\n\t\t\tv = append(v, uint32(n))\n\t\t}\n\t\tvar r uint32\n\t\tvar err error\n\t\tif f[0] == \"savings\" {\n\t\t\tr, err = contracts.Savings(v[0], v[1], v[2])\n\t\t} else {\n\t\t\tr, err = contracts.Balance(v[0], v[1], v[2], v[3])\n\t\t}\n\t\tif err != nil {\n\t\t\tfmt.Println(\"ERR\")\n\t\t} else {\n\t\t\tfmt.Println(r)\n\t\t}\n\t}\n}\n";
    assert_eq!(run_go(&dir, &main, &input), answers);
}

#[test]
fn axiom_run_repeats_the_step() {
    let source = example();
    let savings_rule = &source[..source.find("\n# 대출").unwrap()];
    let dir = temp_project("repeat-run", &[("savings.ax", savings_rule)]);
    let (ok, stdout, stderr) = axiom_output(&dir, &["run", "savings.ax", "--", "1000", "10", "2"]);
    assert!(ok, "{stdout}{stderr}");
    assert!(
        stdout.contains(&format!("result: {}", savings(1000, 10, 2))),
        "{stdout}"
    );
}
