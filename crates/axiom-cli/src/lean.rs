//! Checks a rule's proof with Lean (`--lean`, issue #211).

use std::path::Path;
use std::process::Command;

use axiom_ami::Expr;
use axiom_parser::Contract;
use axiom_verify::lean::{LeanExport, export, export_split, splits_first};

/// What to try when Lean leaves a rule unproven.
pub const HINT_ADVICE: &str =
    "a `hint` line can help (docs/writing-specs.md, \"Proving with Lean\")";

pub enum Outcome {
    Proved,
    /// Lean rejected the theorem; holds Lean's output.
    Failed(String),
    /// Lean ran out of time or memory before deciding (`bv_decide`'s SAT
    /// solver or heartbeats); the rule is neither proven nor disproven.
    Unproven,
    /// The export does not translate this rule yet; holds the reason.
    NotCovered(String),
    /// The file was written but `lean` is not installed.
    Skipped,
}

impl Outcome {
    pub fn line(&self) -> String {
        match self {
            Outcome::Proved => "PROVED".to_string(),
            Outcome::Failed(_) => "FAILED".to_string(),
            Outcome::Unproven => "UNPROVEN (Lean timed out)".to_string(),
            Outcome::NotCovered(reason) => format!("NOT_COVERED ({reason})"),
            Outcome::Skipped => "SKIPPED (lean not found)".to_string(),
        }
    }
}

/// Writes the theorem to `path` (unless the rule is not covered) and runs
/// `lean` on it. A rule that divides by (or multiplies) an input with a small
/// range is split over that input's values from the start (`splits_first`):
/// each case then uses a fixed number, which `bv_decide` solves far faster
/// than a variable divisor. Unless the split is proved, the whole proof
/// decides: a timeout in one case can surface as FAILED (the case tactic's
/// `first` reports its last alternative's error, not "timed out"), so only
/// the whole proof may say FAILED or UNPROVEN.
/// Any other rule is proven whole first and split only after a timeout.
pub fn prove(contract: &Contract, candidate: &Expr, path: &Path) -> Result<Outcome, String> {
    if splits_first(contract, candidate)
        && let Some(split) = export_split(contract, candidate)
    {
        let outcome = check(split, path)?;
        if matches!(outcome, Outcome::Proved | Outcome::Skipped) {
            return Ok(outcome);
        }
        return check(export(contract, candidate), path);
    }
    let outcome = check(export(contract, candidate), path)?;
    if !matches!(outcome, Outcome::Unproven) {
        return Ok(outcome);
    }
    match export_split(contract, candidate) {
        Some(split) => check(split, path),
        None => Ok(outcome),
    }
}

fn check(export: LeanExport, path: &Path) -> Result<Outcome, String> {
    let source = match export {
        LeanExport::Source(source) => source,
        LeanExport::NotCovered(reason) => return Ok(Outcome::NotCovered(reason)),
    };
    crate::write_file(path, source)?;
    Ok(match Command::new("lean").arg(path).output() {
        Err(_) => Outcome::Skipped,
        Ok(run) if run.status.success() => Outcome::Proved,
        Ok(run) => {
            let output = format!(
                "{}{}",
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr)
            );
            if output.contains("timed out") || output.contains("maximum number of heartbeats") {
                Outcome::Unproven
            } else {
                Outcome::Failed(output)
            }
        }
    })
}
