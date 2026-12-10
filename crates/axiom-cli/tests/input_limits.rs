//! Inputs that once crashed `axiom` or never finished now fail with a
//! message, and rules right at the limits still build with every emitter on
//! the 2 MiB stack `axiom dev` checks files on.
//!
//! Before these limits: 10,000 nested `(` or `-(`, a 10,000-term
//! `x + x + ...`, or a chain of tall rules overflowed the stack; doubling
//! `b = a + a` lines, nested `min`/`round`, nested record calls, components
//! used twice and rules calling the previous rule twice grew 2^n and ran for
//! minutes.

use std::{path::Path, process::Command};

mod support;
use support::temp_project;

const PROJECT: &str = "[project]\nentry = \"rules.ax\"\n";

/// Runs `axiom <args>` in `dir`: its exit code (`None` if a signal, such as
/// a stack overflow's abort, ended it) and its stdout then stderr.
fn run(dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_axiom"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    (out.status.code(), text)
}

/// Asserts `axiom <args>` exits with 1 (no crash) and says `message`.
fn assert_rejected(dir: &Path, args: &[&str], message: &str) {
    let (code, text) = run(dir, args);
    assert_eq!(code, Some(1), "expected a clean failure, got:\n{text}");
    assert!(text.contains(message), "expected `{message}`, got:\n{text}");
}

/// One rule of `x` added `terms` times, after `need x <= 1`.
fn sum_rule(name: &str, terms: usize) -> String {
    format!(
        "{name}(x)\n  need x <= 1\n  always -> {}\n\n",
        vec!["x"; terms].join(" + ")
    )
}

/// `x + (x + (... leaf))`, `levels` deep.
fn nested(levels: usize, leaf: &str) -> String {
    format!("{}{leaf}{}", "x + (".repeat(levels), ")".repeat(levels))
}

/// A rule with values that `can be negative`, answering `answer`.
fn signed_rule(answer: &str) -> String {
    format!("f(x) can be negative\n  need x <= 1 and x >= 0\n  always -> {answer}\n")
}

#[test]
fn deeply_open_expressions_fail_with_a_message() {
    let cases = [
        // The parser recursed once per `(`.
        (
            "parens",
            format!(
                "f(x)\n  always -> {}x{}\n",
                "(".repeat(10_000),
                ")".repeat(10_000)
            ),
        ),
        // The negative-number rewrite recursed once per `-(`, copying the
        // rest of the line each time.
        (
            "negatives",
            signed_rule(&format!("{}x{}", "-(".repeat(21_000), ")".repeat(21_000))),
        ),
    ];
    for (tag, source) in cases {
        let dir = temp_project(&format!("limits-{tag}"), &[("f.ax", &source)]);
        assert_rejected(&dir, &["check", "f.ax"], "too many parentheses");
    }
}

#[test]
fn deep_expressions_fail_with_a_message() {
    let cases = [
        // The parser loops here, but every later pass recursed down the chain.
        ("chain", sum_rule("f", 10_000)),
        // Few enough parentheses, but past 200 levels once rewritten.
        (
            "negatives-limit",
            signed_rule(&format!("{}x{}", "-(".repeat(250), ")".repeat(250))),
        ),
        // Each `->` line adds a level to the rule.
        (
            "arrows",
            format!(
                "f(x)\n  need x <= 1000\n{}  else -> 0\n",
                (0..199)
                    .map(|i| format!("  x is {i} -> {i}\n"))
                    .collect::<String>()
            ),
        ),
        // Just past the largest accepted: 199 terms and 198 levels are built
        // below.
        ("chain-limit", sum_rule("f", 200)),
        (
            "nested-limit",
            format!("f(x)\n  need x <= 1\n  always -> {}\n", nested(199, "x")),
        ),
    ];
    for (tag, source) in cases {
        let dir = temp_project(&format!("limits-{tag}"), &[("f.ax", &source)]);
        assert_rejected(&dir, &["check", "f.ax"], "nested too deeply");
    }
}

#[test]
fn a_too_deep_line_is_reported_at_that_line() {
    // The answer line becomes `result == ...`, one level more: it is checked
    // on its own line, not where the rule's last line is.
    let source = format!(
        "f(x)\n  need x <= 1\n  always -> {}\n  promise answer >= 0\n",
        vec!["x"; 200].join(" + ")
    );
    let dir = temp_project("limits-line", &[("f.ax", &source)]);
    assert_rejected(
        &dir,
        &["check", "f.ax"],
        "line 3: this expression is nested",
    );
}

