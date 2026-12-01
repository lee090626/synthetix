//! the fixed recursion-depth bound is exactly
//! `MAX_VERIFIED_RECURSION_DEPTH` edges. A `requires` that allows one more
//! recursive edge must make the `fn` invalid, and the emitted guard must trap
//! at the first input past the bound.

use axiom_parser::{MAX_VERIFIED_RECURSION_DEPTH, parse};
use axiom_verify::{ContractCheck, check_contract, implementation_to_ami};

fn sum_to(limit: u32) -> String {
    format!(
        "fn sum_to(n: u32) -> u32 {{ requires n <= {limit}; return if n == 0 {{ 0 }} else {{ 1 +% sum_to(n -% 1) }}; ensures result == n; }}"
    )
}

#[test]
fn bound_allows_exactly_the_documented_depth() {
    let bound = MAX_VERIFIED_RECURSION_DEPTH;
    assert_eq!(bound, 16, "docs/semantics.md says 16 edges");

    let inside = parse(&sum_to(bound)).unwrap();
    assert_eq!(check_contract(&inside).unwrap(), ContractCheck::Valid);

    let one_past = parse(&sum_to(bound + 1)).unwrap();
    match check_contract(&one_past).unwrap() {
        ContractCheck::Invalid(message) => {
            assert!(message.contains("recursion-depth"), "{message}");
        }
        other => panic!("requires n <= {} must not verify, got {other:?}", bound + 1),
    }

    // The emitted candidate traps on the first input past the bound.
    let candidate = implementation_to_ami(&inside).unwrap();
    assert_eq!(candidate.try_eval(&[bound]).unwrap(), bound);
    assert!(candidate.try_eval(&[bound + 1]).is_err());
}
