//! Non-test code in every workspace crate handles errors one way; see
//! `docs/error-handling.md`. This test fails on the shapes that pattern
//! replaces, and each failure names the replacement.

use std::path::{Path, PathBuf};

/// (what is found, why it is refused and what to write instead)
const REFUSED: &[(&str, &str)] = &[
    (
        ".unwrap()",
        "return the error with `?`, or for a case that cannot happen write `.expect(\"why it cannot happen\")`",
    ),
    (
        "unreachable!()",
        "say why the case cannot happen: `unreachable!(\"why\")`",
    ),
    ("panic!()", "say which invariant broke: `panic!(\"why\")`"),
    ("todo!(", "finish the code or return an `Err` message"),
    (
        "unimplemented!(",
        "finish the code or return an `Err` message",
    ),
    ("dbg!(", "remove the debug print"),
    (
        "process::exit",
        "return `Err(message)`; only `main` in axiom-cli prints it and sets the exit code",
    ),
    (
        "dyn Error",
        "return `Result<T, String>` with the user-facing message, or a crate enum if callers match on it",
    ),
    (
        "dyn std::error::Error",
        "return `Result<T, String>` with the user-facing message, or a crate enum if callers match on it",
    ),
    (
        "anyhow",
        "return `Result<T, String>` with the user-facing message",
    ),
    (
        "thiserror",
        "write the enum's `Display` by hand, as axiom-application does",
    ),
    (
        ", ()>",
        "`Result<T, ()>` carries no message: return an `Option`, or `Result<T, String>`",
    ),
    (
        ", Cow<'static, str>>",
        "return `Result<T, String>`, or a `Copy` enum with `Display` where the error path must not allocate",
    ),
];

/// Files that may print to stderr: the CLI's `main`, and the dev server,
/// which logs a failed rebuild or connection and keeps serving.
const MAY_PRINT_ERRORS: &[&str] = &["axiom-cli/src/main.rs", "axiom-cli/src/web.rs"];

/// Error crates the pattern does not use.
const REFUSED_DEPENDENCIES: &[&str] = &["anyhow", "thiserror", "eyre", "color-eyre", "snafu"];

#[test]
fn non_test_code_follows_the_error_pattern() {
    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut failures = Vec::new();
    for dir in subdirectories(crates_dir) {
        let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap_or_default();
        for line in manifest.lines() {
            let name = line.split('=').next().unwrap_or_default().trim();
            if REFUSED_DEPENDENCIES.contains(&name) {
                failures.push(format!(
                    "{}/Cargo.toml: depends on {name}; see docs/error-handling.md",
                    dir.display()
                ));
            }
        }
        let mut files = Vec::new();
        rust_files(&dir.join("src"), &mut files);
        let test_files = test_module_files(&files);
        for file in files.iter().filter(|f| !test_files.contains(f)) {
            let source = std::fs::read_to_string(file).unwrap();
            let relative = file.strip_prefix(crates_dir).unwrap().to_string_lossy();
            for (number, line) in non_test_lines(&source) {
                let code = line.trim_start();
                if code.starts_with("//") {
                    continue;
                }
                for (found, instead) in REFUSED {
                    if code.contains(found) {
                        failures.push(format!("{relative}:{number}: `{found}`: {instead}"));
                    }
                }
                if (code.contains("eprintln!") || code.contains("eprint!"))
                    && !MAY_PRINT_ERRORS.contains(&relative.as_ref())
                {
                    failures.push(format!(
                        "{relative}:{number}: prints to stderr: return `Err(message)` and let `main` print it"
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "error handling outside the pattern in docs/error-handling.md:\n{}",
        failures.join("\n")
    );
}

fn subdirectories(dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join("Cargo.toml").is_file())
        .collect();
    dirs.sort();
    dirs
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Files of modules declared as `#[cfg(test)] mod name;`, and everything below them.
fn test_module_files(files: &[PathBuf]) -> Vec<PathBuf> {
    let mut modules = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(file).unwrap();
        let lines: Vec<&str> = source.lines().collect();
        for pair in lines.windows(2) {
            let Some(name) = pair[1]
                .trim()
                .trim_start_matches("pub ")
                .strip_prefix("mod ")
                .and_then(|rest| rest.strip_suffix(';'))
            else {
                continue;
            };
            if pair[0].trim() != "#[cfg(test)]" {
                continue;
            }
            let stem = file.file_stem().unwrap();
            let parent = if ["lib", "main", "mod"].iter().any(|s| *s == stem) {
                file.parent().unwrap().to_path_buf()
            } else {
                file.with_extension("")
            };
            modules.push(parent.join(name));
        }
    }
    files
        .iter()
        .filter(|file| {
            modules
                .iter()
                .any(|m| file.with_extension("") == *m || file.starts_with(m))
        })
        .cloned()
        .collect()
}

/// The lines outside `#[cfg(test)]` items, numbered from 1. A top-level
/// `#[cfg(test)] mod name {` runs to the end of the file.
fn non_test_lines(source: &str) -> Vec<(usize, &str)> {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if line.trim() != "#[cfg(test)]" {
            out.push((index + 1, line));
            index += 1;
            continue;
        }
        let next = lines.get(index + 1).copied().unwrap_or_default();
        if line.starts_with('#') && next.starts_with("mod ") && next.ends_with('{') {
            break;
        }
        // Skip the item: to its `;`, or until its braces close.
        index += 1;
        let mut depth = 0i32;
        let mut opened = false;
        while index < lines.len() {
            let text = lines[index];
            depth += text.matches('{').count() as i32 - text.matches('}').count() as i32;
            opened |= text.contains('{');
            index += 1;
            if (opened && depth <= 0) || (!opened && text.trim_end().ends_with(';')) {
                break;
            }
        }
    }
    out
}

#[test]
fn the_check_sees_refused_shapes_and_skips_test_code() {
    let source = "fn a() { x.unwrap(); }\n#[cfg(test)]\nfn helper() {\n    y.unwrap();\n}\nfn b() {}\n#[cfg(test)]\nmod tests {\n    fn c() { z.unwrap(); }\n}\n";
    let kept: Vec<usize> = non_test_lines(source).iter().map(|(n, _)| *n).collect();
    assert_eq!(kept, [1, 6]);
}
