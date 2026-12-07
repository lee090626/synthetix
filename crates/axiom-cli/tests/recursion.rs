//! Rules that call themselves (issue #225, M2): the code emitted for JS,
//! Python, Go and Rust and `axiom run` give the answers written here by hand.

mod support;
use support::{
    JS_NUMBERS, PYTHON_NUMBERS, axiom_output, build_example, run_go, run_js, run_python, run_rust,
    temp_project,
};

fn example() -> String {
    support::example("recursion")
}

fn build(emit: &str) -> std::path::PathBuf {
    build_example("recursion", "recursion", emit)
}

fn triangle(n: u64) -> String {
    if n > 1000 {
        return "ERR".into();
    }
    (1..=n).sum::<u64>().to_string()
}

fn stairs(fee: u64, n: u64) -> String {
    if n > 100 || fee > 10_000 {
        return "ERR".into();
    }
    (1..=n)
        .map(|k| if k > 10 { fee / 2 } else { fee })
        .sum::<u64>()
        .to_string()
}

/// `name a b` lines and the answers expected for them.
fn cases() -> (String, Vec<String>) {
    let mut input = String::new();
    let mut answers = Vec::new();
    for n in [0, 1, 4, 100, 1000, 1001] {
        input += &format!("triangle {n}\n");
        answers.push(triangle(n));
    }
    for (fee, n) in [
        (1000, 0),
        (1000, 10),
        (1001, 11),
        (10_000, 100),
        (7, 12),
        (10_001, 1),
        (5, 101),
    ] {
        input += &format!("stairs {fee} {n}\n");
        answers.push(stairs(fee, n));
    }
    assert!(answers.iter().any(|a| a == "ERR"));
    assert!(answers.iter().any(|a| a == "500500"));
    (input, answers)
}

#[test]
fn js_matches_the_sum() {
    let (input, answers) = cases();
    let dir = build("js");
    assert_eq!(run_js(&dir, JS_NUMBERS, &[], &input), answers);
}

#[test]
fn python_matches_the_sum() {
    let (input, answers) = cases();
    let dir = build("python");
    assert_eq!(run_python(&dir, PYTHON_NUMBERS, &input), answers);
}

#[test]
fn rust_matches_the_sum() {
    let (input, answers) = cases();
    let dir = build("rust");
    let main = "mod contracts;\nuse contracts::*;\nuse std::io::BufRead;\nfn show(r: Result<u32, AxiomError>) {\n    match r { Ok(v) => println!(\"{v}\"), Err(_) => println!(\"ERR\") }\n}\nfn main() {\n    for line in std::io::stdin().lock().lines() {\n        let line = line.unwrap();\n        let f: Vec<u32> = line.split(' ').skip(1).map(|v| v.parse().unwrap()).collect();\n        if line.starts_with(\"triangle\") { show(triangle(f[0])) } else { show(stairs(f[0], f[1])) }\n    }\n}\n";
    assert_eq!(run_rust(&dir, &main, &[], &input), answers);
}

#[test]
fn go_matches_the_sum() {
    let (input, answers) = cases();
    let dir = build("go");
    let main = "package main\n\nimport (\n\t\"bufio\"\n\t\"fmt\"\n\t\"os\"\n\t\"strconv\"\n\t\"strings\"\n\t\"t/contracts\"\n)\n\nfunc main() {\n\tin := bufio.NewScanner(os.Stdin)\n\tfor in.Scan() {\n\t\tf := strings.Fields(in.Text())\n\t\tv := []uint32{}\n\t\tfor _, s := range f[1:] {\n\t\t\tn, _ := strconv.ParseUint(s, 10, 32)\n\t\t\tv = append(v, uint32(n))\n\t\t}\n\t\tvar r uint32\n\t\tvar err error\n\t\tif f[0] == \"triangle\" {\n\t\t\tr, err = contracts.Triangle(v[0])\n\t\t} else {\n\t\t\tr, err = contracts.Stairs(v[0], v[1])\n\t\t}\n\t\tif err != nil {\n\t\t\tfmt.Println(\"ERR\")\n\t\t} else {\n\t\t\tfmt.Println(r)\n\t\t}\n\t}\n}\n";
    assert_eq!(run_go(&dir, &main, &input), answers);
}

#[test]
fn axiom_run_calls_down_to_0() {
    let source = example();
    let stairs_rule = &source[source.find("# 계단").unwrap()..];
    let dir = temp_project("recursion-run", &[("stairs.ax", stairs_rule)]);
    let (ok, stdout, stderr) = axiom_output(&dir, &["run", "stairs.ax", "--", "1001", "12"]);
    assert!(ok, "{stdout}{stderr}");
    assert!(
        stdout.contains(&format!("result: {}", stairs(1001, 12))),
        "{stdout}"
    );
}
