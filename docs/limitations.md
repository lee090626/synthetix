# Support scope and known limitations

This page describes what the current Synthetix release supports and what it
does not. The detailed rules are in [semantics.md](semantics.md) and
[application-boundary.md](application-boundary.md).

## Supported

- **Platforms:** CLI binaries for Linux x64, Windows x64, macOS arm64, and
  macOS x64. The VSCode extension bundles all four CLIs.
- **Install:** GitHub Release assets, npm (`npm install -g synthetix-cli`),
  and the VSCode extension (see [setup.md](setup.md)).
- **Values:** whole numbers from 0 to 4294967295; negative numbers
  (`can be negative`), decimals with 1 to 6 places (`with 2 decimals`),
  fixed-size lists up to 16 items (`prices[3]`), and text answers. Arithmetic must be provably
  in range (see [writing-specs.md](writing-specs.md)).
- **Rules:** `need` lines, `condition -> value` lines read top to bottom, and a
  final `else -> value` (or `always -> value` for a rule with one answer).
- **Web target:** `synthetix.toml` projects with pages, state, buttons,
  persisted state with schema migration, effects declared with `effect` (see
  writing-specs.md), and adapters through the application boundary. Start one
  with `axiom new <dir>`.

## Known limitations

- **Bounded search.** Synthesis enumerates candidates up to a budget (default
  50,000 candidates and 64 MiB, adjustable with `--max-candidates`,
  `--max-memory-bytes`, `--timeout-ms`). A result of `NOT_FOUND` means no
  candidate within that budget satisfied the rule.
- **The rule decides what is correct.** Synthetix proves the app computes
  exactly what the rule says; whether the rule matches your intent is for you
  to read and judge.
- **Old syntax removed from user files.** Property-only results (`ensures`)
  exist in the engine but have no simple syntax yet. Tables (`table of`) keep
  rows on the page but cannot be passed to a rule; add each row's numbers into
  running totals instead (see examples/group-settle).
- **A rule that repeats or recurses cannot be called from another rule.** It
  answers on its own (`repeat` in examples/repeat, self-calls in
  examples/recursion), but a rule that calls it fails with `unknown contract
  call`.
- **Some number forms do not mix.** A button passes values only to a rule with
  the same decimal places, and a rule uses a rule from another file only with
  the same places; pages calculate only with values that cannot be negative.
- **Text answers are for pages.** A rule with text answers that are not in a
  `type` cannot be used by another rule, and `contracts.js` returns the answer's
  position, not the text. Texts in a `type` (`type Grade = "A" | "B"`) can be
  used by rules, and a page reaches them through a text state (see
  writing-specs.md). The browser maps that text to its place; the mapping is
  tested, not proven.
- **Settling is not the fewest transfers.** `settle` uses at most n - 1
  transfers, not always the fewest. Its proof is in Lean and covers the formula;
  that the generated code matches the formula is checked by tests, not proven.
- **Effects are unproven host calls.** An effect takes and answers `u32`,
  `i32`, or `bool` only, and runs only from a page's `when` line. Axiom checks
  the answer's type, not whether it is true; the build reports effects as
  `UNVERIFIED`. The language has no error values: a failed answer leaves the
  page unchanged, and the transition reads `FAILED`.
- **Headless runs need Node.js.** `axiom run <project> --action` runs the
  generated page under Node.js and rebuilds the project on each run.
- **Not validated with real users.** Ergonomics and error messages reflect
  internal testing only.