#[test]
fn expressions_that_double_when_written_out_fail_with_a_message() {
    // `a1 = a0 + a0`, `a2 = a1 + a1`, ...: each name copies the one before
    // twice.
    let mut names = String::from("f(x)\n  need x <= 1\n  a0 = x\n");
    for i in 1..30 {
        names += &format!("  a{i} = a{} + a{}\n", i - 1, i - 1);
    }
    names += "  always -> a29\n";
    // `min(a, b)` becomes `if a <= b { a } else { b }`, copying both: 20
    // levels would be 2^20 copies, with only 20 parentheses open.
    let mins = format!(
        "f(x)\n  always -> {}x{}\n",
        "min(".repeat(20),
        ", x)".repeat(20)
    );
    // `round(a / b)` writes `b` twice, and twice the quotient when signed.
    let rounds = format!(
        "f(x)\n  need x <= 1\n  need x >= 1\n  always -> {}1{}\n",
        "round(x / ".repeat(30),
        ")".repeat(30)
    );
    let signed_rounds = signed_rule(&format!("{}x{}", "round(".repeat(30), " / 2)".repeat(30)));
    // Calls side by side once recursed on the rest of the line.
    let round_siblings = format!(
        "f(x)\n  need x <= 1\n  always -> {}\n",
        vec!["round(x / 2)"; 5_000].join(" + ")
    );
    // A line far past the limit before anything is written out.
    let long = sum_rule("f", 30_000);
    for (tag, source) in [
        ("names", names),
        ("mins", mins),
        ("rounds", rounds),
        ("signed-rounds", signed_rounds),
        ("round-siblings", round_siblings),
        ("long", long),
    ] {
        let dir = temp_project(&format!("limits-{tag}"), &[("f.ax", &source)]);
        assert_rejected(&dir, &["check", "f.ax"], "this expression is too large");
    }
}

#[test]
fn rules_that_double_when_inlined_fail_with_a_message() {
    // Each rule uses the one before twice: rule 30 would inline 2^29 copies.
    let mut source = String::from("f0(x)\n  need x <= 1\n  always -> x\n\n");
    for i in 1..30 {
        source += &format!(
            "f{i}(x)\n  need x <= 1\n  always -> f{}(x) + f{}(x)\n\n",
            i - 1,
            i - 1
        );
    }
    let dir = temp_project(
        "limits-doubling",
        &[("rules.ax", &source), ("synthetix.toml", PROJECT)],
    );
    assert_rejected(
        &dir,
        &["check"],
        "is too large once the rules it uses are written out in place",
    );
}

#[test]
fn a_long_chain_of_rules_fails_however_its_rules_are_named() {
    // 65 rules each using the one before. Visited in name order, `f10`
    // reaches `f1`, already done, so only the chain's full length can catch
    // this; the names must not decide it.
    let mut source = String::from("f0(x)\n  need x <= 1\n  always -> x\n\n");
    for i in 1..65 {
        source += &format!("f{i}(x)\n  need x <= 1\n  always -> f{}(x)\n\n", i - 1);
    }
    let dir = temp_project(
        "limits-rule-chain",
        &[("rules.ax", &source), ("synthetix.toml", PROJECT)],
    );
    assert_rejected(&dir, &["check"], "chain of more than 64 rules");
}

/// Rules right at the expression limits build with every emitter on a 2 MiB
/// main stack: the default stack of a spawned thread, which `axiom dev`'s
/// watcher checks files on. Without the limits, these trees could be made
/// arbitrarily deep.
#[cfg(unix)]
#[test]
fn rules_at_the_limits_build_on_a_two_mebibyte_stack() {
    let source = [
        // The longest accepted chain: a left-leaning tree 200 tall.
        sum_rule("chain", 199),
        // The deepest accepted nesting.
        format!(
            "nest(x)\n  need x <= 1\n  always -> {}\n\n",
            nested(198, "x")
        ),
        // As tall, but only once `low` is inlined at the bottom.
        sum_rule("low", 100),
        format!(
            "high(x)\n  need x <= 1\n  always -> {}\n\n",
            nested(99, "low(x)")
        ),
    ]
    .concat();
    let dir = temp_project(
        "limits-stack",
        &[("rules.ax", &source), ("synthetix.toml", PROJECT)],
    );
    for args in [
        "check",
        "build --emit js",
        "build --emit rust",
        "build --emit python",
        "build --emit go",
    ] {
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("ulimit -s 2048 && exec \"$0\" {args}"))
            .arg(env!("CARGO_BIN_EXE_axiom"))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "`axiom {args}` on a 2 MiB stack: {:?}\n{}{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // One level more, once inlined, is refused before any proof starts.
    let over = [
        sum_rule("low", 100),
        format!(
            "high(x)\n  need x <= 1\n  always -> {}\n\n",
            nested(100, "low(x)")
        ),
    ]
    .concat();
    let dir = temp_project(
        "limits-stack-over",
        &[("rules.ax", &over), ("synthetix.toml", PROJECT)],
    );
    assert_rejected(&dir, &["check"], "or 200 levels");
}

