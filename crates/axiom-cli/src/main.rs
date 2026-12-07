use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use axiom_application::{
    ApplicationCall, ApplicationValue, BoundaryOperation, VerifiedComputation,
};

const SEMANTICS_VERSION: &str = "v4.1-scalar-baseline";
type SynthesisOutput = (
    axiom_parser::Contract,
    axiom_ami::Expr,
    Vec<u8>,
    Option<String>,
    usize,
);

mod go;
mod headless;
mod init;
mod js;
mod lean;
mod py;
mod rs;
mod web;

const USAGE: &str = "\
usage:
  axiom init [<folder>] [--emit js|rust|python|go]
  axiom new <directory>
  axiom dev [--port N] [--no-open] [--once]
  axiom check <contract.ax>
  axiom analyze <contract.ax> [--timeout-ms N] [--report report.json]
  axiom check [--report check.json]
  axiom build <contract.ax> [-o output.wasm] [--report report.json] [--timeout-ms N] [--max-candidates N] [--max-memory-bytes N] [--emit js] [--lean]
  axiom build [--emit js|rust|python|go] [--lean]
  axiom run <contract.ax> [--] [<value>...] [-o output.wasm] [--report report.json] [--timeout-ms N] [--max-candidates N] [--max-memory-bytes N]
  axiom run <project> --action <button> [--set name=value]... [--adapter effects.js] [--wait-ms N]
  axiom app-run <contract.ax> [--] [<application-value>...]
  axiom <contract.ax> [-o output.wasm]
";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if matches!(
        args.first().map(String::as_str),
        Some("-h" | "--help" | "help")
    ) {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            eprintln!("run `axiom --help` for usage");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("init") => init::init_command(&args[1..]),
        Some("new") => new_command(&args[1..]),
        Some("dev") => dev_command(&args[1..]),
        Some("check") => check_command(&args[1..]),
        Some("analyze") => analyze_command(&args[1..]),
        Some("build") => build_command(&args[1..]),
        Some("run") => run_command(&args[1..]),
        Some("app-run") => application_run_command(&args[1..]),
        _ => build_command(&args),
    }
}

const NEW_PROJECT_FILES: [(&str, &str); 3] = [
    (
        "synthetix.toml",
        include_str!("../../../examples/web-counter/synthetix.toml"),
    ),
    (
        "main.ax",
        include_str!("../../../examples/web-counter/main.ax"),
    ),
    (
        "logic.ax",
        include_str!("../../../examples/web-counter/logic.ax"),
    ),
];

fn new_command(args: &[String]) -> Result<(), String> {
    let [directory] = args else {
        return Err("new expects exactly one directory".to_string());
    };
    let root = Path::new(directory);
    if root.exists()
        && fs::read_dir(root)
            .map_err(|error| format!("cannot read {directory}: {error}"))?
            .next()
            .is_some()
    {
        return Err(format!("{directory} already exists and is not empty"));
    }
    fs::create_dir_all(root).map_err(|error| format!("cannot create {directory}: {error}"))?;
    for (name, contents) in NEW_PROJECT_FILES {
        fs::write(root.join(name), contents)
            .map_err(|error| format!("cannot write {name}: {error}"))?;
    }
    println!("created: {directory}");
    println!("next: cd {directory} && axiom dev");
    Ok(())
}

fn check_command(args: &[String]) -> Result<(), String> {
    let report = match args {
        [] => None,
        [flag, path] if flag == "--report" => Some(path),
        _ => None,
    };
    if args.is_empty() || report.is_some() {
        let config =
            axiom_project::find_config(env::current_dir().map_err(|error| error.to_string())?)?;
        let result = web::check(&config);
        if let Some(path) = report {
            fs::write(path, format!("{}\n", check_report(&result)))
                .map_err(|error| format!("cannot write check report {path}: {error}"))?;
        }
        return result;
    }
    let input = single_input(args, "check")?;
    let contract = read_contract(input)?;
    let contract_check = axiom_verify::check_contract(&contract)?;
    if !matches!(contract_check, axiom_verify::ContractCheck::Valid) {
        return Err(format_contract_check_error(&contract_check));
    }

    println!("contract: {}", contract.name);
    println!("contract_check: {}", contract_check.status_name());
    print_unreachable_rules(&contract);
    println!("status: valid");
    Ok(())
}

/// `axiom check --report`: the outcome as JSON for tools and AI agents. The
/// error text is kept whole; known parts are also given as fields.
fn check_report(result: &Result<(), String>) -> serde_json::Value {
    let Err(message) = result else {
        return serde_json::json!({ "ok": true });
    };
    let mut error = serde_json::json!({ "message": message });
    let first = message.lines().next().unwrap_or_default();
    // `path.ax:rule: ...`, `path.ax: line N: ...` or `path.ax:N:M: ...`
    if let Some((file, rest)) = first.split_once(".ax") {
        error["file"] = format!("{}.ax", file.trim_start_matches("error: ")).into();
        let rest = rest.trim_start_matches(':').trim_start();
        let head = rest.split(':').next().unwrap_or_default();
        if let Some(line) = rest.strip_prefix("line ").and_then(|r| r.split(':').next()) {
            error["line"] = line.trim().parse::<u64>().ok().into();
        } else if let Ok(line) = head.parse::<u64>() {
            error["line"] = line.into();
        } else if !head.is_empty() && !head.contains(' ') {
            error["rule"] = head.into();
        }
    }
    // `promise N does not hold for a=1, b=2 (answer 3)`
    if let Some(line) = message.lines().find(|l| l.starts_with("promise ")) {
        let mut words = line.split(' ');
        error["promise"] = words.nth(1).and_then(|n| n.parse::<u64>().ok()).into();
        if let Some((inputs, answer)) = line
            .split_once(" for ")
            .and_then(|(_, r)| r.rsplit_once(" (answer "))
        {
            let inputs: serde_json::Map<_, _> = inputs
                .split(", ")
                .filter_map(|pair| pair.split_once('='))
                .filter_map(|(k, v)| Some((k.to_string(), v.parse::<i64>().ok()?.into())))
                .collect();
            error["inputs"] = inputs.into();
            error["answer"] = answer.trim_end_matches(')').parse::<i64>().ok().into();
        }
    }
    if let Some(hint) = message.lines().find_map(|l| l.strip_prefix("hint: ")) {
        error["hint"] = hint.into();
    }
    serde_json::json!({ "ok": false, "error": error })
}

fn analyze_command(args: &[String]) -> Result<(), String> {
    use axiom_verify::uniqueness::{ResultUniqueness, analyze_result_uniqueness};

    let input = args.first().ok_or("missing input file for analyze")?;
    let mut timeout_ms = 10_000_u32;
    let mut report = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--timeout-ms" => {
                timeout_ms = required_value(args, &mut index, "timeout in milliseconds")?
                    .parse()
                    .map_err(|_| "analysis timeout must be a u32 millisecond value")?;
            }
            "--report" => report = Some(required_value(args, &mut index, "report path")?),
            flag => return Err(format!("unknown analyze option: {flag}")),
        }
        index += 1;
    }
    let contract = read_contract(input)?;
    let (status, witness, reason) = match analyze_result_uniqueness(&contract, timeout_ms)? {
        ResultUniqueness::AtMostOne => ("AT_MOST_ONE", serde_json::Value::Null, None),
        ResultUniqueness::NonUnique {
            inputs,
            first,
            second,
        } => (
            "NON_UNIQUE",
            serde_json::json!({"inputs": inputs, "results": [first, second]}),
            None,
        ),
        ResultUniqueness::EmptyDomain => {
            ("UNSATISFIABLE_PRECONDITION", serde_json::Value::Null, None)
        }
        ResultUniqueness::Unknown { reason } => ("UNKNOWN", serde_json::Value::Null, Some(reason)),
    };
    let artifact = serde_json::json!({
        "version": 1, "command": "analyze", "source": input, "contract": contract.name,
        "analysis": "RESULT_UNIQUENESS", "status": status, "reason": reason,
        "witness": witness, "result_existence": "NOT_CHECKED", "exactly_one": null,
        "timeout_ms": timeout_ms, "semantics_version": axiom_parser::VERIFIED_SEMANTICS_VERSION,
        "input_layout": contract.params.iter().map(|param| serde_json::json!({
            "name": param.name, "type": format!("{:?}", param.ty),
        })).collect::<Vec<_>>(),
        "witness_input_order": "declaration order; fixed arrays flattened in element order",
    });
    let serialized = serde_json::to_string_pretty(&artifact).map_err(|error| error.to_string())?;
    if let Some(path) = report {
        let source_path = fs::canonicalize(input).map_err(|error| error.to_string())?;
        if fs::canonicalize(path).ok().as_ref() == Some(&source_path) {
            return Err("analysis report must not overwrite the source file".into());
        }
        fs::write(path, format!("{serialized}\n"))
            .map_err(|error| format!("cannot write analysis report {path}: {error}"))?;
    }
    println!("{serialized}");
    Ok(())
}

