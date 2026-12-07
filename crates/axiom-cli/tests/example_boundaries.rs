//! Every example rule at the edges of its own `need` lines, through the AMI
//! evaluator, WASM, and the emitted JS and Python. No hand-written oracle: an
//! admitted input must give one answer everywhere and that answer must satisfy
//! the rule's `ensures`; a rejected input must be rejected everywhere.
//!
//! Edges come from the constants in the lowered `need` lines (c - 1, c, c + 1)
//! plus fixed 32-bit edges, so a new example is checked without editing this file.
//! Go and Rust are left out: compiling them per project costs too much here.

use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use axiom_ami::Expr;
use axiom_parser::{Contract, Type};
use axiom_synth::{SynthesisOptions, check_requires, lower_requires, synthesize_wasm_with_metrics};
use axiom_verify::reference::{self, Value};

/// Edges every 32-bit parameter gets, signed or not.
const FIXED_EDGES: [u32; 7] = [
    0,
    1,
    2,
    i32::MAX as u32,
    i32::MIN as u32,
    u32::MAX,
    0xFFFF_FFFE,
];
const MAX_ROWS_PER_RULE: usize = 4096;

const JS_HARNESS: &str = r#"
import { readFileSync } from 'node:fs';
const m = await import(process.argv[1]);
const lines = readFileSync(0, 'utf8').split('\n').filter(Boolean);
for (const line of lines) {
  const [name, ...args] = line.split(' ');
  try { console.log(String(m[name](...args.map(Number)))); }
  catch (e) { console.log(e instanceof RangeError ? 'ERR' : 'THROW:' + e.constructor.name); }
}
"#;

const PY_HARNESS: &str = r#"
import sys
sys.path.insert(0, sys.argv[1])
import contracts as c
for line in sys.stdin:
    name, *args = line.split()
    try:
        print(getattr(c, name)(*map(int, args)))
    except c.AxiomError:
        print("ERR")
"#;

struct Rule {
    contract: Contract,
    candidate: Expr,
    wasm: Vec<u8>,
    rows: Vec<Vec<u32>>,
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn scratch(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("axiom-edges-{}-{name}", std::process::id()))
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            if entry.file_name() != "dist" {
                copy_dir(&entry.path(), &target);
            }
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Why a rule is out of this test's scope, or `None` when it is in.
fn out_of_scope(contract: &Contract) -> Option<&'static str> {
    let word = |ty: &Type| matches!(ty, Type::U32 | Type::I32);
    if contract.wide {
        Some("big numbers")
    } else if contract.list.is_some() {
        Some("list of any length")
    } else if contract.repeat.is_some() {
        Some("repeat")
    } else if !contract.labels.is_empty() {
        Some("text answers")
    } else if !contract.params.iter().all(|p| word(&p.ty)) {
        Some("non-number parameter")
    } else if !word(&contract.return_type) {
        Some("non-number answer")
    } else {
        None
    }
}

fn constants(expr: &Expr, out: &mut BTreeSet<u32>) {
    use Expr::*;
    match expr {
        Arg(_) => {}
        Const(value) => {
            out.insert(*value as u32);
        }
        Add(l, r)
        | Sub(l, r)
        | Mul(l, r)
        | Div(l, r)
        | Rem(l, r)
        | SDiv(l, r)
        | SRem(l, r)
        | Shl(l, r)
        | BitAnd(l, r)
        | BitOr(l, r)
        | BitXor(l, r)
        | Eq(l, r)
        | Ne(l, r)
        | Lt(l, r)
        | Le(l, r)
        | Gt(l, r)
        | Ge(l, r)
        | SLt(l, r)
        | SLe(l, r)
        | SGt(l, r)
        | SGe(l, r)
        | And(l, r)
        | Or(l, r) => {
            constants(l, out);
            constants(r, out);
        }
        Select {
            condition,
            then_branch,
            else_branch,
        } => {
            constants(condition, out);
            constants(then_branch, out);
            constants(else_branch, out);
        }
        ArrayGet { elements, index } => {
            elements.iter().for_each(|e| constants(e, out));
            constants(index, out);
        }
        Guard { condition, value } => {
            constants(condition, out);
            constants(value, out);
        }
    }
}

