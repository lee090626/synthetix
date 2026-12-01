//! `axiom run <project> --action <button>` (issue #225, M6): runs one page
//! action without a browser. The project is built into `.synthetix/run`, then
//! the generated runtime runs under Node.js, the same code the browser runs.
//! Rules run through their verified WASM. Effects are answered by the
//! `--adapter` file, which is the user's own host code and is not verified;
//! its answers are checked against the declared type, as in the browser.
//!
//! Arguments reach Node as argv entries, never as code, so a label or value
//! cannot change the driver script. Saved values are not read or written: each
//! run starts from the declared values.

use std::{
    collections::hash_map::DefaultHasher,
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, UNIX_EPOCH},
};

/// Written into `.synthetix/run` after a build: the key of the sources, the
/// compiler and the settings that built it. A run with the same key reuses the
/// bundle instead of verifying every rule again.
const BUILD_KEY: &str = "build.key";

/// The driver: a DOM stub, the generated page, then one click.
const DRIVER: &str = r#"
const fs = require('node:fs');
const vm = require('node:vm');
const [action, adapter, waitText, ...sets] = process.argv.slice(1);
const waitMs = Number(waitText);
const bytes = fs.readFileSync(process.env.AXIOM_WASM);
class Element {
  constructor(tagName) { this.tagName = tagName; this.children = []; this.listeners = {}; this.dataset = {}; this.hidden = true; this.textContent = ''; }
  append(...items) { this.children.push(...items); }
  replaceChildren() { this.children = []; }
  addEventListener(name, callback) { this.listeners[name] = callback; }
}
const root = new Element('main');
const errorBox = new Element('div');
global.window = {};
global.location = { reload() {} };
global.localStorage = { getItem() { return null; }, setItem() {} };
global.document = {
  querySelector(selector) { return selector === '#app' ? root : errorBox; },
  createElement(tagName) { return new Element(tagName); },
};
global.setInterval = () => 0;
global.fetch = async (url) => url === './app.wasm'
  ? { ok: true, arrayBuffer: async () => bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) }
  : { ok: false, text: async () => '' };
vm.runInThisContext(fs.readFileSync(process.env.AXIOM_JS, 'utf8'));
const fail = (message) => { process.stderr.write(`${message}\n`); process.exit(1); };
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const findButton = (node, label) => {
  if (node.tagName === 'button' && node.textContent === label) return node;
  for (const child of node.children) {
    const found = findButton(child, label);
    if (found) return found;
  }
  return null;
};
const findAction = (elements, label) => {
  for (const element of elements ?? []) {
    if ((element.kind === 'button' || element.kind === 'reducer') && element.label === label) return element;
    const nested = findAction(element.elements, label);
    if (nested) return nested;
  }
  return null;
};
const report = (synthetix, transition) => {
  if (transition) process.stdout.write(`transition: ${transition.status}\n`);
  const effect = synthetix.lastEffect;
  if (effect) process.stdout.write(`effect: ${effect.status} ${effect.name}\n`);
  process.stdout.write(`state: ${JSON.stringify(synthetix.state)}\n`);
  process.exit(0);
};
(async () => {
  try {
    await window.synthetixReady;
  } catch (error) {
    fail(`page did not start: ${error.message}`);
  }
  const synthetix = window.synthetix;
  if (adapter) {
    try {
      synthetix.registerEffectAdapter(require(adapter));
    } catch (error) {
      fail(`effect adapter: ${error.message}`);
    }
  }
  for (const pair of sets) {
    const split = pair.indexOf('=');
    const name = pair.slice(0, split);
    const text = pair.slice(split + 1);
    const declared = __page.states.find((state) => state.name === name);
    if (!declared) fail(`no state named ${name}`);
    if (declared.type === 'bool' && text !== 'true' && text !== 'false') fail(`${name} takes true or false`);
    try {
      synthetix.state[name] = parseInputValue({ value: text, checked: text === 'true' }, declared.type, decimalsOf(name));
    } catch (error) {
      fail(`${name}: ${error.message}`);
    }
  }
  const element = findAction(__page.elements, action);
  if (!element) fail(`no button named ${action}`);
  const effectful = element.kind === 'button'
    ? Object.hasOwn(__externs, element.function)
    : element.updates.some((update) => Object.hasOwn(__externs, update.function));
  const before = synthetix.lastTransition;
  const button = findButton(root, action);
  if (!button) fail(`button ${action} is not rendered`);
  button.listeners.click();
  if (!effectful) {
    if (synthetix.lastError) fail(synthetix.lastError.message);
    report(synthetix, null);
  }
  const deadline = Date.now() + waitMs;
  while (synthetix.lastTransition === before && Date.now() < deadline) await sleep(5);
  const transition = synthetix.lastTransition;
  if (transition === before) fail(`no answer from the effect within ${waitMs} ms`);
  if (transition.status !== 'APPLIED') {
    fail(`${transition.status}: ${transition.error?.message ?? 'the effect was cancelled before it answered'}`);
  }
  report(synthetix, transition);
})().catch((error) => { console.error(error); process.exit(1); });
"#;