fn build_command(args: &[String]) -> Result<(), String> {
    if args.is_empty() || args[0].starts_with("--") {
        let mut emit = None;
        let mut lean = false;
        let mut rest = args.iter();
        while let Some(flag) = rest.next() {
            match (flag.as_str(), rest.clone().next()) {
                ("--emit", Some(target)) if emit.is_none() => {
                    emit = Some(web::emit_named(target)?);
                    rest.next();
                }
                ("--lean", _) if !lean => lean = true,
                _ => return Err(format!("unknown project build option: {}", args.join(" "))),
            }
        }
        let config =
            axiom_project::find_config(env::current_dir().map_err(|error| error.to_string())?)?;
        let root = config
            .parent()
            .ok_or_else(|| "cannot determine project root".to_string())?;
        // Without `--emit`, the project's own `emit = "..."` setting picks the language.
        if emit.is_none()
            && let Some(name) = axiom_project::read_config(&config)?.emit
        {
            emit = Some(web::emit_named(&name).map_err(|_| {
                format!(
                    "{}: unknown emit setting {:?} (supported: js, rust, python, go)",
                    config.display(),
                    name
                )
            })?);
        }
        return web::build_with_options(&config, &root.join("dist"), emit, lean).map(|_| ());
    }
    let options = parse_build_args(args)?;
    let (contract, candidate, module, diagnostic, candidates_checked) = match synthesize(
        options.input,
        options.timeout,
        options.max_candidates,
        options.max_memory_bytes,
    ) {
        Ok(result) => result,
        Err(error) => {
            if let Some(report) = &options.report {
                write_failure_report(
                    report,
                    "build",
                    &error,
                    ReportDetails {
                        source: options.input,
                        inputs: None,
                        result: None,
                        diagnostic: None,
                        timeout: options.timeout,
                        max_candidates: options.max_candidates,
                        max_memory_bytes: options.max_memory_bytes,
                        candidates_checked: 0,
                    },
                )?;
            }
            return Err(error);
        }
    };
    fs::write(&options.output, &module)
        .map_err(|error| format!("cannot write {}: {error}", options.output.display()))?;
    if options.emit_js {
        let guard = axiom_synth::lower_requires(&contract)?;
        let (js, dts) = js::emit_module(&contract, &candidate, guard.as_ref(), js::PROOF_NOTE)?;
        let js_path = options.output.with_extension("js");
        let dts_path = options.output.with_extension("d.ts");
        fs::write(&js_path, js)
            .map_err(|error| format!("cannot write {}: {error}", js_path.display()))?;
        fs::write(&dts_path, dts)
            .map_err(|error| format!("cannot write {}: {error}", dts_path.display()))?;
        println!("wrote: {}", js_path.display());
        println!("wrote: {}", dts_path.display());
    }
    if let Some(report) = &options.report {
        write_report(
            report,
            "build",
            &contract,
            &candidate,
            &options.output,
            ReportDetails {
                inputs: None,
                result: None,
                diagnostic: diagnostic.as_deref(),
                source: options.input,
                timeout: options.timeout,
                max_candidates: options.max_candidates,
                max_memory_bytes: options.max_memory_bytes,
                candidates_checked,
            },
        )?;
    }

    println!("contract: {}", contract.name);
    println!("contract_check: VALID");
    println!("synthesis_result: FOUND");
    println!("proof_result: VERIFIED");
    if let Some(diagnostic) = &diagnostic {
        println!("diagnostic: {diagnostic}");
    }
    println!("candidate: {candidate:?}");
    if options.lean {
        prove_with_lean(&contract, &candidate, &options.output)?;
    }
    println!("verified: true");
    println!("wrote: {}", options.output.display());
    if let Some(report) = options.report {
        println!("report: {}", report.display());
    }
    Ok(())
}

fn dev_command(args: &[String]) -> Result<(), String> {
    let mut port = 3000_u16;
    let mut open_browser = true;
    let mut once = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--port" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing port after --port".to_string())?;
                port = value
                    .parse()
                    .map_err(|error| format!("invalid port '{value}': {error}"))?;
            }
            "--no-open" => open_browser = false,
            "--once" => once = true,
            flag => return Err(format!("unknown dev option: {flag}")),
        }
        index += 1;
    }

    let config =
        axiom_project::find_config(env::current_dir().map_err(|error| error.to_string())?)?;
    web::dev(&config, port, open_browser, once)
}

