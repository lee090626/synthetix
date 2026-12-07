//! `axiom init`: a rules folder set up for the app's own language, whose
//! build never touches the app's files.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn axiom(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_axiom"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run axiom")
}

fn app(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("axiom-init-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for (file, contents) in files {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    dir
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn js_app_gets_js_rules_and_keeps_its_own_dist() {
    let dir = app(
        "js",
        &[
            ("package.json", "{}"),
            ("dist/index.html", "the app's own page"),
        ],
    );

    let init = axiom(&dir, &["init"]);
    assert!(init.status.success(), "{init:?}");
    let text = stdout(&init);
    assert!(
        text.contains("JavaScript/TypeScript (from package.json)"),
        "{text}"
    );
    assert!(
        text.contains("from \"./rules/dist/contracts.js\""),
        "{text}"
    );

    // `emit = "js"` in the folder's settings: a plain build writes the library.
    let build = axiom(&dir.join("rules"), &["build"]);
    assert!(build.status.success(), "{build:?}");
    assert!(dir.join("rules/dist/contracts.js").exists());
    assert!(dir.join("rules/dist/contracts.d.ts").exists());
    assert_eq!(
        fs::read_to_string(dir.join("dist/index.html")).unwrap(),
        "the app's own page"
    );

    let again = axiom(&dir, &["init"]);
    assert!(!again.status.success());
    assert!(stderr(&again).contains("not empty"), "{again:?}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn go_app_is_told_its_own_module_path() {
    let dir = app("go", &[("go.mod", "module example.com/shop\n\ngo 1.22\n")]);
    let init = axiom(&dir, &["init", "pricing"]);
    assert!(init.status.success(), "{init:?}");
    let text = stdout(&init);
    assert!(
        text.contains("import contracts \"example.com/shop/pricing/dist\""),
        "{text}"
    );
    assert!(text.contains("cd pricing && axiom build"), "{text}");
    let config = fs::read_to_string(dir.join("pricing/synthetix.toml")).unwrap();
    assert!(config.contains("emit = \"go\""), "{config}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn two_languages_ask_for_a_choice_and_emit_decides() {
    let dir = app("mixed", &[("go.mod", ""), ("pyproject.toml", "")]);
    let init = axiom(&dir, &["init"]);
    assert!(!init.status.success());
    let error = stderr(&init);
    assert!(error.contains("pyproject.toml (python)"), "{error}");
    assert!(error.contains("go.mod (go)"), "{error}");
    assert!(!dir.join("rules").exists());

    let chosen = axiom(&dir, &["init", "--emit", "python"]);
    assert!(chosen.status.success(), "{chosen:?}");
    assert!(stdout(&chosen).contains("Python (from --emit)"));
    let config = fs::read_to_string(dir.join("rules/synthetix.toml")).unwrap();
    assert!(config.contains("emit = \"python\""), "{config}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unknown_app_and_unsafe_folders_are_refused() {
    let dir = app("none", &[]);
    let init = axiom(&dir, &["init"]);
    assert!(!init.status.success());
    assert!(
        stderr(&init).contains("--emit js|rust|python|go"),
        "{init:?}"
    );

    for folder in [
        "../outside",
        "/tmp/x",
        ".",
        "..",
        ".hidden",
        "a/b",
        "a\"b",
        "a b",
        "",
    ] {
        let out = axiom(&dir, &["init", folder, "--emit", "js"]);
        assert!(!out.status.success(), "{folder}: {out:?}");
        assert!(stderr(&out).contains("plain name"), "{folder}: {out:?}");
    }
    assert!(!dir.parent().unwrap().join("outside").exists());

    #[cfg(unix)]
    {
        let outside = app("linked-target", &[]);
        std::os::unix::fs::symlink(&outside, dir.join("rules")).unwrap();
        let linked = axiom(&dir, &["init", "--emit", "js"]);
        assert!(!linked.status.success(), "{linked:?}");
        assert!(stderr(&linked).contains("is a link"), "{linked:?}");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        fs::remove_dir_all(&outside).unwrap();
    }

    let bad = axiom(&dir, &["init", "--emit", "cobol"]);
    assert!(!bad.status.success());
    assert!(stderr(&bad).contains("unknown emit target"), "{bad:?}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unknown_emit_setting_names_the_settings_file() {
    let dir = app(
        "badsetting",
        &[
            (
                "synthetix.toml",
                "[project]\nentry = \"rules.ax\"\nemit = \"cobol\"\n",
            ),
            (
                "rules.ax",
                "double(x)\n  need x <= 1000\n  always -> x * 2\n",
            ),
        ],
    );
    let build = axiom(&dir, &["build"]);
    assert!(!build.status.success());
    let error = stderr(&build);
    assert!(error.contains("synthetix.toml"), "{error}");
    assert!(error.contains("unknown emit setting \"cobol\""), "{error}");
    fs::remove_dir_all(&dir).unwrap();
}