/// Builds `config` into `output`, unless `output` already holds a build with
/// the same key.
fn ensure_built(config: &Path, output: &Path) -> Result<(), String> {
    let key = build_key(config)?;
    let marker = output.join(BUILD_KEY);
    if cached_build_is_current(output, &key) {
        return Ok(());
    }
    // Removed first: a failed build must not leave a key that matches its old files.
    let _ = fs::remove_file(&marker);
    crate::web::build_with_options(config, output, None, false)?;
    fs::write(&marker, key).map_err(|error| format!("cannot write {}: {error}", marker.display()))
}

/// Whether `output` holds a build made from `key` whose bundle files are all
/// still there. Removing any of them makes the build stale.
fn cached_build_is_current(output: &Path, key: &str) -> bool {
    fs::read_to_string(output.join(BUILD_KEY)).is_ok_and(|saved| saved == key)
        && output.join("app.js").is_file()
        && output.join("app.wasm").is_file()
}

/// A hash of the compiler binary, the semantics version, the config file and
/// every module's source. Only a change to one of these can change the build.
fn build_key(config: &Path) -> Result<String, String> {
    let project = axiom_project::load(config)?;
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let meta =
        fs::metadata(&exe).map_err(|error| format!("cannot read {}: {error}", exe.display()))?;
    let mut sources: Vec<(&Path, &[u8])> = project
        .source_contents
        .iter()
        .map(|(path, text)| (path.as_path(), text.as_ref()))
        .collect();
    sources.sort_by(|a, b| a.0.cmp(b.0));
    let config_bytes =
        fs::read(config).map_err(|error| format!("cannot read {}: {error}", config.display()))?;
    // The parser also reads this variable, so a build made with it must not be
    // reused without it.
    let legacy = std::env::var("AXIOM_LEGACY_SYNTAX").ok();
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    Ok(hash_build_inputs(
        meta.len(),
        modified,
        &sources,
        &config_bytes,
        legacy.as_deref(),
    ))
}