fn run_command(args: &[String]) -> Result<(), String> {
    // A project folder runs one of its page actions (M6), not a single rule.
    if args.first().is_some_and(|first| Path::new(first).is_dir()) {
        return headless::run(args);
    }
    let options = parse_run_args(args)?;
    if let Ok(source) = fs::read_to_string(options.input)
        && let Ok(module) = axiom_parser::parse_module(&source)
        && let Some(core) = module.contracts.iter().find(|c| c.list.is_some())
        && core
            .list
            .as_ref()
            .is_some_and(|r| r.items.len() + 1 == module.contracts.len())
    {
        if options.report.is_some() || options.output.is_some() {
            return Err(
                "a list rule's run prints the result only: drop --report and -o".to_string(),
            );
        }
        return run_any_length(&module.contracts, core, &options.values);
    }
    if let Ok(source) = fs::read_to_string(options.input)
        && let Ok(module) = axiom_parser::parse_module(&source)
        && module.contracts.len() == 2
        && let Some(step) = module.contracts.iter().find(|c| c.repeat.is_some())
    {
        if options.report.is_some() || options.output.is_some() {
            return Err(
                "a repeat rule's run prints the result only: drop --report and -o".to_string(),
            );
        }
        return run_repeat(&module.contracts, step, &options.values);
    }
    let contract = read_contract(options.input)?;
    if contract.params.len() != options.values.len() {
        return Err(format!(
            "contract expects {} inputs, got {}",
            contract.params.len(),
            options.values.len()
        ));
    }
    let values = options
        .values
        .iter()
        .zip(&contract.params)
        .map(|(value, param)| {
            // A choice value is its place, the same in a rule with decimals.
            let value = if contract.choices.iter().any(|(name, _)| name == &param.name) {
                choice_value(&contract, &param.name, value)?
            } else {
                unscale(value, contract.decimals)?
            };
            parse_input_value(&value, &param.ty, contract.wide)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if let Err(error) = check_requires(&contract, &values) {
        if let Some(report) = &options.report {
            write_failure_report(
                report,
                "run",
                &error,
                ReportDetails {
                    source: options.input,
                    inputs: Some(&values),
                    result: None,
                    diagnostic: None,
                    timeout: options.timeout,
                    max_candidates: options.max_candidates,
                    max_memory_bytes: options.max_memory_bytes,
                    candidates_checked: 0,
                },
            )?;
        }
        return Err(error);
    }
    let (candidate, module, diagnostic, candidates_checked) =
        match axiom_synth::synthesize_wasm_with_metrics(
            &contract,
            axiom_synth::SynthesisOptions {
                timeout: options.timeout,
                max_candidates: options.max_candidates,
                max_memory_bytes: options.max_memory_bytes,
            },
        ) {
            Ok(result) => result,
            Err(error) => {
                if let Some(report) = &options.report {
                    write_failure_report(
                        report,
                        "run",
                        &error,
                        ReportDetails {
                            source: options.input,
                            inputs: Some(&values),
                            result: None,
                            diagnostic: None,
                            timeout: options.timeout,
                            max_candidates: options.max_candidates,
                            max_memory_bytes: options.max_memory_bytes,
                            candidates_checked: 0,
                        },
                    )?;
                }
                return Err(error);
            }
        };
    let output = options
        .output
        .clone()
        .unwrap_or_else(|| default_output_path(options.input));
    fs::write(&output, &module)
        .map_err(|error| format!("cannot write {}: {error}", output.display()))?;
    let result = if contract.wide {
        axiom_wasm::run_wide(&module, &values)?
    } else {
        let narrow: Vec<u32> = values.iter().map(|value| *value as u32).collect();
        u64::from(axiom_wasm::run_with_args(&module, &narrow)?)
    };
    if let Some(report) = &options.report {
        write_report(
            report,
            "run",
            &contract,
            &candidate,
            &output,
            ReportDetails {
                inputs: Some(&values),
                result: Some(result),
                diagnostic: diagnostic
                    .as_ref()
                    .map(axiom_verify::Diagnostic::status_name),
                source: options.input,
                timeout: options.timeout,
                max_candidates: options.max_candidates,
                max_memory_bytes: options.max_memory_bytes,
                candidates_checked,
            },
        )?;
    }

    println!("contract: {}", contract.name);
    println!("contract_check: VALID");
    println!("synthesis_result: FOUND");
    println!("proof_result: VERIFIED");
    if let Some(diagnostic) = &diagnostic {
        println!("diagnostic: {}", diagnostic.status_name());
    }
    println!("candidate: {candidate:?}");
    println!("verified: true");
    if values.len() == 1 {
        println!(
            "input: {}",
            shown_input(&contract, &contract.params[0], values[0])
        );
    } else {
        let inputs = contract
            .params
            .iter()
            .zip(&values)
            .map(|(param, value)| shown_input(&contract, param, *value))
            .collect::<Vec<_>>();
        println!("inputs: {inputs:?}");
    }
    let answer = match contract.labels.get(result as usize) {
        Some(label) if !contract.labels.is_empty() => format!("{label:?}"),
        _ => choice_name(&contract, result)
            .unwrap_or_else(|| shown(&contract, &contract.return_type, result)),
    };
    println!("result: {answer}");
    println!("wrote: {}", output.display());
    if let Some(report) = options.report {
        println!("report: {}", report.display());
    }
    Ok(())
}

fn application_run_command(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .ok_or_else(|| "app-run requires a contract file".to_string())?;
    let values_start = if args.get(1).map(String::as_str) == Some("--") {
        2
    } else {
        1
    };
    let values = args[values_start..]
        .iter()
        .map(|value| ApplicationValue::from_cli_token(value))
        .collect::<Vec<_>>();
    let contract = read_contract(input)?;
    let verified = VerifiedComputation::synthesize(&contract)
        .map_err(|error| format!("cannot prepare verified computation: {error}"))?;
    let call = ApplicationCall::new(verified, &values).map_err(|error| error.to_string())?;
    let result = BoundaryOperation::Application(call)
        .execute()
        .map_err(|error| error.to_string())?;

    println!("contract: {}", contract.name);
    println!("boundary: APPLICATION -> VERIFIED_CORE -> APPLICATION");
    println!("proof_result: VERIFIED");
    println!("result: {result:?}");
    Ok(())
}

/// `need` lines for one input. Wide rules check the lowered `need` at 64 bits.
/// `axiom run` on a rule over lists of any length (lists written `[1,2,3]`):
/// the same steps as emitted code, on the proven candidates of each item
/// rule and the core.
/// `axiom run` on a `repeat` rule (issue #214): the start, then the step.
/// The value name of a choice answer (`large` for 2).
fn choice_name(contract: &axiom_parser::Contract, answer: u64) -> Option<String> {
    let choice = contract.answer_choice.as_ref()?;
    choice
        .values
        .get(usize::try_from(answer).ok()?)
        .map(|v| axiom_parser::value_text(v).to_string())
}

/// A choice value typed by name (`large`) as its place (`2`, issue #226).
fn choice_value(
    contract: &axiom_parser::Contract,
    input: &str,
    token: &str,
) -> Result<String, String> {
    let Some((_, choice)) = contract.choices.iter().find(|(name, _)| name == input) else {
        return Ok(token.to_string());
    };
    match choice
        .values
        .iter()
        .position(|v| v == token || axiom_parser::value_text(v) == token)
    {
        Some(at) => Ok(at.to_string()),
        None if token.parse::<u64>().is_ok() => Ok(token.to_string()),
        None => Err(format!(
            "`{token}` is not a value of `{}` ({}) for input {input}",
            choice.name,
            choice.values.join(", ")
        )),
    }
}

fn run_repeat(
    all: &[axiom_parser::Contract],
    step: &axiom_parser::Contract,
    values: &[String],
) -> Result<(), String> {
    let rule = step.repeat.as_ref().expect("step of a repeat rule");
    let start = all
        .iter()
        .find(|c| c.name == rule.start)
        .ok_or_else(|| format!("missing start rule {}", rule.start))?;
    if values.len() != start.params.len() {
        return Err(format!(
            "{} expects {} inputs, got {}",
            rule.name,
            start.params.len(),
            values.len()
        ));
    }
    let bits = if step.wide { 64 } else { 32 };
    let inputs = values
        .iter()
        .zip(&start.params)
        .map(|(v, p)| parse_input_value(&choice_value(start, &p.name, v)?, &p.ty, step.wide))
        .collect::<Result<Vec<_>, _>>()?;
    let proven = |contract: &axiom_parser::Contract| {
        axiom_synth::synthesize_with_options(contract, axiom_synth::SynthesisOptions::default())
    };
    check_requires(start, &inputs)?;
    let mut value = proven(start)?.try_eval_bits(&inputs, bits)?;
    let code = proven(step)?;
    for i in 0..inputs[rule.count] {
        let mut args = [inputs.clone(), vec![value]].concat();
        if rule.counted {
            args[rule.count] = i;
        }
        check_requires(step, &args)?;
        value = code.try_eval_bits(&args, bits)?;
    }
    println!("contract: {}", rule.name);
    println!("proof_result: VERIFIED");
    println!("verified: true");
    println!(
        "result: {}",
        display_result(&step.return_type, value, step.wide)
    );
    Ok(())
}

fn run_any_length(
    all: &[axiom_parser::Contract],
    core: &axiom_parser::Contract,
    values: &[String],
) -> Result<(), String> {
    let rule = core.list.as_ref().expect("core of a list rule");
    if values.len() != rule.params.len() {
        return Err(format!(
            "{} expects {} inputs, got {}",
            rule.name,
            rule.params.len(),
            values.len()
        ));
    }
    let ty = &core.params[0].ty;
    let bits = if core.wide { 64 } else { 32 };
    let mut inputs = Vec::new();
    for (value, (name, list)) in values.iter().zip(&rule.params) {
        let items: Vec<&str> = if *list {
            let inner = value
                .strip_prefix('[')
                .and_then(|v| v.strip_suffix(']'))
                .ok_or_else(|| format!("{name}: write a list as [1,2,3]"))?;
            if inner.trim().is_empty() {
                Vec::new()
            } else {
                // An empty item (`[1,,2]`) fails to parse as a number below.
                inner.split(',').map(str::trim).collect()
            }
        } else {
            vec![value.as_str()]
        };
        inputs.push(
            items
                .iter()
                .map(|v| parse_input_value(&choice_value(core, name, v)?, ty, core.wide))
                .collect::<Result<Vec<_>, _>>()?,
        );
    }
    let mut lengths = inputs
        .iter()
        .zip(&rule.params)
        .filter(|(_, (_, list))| *list)
        .map(|(v, _)| v.len());
    let n = lengths.next().unwrap_or(0);
    if lengths.any(|len| len != n) {
        return Err(format!("{}: lists must have the same length", rule.name));
    }
    if (n as u64) < rule.least || n as u64 > rule.max {
        return Err("input violates a requires clause".to_string());
    }
    let proven = |contract: &axiom_parser::Contract| {
        axiom_synth::synthesize_with_options(contract, axiom_synth::SynthesisOptions::default())
    };
    let mask = if core.wide {
        u64::MAX
    } else {
        u64::from(u32::MAX)
    };
    let item_args = |i: usize| -> Vec<u64> {
        inputs
            .iter()
            .zip(&rule.params)
            .map(|(v, (_, list))| if *list { v[i] } else { v[0] })
            .collect()
    };
    let mut core_args: Vec<u64> = inputs
        .iter()
        .zip(&rule.params)
        .filter(|(_, (_, list))| !*list)
        .map(|(v, _)| v[0])
        .collect();
    core_args.push(n as u64);
    // Signed items compare as signed numbers for `min`/`max`.
    let shift = 64 - bits;
    let key = |v: u64| match core.params[0].ty {
        axiom_parser::Type::I32 => ((v << shift) as i64) >> shift,
        _ => v as i64 ^ i64::MIN,
    };
    let base = core_args.len();
    for (k, (item, fold)) in rule.items.iter().zip(&rule.folds).enumerate() {
        let contract = all
            .iter()
            .find(|c| &c.name == item)
            .ok_or_else(|| format!("missing item rule {item}"))?;
        let code = proven(contract)?;
        // Totals this item takes (`sum(w / sum(w))`) come before it in `items`.
        let uses: Vec<u64> = rule.uses[k].iter().map(|&j| core_args[base + j]).collect();
        let mut total = 0u64;
        for i in 0..n {
            let args = [item_args(i), uses.clone()].concat();
            check_requires(contract, &args)?;
            let v = code.try_eval_bits(&args, bits)?;
            total = match fold {
                axiom_parser::Fold::Sum => total.wrapping_add(v) & mask,
                axiom_parser::Fold::Min if i > 0 && key(total) <= key(v) => total,
                axiom_parser::Fold::Max if i > 0 && key(total) >= key(v) => total,
                _ => v,
            };
        }
        core_args.push(total);
    }
    let code = proven(core)?;
    let answer = |args: &[u64]| -> Result<String, String> {
        check_requires(core, args)?;
        let result = code.try_eval_bits(args, bits)?;
        Ok(display_result(&core.return_type, result, core.wide))
    };
    let result = if rule.each {
        let totals = core_args.split_off(core_args.len() - rule.items.len());
        let answers = (0..n)
            .map(|i| {
                let position = if rule.position {
                    vec![i as u64 + 1]
                } else {
                    vec![]
                };
                answer(&[item_args(i), vec![n as u64], position, totals.clone()].concat())
            })
            .collect::<Result<Vec<_>, _>>()?;
        format!("[{}]", answers.join(","))
    } else {
        answer(&core_args)?
    };
    println!("contract: {}", rule.name);
    println!("proof_result: VERIFIED");
    println!("verified: true");
    println!("result: {result}");
    Ok(())
}

fn check_requires(contract: &axiom_parser::Contract, values: &[u64]) -> Result<(), String> {
    if !contract.wide {
        let narrow: Vec<u32> = values.iter().map(|value| *value as u32).collect();
        return axiom_synth::check_requires(contract, &narrow);
    }
    match axiom_synth::lower_requires(contract)? {
        Some(requires) if requires.try_eval_bits(values, 64)? == 0 => {
            Err("input violates a requires clause".to_string())
        }
        _ => Ok(()),
    }
}

/// A value as written in the rule: with its decimal places (`12.50`).
/// An input as the user typed it: a choice input shows its value's text
/// (`B`, `large`), other inputs their number.
fn shown_input(
    contract: &axiom_parser::Contract,
    param: &axiom_parser::Param,
    value: u64,
) -> String {
    if let Some((_, choice)) = contract
        .choices
        .iter()
        .find(|(name, _)| name == &param.name)
        && let Some(v) = choice
            .values
            .get(usize::try_from(value).unwrap_or(usize::MAX))
    {
        return axiom_parser::value_text(v).to_string();
    }
    shown(contract, &param.ty, value)
}

fn shown(contract: &axiom_parser::Contract, ty: &axiom_parser::Type, value: u64) -> String {
    let text = display_result(ty, value, contract.wide);
    let places = contract.decimals as usize;
    if places == 0 || !matches!(ty, axiom_parser::Type::U32 | axiom_parser::Type::I32) {
        return text;
    }
    let (sign, digits) = match text.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", text.as_str()),
    };
    let digits = format!("{digits:0>width$}", width = places + 1);
    let (whole, fraction) = digits.split_at(digits.len() - places);
    format!("{sign}{whole}.{fraction}")
}

/// Reads `12.5` for a rule with 2 decimal places as `1250`.
fn unscale(value: &str, places: u32) -> Result<String, String> {
    if places == 0 {
        return Ok(value.to_string());
    }
    let (sign, digits) = match value.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", value),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty()
        || fraction.len() > places as usize
        || !whole
            .chars()
            .chain(fraction.chars())
            .all(|c| c.is_ascii_digit())
    {
        return Err(format!(
            "invalid input '{value}': expected a number with at most {places} decimal places"
        ));
    }
    Ok(format!(
        "{sign}{whole}{fraction:0<width$}",
        width = places as usize
    ))
}

fn display_result(ty: &axiom_parser::Type, result: u64, wide: bool) -> String {
    match ty {
        axiom_parser::Type::Bool => (result != 0).to_string(),
        axiom_parser::Type::I32 if wide => (result as i64).to_string(),
        axiom_parser::Type::I32 => (result as u32 as i32).to_string(),
        _ => result.to_string(),
    }
}

fn parse_input_value(value: &str, ty: &axiom_parser::Type, wide: bool) -> Result<u64, String> {
    match ty {
        axiom_parser::Type::U32 if wide => value
            .parse::<u64>()
            .map_err(|error| format!("invalid u64 input '{value}': {error}")),
        axiom_parser::Type::I32 if wide => value
            .parse::<i64>()
            .map(|value| value as u64)
            .map_err(|error| format!("invalid i64 input '{value}': {error}")),
        axiom_parser::Type::U32 => value
            .parse::<u32>()
            .map(u64::from)
            .map_err(|error| format!("invalid u32 input '{value}': {error}")),
        axiom_parser::Type::I32 => value
            .parse::<i32>()
            .map(|value| u64::from(value as u32))
            .map_err(|error| format!("invalid i32 input '{value}': {error}")),
        axiom_parser::Type::Bool => match value {
            "true" | "1" => Ok(1),
            "false" | "0" => Ok(0),
            _ => Err(format!(
                "invalid bool input '{value}' (use true, false, 1, or 0)"
            )),
        },
        _ => Err(format!(
            "cannot run a contract with {} input type",
            type_name(ty)
        )),
    }
}

fn type_name(ty: &axiom_parser::Type) -> &'static str {
    match ty {
        axiom_parser::Type::U32 => "u32",
        axiom_parser::Type::I32 => "i32",
        axiom_parser::Type::Bool => "bool",
        _ => "non-scalar",
    }
}