#[test]
fn nested_record_calls_fail_with_a_message() {
    // Each call to a rule answering a record recursed and re-checked the
    // whole rest of the line.
    let record = |n: usize| {
        format!(
            "type P\n  a\n  b\n\nq(x) -> P\n  need x <= 1\n  a:\n    always -> x\n  b:\n    always -> x\n\nf(p)\n  need p <= 1\n  always -> {}p{}\n",
            "q(".repeat(n),
            ").a".repeat(n)
        )
    };
    for (n, message) in [(250, "nested too deeply"), (1_000, "too many parentheses")] {
        let dir = temp_project(
            &format!("limits-records-{n}"),
            &[("rules.ax", &record(n)), ("synthetix.toml", PROJECT)],
        );
        assert_rejected(&dir, &["check"], message);
    }
}

#[test]
fn components_used_twice_fail_with_a_message() {
    // Old internal syntax: each component uses the one before twice.
    let mut source = String::from("component C0 { show \"x\"; }\n");
    for i in 1..=24 {
        source += &format!("component C{i} {{ use C{}; use C{}; }}\n", i - 1, i - 1);
    }
    source += "page Main { use C24; }\n";
    let dir = temp_project(
        "limits-components",
        &[
            ("entry.ax", &source),
            (
                "synthetix.toml",
                "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
            ),
        ],
    );
    let out = Command::new(env!("CARGO_BIN_EXE_axiom"))
        .arg("check")
        .env("AXIOM_LEGACY_SYNTAX", "1")
        .current_dir(&dir)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains("too large once its components are written out"),
        "{text}"
    );
}

/// A chain of 64 rules, each 196 levels tall with its call at the bottom.
/// Each is fine alone; inlining used to link each callee from deep inside
/// its caller's walk, so the stack grew by every rule's height at once.
#[cfg(unix)]
#[test]
fn a_chain_of_tall_rules_fails_on_a_two_mebibyte_stack() {
    let mut source = String::new();
    for i in 0..64 {
        let body = if i == 63 {
            "x".to_string()
        } else {
            nested(196, &format!("a{:02}(x)", i + 1))
        };
        source += &format!("a{i:02}(x)\n  need x <= 1\n  always -> {body}\n\n");
    }
    let dir = temp_project(
        "limits-tall-chain",
        &[("rules.ax", &source), ("synthetix.toml", PROJECT)],
    );
    let out = Command::new("/bin/sh")
        .arg("-c")
        .arg("ulimit -s 2048 && exec \"$0\" check")
        .arg(env!("CARGO_BIN_EXE_axiom"))
        .current_dir(&dir)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains("is too large once the rules it uses are written out"),
        "{text}"
    );
}

#[test]
fn open_parentheses_are_limited_at_their_line() {
    let parens = |n: usize| {
        format!(
            "f(x)\n  need x <= 1\n  always -> {}x{}\n  promise answer >= 0\n",
            "(".repeat(n),
            ")".repeat(n)
        )
    };
    let dir = temp_project("limits-parens-390", &[("f.ax", &parens(390))]);
    let (code, text) = run(&dir, &["check", "f.ax"]);
    assert_eq!(code, Some(0), "390 open parentheses are allowed:\n{text}");
    let dir = temp_project("limits-parens-391", &[("f.ax", &parens(391))]);
    assert_rejected(
        &dir,
        &["check", "f.ax"],
        "line 3: this expression has too many parentheses open at once (more than 390)",
    );
}

#[test]
fn inlining_counts_how_deep_each_input_is_used() {
    // `x` is used near the top of `f` and `z` at the bottom: a tall `x`
    // argument stays within 200 levels, so the rule is accepted.
    let source = format!(
        "f(x, z)\n  need x <= 3\n  need z <= 1\n  always -> x + ({})\n\ng(y)\n  need y <= 1\n  always -> f(y + y + y, y)\n",
        vec!["z"; 197].join(" + ")
    );
    let dir = temp_project(
        "limits-shallow-input",
        &[("rules.ax", &source), ("synthetix.toml", PROJECT)],
    );
    let (code, text) = run(&dir, &["check"]);
    assert_eq!(code, Some(0), "{text}");
}

