//! Lists of any length (`prices[n]`): `--emit js|python|rust|go` all give the
//! AMI evaluator's answer on random lists (each item rule, added up, then the
//! core rule), including empty lists, lists past the length limit, and items
//! past their `need` lines. Uses `$GO` when set, else `go` on the PATH.

use std::{collections::HashMap, fs};

use axiom_parser::{Contract, Fold, ListRule, Type, parse_module};

mod support;
use support::{axiom, build_example, next, run_go, run_js, run_lines, run_rust, temp_project};

fn example() -> String {
    support::example("any-length")
}

fn build(emit: &str) -> std::path::PathBuf {
    build_example("any-length", "any", emit)
}

/// A value as a word of the rule's width.
fn word(v: i128, bits: u32) -> u64 {
    (v as u64) & if bits == 32 { 0xFFFF_FFFF } else { u64::MAX }
}

/// A rule's `need` check and its proven code, compiled once.
struct Compiled {
    wide: bool,
    requires: Option<axiom_ami::Expr>,
    code: axiom_ami::Expr,
}

impl Compiled {
    fn new(c: &Contract) -> Self {
        Compiled {
            wide: c.wide,
            requires: axiom_synth::lower_requires(c).unwrap(),
            code: axiom_synth::synthesize_with_options(c, Default::default()).unwrap(),
        }
    }

    /// Whether the `need` lines accept `args`, and the answer.
    fn eval(&self, args: &[u64]) -> Option<u64> {
        let bits = if self.wide { 64 } else { 32 };
        if let Some(r) = &self.requires
            && r.try_eval_bits(args, bits).unwrap() == 0
        {
            return None;
        }
        Some(self.code.try_eval_bits(args, bits).unwrap())
    }
}

/// The answer a caller should get, or `ERR`.
fn expected(
    compiled: &HashMap<String, Compiled>,
    core: &Contract,
    rule: &ListRule,
    values: &[Vec<i128>],
) -> String {
    let bits = if core.wide { 64 } else { 32 };
    let n = values
        .iter()
        .zip(&rule.params)
        .find(|(_, (_, list))| *list)
        .map_or(0, |(v, _)| v.len());
    if (n as u64) < rule.least || n as u64 > rule.max {
        return "ERR".into();
    }
    let signed = |v: u64| match core.return_type {
        Type::I32 => i128::from(if bits == 32 {
            v as u32 as i32 as i64
        } else {
            v as i64
        }),
        _ => i128::from(v),
    };
    let mut sums = Vec::new();
    for (k, (item, fold)) in rule.items.iter().zip(&rule.folds).enumerate() {
        let contract = &compiled[item];
        let mut total = 0u64;
        for i in 0..n {
            let mut args: Vec<u64> = values
                .iter()
                .zip(&rule.params)
                .map(|(v, (_, list))| word(if *list { v[i] } else { v[0] }, bits))
                .collect();
            args.extend(rule.uses[k].iter().map(|&j| sums[j]));
            let Some(value) = contract.eval(&args) else {
                return "ERR".into();
            };
            total = match fold {
                Fold::Sum => word(i128::from(total) + i128::from(value), bits),
                Fold::Min if i > 0 && signed(total) <= signed(value) => total,
                Fold::Max if i > 0 && signed(total) >= signed(value) => total,
                _ => value,
            };
        }
        sums.push(total);
    }
    let show = |v: u64| match (&core.return_type, bits) {
        (Type::I32, 32) => (v as u32 as i32).to_string(),
        (Type::I32, _) => (v as i64).to_string(),
        _ => v.to_string(),
    };
    let core = &compiled[&core.name];
    if rule.each {
        // A list answer, shown as `1,2,3`: the core once per item.
        let mut answers = Vec::new();
        for i in 0..n {
            let mut args: Vec<u64> = values
                .iter()
                .zip(&rule.params)
                .map(|(v, (_, list))| word(if *list { v[i] } else { v[0] }, bits))
                .collect();
            args.push(n as u64);
            if rule.position {
                args.push(i as u64 + 1);
            }
            args.extend(&sums);
            let Some(v) = core.eval(&args) else {
                return "ERR".into();
            };
            answers.push(show(v));
        }
        return answers.join(",");
    }
    let mut args: Vec<u64> = values
        .iter()
        .zip(&rule.params)
        .filter(|(_, (_, list))| !*list)
        .map(|(v, _)| word(v[0], bits))
        .collect();
    args.push(n as u64);
    args.extend(sums);
    core.eval(&args).map_or("ERR".into(), show)
}

