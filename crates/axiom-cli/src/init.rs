//! `axiom init`: adds a rules folder to the app in the current directory,
//! set up for that app's language, and says how to import the proven rules
//! from there.
//!
//! The rules get their own folder because a project build owns its `dist/`
//! and clears it when a proof fails: at the app's root that would be the
//! app's own build output.

use std::{fs, io::Write as _, path::Path};

use crate::web;

const DEFAULT_FOLDER: &str = "rules";

/// Starter rules: two small proven rules with no page, from `examples/split-bill`.
const STARTER_RULES: &str = include_str!("../../../examples/split-bill/split.ax");

/// Files that name an app's language, in the order they are reported.
const MARKERS: &[(&str, &str)] = &[
    ("package.json", "js"),
    ("Cargo.toml", "rust"),
    ("pyproject.toml", "python"),
    ("setup.py", "python"),
    ("requirements.txt", "python"),
    ("go.mod", "go"),
];

pub fn init_command(args: &[String]) -> Result<(), String> {
    let mut emit = None;
    let mut folder = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--emit" if emit.is_none() => {
                let name = rest
                    .next()
                    .ok_or_else(|| "--emit needs a language: js, rust, python or go".to_string())?;
                emit = Some(web::emit_named(name)?.name);
            }
            flag if flag.starts_with('-') => return Err(format!("unknown init option: {flag}")),
            name if folder.is_none() => folder = Some(name),
            _ => return Err("init expects at most one folder name".to_string()),
        }
    }
    let folder = folder.unwrap_or(DEFAULT_FOLDER);
    check_folder_name(folder)?;

    let app = std::env::current_dir().map_err(|error| error.to_string())?;
    let (emit, reason) = match emit {
        Some(emit) => (emit, "--emit".to_string()),
        None => detect(&app)?,
    };

    let root = app.join(folder);
    // A link named like the folder would carry the files out of the app.
    if fs::symlink_metadata(&root).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(format!(
            "{folder} is a link; init writes only into a real folder of this app"
        ));
    }
    if root.exists()
        && fs::read_dir(&root)
            .map_err(|error| format!("cannot read {folder}: {error}"))?
            .next()
            .is_some()
    {
        return Err(format!(
            "{folder} already exists and is not empty; choose another name: axiom init <folder>"
        ));
    }
    fs::create_dir_all(&root).map_err(|error| format!("cannot create {folder}: {error}"))?;
    let config = format!(
        "[project]\nentry = \"rules.ax\"\nemit = \"{emit}\"  # from {reason}; `axiom build --emit <language>` overrides it\n"
    );
    for (name, contents) in [
        ("synthetix.toml", config.as_str()),
        ("rules.ax", STARTER_RULES),
    ] {
        // `create_new`: never follow or replace a file that appeared meanwhile.
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(root.join(name))
            .and_then(|mut file| file.write_all(contents.as_bytes()))
            .map_err(|error| format!("cannot write {folder}/{name}: {error}"))?;
    }

    println!("created: {folder}/rules.ax, {folder}/synthetix.toml");
    println!("language: {} (from {reason})", language_name(emit));
    println!("next: cd {folder} && axiom build");
    println!("then, from your app:");
    for line in usage(emit, folder, &app) {
        println!("  {line}");
    }
    Ok(())
}

/// One plain folder name inside the app (letters, digits, `_`, `-`), so init
/// never writes elsewhere and the printed import lines stay valid.
fn check_folder_name(folder: &str) -> Result<(), String> {
    let plain = folder
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric())
        && folder
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if plain {
        Ok(())
    } else {
        Err(format!(
            "folder must be a plain name inside this app (letters, digits, _ and -), such as `rules`: {:?}",
            folder
        ))
    }
}

/// The app's language from the files at its root, and which file said so.
fn detect(app: &Path) -> Result<(&'static str, String), String> {
    let found: Vec<(&str, &str)> = MARKERS
        .iter()
        .copied()
        .filter(|(file, _)| app.join(file).is_file())
        .collect();
    let mut languages: Vec<&str> = found.iter().map(|(_, emit)| *emit).collect();
    languages.dedup();
    match languages.as_slice() {
        [emit] => Ok((emit, found[0].0.to_string())),
        [] => Err(format!(
            "cannot tell this app's language: none of {} is here; choose one: axiom init --emit js|rust|python|go",
            MARKERS
                .iter()
                .map(|(file, _)| *file)
                .collect::<Vec<_>>()
                .join(", ")
        )),
        _ => Err(format!(
            "this folder has more than one language: {}; choose one: axiom init --emit <language>",
            found
                .iter()
                .map(|(file, emit)| format!("{file} ({emit})"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn language_name(emit: &str) -> &'static str {
    match emit {
        "js" => "JavaScript/TypeScript",
        "rust" => "Rust",
        "python" => "Python",
        "go" => "Go",
        _ => "unknown",
    }
}

/// How the app imports and calls the starter rules, in its own language.
fn usage(emit: &str, folder: &str, app: &Path) -> Vec<String> {
    match emit {
        "js" => vec![
            format!("import {{ per_person, leftover }} from \"./{folder}/dist/contracts.js\";"),
            "per_person(10001, 3); // 3400".to_string(),
        ],
        "rust" => vec![
            format!(
                "#[path = \"../{folder}/dist/contracts.rs\"] mod contracts; // in src/main.rs or src/lib.rs"
            ),
            "contracts::per_person(10001, 3)?; // 3400".to_string(),
        ],
        "python" => vec![
            format!("import sys; sys.path.insert(0, \"{folder}/dist\")"),
            "import contracts".to_string(),
            "contracts.per_person(10001, 3)  # 3400".to_string(),
        ],
        "go" => vec![
            format!("import contracts \"{}/{folder}/dist\"", go_module(app)),
            "contracts.PerPerson(10001, 3) // 3400, nil".to_string(),
        ],
        _ => Vec::new(),
    }
}

/// The `module` path from `go.mod`, or a placeholder when there is none.
fn go_module(app: &Path) -> String {
    // Only a small regular file: a go.mod linked to a device must not hang init.
    let path = app.join("go.mod");
    fs::metadata(&path)
        .ok()
        .filter(|meta| meta.is_file() && meta.len() <= 64 * 1024)
        .and_then(|_| fs::read_to_string(&path).ok())
        .and_then(|text| {
            text.lines().find_map(|line| {
                let mut words = line.split_whitespace();
                if words.next() != Some("module") {
                    return None;
                }
                let path = words.next()?.trim_matches('"');
                path.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "./-_~".contains(c))
                    .then(|| path.to_string())
                    .filter(|path| !path.is_empty())
            })
        })
        .unwrap_or_else(|| "<your module>".to_string())
}
