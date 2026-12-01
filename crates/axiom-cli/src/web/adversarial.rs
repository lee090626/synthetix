//! Adversarial fuzzing of the dev server's request checks.
//!
//! The oracle is a model written from the spec in this file, not from
//! `is_local_host` or `is_plain_relative_path`:
//!
//! - a Host is local when it is `localhost` or `127.0.0.1`, optionally followed
//!   by `:` and digits, or `[::1]`, optionally followed by `:` and digits
//!   (letters in any case);
//! - a path is refused when it starts with `/` or has a part that is `.` or `..`;
//! - a served file is always a file inside the output folder.
//!
//! Run for a wall-clock budget (default 60 seconds):
//! `SYNTHETIX_FUZZ_SECS=60 cargo test -p axiom-cli fuzz_dev_server -- --ignored --nocapture`

use super::*;
use std::io::{Read, Write};
use std::time::{Duration, Instant};
use std::{fs, path::PathBuf};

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

    fn pick(&mut self, items: &[&'static str]) -> &'static str {
        items[self.below(items.len())]
    }
}

/// Host fragments: valid forms, near misses, and separators an attacker would try.
const HOST_PARTS: &[&str] = &[
    "localhost",
    "LOCALHOST",
    "LocalHost",
    "127.0.0.1",
    "127.0.0.2",
    "127.0.0.01",
    "::1",
    "[::1]",
    "[::1",
    "::1]",
    "[",
    "]",
    "[localhost]",
    "[127.0.0.1]",
    ":",
    "::",
    ":5173",
    ":0",
    ":65536",
    ":abc",
    ":",
    "1",
    "0",
    ".",
    "..",
    "localhost.",
    "localhost.attacker.example",
    "attacker.example",
    "%",
    "é",
    " ",
    "\t",
];

/// Path fragments: plain names, traversal forms, and encoded or drive-like ones.
/// No whitespace, because the request line is split on it.
const PATH_PARTS: &[&str] = &[
    "index.html",
    "app.js",
    "sub",
    "a.txt",
    "..",
    ".",
    "",
    "%2e%2e",
    "..%2f",
    "sub/..",
    "./app.js",
    "../secret.txt",
    "x?y",
    "C:",
    "é",
    "a\\..",
    "~",
];

fn budget() -> Duration {
    let seconds = std::env::var("SYNTHETIX_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(60);
    Duration::from_secs(seconds)
}

/// The spec for a Host value that has already been trimmed.
fn spec_host_is_local(host: &str) -> bool {
    fn port_ok(rest: &str) -> bool {
        rest.is_empty()
            || rest.strip_prefix(':').is_some_and(|digits| {
                !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
            })
    }
    for name in ["localhost", "127.0.0.1"] {
        if host
            .get(..name.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(name))
            && port_ok(&host[name.len()..])
        {
            return true;
        }
    }
    host.get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("[::1]"))
        && port_ok(&host[5..])
}

/// The spec for a request path after its leading slashes are removed: no
/// leading slash, and no part that is `.` or `..`.
fn spec_plain(relative: &str) -> bool {
    !relative.starts_with('/') && relative.split('/').all(|part| part != "." && part != "..")
}

fn random_host(rng: &mut Rng) -> String {
    (0..1 + rng.below(4))
        .map(|_| rng.pick(HOST_PARTS))
        .collect()
}

fn random_path(rng: &mut Rng) -> String {
    (0..rng.below(5))
        .map(|_| rng.pick(PATH_PARTS))
        .collect::<Vec<_>>()
        .join("/")
}

struct Fixture {
    root: PathBuf,
    output: PathBuf,
}

fn fixture() -> Fixture {
    let root = std::env::temp_dir().join(format!("synthetix-fuzz-dev-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let output = root.join("out");
    fs::create_dir_all(output.join("sub")).unwrap();
    fs::write(output.join("index.html"), "INDEX").unwrap();
    fs::write(output.join("app.js"), "JS").unwrap();
    fs::write(output.join("sub").join("a.txt"), "SUB").unwrap();
    fs::write(root.join("secret.txt"), "SECRET-OUTSIDE").unwrap();
    Fixture { root, output }
}

#[test]
#[ignore = "fuzzing: run with --ignored; SYNTHETIX_FUZZ_SECS sets the budget"]
fn fuzz_dev_server_request_checks() {
    let fixture = fixture();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let output = fixture.output.clone();
    let state = Arc::new(Mutex::new(DevState {
        version: 1,
        error: None,
    }));
    thread::spawn(move || {
        for stream in listener.incoming() {
            handle_request(stream.unwrap(), &output, &state);
        }
    });

    let deadline = Instant::now() + budget();
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let (mut direct, mut http) = (0u64, 0u64);
    while Instant::now() < deadline {
        if rng.below(2) == 0 {
            let host = random_host(&mut rng);
            let trimmed = host.trim();
            assert_eq!(
                is_local_host(trimmed),
                spec_host_is_local(trimmed),
                "is_local_host({trimmed:?})"
            );
        } else {
            let relative = random_path(&mut rng);
            let accepted = is_plain_relative_path(&relative);
            assert_eq!(
                accepted,
                spec_plain(&relative),
                "is_plain_relative_path({relative:?})"
            );
            if accepted {
                let joined = fixture.output.join(&relative);
                assert!(
                    joined.starts_with(&fixture.output),
                    "accepted path leaves the output folder: {relative:?} -> {}",
                    joined.display()
                );
            }
        }
        direct += 1;

        // One real request in four goes through the socket, end to end.
        if rng.below(4) != 0 {
            continue;
        }
        let host = random_host(&mut rng);
        let path = format!("/{}", random_path(&mut rng));
        let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let trimmed_host = host.trim();
        let (status, expected_body) = if !spec_host_is_local(trimmed_host) {
            (403, None)
        } else {
            let relative = path.trim_start_matches('/');
            let relative = if relative.is_empty() {
                "index.html"
            } else {
                relative
            };
            if !spec_plain(relative) {
                (400, None)
            } else {
                match fs::read(fixture.output.join(relative)) {
                    Ok(bytes) => (200, Some(bytes)),
                    Err(_) => (404, None),
                }
            }
        };

        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // A third of the requests arrive in two TCP segments, as a slow client
        // or a split write would send them.
        let bytes = request.as_bytes();
        if rng.below(3) == 0 {
            let cut = 1 + rng.below(bytes.len() - 1);
            stream.write_all(&bytes[..cut]).unwrap();
            stream.flush().unwrap();
            thread::sleep(Duration::from_millis(2));
            stream.write_all(&bytes[cut..]).unwrap();
        } else {
            stream.write_all(bytes).unwrap();
        }
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("no headers for {request:?}"));
        let head = String::from_utf8_lossy(&response[..split]).into_owned();
        let served: u16 = head
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or_else(|| panic!("bad status line {head:?} for {request:?}"));
        let body = &response[split + 4..];
        assert_eq!(served, status, "status for {request:?}");
        if let Some(bytes) = expected_body {
            assert_eq!(body, bytes.as_slice(), "body for {request:?}");
        }
        assert!(
            !body.windows(6).any(|window| window == b"SECRET"),
            "served a file outside the output folder for {request:?}"
        );
        http += 1;
    }
    eprintln!("fuzz_dev_server: {direct} direct checks, {http} socket requests, no counterexample");
    let _ = fs::remove_dir_all(&fixture.root);
}
