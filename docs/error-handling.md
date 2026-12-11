# Error handling

Non-test code in every crate under `crates/` handles errors one way.
`crates/axiom-cli/tests/error_pattern.rs` fails on the shapes this page
replaces, and each failure names what to write instead.

1. **A failure the user can cause returns `Err`.** The error is a `String`
   holding the finished message, in lowercase, without an `error:` prefix.
   Add context where the failure happens, for example
   `.map_err(|e| format!("cannot read {path}: {e}"))`, and pass it up with `?`.
2. **A crate defines an error enum only when a caller needs more than the
   text:** a caller matches the variants (`CompileError`, `BoundaryError` and
   `BoundaryFailure` in axiom-application, `SampleError` in axiom-synth), or
   the error path must not allocate because the synthesis search discards the
   error for every candidate (`Trap` in axiom-ami, `SpecError` in
   axiom-synth). The enum implements `Display` by hand with the user-facing
   message; a caller that only reports it calls `to_string()`.
3. **Only `main` in axiom-cli turns an error into output.** It prints
   `error: <message>` and a pointer to `axiom --help` to stderr and exits
   with code 1; `axiom check --report` also writes the message as JSON. The
   dev server (`web.rs`) logs a failed rebuild or connection and keeps
   serving. No other code prints errors or calls `process::exit`.
4. **A panic means a bug in axiom, never bad input.** Write it as
   `.expect("why it cannot fail")` or `unreachable!("why")`, never as a bare
   `.unwrap()`, so the panic names the broken assumption.

Not used: `Box<dyn Error>`, `anyhow`, `thiserror`, `Result<T, ()>` (return an
`Option`), and `Cow<str>` errors.

Tests (`#[cfg(test)]` code and `tests/`) may unwrap freely.
