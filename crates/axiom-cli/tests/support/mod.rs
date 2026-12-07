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
    let dir = temp_project(
        &format!("{tag}-{emit}"),
        &[
            ("rules.ax", &example(example_name)),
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
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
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

/// Runs the Python `script` with `dist/` of the build folder `dir` as its argument.
pub fn run_python(dir: &Path, script: &str, input: &str) -> Vec<String> {
    let dist = dir.join("dist").display().to_string();
    run_lines("python3", &["-c", script, &dist], dir, input)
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
/// `dist/contracts.go` of the build folder `dir`. Uses `$GO` when set.
pub fn run_go(dir: &Path, main: &str, input: &str) -> Vec<String> {
    let app = dir.join("app");
    fs::create_dir_all(app.join("contracts")).unwrap();
    fs::copy(
        dir.join("dist/contracts.go"),
        app.join("contracts/contracts.go"),
    )
    .unwrap();
    fs::write(app.join("go.mod"), "module t\n\ngo 1.21\n").unwrap();
    fs::write(app.join("main.go"), main).unwrap();
    let go = std::env::var("GO").unwrap_or_else(|_| "go".into());
    run_lines(&go, &["run", "."], &app, input)
}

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