/// Single-parameter sweeps from an admitted base input, plus the full product
/// when it is small. Deterministic order, capped.
fn edge_rows(contract: &Contract, requires: Option<&Expr>) -> Vec<Vec<u32>> {
    let mut edges: BTreeSet<u32> = FIXED_EDGES.into_iter().collect();
    let mut found = BTreeSet::new();
    if let Some(requires) = requires {
        constants(requires, &mut found);
    }
    for c in found {
        edges.extend([c.wrapping_sub(1), c, c.wrapping_add(1)]);
    }
    let edges: Vec<u32> = edges.into_iter().collect();
    let arity = contract.params.len();
    let product = edges.len().checked_pow(arity as u32);

    let mut rows = BTreeSet::new();
    if product.is_some_and(|n| n <= MAX_ROWS_PER_RULE) {
        let mut row = vec![0; arity];
        product_rows(&edges, 0, &mut row, &mut rows);
    } else {
        let small = [0u32, 1, 2, 10, 100];
        let base = (0..small.len().pow(arity as u32))
            .map(|mut n| {
                (0..arity)
                    .map(|_| {
                        let value = small[n % small.len()];
                        n /= small.len();
                        value
                    })
                    .collect::<Vec<u32>>()
            })
            .find(|args| check_requires(contract, args).is_ok())
            .unwrap_or_else(|| vec![0; arity]);
        rows.insert(base.clone());
        for index in 0..arity {
            for &value in &edges {
                let mut row = base.clone();
                row[index] = value;
                rows.insert(row);
            }
        }
    }
    rows.into_iter().take(MAX_ROWS_PER_RULE).collect()
}

fn product_rows(edges: &[u32], index: usize, row: &mut Vec<u32>, out: &mut BTreeSet<Vec<u32>>) {
    if index == row.len() {
        out.insert(row.clone());
        return;
    }
    for &value in edges {
        row[index] = value;
        product_rows(edges, index + 1, row, out);
    }
}

fn rules(project: &Path, skipped: &mut Vec<String>) -> Vec<Rule> {
    let project = axiom_project::load(project.join("synthetix.toml")).unwrap();
    let mut rules = Vec::new();
    for linked in project.contracts {
        let contract = linked.contract;
        if let Some(reason) = out_of_scope(&contract) {
            skipped.push(format!("{}: {reason}", contract.name));
            continue;
        }
        let options = SynthesisOptions {
            // Generous: CI runners are slower and run tests in parallel.
            timeout: Some(Duration::from_secs(120)),
            ..SynthesisOptions::default()
        };
        let (candidate, wasm, _, _) = match synthesize_wasm_with_metrics(&contract, options) {
            Ok(found) => found,
            Err(error) => {
                skipped.push(format!("{}: no WASM ({error})", contract.name));
                continue;
            }
        };
        let requires = lower_requires(&contract).unwrap();
        let rows = edge_rows(&contract, requires.as_ref());
        rules.push(Rule {
            contract,
            candidate,
            wasm,
            rows,
        });
    }
    rules
}

fn shown(ty: &Type, value: u32) -> String {
    match ty {
        Type::I32 => (value as i32).to_string(),
        _ => value.to_string(),
    }
}

fn emit(project: &Path, target: &str) -> PathBuf {
    let dir = scratch(&format!(
        "{}-{target}",
        project.file_name().unwrap().to_string_lossy()
    ));
    let _ = fs::remove_dir_all(&dir);
    copy_dir(project, &dir);
    let out = Command::new(env!("CARGO_BIN_EXE_axiom"))
        .args(["build", "--emit", target])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{} --emit {target}: {}",
        project.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    dir.join("dist")
}