/// `name [1,2] 7` lines, and the answers expected for them.
fn cases() -> (String, Vec<String>) {
    let module = parse_module(&example()).unwrap();
    // Synthesis is the slow part: once per rule, not once per case.
    let compiled: HashMap<String, Compiled> = module
        .contracts
        .iter()
        .map(|c| (c.name.clone(), Compiled::new(c)))
        .collect();
    let mut seed = 5u64;
    let mut input = String::new();
    let mut answers = Vec::new();
    for core in module.contracts.iter().filter(|c| c.list.is_some()) {
        let rule = core.list.as_ref().unwrap();
        let signed = core.return_type == Type::I32;
        for case in 0..60 {
            let n = match case {
                0 => 0,
                1 => rule.max as usize,
                2 => rule.max as usize + 1,
                _ => (next(&mut seed) % 12) as usize,
            };
            // Every few cases, items small enough for every `need` line.
            let small = case % 4 == 3;
            let value = |seed: &mut u64| -> i128 {
                if small {
                    return i128::from(1 + next(seed) % 100);
                }
                let v = match next(seed) % 5 {
                    0 => next(seed) % 2_000_000,
                    1 => next(seed) % 1_100_000_000_000,
                    2 => next(seed) % 200_000,
                    _ => next(seed) % 110_000,
                };
                let v = i128::from(if core.wide { v } else { v % 1_100_000 });
                if signed && next(seed).is_multiple_of(8) {
                    -v
                } else {
                    v
                }
            };
            let values: Vec<Vec<i128>> = rule
                .params
                .iter()
                .map(|(_, list)| {
                    let count = if *list { n } else { 1 };
                    (0..count).map(|_| value(&mut seed)).collect()
                })
                .collect();
            let shown: Vec<String> = values
                .iter()
                .zip(&rule.params)
                .map(|(v, (_, list))| {
                    let items: Vec<String> = v.iter().map(i128::to_string).collect();
                    if *list {
                        format!("[{}]", items.join(","))
                    } else {
                        items[0].clone()
                    }
                })
                .collect();
            input += &format!("{} {}\n", rule.name, shown.join(" "));
            answers.push(expected(&compiled, core, rule, &values));
        }
    }
    assert!(answers.iter().any(|a| a == "ERR"));
    assert!(answers.iter().any(|a| a.starts_with('-')));
    assert!(answers.iter().any(|a| a.contains(',')));
    (input, answers)
}

const JS: &str = r#"
const c = await import(process.argv[2] + "/dist/contracts.js");
const wide = new Set(process.argv.slice(3));
const lines = require("fs").readFileSync(0, "utf8").trim().split("\n");
for (const line of lines) {
  const [name, ...args] = line.split(" ");
  const num = wide.has(name) ? BigInt : Number;
  const parsed = args.map((a) => a.startsWith("[") ? (a === "[]" ? [] : a.slice(1, -1).split(",").map(num)) : num(a));
  try { console.log(String(c[name](...parsed))); } catch (e) { console.log("ERR"); }
}
"#;

#[test]
fn js_matches_the_evaluator() {
    let (input, answers) = cases();
    let dir = build("js");
    let harness = format!(
        "import {{ createRequire }} from \"module\";\nconst require = createRequire(import.meta.url);\n{JS}"
    );
    let module = parse_module(&example()).unwrap();
    let wide: Vec<String> = module
        .contracts
        .iter()
        .filter_map(|c| c.list.as_ref().filter(|_| c.wide).map(|r| r.name.clone()))
        .collect();
    let wide: Vec<&str> = wide.iter().map(String::as_str).collect();
    assert_eq!(run_js(&dir, &harness, &wide, &input), answers);
}

const PY: &str = r#"
import sys
sys.path.insert(0, sys.argv[1])
import contracts as c
for line in sys.stdin:
    name, *args = line.split()
    parsed = [[int(v) for v in a[1:-1].split(",") if v] if a.startswith("[") else int(a) for a in args]
    try:
        r = getattr(c, name)(*parsed)
        print(",".join(map(str, r)) if isinstance(r, list) else r)
    except (c.AxiomError, TypeError):
        print("ERR")
"#;