fn synthesize(
    input: &str,
    timeout: Option<Duration>,
    max_candidates: usize,
    max_memory_bytes: usize,
) -> Result<SynthesisOutput, String> {
    let contract = read_contract(input)?;
    let (candidate, module, diagnostic, candidates_checked) =
        axiom_synth::synthesize_wasm_with_metrics(
            &contract,
            axiom_synth::SynthesisOptions {
                timeout,
                max_candidates,
                max_memory_bytes,
            },
        )?;
    Ok((
        contract,
        candidate,
        module,
        diagnostic.map(|value| value.status_name().to_string()),
        candidates_checked,
    ))
}

fn read_contract(input: &str) -> Result<axiom_parser::Contract, String> {
    let source =
        fs::read_to_string(input).map_err(|error| format!("cannot read {input}: {error}"))?;
    axiom_parser::simple::check_user_syntax(&source)
        .map_err(|error| format!("INVALID: {error}"))?;
    axiom_parser::parse(&source).map_err(|error| {
        if axiom_parser::parse_module(&source)
            .is_ok_and(|module| module.contracts.iter().any(|c| c.list.is_some()))
        {
            "INVALID: a rule over lists of any length needs a project: put it in a folder with synthetix.toml and build it there".to_string()
        } else {
            format!("INVALID: {error}")
        }
    })
}