fn run(program: &str, args: &[&str], input: &str) -> Vec<String> {
    let mut child = Command::new(program)
        .args(args)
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

/// Whether `program` runs. On CI (`CI` set) a missing one fails the test, so
/// the emitted code is never skipped there.
fn available(program: &str) -> bool {
    let found = Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    assert!(
        found || std::env::var_os("CI").is_none(),
        "{program} is required on CI"
    );
    found
}

#[derive(Default)]
struct Tally {
    rules: usize,
    admitted: usize,
    rejected: usize,
    /// Admitted rows whose answer was checked against `ensures`.
    ensured: usize,
}

/// Checks one project; returns what it compared.
fn check_project(project: &Path, skipped: &mut Vec<String>) -> Tally {
    let rules = rules(project, skipped);
    let mut tally = Tally::default();
    let mut input = String::new();
    let mut expected = Vec::new();
    for rule in &rules {
        let contract = &rule.contract;
        tally.rules += 1;
        for args in &rule.rows {
            let answer = if check_requires(contract, args).is_ok() {
                tally.admitted += 1;
                let ami = rule.candidate.try_eval(args).unwrap_or_else(|error| {
                    panic!(
                        "{} {args:?}: AMI trapped on an admitted input: {error}",
                        contract.name
                    )
                });
                let wasm = axiom_wasm::run_with_args(&rule.wasm, args).unwrap();
                assert_eq!(ami, wasm, "{} {args:?}: AMI and WASM differ", contract.name);
                if !contract.ensures.is_empty() {
                    let holds = contract.ensures.iter().all(|clause| {
                        reference::eval_spec(clause, contract, args, ami) == Ok(Value::Bool(true))
                    });
                    assert!(
                        holds,
                        "{} {args:?}: answer {ami} breaks `ensures`",
                        contract.name
                    );
                    tally.ensured += 1;
                }
                shown(&contract.return_type, ami)
            } else {
                tally.rejected += 1;
                "ERR".to_string()
            };
            let values: Vec<String> = contract
                .params
                .iter()
                .zip(args)
                .map(|(param, value)| shown(&param.ty, *value))
                .collect();
            input += &format!("{} {}\n", contract.name, values.join(" "));
            expected.push((contract.name.clone(), args.clone(), answer));
        }
    }
    if rules.is_empty() {
        return tally;
    }
    let mut targets = Vec::new();
    if available("node") {
        let dist = emit(project, "js");
        let js = dist.join("contracts.js");
        targets.push((
            "js",
            run(
                "node",
                &[
                    "--input-type=module",
                    "-e",
                    JS_HARNESS,
                    js.to_str().unwrap(),
                ],
                &input,
            ),
        ));
    } else {
        eprintln!("SKIPPED js for {}: node not found", project.display());
    }
    if available("python3") {
        let dist = emit(project, "python");
        targets.push((
            "python",
            run(
                "python3",
                &["-I", "-c", PY_HARNESS, dist.to_str().unwrap()],
                &input,
            ),
        ));
    } else {
        eprintln!(
            "SKIPPED python for {}: python3 not found",
            project.display()
        );
    }
    for (target, got) in targets {
        assert_eq!(got.len(), expected.len(), "{target}: row count");
        for ((name, args, want), got) in expected.iter().zip(&got) {
            assert_eq!(got, want, "{} {target} {name} {args:?}", project.display());
        }
    }
    tally
}

#[test]
fn example_rules_agree_at_need_edges_on_every_target() {
    let mut projects: Vec<PathBuf> = fs::read_dir(root().join("examples"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join("synthetix.toml").exists())
        .collect();
    projects.sort();
    let mut skipped = Vec::new();
    let mut total = Tally::default();
    for project in &projects {
        let tally = check_project(project, &mut skipped);
        total.rules += tally.rules;
        total.admitted += tally.admitted;
        total.rejected += tally.rejected;
        total.ensured += tally.ensured;
    }
    eprintln!(
        "checked {} rules: {} admitted ({} against ensures), {} rejected; skipped {}:\n  {}",
        total.rules,
        total.admitted,
        total.ensured,
        total.rejected,
        skipped.len(),
        skipped.join("\n  ")
    );
    // A loader that finds nothing must not pass.
    assert!(total.rules >= 10, "too few rules checked");
    assert!(total.admitted >= 1000 && total.rejected >= 1000);
    assert!(
        total.ensured * 2 >= total.admitted,
        "too few answers checked against ensures"
    );
}

/// Signed comparison and division with a literal on the left. No example
/// reaches the signed operations at their edges, so this rule set does: an
/// emitter that drops the sign (JS `<` or Python division) fails here.
#[test]
fn literal_left_signed_operations_agree_on_every_target() {
    let dir = scratch("literal-left");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("synthetix.toml"),
        "[project]\nentry = \"rules.ax\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("rules.ax"),
        "\
above_five(x) can be negative
  need x >= -1000 and x <= 1000
  5 < x -> x
  else -> 0 - x

ten_over(x) can be negative
  need x >= -100 and x <= -1
  always -> 10 / x

ten_left(x) can be negative
  need x >= -100 and x <= -1
  always -> 10 mod x
",
    )
    .unwrap();
    let mut skipped = Vec::new();
    let tally = check_project(&dir, &mut skipped);
    assert!(skipped.is_empty(), "{skipped:?}");
    assert_eq!(tally.rules, 3);
    assert!(tally.admitted >= 9 && tally.rejected >= 9);
}
