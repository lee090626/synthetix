//! Adversarial fuzzing of the page-run build cache.
//!
//! Oracle, written from the rule and not from the hashing code:
//! - the key is a function of its inputs: equal inputs give equal keys;
//! - any change to one input gives another key: the compiler binary's size or
//!   time, the legacy-syntax setting, any byte of any source or the config, the
//!   set of sources, and bytes moved across the boundary between two sources;
//! - the cache is used only when the marker holds exactly the current key and
//!   both bundle files exist.
//!
//! Run for a wall-clock budget (default 60 seconds):
//! `SYNTHETIX_FUZZ_SECS=60 cargo test -p axiom-cli fuzz_build_cache -- --ignored --nocapture`

use super::*;
use std::time::{Duration as StdDuration, Instant};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn byte(&mut self) -> u8 {
        self.next() as u8
    }
}

#[derive(Clone)]
struct Inputs {
    exe_len: u64,
    exe_modified: Option<StdDuration>,
    /// Sorted by path, as `build_key` gives them.
    sources: Vec<(PathBuf, Vec<u8>)>,
    config: Vec<u8>,
    legacy: Option<String>,
}

impl Inputs {
    fn random(rng: &mut Rng) -> Inputs {
        let count = 1 + rng.below(3);
        let mut sources: Vec<(PathBuf, Vec<u8>)> = (0..count)
            .map(|index| {
                let folder = ["", "sub/", "a b/", "é/"][rng.below(4)];
                let length = 1 + rng.below(40);
                let text = (0..length).map(|_| rng.byte()).collect();
                (PathBuf::from(format!("{folder}module{index}.ax")), text)
            })
            .collect();
        sources.sort_by(|a, b| a.0.cmp(&b.0));
        let config = (0..1 + rng.below(40)).map(|_| rng.byte()).collect();
        Inputs {
            exe_len: rng.next() % 100_000,
            exe_modified: (rng.below(2) == 0)
                .then(|| StdDuration::from_nanos(rng.next() % 1_000_000_000)),
            sources,
            config,
            legacy: [None, Some(""), Some("0"), Some("1")][rng.below(4)].map(String::from),
        }
    }

    fn key(&self) -> String {
        let refs: Vec<(&Path, &[u8])> = self
            .sources
            .iter()
            .map(|(path, text)| (path.as_path(), text.as_slice()))
            .collect();
        hash_build_inputs(
            self.exe_len,
            self.exe_modified,
            &refs,
            &self.config,
            self.legacy.as_deref(),
        )
    }

    /// One change to one input, chosen at random. Every change must change the key.
    fn mutate(&self, rng: &mut Rng) -> Inputs {
        let mut next = self.clone();
        match rng.below(10) {
            0 => next.exe_len = next.exe_len.wrapping_add(1),
            1 => {
                next.exe_modified = match next.exe_modified {
                    None => Some(StdDuration::from_secs(1)),
                    Some(time) => Some(time + StdDuration::from_nanos(1)),
                }
            }
            2 => {
                next.legacy = match next.legacy.as_deref() {
                    None => Some("1".to_string()),
                    Some("1") => Some("0".to_string()),
                    _ => None,
                }
            }
            3 => {
                let index = rng.below(next.sources.len());
                let text = &mut next.sources[index].1;
                if !text.is_empty() {
                    let at = rng.below(text.len());
                    text[at] ^= 1 << rng.below(8);
                }
            }
            4 => {
                let at = rng.below(next.config.len());
                next.config[at] ^= 1 << rng.below(8);
            }
            5 => {
                let index = rng.below(next.sources.len());
                next.sources[index].1.push(rng.byte());
            }
            6 => {
                // Move the last byte of one source into the start of the next:
                // the concatenated bytes stay the same, only the boundary moves.
                if next.sources.len() > 1 {
                    let index = rng.below(next.sources.len() - 1);
                    if let Some(byte) = next.sources[index].1.pop() {
                        next.sources[index + 1].1.insert(0, byte);
                    }
                }
            }
            7 => {
                let index = rng.below(next.sources.len());
                next.sources[index].0.push("x");
            }
            8 => next
                .sources
                .push((PathBuf::from("zz.ax"), vec![rng.byte()])),
            _ => {
                if next.sources.len() > 1 {
                    next.sources.pop();
                }
            }
        }
        next
    }
}

/// The marker must equal the key exactly, so near misses must not match.
fn near_misses(key: &str, rng: &mut Rng) -> Vec<String> {
    let mut variants = vec![
        format!("{key}\n"),
        format!(" {key}"),
        key.to_uppercase(),
        String::new(),
        key[..key.len() - 1].to_string(),
    ];
    let mut bytes = key.as_bytes().to_vec();
    let at = rng.below(bytes.len());
    bytes[at] = if bytes[at] == b'0' { b'1' } else { b'0' };
    variants.push(String::from_utf8(bytes).unwrap());
    // An all-digit key is its own uppercase form, which is not a near miss.
    variants.retain(|variant| variant != key);
    variants
}

#[test]
#[ignore = "fuzzing: run with --ignored; SYNTHETIX_FUZZ_SECS sets the budget"]
fn fuzz_build_cache() {
    let seconds: u64 = std::env::var("SYNTHETIX_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(60);
    let deadline = Instant::now() + StdDuration::from_secs(seconds);
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    let dir = std::env::temp_dir().join(format!("synthetix-fuzz-cache-{}", std::process::id()));
    let (mut keys, mut changes, mut markers) = (0u64, 0u64, 0u64);
    while Instant::now() < deadline {
        let base = Inputs::random(&mut rng);
        let key = base.key();
        assert_eq!(key, base.clone().key(), "same inputs gave another key");
        keys += 1;

        let changed = base.mutate(&mut rng);
        if changed.sources.len() == base.sources.len()
            && changed.sources == base.sources
            && changed.config == base.config
            && changed.legacy == base.legacy
            && changed.exe_len == base.exe_len
            && changed.exe_modified == base.exe_modified
        {
            // The mutation was a no-op (for example an empty source had no byte to
            // flip); nothing to check.
            continue;
        }
        assert_ne!(
            changed.key(),
            key,
            "a changed input kept the key: base {base:?}, changed {changed:?}",
            base = base.sources,
            changed = changed.sources
        );
        changes += 1;

        // Cache: only the exact key with both bundle files is used.
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("app.js"), "").unwrap();
        fs::write(dir.join("app.wasm"), "").unwrap();
        fs::write(dir.join(BUILD_KEY), &key).unwrap();
        assert!(
            cached_build_is_current(&dir, &key),
            "exact key was not reused"
        );
        for variant in near_misses(&key, &mut rng) {
            fs::write(dir.join(BUILD_KEY), &variant).unwrap();
            assert!(
                !cached_build_is_current(&dir, &key),
                "marker {variant:?} was reused for key {key}"
            );
            markers += 1;
        }
    }
    let _ = fs::remove_dir_all(&dir);
    eprintln!(
        "fuzz_build_cache: {keys} key pairs, {changes} changed inputs, {markers} near-miss markers, no counterexample"
    );
}