#[test]
fn python_matches_the_evaluator() {
    let (input, answers) = cases();
    let dir = build("python");
    fs::write(dir.join("harness.py"), PY).unwrap();
    let dist = dir.join("dist").display().to_string();
    assert_eq!(
        run_lines("python3", &["-I", "harness.py", &dist], &dir, &input),
        answers
    );
}

/// Per rule: its typed call, built from each input token `f[k]`, and
/// whether it answers with a list.
fn calls(
    convert: impl Fn(&str, bool, usize) -> String,
    name: impl Fn(&str) -> String,
) -> Vec<(String, String, bool)> {
    let module = parse_module(&example()).unwrap();
    module
        .contracts
        .iter()
        .filter_map(|c| c.list.as_ref().map(|r| (c, r)))
        .map(|(c, r)| {
            let ty = match (&c.params[0].ty, c.wide) {
                (Type::I32, false) => "i32",
                (Type::I32, true) => "i64",
                (_, false) => "u32",
                (_, true) => "u64",
            };
            let args: Vec<String> = r
                .params
                .iter()
                .enumerate()
                .map(|(k, (_, list))| convert(ty, *list, k + 1))
                .collect();
            (
                r.name.clone(),
                format!("{}({})", name(&r.name), args.join(", ")),
                r.each,
            )
        })
        .collect()
}

#[test]
fn rust_matches_the_evaluator() {
    let (input, answers) = cases();
    let dir = build("rust");
    let arms: String = calls(
        |ty, list, k| {
            if list {
                format!("&f[{k}].trim_matches(|c| c == '[' || c == ']').split(',').filter(|v| !v.is_empty()).map(|v| v.parse::<{ty}>().unwrap()).collect::<Vec<_>>()")
            } else {
                format!("f[{k}].parse::<{ty}>().unwrap()")
            }
        },
        |n| n.to_string(),
    )
    .into_iter()
    .map(|(name, call, each)| {
        let call = if each {
            format!("{call}.map(|v| v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(\",\"))")
        } else {
            call
        };
        format!("            \"{name}\" => show({call}),\n")
    })
    .collect();
    let main = format!(
        "mod contracts;\nuse contracts::*;\nuse std::io::BufRead;\nfn show<T: std::fmt::Display>(r: Result<T, AxiomError>) {{\n    match r {{ Ok(v) => println!(\"{{v}}\"), Err(_) => println!(\"ERR\") }}\n}}\nfn main() {{\n    for line in std::io::stdin().lock().lines() {{\n        let line = line.unwrap();\n        let f: Vec<&str> = line.split(' ').collect();\n        match f[0] {{\n{arms}            _ => unreachable!(),\n        }}\n    }}\n}}\n"
    );
    assert_eq!(run_rust(&dir, &main, &["-O"], &input), answers);
}

#[test]
fn go_matches_the_evaluator() {
    let (input, answers) = cases();
    let dir = build("go");
    let go_ty = |ty: &str| match ty {
        "i32" => "int32",
        "i64" => "int64",
        "u32" => "uint32",
        _ => "uint64",
    };
    let cases: String = calls(
        |ty, list, k| {
            let t = go_ty(ty);
            if list {
                format!("nums[{t}](f[{k}])")
            } else {
                format!("{t}(num(f[{k}]))")
            }
        },
        |n| {
            let mut s = n.to_string();
            s[..1].make_ascii_uppercase();
            format!("contracts.{s}")
        },
    )
    .into_iter()
    .map(|(name, call, each)| {
        let show = if each { "showList" } else { "show" };
        format!("\t\tcase \"{name}\":\n\t\t\t{show}({call})\n")
    })
    .collect();
    let main = format!(
        "package main\n\nimport (\n\t\"bufio\"\n\t\"fmt\"\n\t\"os\"\n\t\"strconv\"\n\t\"strings\"\n\t\"t/contracts\"\n)\n\nfunc num(s string) int64 {{\n\tif v, err := strconv.ParseInt(s, 10, 64); err == nil {{\n\t\treturn v\n\t}}\n\tv, _ := strconv.ParseUint(s, 10, 64)\n\treturn int64(v)\n}}\n\nfunc nums[T int32 | int64 | uint32 | uint64](s string) []T {{\n\tout := []T{{}}\n\tfor _, v := range strings.Split(strings.Trim(s, \"[]\"), \",\") {{\n\t\tif v != \"\" {{\n\t\t\tout = append(out, T(num(v)))\n\t\t}}\n\t}}\n\treturn out\n}}\n\nfunc show[T any](r T, err error) {{\n\tif err != nil {{\n\t\tfmt.Println(\"ERR\")\n\t}} else {{\n\t\tfmt.Println(r)\n\t}}\n}}\n\nfunc showList[T any](r []T, err error) {{\n\tif err != nil {{\n\t\tfmt.Println(\"ERR\")\n\t}} else {{\n\t\tfmt.Println(strings.ReplaceAll(strings.Trim(fmt.Sprint(r), \"[]\"), \" \", \",\"))\n\t}}\n}}\n\nfunc main() {{\n\tin := bufio.NewScanner(os.Stdin)\n\tin.Buffer(make([]byte, 1<<20), 1<<26)\n\tfor in.Scan() {{\n\t\tf := strings.Fields(in.Text())\n\t\tswitch f[0] {{\n{cases}\t\t}}\n\t}}\n}}\n"
    );
    assert_eq!(run_go(&dir, &main, &input), answers);
}