#[test]
fn records_holding_records_are_limited() {
    // `T{i}` holds `T{i-1}` twice: 2^24 numbers once written out, and the
    // check for a record holding itself once searched every path.
    let mut diamond = String::from("type T0\n  a\n\n");
    for i in 1..=24 {
        diamond += &format!("type T{i}\n  l: T{}\n  r: T{}\n\n", i - 1, i - 1);
    }
    diamond += "f(p: T24)\n  always -> 1\n";
    let dir = temp_project(
        "limits-record-diamond",
        &[("rules.ax", &diamond), ("synthetix.toml", PROJECT)],
    );
    assert_rejected(&dir, &["check"], "holds more than 256 numbers");

    // A chain of records, each holding the one before, defined in order so
    // each is only one level below one already measured.
    let mut chain = String::from("type T0\n  a\n\n");
    for i in 1..=5_000 {
        chain += &format!("type T{i}\n  l: T{}\n\n", i - 1);
    }
    chain += "f(x)\n  need x <= 1\n  always -> x\n";
    let dir = temp_project(
        "limits-record-chain",
        &[("rules.ax", &chain), ("synthetix.toml", PROJECT)],
    );
    assert_rejected(&dir, &["check"], "holds records nested more than 16 deep");
}

/// 2,000 files, each naming the next in a `from` line: loading followed the
/// chain recursively and overflowed the stack.
#[cfg(unix)]
#[test]
fn a_long_chain_of_imports_fails_on_a_two_mebibyte_stack() {
    let mut files = vec![(
        "synthetix.toml".to_string(),
        "[project]\nentry = \"f0.ax\"\n".to_string(),
    )];
    for i in 0..2_000 {
        let head = if i + 1 < 2_000 {
            format!("from f{}: g{}\n\n", i + 1, i + 1)
        } else {
            String::new()
        };
        files.push((
            format!("f{i}.ax"),
            format!("{head}g{i}(x)\n  need x <= 1\n  always -> x\n"),
        ));
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let dir = temp_project("limits-imports", &files);
    // `axiom dev` first hashes each file and the files it names, a second
    // walk down the same chain.
    for args in ["check", "dev --once --no-open"] {
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("ulimit -s 2048 && exec \"$0\" {args}"))
            .arg(env!("CARGO_BIN_EXE_axiom"))
            .current_dir(&dir)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "`axiom {args}`: {text}");
        assert!(
            text.contains("more than 64 files"),
            "`axiom {args}`: {text}"
        );
    }
}

#[test]
fn a_rule_with_too_many_arrow_lines_fails_at_the_first_one_over() {
    // Each `->` line once copied the whole `if ... else` chain built so far.
    let source = format!(
        "f(x)\n  need x <= 100000\n{}  else -> 0\n",
        (0..20_000)
            .map(|i| format!("  x is {i} -> {i}\n"))
            .collect::<String>()
    );
    let dir = temp_project("limits-many-arrows", &[("f.ax", &source)]);
    assert_rejected(
        &dir,
        &["check", "f.ax"],
        "line 203: a rule may have at most 200 `->` lines",
    );
}

#[test]
fn record_nesting_is_limited_at_sixteen() {
    // `T16` holds 16 records nested inside one another; `T17` holds 17.
    let chain = |n: usize| {
        let mut source = String::from("type T0\n  a\n\n");
        for i in 1..=n {
            source += &format!("type T{i}\n  l: T{}\n\n", i - 1);
        }
        source + "f(x)\n  need x <= 1\n  always -> x\n"
    };
    let dir = temp_project(
        "limits-record-16",
        &[("rules.ax", &chain(16)), ("synthetix.toml", PROJECT)],
    );
    let (code, text) = run(&dir, &["check"]);
    assert_eq!(code, Some(0), "{text}");
    let dir = temp_project(
        "limits-record-17",
        &[("rules.ax", &chain(17)), ("synthetix.toml", PROJECT)],
    );
    assert_rejected(
        &dir,
        &["check"],
        "`T17` holds records nested more than 16 deep",
    );
}

#[test]
fn parentheses_in_text_answers_are_not_counted() {
    // In a file with types every rule line is checked for open
    // parentheses; the ones inside a text answer are text.
    let source = "type P\n  a\n  b\n\nlabel(x)\n  need x <= 1\n  x is 0 -> \"a)\"\n  x is 1 -> \"c\\\")\"\n  else -> \"(b\"\n";
    let dir = temp_project(
        "limits-quoted-parens",
        &[("rules.ax", source), ("synthetix.toml", PROJECT)],
    );
    let (code, text) = run(&dir, &["check"]);
    assert_eq!(code, Some(0), "{text}");
}

#[test]
fn an_unclosed_record_call_fails_with_a_message() {
    // `q(p` with no `)` used to panic while rewriting the record call.
    let source = "type P\n  a\n  b\n\nq(x) -> P\n  need x <= 1\n  a:\n    always -> x\n  b:\n    always -> x\n\nf(p)\n  need p <= 1\n  always -> q(p\n";
    let dir = temp_project(
        "limits-unclosed-record-call",
        &[("rules.ax", source), ("synthetix.toml", PROJECT)],
    );
    assert_rejected(&dir, &["check"], "line 14: a `(` is not closed");
}