/// Warns about `->` lines that an earlier line always beats, and prints one
/// example per reachable `->` line so people can compare it with their intent.
pub(crate) fn print_unreachable_rules(contract: &axiom_parser::Contract) {
    for rule in axiom_verify::unreachable_rules(contract) {
        println!(
            "warning: {}: `->` line {rule} never applies; an earlier line or a `need` line always matches first",
            contract.name
        );
    }
    for (rule, args, answer) in axiom_verify::rule_examples(contract) {
        let args: Vec<String> = args
            .iter()
            .zip(&contract.params)
            .map(|(value, param)| shown_input(contract, param, u64::from(*value)))
            .collect();
        let answer = match contract.labels.get(answer as usize) {
            Some(label) => format!("{label:?}"),
            None => choice_name(contract, u64::from(answer))
                .unwrap_or_else(|| shown(contract, &contract.return_type, u64::from(answer))),
        };
        println!(
            "example: {}({}) = {answer}   (`->` line {rule})",
            contract.name,
            args.join(", ")
        );
    }
}

fn format_contract_check_error(check: &axiom_verify::ContractCheck) -> String {
    match check {
        axiom_verify::ContractCheck::Valid => "VALID".to_string(),
        axiom_verify::ContractCheck::Invalid(error) => format!("INVALID: {error}"),
        axiom_verify::ContractCheck::UnsatisfiablePrecondition => {
            "UNSATISFIABLE_PRECONDITION: requires clauses are contradictory".to_string()
        }
        axiom_verify::ContractCheck::UnsatisfiablePostcondition => {
            "UNSATISFIABLE_POSTCONDITION: ensures clauses have no valid result".to_string()
        }
    }
}

fn write_report(
    path: &Path,
    command: &str,
    contract: &axiom_parser::Contract,
    candidate: &axiom_ami::Expr,
    output: &Path,
    details: ReportDetails<'_>,
) -> Result<(), String> {
    let source_bytes = fs::read(details.source)
        .map_err(|error| format!("cannot read {} for report: {error}", details.source))?;
    let wasm_bytes = fs::read(output)
        .map_err(|error| format!("cannot read {} for report: {error}", output.display()))?;
    let mut artifact = ReportArtifact {
        command: command.to_string(),
        source: details.source.to_string(),
        contract: Some(contract.name.clone()),
        contract_check: Some("VALID".to_string()),
        synthesis_result: Some("FOUND".to_string()),
        proof_result: Some("VERIFIED".to_string()),
        solver_result: Some("UNSAT".to_string()),
        diagnostic: details.diagnostic.map(str::to_string),
        reason: "The contract is valid and the synthesized candidate is proven by Z3.".to_string(),
        next_action: "Run or integrate the emitted WASM artifact.".to_string(),
        candidate: Some(format!("{candidate:?}")),
        verified: true,
        timeout_ms: details.timeout.map(|value| value.as_millis()),
        timed_out: false,
        max_candidates: details.max_candidates,
        max_memory_bytes: details.max_memory_bytes,
        candidate_count: Some(details.candidates_checked),
        resource_status: None,
        resource_limit: None,
        counterexample: None,
        verification_artifact_hash: None,
        wasm_hash: Some(stable_hash(&wasm_bytes)),
        output: Some(output.display().to_string()),
        inputs: details.inputs.map(<[u64]>::to_vec),
        result: details.result,
    };
    write_artifact(path, &mut artifact, &source_bytes)
}

struct ReportDetails<'a> {
    source: &'a str,
    inputs: Option<&'a [u64]>,
    result: Option<u64>,
    diagnostic: Option<&'a str>,
    timeout: Option<Duration>,
    max_candidates: usize,
    max_memory_bytes: usize,
    candidates_checked: usize,
}

fn stable_hash(bytes: &[u8]) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("fnv1a64:{hash:016x}")
}

fn write_failure_report(
    path: &Path,
    command: &str,
    error: &str,
    details: ReportDetails<'_>,
) -> Result<(), String> {
    let contract_check = error_status(error, "contract");
    let synthesis_result = error_status(error, "synthesis");
    let proof_result = error_status(error, "proof");
    let contract = read_contract(details.source).ok();
    let resource_limited = synthesis_result == "RESOURCE_LIMIT";
    let timed_out = synthesis_result == "TIMEOUT";
    let source_bytes =
        fs::read(details.source).unwrap_or_else(|_| details.source.as_bytes().to_vec());
    let mut artifact = ReportArtifact {
        command: command.to_string(),
        source: details.source.to_string(),
        contract: contract.as_ref().map(|contract| contract.name.clone()),
        contract_check: (contract_check != "null").then_some(contract_check),
        synthesis_result: (synthesis_result != "null").then_some(synthesis_result),
        proof_result: (proof_result != "null").then_some(proof_result.clone()),
        solver_result: solver_result_for_error(error).map(str::to_string),
        diagnostic: error
            .contains("CALL_PRECONDITION_VIOLATION")
            .then(|| "CALL_PRECONDITION_VIOLATION".to_string()),
        reason: error.to_string(),
        next_action: next_action_for_status(error).to_string(),
        candidate: None,
        verified: false,
        timeout_ms: details.timeout.map(|value| value.as_millis()),
        timed_out,
        max_candidates: details.max_candidates,
        max_memory_bytes: details.max_memory_bytes,
        candidate_count: parse_candidate_count(error),
        resource_status: resource_limited.then(|| "RESOURCE_LIMIT".to_string()),
        resource_limit: resource_limited
            .then(|| parse_resource_limit(error).unwrap_or(details.max_candidates)),
        counterexample: parse_counterexample(error),
        verification_artifact_hash: None,
        wasm_hash: None,
        output: None,
        inputs: details.inputs.map(<[u64]>::to_vec),
        result: None,
    };
    write_artifact(path, &mut artifact, &source_bytes)
}