/// The build key of already-read inputs. `exe_len` and `exe_modified` stand in
/// for the compiler binary: a rebuilt compiler may verify differently.
fn hash_build_inputs(
    exe_len: u64,
    exe_modified: Option<Duration>,
    sources: &[(&Path, &[u8])],
    config: &[u8],
    legacy: Option<&str>,
) -> String {
    let mut hasher = DefaultHasher::new();
    exe_len.hash(&mut hasher);
    exe_modified.hash(&mut hasher);
    axiom_parser::VERIFIED_SEMANTICS_VERSION.hash(&mut hasher);
    legacy.hash(&mut hasher);
    for (path, text) in sources {
        path.hash(&mut hasher);
        text.hash(&mut hasher);
    }
    config.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

#[cfg(test)]
mod adversarial;

#[cfg(test)]
mod tests {
    use super::*;

    fn xorshift(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    /// One to three non-empty sources and a non-empty config, all random.
    fn random_inputs(state: &mut u64) -> (Vec<(PathBuf, Vec<u8>)>, Vec<u8>) {
        let count = 1 + xorshift(state) % 3;
        let sources = (0..count)
            .map(|index| {
                let length = 1 + xorshift(state) % 40;
                let text = (0..length).map(|_| xorshift(state) as u8).collect();
                (PathBuf::from(format!("module{index}.ax")), text)
            })
            .collect();
        let length = 1 + xorshift(state) % 40;
        let config = (0..length).map(|_| xorshift(state) as u8).collect();
        (sources, config)
    }

    fn key(sources: &[(PathBuf, Vec<u8>)], config: &[u8], legacy: Option<&str>) -> String {
        let mut refs: Vec<(&Path, &[u8])> = sources
            .iter()
            .map(|(path, text)| (path.as_path(), text.as_slice()))
            .collect();
        refs.sort_by(|a, b| a.0.cmp(b.0));
        hash_build_inputs(4096, Some(Duration::from_secs(7)), &refs, config, legacy)
    }

    /// Property: the key is a function of its inputs, and the legacy-syntax
    /// setting is one of them. Turning it on, off, or to another value gives a
    /// different key for the same sources and config.
    #[test]
    fn property_legacy_setting_changes_the_build_key() {
        let mut state = 0xD1B5_4A32_D192_ED03;
        for _ in 0..500 {
            let (sources, config) = random_inputs(&mut state);
            let off = key(&sources, &config, None);
            let on = key(&sources, &config, Some("1"));
            let other = key(&sources, &config, Some("0"));
            assert_eq!(off, key(&sources, &config, None));
            assert_ne!(off, on);
            assert_ne!(on, other);
            assert_ne!(off, other);
        }
    }

    /// Property: flipping one bit of any source byte or config byte changes the key.
    #[test]
    fn property_one_bit_change_in_any_input_changes_the_build_key() {
        let mut state = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..500 {
            let (mut sources, mut config) = random_inputs(&mut state);
            let before = key(&sources, &config, None);
            let total: usize =
                sources.iter().map(|(_, text)| text.len()).sum::<usize>() + config.len();
            let mut target = xorshift(&mut state) as usize % total;
            let mut flipped = false;
            for (_, text) in sources.iter_mut() {
                if target < text.len() {
                    text[target] ^= 1;
                    flipped = true;
                    break;
                }
                target -= text.len();
            }
            if !flipped {
                config[target] ^= 1;
            }
            assert_ne!(before, key(&sources, &config, None));
        }
    }

    /// Property: the cache is used exactly when the marker holds the same key
    /// and both bundle files exist. All twelve combinations are checked.
    #[test]
    fn property_cache_needs_matching_marker_and_both_bundle_files() {
        let dir =
            std::env::temp_dir().join(format!("synthetix-cache-property-{}", std::process::id()));
        for marker in [None, Some("stale"), Some("key")] {
            for js in [false, true] {
                for wasm in [false, true] {
                    let _ = fs::remove_dir_all(&dir);
                    fs::create_dir_all(&dir).unwrap();
                    if let Some(text) = marker {
                        fs::write(dir.join(BUILD_KEY), text).unwrap();
                    }
                    if js {
                        fs::write(dir.join("app.js"), "").unwrap();
                    }
                    if wasm {
                        fs::write(dir.join("app.wasm"), "").unwrap();
                    }
                    let expected = marker == Some("key") && js && wasm;
                    assert_eq!(
                        cached_build_is_current(&dir, "key"),
                        expected,
                        "marker={marker:?} app.js={js} app.wasm={wasm}"
                    );
                }
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}

/// Runs `args[0]` (a project folder) with the page options that follow.
pub fn run(args: &[String]) -> Result<(), String> {
    let project = PathBuf::from(&args[0]);
    let mut action = None;
    let mut adapter = None;
    let mut sets: Vec<&str> = Vec::new();
    let mut wait_ms: u64 = 5000;
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--action" => {
                action = Some(rest.next().ok_or("--action needs a button label")?.as_str());
            }
            "--set" => {
                let pair = rest.next().ok_or("--set needs name=value")?;
                match pair.split_once('=') {
                    Some((name, _)) if !name.is_empty() => sets.push(pair.as_str()),
                    _ => return Err(format!("--set expects name=value, got {pair}")),
                }
            }
            "--adapter" => {
                let path = rest.next().ok_or("--adapter needs a JavaScript file")?;
                adapter = Some(
                    fs::canonicalize(path)
                        .map_err(|error| format!("cannot read adapter {path}: {error}"))?,
                );
            }
            "--wait-ms" => {
                wait_ms = rest
                    .next()
                    .and_then(|text| text.parse().ok())
                    .filter(|ms| (1..=60_000).contains(ms))
                    .ok_or("--wait-ms takes a number from 1 to 60000")?;
            }
            other => return Err(format!("unknown option for a page run: {other}")),
        }
    }
    let action = action.ok_or("a page run needs --action <button label>")?;
    let config = project.join("synthetix.toml");
    if !config.is_file() {
        return Err(format!("no synthetix.toml in {}", project.display()));
    }
    let output = project.join(".synthetix").join("run");
    ensure_built(&config, &output)?;

    let mut node = Command::new("node");
    node.arg("-e")
        .arg(DRIVER)
        .arg("--")
        .arg(action)
        .arg(adapter.as_deref().unwrap_or(Path::new("")))
        .arg(wait_ms.to_string())
        .args(&sets)
        .env("AXIOM_JS", output.join("app.js"))
        .env("AXIOM_WASM", output.join("app.wasm"));
    let result = node
        .output()
        .map_err(|error| format!("a page run needs Node.js on PATH: {error}"))?;
    print!("{}", String::from_utf8_lossy(&result.stdout));
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).trim().to_string());
    }
    Ok(())
}