#[test]
fn axiom_run_adds_up_a_list() {
    let dir = temp_project("any-run", &[("cart.ax", &cart_lines())]);
    let run = |list: &str| axiom(&dir, &["run", "cart.ax", "--", list]).1;
    assert!(run("[1,2,3]").contains("result: 6"));
    assert!(run("[100000,100000,100000]").contains("result: 200000"));
    assert!(run("[]").contains("result: 0"));
    assert!(run("[100001]").contains("input violates a requires clause"));
}

#[test]
fn axiom_run_answers_with_a_list() {
    let source = example();
    let share = source[source.find("share(").unwrap()..]
        .split("\n\n")
        .next()
        .unwrap();
    let dir = temp_project("any-each", &[("share.ax", share)]);
    let run = |list: &str| axiom(&dir, &["run", "share.ax", "--", list, "1000"]).1;
    assert!(run("[1,2,1]").contains("result: [250,500,250]"));
    assert!(run("[]").contains("input violates a requires clause"));
}

#[test]
fn a_share_promise_of_at_least_zero_is_proven() {
    let dir = temp_project(
        "any-promise",
        &[
            ("synthetix.toml", "[project]\nentry = \"share.ax\"\n"),
            (
                "share.ax",
                "share(weights[n], total)\n  need n <= 50\n  need n >= 1\n  need weights >= 1 and weights <= 1000\n  need total <= 1000000\n  always -> total * weights / sum(weights)\n  promise sum(answer) >= 0\n",
            ),
        ],
    );
    let (ok, text) = axiom(&dir, &["build"]);
    assert!(ok, "{text}");
    assert!(text.contains("proof_result: VERIFIED"), "{text}");
}

#[test]
fn a_list_rule_is_built_only_in_a_project() {
    let dir = temp_project("any-single", &[("cart.ax", &cart_lines())]);
    let (ok, text) = axiom(&dir, &["build", "cart.ax"]);
    assert!(!ok);
    assert!(text.contains("needs a project"), "{text}");
}

fn cart_lines() -> String {
    example()
        .lines()
        .take(8)
        .map(|l| format!("{l}\n"))
        .collect()
}

#[test]
fn axiom_run_rejects_an_empty_list_item() {
    let dir = temp_project("any-empty-item", &[("cart.ax", &cart_lines())]);
    let (ok, text) = axiom(&dir, &["run", "cart.ax", "--", "[10,,20]"]);
    assert!(!ok);
    assert!(text.contains("invalid u32 input ''"), "{text}");
}

#[test]
fn axiom_run_rejects_report_and_output_for_a_list_rule() {
    let dir = temp_project("any-run-flags", &[("cart.ax", &cart_lines())]);
    let (ok, text) = axiom(
        &dir,
        &["run", "cart.ax", "--", "[10,20]", "--report", "r.json"],
    );
    assert!(!ok);
    assert!(text.contains("drop --report and -o"), "{text}");
}

#[test]
fn emitted_list_checks_compare_each_list_to_the_first_only() {
    let rust = build("rust");
    let text = fs::read_to_string(rust.join("dist/contracts.rs")).unwrap();
    assert!(text.contains("p1.len() != p0.len()"));
    assert!(!text.contains("p0.len() != p0.len()"));
    let go = build("go");
    let text = fs::read_to_string(go.join("dist/contracts.go")).unwrap();
    assert!(text.contains("len(share) != len(paid)"));
    assert!(!text.contains("len(paid) != len(paid)"));
}