#[derive(Debug)]
struct ReportArtifact {
    command: String,
    source: String,
    contract: Option<String>,
    contract_check: Option<String>,
    synthesis_result: Option<String>,
    proof_result: Option<String>,
    solver_result: Option<String>,
    diagnostic: Option<String>,
    reason: String,
    next_action: String,
    candidate: Option<String>,
    verified: bool,
    timeout_ms: Option<u128>,
    timed_out: bool,
    max_candidates: usize,
    max_memory_bytes: usize,
    candidate_count: Option<usize>,
    resource_status: Option<String>,
    resource_limit: Option<usize>,
    counterexample: Option<Vec<u32>>,
    verification_artifact_hash: Option<String>,
    wasm_hash: Option<String>,
    output: Option<String>,
    inputs: Option<Vec<u64>>,
    result: Option<u64>,
}

fn write_artifact(
    path: &Path,
    artifact: &mut ReportArtifact,
    source_bytes: &[u8],
) -> Result<(), String> {
    let mut integrity_bytes = source_bytes.to_vec();
    integrity_bytes.extend_from_slice(format!("\n{artifact:?}").as_bytes());
    artifact.verification_artifact_hash = Some(stable_hash(&integrity_bytes));
    let contents = format!(
        "{{\n  \"version\": 4,\n  \"command\": {},\n  \"source\": {},\n  \"contract\": {},\n  \"semantics_version\": {},\n  \"contract_check\": {},\n  \"synthesis_result\": {},\n  \"proof_result\": {},\n  \"solver_result\": {},\n  \"diagnostic\": {},\n  \"reason\": {},\n  \"next_action\": {},\n  \"candidate\": {},\n  \"verified\": {},\n  \"synthesis_bounds\": {{\"timeout_ms\": {}, \"max_candidates\": {}, \"max_memory_bytes\": {}}},\n  \"candidate_count\": {},\n  \"candidates_checked\": {},\n  \"timed_out\": {},\n  \"resource_status\": {},\n  \"resource_limit\": {},\n  \"counterexample\": {},\n  \"verification_artifact_hash\": {},\n  \"wasm_hash\": {},\n  \"output\": {},\n  \"inputs\": {},\n  \"result\": {}\n}}\n",
        json_string(&artifact.command),
        json_string(&artifact.source),
        option_string(&artifact.contract),
        json_string(SEMANTICS_VERSION),
        option_string(&artifact.contract_check),
        option_string(&artifact.synthesis_result),
        option_string(&artifact.proof_result),
        option_string(&artifact.solver_result),
        option_string(&artifact.diagnostic),
        json_string(&artifact.reason),
        json_string(&artifact.next_action),
        option_string(&artifact.candidate),
        artifact.verified,
        option_u128(artifact.timeout_ms),
        artifact.max_candidates,
        artifact.max_memory_bytes,
        option_usize(artifact.candidate_count),
        option_usize(artifact.candidate_count),
        artifact.timed_out,
        option_string(&artifact.resource_status),
        option_usize(artifact.resource_limit),
        option_vec(&artifact.counterexample),
        option_string(&artifact.verification_artifact_hash),
        option_string(&artifact.wasm_hash),
        option_string(&artifact.output),
        option_vec(&artifact.inputs),
        artifact
            .result
            .map_or_else(|| "null".to_string(), |value| value.to_string()),
    );
    fs::write(path, contents).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn option_string(value: &Option<String>) -> String {
    value
        .as_deref()
        .map(json_string)
        .unwrap_or_else(|| "null".to_string())
}

fn option_u128(value: Option<u128>) -> String {
    value.map_or_else(|| "null".to_string(), |value| value.to_string())
}

fn option_usize(value: Option<usize>) -> String {
    value.map_or_else(|| "null".to_string(), |value| value.to_string())
}

fn option_vec<T: ToString>(value: &Option<Vec<T>>) -> String {
    value
        .as_ref()
        .map(|values| {
            format!(
                "[{}]",
                values
                    .iter()
                    .map(T::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            )
        })
        .unwrap_or_else(|| "null".to_string())
}

fn parse_candidate_count(error: &str) -> Option<usize> {
    let remainder = error
        .split_once("candidates checked: ")
        .map(|(_, rest)| rest)
        .or_else(|| error.split_once("after checking ").map(|(_, rest)| rest))
        .or_else(|| error.split_once("candidate limit (").map(|(_, rest)| rest))?;
    remainder
        .split(|character: char| !character.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

fn parse_counterexample(error: &str) -> Option<Vec<u32>> {
    let marker = "last counterexample: [";
    let start = error.find(marker)? + marker.len();
    let end = error[start..].find(']')? + start;
    error[start..end]
        .split(',')
        .map(|value| value.trim().parse().ok())
        .collect()
}

fn parse_resource_limit(error: &str) -> Option<usize> {
    let (_, bounds) = error.split_once("candidate limit (")?;
    bounds.split_once('/')?.1.split(')').next()?.parse().ok()
}

fn solver_result_for_error(error: &str) -> Option<&'static str> {
    if error.contains("SOLVER_UNKNOWN") {
        Some("UNKNOWN")
    } else if error.contains("COUNTEREXAMPLE") || error.contains("last counterexample:") {
        Some("SAT")
    } else if error.contains("UNSATISFIABLE_PRECONDITION")
        || error.contains("UNSATISFIABLE_POSTCONDITION")
    {
        Some("UNSAT")
    } else {
        None
    }
}

fn error_status(error: &str, kind: &str) -> String {
    let status = [
        "INVALID",
        "UNSATISFIABLE_PRECONDITION",
        "UNSATISFIABLE_POSTCONDITION",
        "NO_CANDIDATE",
        "TIMEOUT",
        "RESOURCE_LIMIT",
        "SOLVER_UNKNOWN",
        "COUNTEREXAMPLE",
    ]
    .into_iter()
    .find(|status| error.contains(status));

    match (kind, status) {
        (
            "contract",
            Some(
                status @ ("INVALID" | "UNSATISFIABLE_PRECONDITION" | "UNSATISFIABLE_POSTCONDITION"),
            ),
        ) => status.to_string(),
        ("synthesis", Some(status @ ("NO_CANDIDATE" | "TIMEOUT" | "RESOURCE_LIMIT"))) => {
            status.to_string()
        }
        ("proof", Some(status @ ("SOLVER_UNKNOWN" | "COUNTEREXAMPLE"))) => status.to_string(),
        ("contract", _) => "VALID".to_string(),
        ("synthesis", _) => "null".to_string(),
        ("proof", _) => "null".to_string(),
        _ => "null".to_string(),
    }
}

fn next_action_for_status(error: &str) -> &'static str {
    if error.contains("INVALID") {
        "Fix the syntax or type error and run the check again."
    } else if error.contains("UNSATISFIABLE_PRECONDITION") {
        "Make the requires clauses jointly satisfiable."
    } else if error.contains("UNSATISFIABLE_POSTCONDITION") {
        "Relax or correct the ensures clauses so a result can exist."
    } else if error.contains("NO_CANDIDATE") {
        "Simplify the contract or stay within the supported synthesis boundary."
    } else if error.contains("TIMEOUT") {
        "Increase the timeout or simplify the contract."
    } else if error.contains("RESOURCE_LIMIT") {
        "Increase the candidate limit or simplify the contract."
    } else if error.contains("SOLVER_UNKNOWN") {
        "Retry or inspect the solver configuration; no proof was accepted."
    } else {
        "Inspect the error and rerun the command."
    }
}

fn json_string(value: &str) -> String {
    let mut result = String::with_capacity(value.len() + 2);
    result.push('"');
    for character in value.chars() {
        match character {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            character if character.is_control() => {
                let _ = write!(result, "\\u{:04x}", character as u32);
            }
            character => result.push(character),
        }
    }
    result.push('"');
    result
}

fn single_input<'a>(args: &'a [String], command: &str) -> Result<&'a str, String> {
    match args {
        [input] => Ok(input),
        [] => Err(format!("missing input file for {command}")),
        _ => Err(format!("expected exactly one input file for {command}")),
    }
}

