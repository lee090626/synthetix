//! Helpers shared by the CLI integration tests: a test file adds
//! `mod support;` and uses the ones it needs.
#![allow(dead_code)] // each test binary compiles this module but uses only some helpers

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// `examples/<name>/rules.ax`.
pub fn example(name: &str) -> String {
    fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples")
            .join(name)
            .join("rules.ax"),
    )
    .unwrap()
}

/// An empty folder `axiom-<tag>-<pid>` in the temp folder, holding `files`.
pub fn temp_project(tag: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("axiom-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for (path, text) in files {
        let file = dir.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    dir
}

/// Runs `axiom <args>` in `dir`: whether it succeeded, stdout, and stderr.
pub fn axiom_output(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_axiom"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Runs `axiom <args>` in `dir`: whether it succeeded, and stdout then stderr.
pub fn axiom(dir: &Path, args: &[&str]) -> (bool, String) {
    let (ok, stdout, stderr) = axiom_output(dir, args);
    (ok, stdout + &stderr)
}

/// Copies `examples/<example>/rules.ax` into a project folder and runs
/// `axiom build --emit <emit>` there; panics if the build fails.
pub fn build_example(example_name: &str, tag: &str, emit: &str) -> PathBuf {
    build_rules(&format!("{tag}-{emit}"), &example(example_name), emit)
}

/// A project folder `axiom-<tag>-<pid>` with `rules` as its entry, built with
/// `axiom build --emit <emit>`; panics if the build fails.
pub fn build_rules(tag: &str, rules: &str, emit: &str) -> PathBuf {
    let dir = temp_project(
        tag,
        &[
            ("rules.ax", rules),
            ("synthetix.toml", "[project]\nentry = \"rules.ax\"\n"),
        ],
    );
    let (ok, text) = axiom(&dir, &["build", "--emit", emit]);
    assert!(ok, "{text}");
    dir
}

/// Runs `program` in `dir` with `input` on stdin and returns its stdout
/// lines; panics with stderr if it fails.
pub fn run_lines(program: &str, args: &[&str], dir: &Path, input: &str) -> Vec<String> {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("GOCACHE", dir.join("gocache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Write from another thread: a child that answers line by line fills its
    // stdout pipe while we are still writing, and both would block.
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_owned();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(
        out.status.success(),
        "{program}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(String::from)
        .collect()
}

/// A JS harness for `dist/contracts.js`: each input line is `name n1 n2 ...`;
/// prints the answer or `ERR`.
pub const JS_NUMBERS: &str = "import { readFileSync } from \"fs\";\nconst c = await import(process.argv[2] + \"/dist/contracts.js\");\nfor (const line of readFileSync(0, \"utf8\").trim().split(\"\\n\")) {\n  const [name, ...args] = line.split(\" \");\n  try { console.log(String(c[name](...args.map(Number)))); } catch (e) { console.log(\"ERR\"); }\n}\n";

/// A Python harness for `dist/contracts.py`, like [`JS_NUMBERS`].
pub const PYTHON_NUMBERS: &str = "import sys\nsys.path.insert(0, sys.argv[1])\nimport contracts as c\nfor line in sys.stdin:\n    name, *args = line.split()\n    try:\n        print(getattr(c, name)(*map(int, args)))\n    except c.AxiomError:\n        print(\"ERR\")\n";

/// Writes `harness` as `harness.mjs` in the build folder `dir` and runs it
/// with Node: `node harness.mjs <dir> <extra>...`.
pub fn run_js(dir: &Path, harness: &str, extra: &[&str], input: &str) -> Vec<String> {
    fs::write(dir.join("harness.mjs"), harness).unwrap();
    let dir_arg = dir.display().to_string();
    let args = [&["harness.mjs", dir_arg.as_str()], extra].concat();
    run_lines("node", &args, dir, input)
}

/// Runs the Python `script` (isolated: `-I`) with `dist/` of the build
/// folder `dir` as its argument.
pub fn run_python(dir: &Path, script: &str, input: &str) -> Vec<String> {
    let dist = dir.join("dist").display().to_string();
    run_lines("python3", &["-I", "-c", script, &dist], dir, input)
}

/// Compiles `main` next to `dist/contracts.rs` of the build folder `dir`
/// with `rustc --edition 2024 <flags>` and runs it.
pub fn run_rust(dir: &Path, main: &str, flags: &[&str], input: &str) -> Vec<String> {
    fs::copy(dir.join("dist/contracts.rs"), dir.join("contracts.rs")).unwrap();
    fs::write(dir.join("main.rs"), main).unwrap();
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let out = Command::new(rustc)
        .args(["--edition", "2024"])
        .args(flags)
        .args(["main.rs", "-o", "main"])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    run_lines(&dir.join("main").display().to_string(), &[], dir, input)
}

/// Runs the Go `main` as module `t` importing `t/contracts` from
/// `dist/contracts.go` of the build folder `dir`.
pub fn run_go(dir: &Path, main: &str, input: &str) -> Vec<String> {
    run_lines(&go(), &["run", "."], &go_module(dir, main), input)
}

/// `$GO` when set, else `go` on the PATH.
pub fn go() -> String {
    std::env::var("GO").unwrap_or_else(|_| "go".into())
}

/// Lays out `dir/app`: module `t` with `main` and the package `t/contracts`
/// from `dist/contracts.go` of the build folder `dir`.
pub fn go_module(dir: &Path, main: &str) -> PathBuf {
    let app = dir.join("app");
    fs::create_dir_all(app.join("contracts")).unwrap();
    fs::copy(
        dir.join("dist/contracts.go"),
        app.join("contracts/contracts.go"),
    )
    .unwrap();
    fs::write(app.join("go.mod"), "module t\n\ngo 1.21\n").unwrap();
    fs::write(app.join("main.go"), main).unwrap();
    app
}

/// The browser a Node page test runs the built page in (see the file).
pub const PAGE_DOM: &str = include_str!("page_dom.js");

/// A pseudo-random step (PCG multiplier) for reproducible test inputs.
pub fn next(seed: &mut u64) -> u64 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *seed >> 11
}

/// `tests/fixtures/first-product/<name>.ax`.
pub fn first_product_fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/first-product")
        .join(format!("{name}.ax"))
}

/// 300 `use settle for 4` cases from the AMI evaluator: four balances that
/// add up to 0, and the 16 transfers `settle_4_i_j` gives, in `(i, j)` order.
pub fn settle_cases() -> Vec<(Vec<i32>, Vec<i32>)> {
    let module = axiom_parser::parse_module("use settle for 4\n").unwrap();
    let mut seed = 11u64;
    (0..300)
        .map(|_| {
            let mut owe: Vec<i32> = (0..3)
                .map(|_| (next(&mut seed) % 2_000_001) as i32 - 1_000_000)
                .collect();
            // `settle` needs balances that add up to 0.
            owe.push(-owe.iter().sum::<i32>());
            let args: Vec<u64> = owe.iter().map(|v| u64::from(*v as u32)).collect();
            let sends = (1..=4)
                .flat_map(|i| (1..=4).map(move |j| (i, j)))
                .map(|(i, j)| {
                    let contract = module
                        .contracts
                        .iter()
                        .find(|c| c.name == format!("settle_4_{i}_{j}"))
                        .unwrap();
                    let value = axiom_verify::implementation_to_ami(contract)
                        .unwrap()
                        .try_eval_bits(&args, 32)
                        .unwrap();
                    value as u32 as i32
                })
                .collect();
            (owe, sends)
        })
        .collect()
}

/// One call of a 64-bit rule and the answer the AMI evaluator gives, or
/// `ERR` when a `need` line rejects the inputs.
pub struct Case {
    pub rule: String,
    pub args: Vec<u64>,
    pub answer: String,
}

/// 200 cases for each rule of `contracts` that synthesizes on its own (rules
/// that call other rules need the project linker; their callees are covered),
/// with the rules compared. Inputs are mostly inside the `need` lines.
pub fn big_number_cases(
    contracts: &[axiom_parser::Contract],
) -> (Vec<&axiom_parser::Contract>, Vec<Case>) {
    let compared: Vec<_> = contracts
        .iter()
        .filter_map(|c| {
            axiom_synth::synthesize_with_options(c, Default::default())
                .ok()
                .map(|code| (c, code))
        })
        .collect();
    let mut seed = 7u64;
    let mut cases = Vec::new();
    for (contract, code) in &compared {
        let requires = axiom_synth::lower_requires(contract).unwrap();
        for _ in 0..200 {
            let args: Vec<u64> = contract
                .params
                .iter()
                .map(|_| match next(&mut seed) % 4 {
                    0 => next(&mut seed) % 40,
                    1 => next(&mut seed) % 1_100_000_000_000,
                    2 => next(&mut seed) % 10_000,
                    _ => next(&mut seed) % 20_000_000,
                })
                .collect();
            let allowed = requires
                .as_ref()
                .is_none_or(|r| r.try_eval_bits(&args, 64).unwrap() != 0);
            let answer = if allowed {
                let value = code.try_eval_bits(&args, 64).unwrap();
                match contract.return_type {
                    axiom_parser::Type::I32 => (value as i64).to_string(),
                    _ => value.to_string(),
                }
            } else {
                "ERR".to_string()
            };
            cases.push(Case {
                rule: contract.name.clone(),
                args,
                answer,
            });
        }
    }
    assert!(cases.len() >= 1000, "too few rules compared");
    assert!(cases.iter().any(|c| c.answer == "ERR"));
    assert!(cases.iter().any(|c| c.answer.starts_with('-')));
    (compared.into_iter().map(|(c, _)| c).collect(), cases)
}

/// `name a b c` input lines for `cases`, and the answers expected back.
pub fn case_lines(cases: &[Case]) -> (String, Vec<String>) {
    let input = cases
        .iter()
        .map(|case| {
            let args: Vec<String> = case.args.iter().map(u64::to_string).collect();
            format!("{} {}\n", case.rule, args.join(" "))
        })
        .collect();
    (
        input,
        cases.iter().map(|case| case.answer.clone()).collect(),
    )
}

/// Input rows and expected lines for [`settle_cases`]: transfers printed in
/// brackets and joined by `separator`.
pub fn settle_lines(separator: &str) -> (String, Vec<String>) {
    let cases = settle_cases();
    let input = cases
        .iter()
        .map(|(owe, _)| owe.iter().map(i32::to_string).collect::<Vec<_>>().join(" ") + "\n")
        .collect();
    let expected = cases
        .iter()
        .map(|(_, sends)| {
            let sends: Vec<String> = sends.iter().map(i32::to_string).collect();
            format!("[{}]", sends.join(separator))
        })
        .collect();
    (input, expected)
}