struct BuildArgs<'a> {
    input: &'a str,
    output: PathBuf,
    report: Option<PathBuf>,
    timeout: Option<Duration>,
    max_candidates: usize,
    max_memory_bytes: usize,
    emit_js: bool,
    lean: bool,
}

/// `axiom build FILE --lean`: writes the rule's Lean theorem next to the
/// output and checks it with `lean` when it is installed (issue #211).
fn prove_with_lean(
    contract: &axiom_parser::Contract,
    candidate: &axiom_ami::Expr,
    output: &Path,
) -> Result<(), String> {
    let path = output.with_extension("lean");
    let outcome = lean::prove(contract, candidate, &path)?;
    if !matches!(outcome, lean::Outcome::NotCovered(_)) {
        println!("wrote: {}", path.display());
    }
    println!("lean_result: {}", outcome.line());
    match outcome {
        lean::Outcome::Failed(output) => {
            Err(format!("Lean did not accept {}:\n{output}", path.display()))
        }
        // With `--lean`, only proofs Lean checked pass.
        lean::Outcome::NotCovered(_) | lean::Outcome::Unproven => Err(format!(
            "Lean did not prove {}; a `hint` line can help (docs/writing-specs.md, \"Proving with Lean\")",
            contract.name
        )),
        lean::Outcome::Proved | lean::Outcome::Skipped => Ok(()),
    }
}

fn parse_build_args(args: &[String]) -> Result<BuildArgs<'_>, String> {
    let input = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| "missing input file".to_string())?;
    let mut output = default_output_path(input);
    let mut report = None;
    let mut timeout = None;
    let mut max_candidates = axiom_synth::SynthesisOptions::default().max_candidates;
    let mut max_memory_bytes = axiom_synth::SynthesisOptions::default().max_memory_bytes;
    let mut emit_js = false;
    let mut lean = false;
    let mut index = 1;

    while index < args.len() {
        match args[index].as_str() {
            "--emit" => match required_value(args, &mut index, "emit target")? {
                "js" => emit_js = true,
                other => return Err(format!("unknown emit target: {other} (supported: js)")),
            },
            "--lean" => lean = true,
            "-o" | "--output" => {
                output = PathBuf::from(required_value(args, &mut index, "output path")?);
            }
            "--report" => {
                report = Some(PathBuf::from(required_value(
                    args,
                    &mut index,
                    "report path",
                )?));
            }
            "--timeout-ms" => {
                timeout = Some(parse_timeout(required_value(
                    args,
                    &mut index,
                    "timeout in milliseconds",
                )?)?);
            }
            "--max-candidates" => {
                max_candidates =
                    parse_limit(required_value(args, &mut index, "maximum candidate count")?)?;
            }
            "--max-memory-bytes" => {
                max_memory_bytes =
                    parse_limit(required_value(args, &mut index, "maximum memory in bytes")?)?;
            }
            flag => return Err(format!("unknown build option: {flag}")),
        }
        index += 1;
    }

    if output == Path::new(input) || output.extension().is_some_and(|ext| ext == "ax") {
        return Err(format!(
            "output {} would replace a source file; choose another output path",
            output.display()
        ));
    }

    Ok(BuildArgs {
        input,
        output,
        report,
        timeout,
        max_candidates,
        max_memory_bytes,
        emit_js,
        lean,
    })
}

struct RunArgs<'a> {
    input: &'a str,
    values: Vec<String>,
    output: Option<PathBuf>,
    report: Option<PathBuf>,
    timeout: Option<Duration>,
    max_candidates: usize,
    max_memory_bytes: usize,
}

fn parse_run_args(args: &[String]) -> Result<RunArgs<'_>, String> {
    if args.is_empty() {
        return Err("run requires an input file".to_string());
    }

    let input = args[0].as_str();
    let mut values = Vec::new();
    let mut output = None;
    let mut report = None;
    let mut timeout = None;
    let mut max_candidates = axiom_synth::SynthesisOptions::default().max_candidates;
    let mut max_memory_bytes = axiom_synth::SynthesisOptions::default().max_memory_bytes;
    let mut index = if args.get(1).map(String::as_str) == Some("--") {
        2
    } else {
        1
    };

    while index < args.len() {
        match args[index].as_str() {
            "-o" | "--output" => {
                output = Some(PathBuf::from(required_value(
                    args,
                    &mut index,
                    "output path",
                )?));
            }
            "--report" => {
                report = Some(PathBuf::from(required_value(
                    args,
                    &mut index,
                    "report path",
                )?));
            }
            "--timeout-ms" => {
                timeout = Some(parse_timeout(required_value(
                    args,
                    &mut index,
                    "timeout in milliseconds",
                )?)?);
            }
            "--max-candidates" => {
                max_candidates =
                    parse_limit(required_value(args, &mut index, "maximum candidate count")?)?;
            }
            "--max-memory-bytes" => {
                max_memory_bytes =
                    parse_limit(required_value(args, &mut index, "maximum memory in bytes")?)?;
            }
            "--" => {}
            value => values.push(value.to_string()),
        }
        index += 1;
    }

    Ok(RunArgs {
        input,
        values,
        output,
        report,
        timeout,
        max_candidates,
        max_memory_bytes,
    })
}

fn required_value<'a>(
    args: &'a [String],
    index: &mut usize,
    description: &str,
) -> Result<&'a str, String> {
    *index += 1;
    args.get(*index)
        .map(String::as_str)
        .ok_or_else(|| format!("missing {description}"))
}

fn parse_timeout(value: &str) -> Result<Duration, String> {
    value
        .parse::<u64>()
        .map(Duration::from_millis)
        .map_err(|error| format!("invalid timeout '{value}': {error}"))
}

fn parse_limit(value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|error| format!("invalid candidate limit '{value}': {error}"))
}

fn default_output_path(input: &str) -> PathBuf {
    let path = Path::new(input);
    let stem = match path.file_name().and_then(|value| value.to_str()) {
        Some(".ax") => "out",
        _ => path
            .file_stem()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .unwrap_or("out"),
    };
    path.with_file_name(format!("{stem}.wasm"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_output_is_never_a_source_file() {
        let rejected = |rest: &[&str]| {
            let args: Vec<String> = std::iter::once("r.ax")
                .chain(rest.iter().copied())
                .map(String::from)
                .collect();
            parse_build_args(&args).is_err()
        };
        assert!(rejected(&["-o", "r.ax"]));
        assert!(rejected(&["-o", "other.ax"]));
        assert!(!rejected(&["-o", "r.wasm"]));
    }

    #[test]
    fn check_report_fields() {
        assert_eq!(check_report(&Ok(())), serde_json::json!({ "ok": true }));
        let report = check_report(&Err(
            "a/rules.ax:supply_of: a `promise` line does not always hold\npromise 2 does not hold for total=9, d=-1 (answer 8)\nhint: fix it".into(),
        ));
        assert_eq!(report["error"]["hint"], "fix it");
        assert_eq!(report["error"]["rule"], "supply_of");
        assert_eq!(report["error"]["promise"], 2);
        assert_eq!(
            report["error"]["inputs"],
            serde_json::json!({ "total": 9, "d": -1 })
        );
        assert_eq!(report["error"]["answer"], 8);
        let report = check_report(&Err("error: a/main.ax: line 4: oops".into()));
        assert_eq!(report["error"]["file"], "a/main.ax");
        assert_eq!(report["error"]["line"], 4);
    }

    #[test]
    fn parses_run_value_with_separator() {
        let args = vec!["mul8.ax".to_string(), "--".to_string(), "5".to_string()];

        assert_eq!(parse_run_args(&args).unwrap().values, vec!["5"]);
    }

    #[test]
    fn parses_multiple_run_values_and_output() {
        let args = vec![
            "add.ax".to_string(),
            "--".to_string(),
            "5".to_string(),
            "7".to_string(),
            "-o".to_string(),
            "add.wasm".to_string(),
        ];

        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.values, vec!["5", "7"]);
        assert_eq!(parsed.output, Some(PathBuf::from("add.wasm")));
    }

    #[test]
    fn parses_zero_input_run() {
        let args = vec!["zero.ax".to_string(), "--".to_string()];

        assert!(parse_run_args(&args).unwrap().values.is_empty());
    }

    #[test]
    fn checks_need_lines_of_big_number_rules_at_64_bits() {
        let contract = axiom_parser::parse(
            "total(price, quantity) with big numbers\n  need price <= 1000000000000\n  need quantity <= 1000\n  always -> price * quantity\n",
        )
        .unwrap();
        assert!(check_requires(&contract, &[1_000_000_000_000, 3]).is_ok());
        // 2^32 + 1000000000000 would pass if the check cut values to 32 bits.
        assert!(check_requires(&contract, &[(1 << 32) + 1_000_000_000_000, 3]).is_err());
    }

    #[test]
    fn parses_signed_i32_input() {
        assert_eq!(
            parse_input_value("-1", &axiom_parser::Type::I32, false).unwrap(),
            u64::from(u32::MAX)
        );
        assert_eq!(
            display_result(&axiom_parser::Type::I32, u64::from(u32::MAX), false),
            "-1"
        );
        assert_eq!(
            parse_input_value("-1", &axiom_parser::Type::I32, true).unwrap(),
            u64::MAX
        );
        assert_eq!(
            display_result(&axiom_parser::Type::I32, u64::MAX, true),
            "-1"
        );
    }

    #[test]
    fn avoids_hidden_ax_output_name() {
        assert_eq!(
            default_output_path("editors/.ax"),
            PathBuf::from("editors/out.wasm")
        );
        assert_eq!(
            default_output_path("tests/legacy/basics/mul8.ax"),
            PathBuf::from("tests/legacy/basics/mul8.wasm")
        );
    }

    #[test]
    fn parses_build_report_and_timeout() {
        let args = vec![
            "mul8.ax".to_string(),
            "--report".to_string(),
            "build.json".to_string(),
            "--timeout-ms".to_string(),
            "250".to_string(),
            "--max-candidates".to_string(),
            "12".to_string(),
            "--max-memory-bytes".to_string(),
            "4096".to_string(),
        ];

        let parsed = parse_build_args(&args).unwrap();
        assert_eq!(parsed.report, Some(PathBuf::from("build.json")));
        assert_eq!(parsed.timeout, Some(Duration::from_millis(250)));
        assert_eq!(parsed.max_candidates, 12);
        assert_eq!(parsed.max_memory_bytes, 4096);
    }

    #[test]
    fn maps_state_errors_to_report_statuses_and_actions() {
        let error = "RESOURCE_LIMIT: synthesis reached the candidate limit (0/0)";

        assert_eq!(error_status(error, "contract"), "VALID");
        assert_eq!(error_status(error, "synthesis"), "RESOURCE_LIMIT");
        assert_eq!(error_status(error, "proof"), "null");
        assert!(next_action_for_status(error).contains("candidate limit"));
        assert_eq!(parse_candidate_count(error), Some(0));
        assert_eq!(parse_resource_limit(error), Some(0));
        assert_eq!(
            parse_counterexample("NO_CANDIDATE: last counterexample: [7, 4294967295]"),
            Some(vec![7, u32::MAX])
        );
    }

    #[test]
    fn artifact_fingerprint_is_stable_and_content_sensitive() {
        assert_eq!(stable_hash(b"artifact"), stable_hash(b"artifact"));
        assert_ne!(stable_hash(b"artifact"), stable_hash(b"different"));
    }

    #[test]
    fn success_and_failure_reports_share_the_v4_artifact_schema() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-report-schema-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let success_path = root.join("success.json");
        let failure_path = root.join("failure.json");
        let fields = [
            "contract",
            "candidate",
            "semantics_version",
            "synthesis_bounds",
            "candidate_count",
            "timed_out",
            "resource_status",
            "resource_limit",
            "counterexample",
            "solver_result",
            "proof_result",
            "verification_artifact_hash",
            "wasm_hash",
        ];
        let success = ReportArtifact {
            command: "build".to_string(),
            source: "success.ax".to_string(),
            contract: Some("valid".to_string()),
            contract_check: Some("VALID".to_string()),
            synthesis_result: Some("FOUND".to_string()),
            proof_result: Some("VERIFIED".to_string()),
            solver_result: Some("UNSAT".to_string()),
            diagnostic: None,
            reason: "verified".to_string(),
            next_action: "run".to_string(),
            candidate: Some("Arg(0)".to_string()),
            verified: true,
            timeout_ms: None,
            timed_out: false,
            max_candidates: 50000,
            max_memory_bytes: 1024,
            candidate_count: Some(1),
            resource_status: None,
            resource_limit: None,
            counterexample: None,
            verification_artifact_hash: None,
            wasm_hash: Some("fnv1a64:abc".to_string()),
            output: Some("valid.wasm".to_string()),
            inputs: None,
            result: None,
        };
        let mut success = success;
        write_artifact(&success_path, &mut success, b"success source").unwrap();
        let success_json = fs::read_to_string(&success_path).unwrap();

        let mut failure = ReportArtifact {
            command: "build".to_string(),
            source: "failure.ax".to_string(),
            contract: Some("bounded".to_string()),
            contract_check: Some("VALID".to_string()),
            synthesis_result: Some("RESOURCE_LIMIT".to_string()),
            proof_result: None,
            solver_result: None,
            diagnostic: None,
            reason: "resource limit".to_string(),
            next_action: "retry".to_string(),
            candidate: None,
            verified: false,
            timeout_ms: Some(10),
            timed_out: false,
            max_candidates: 100,
            max_memory_bytes: 1024,
            candidate_count: Some(0),
            resource_status: Some("RESOURCE_LIMIT".to_string()),
            resource_limit: Some(100),
            counterexample: None,
            verification_artifact_hash: None,
            wasm_hash: None,
            output: None,
            inputs: None,
            result: None,
        };
        write_artifact(&failure_path, &mut failure, b"failure source").unwrap();
        let failure_json = fs::read_to_string(&failure_path).unwrap();

        for field in fields {
            assert!(success_json.contains(&format!("\"{field}\":")));
            assert!(failure_json.contains(&format!("\"{field}\":")));
        }
        let top_level_fields = |json: &str| {
            json.lines()
                .filter_map(|line| {
                    let line = line.strip_prefix("  \"")?;
                    Some(line.split_once('\"')?.0.to_string())
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            top_level_fields(&success_json),
            top_level_fields(&failure_json)
        );
        assert!(success_json.contains("\"verified\": true"));
        assert!(success_json.contains("\"verification_artifact_hash\": \"fnv1a64:"));
        assert!(success_json.contains("\"wasm_hash\": \"fnv1a64:abc\""));
        assert!(failure_json.contains("\"verified\": false"));
        assert!(failure_json.contains("\"verification_artifact_hash\": \"fnv1a64:"));
        assert!(failure_json.contains("\"candidate\": null"));
        assert!(failure_json.contains("\"wasm_hash\": null"));
        assert!(!success_json.contains("proof_hash"));
        assert!(!failure_json.contains("proof_hash"));

        fs::remove_dir_all(root).unwrap();
    }
}
