//! Counts heap allocations on the synthesis hot path: one candidate checked
//! against one sample, which runs for every candidate and every sample.
//!
//! The counter is per thread, so tests running in parallel do not disturb
//! each other.

use super::*;
use axiom_parser::parse;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    ALLOCATIONS.with(|allocations| allocations.set(allocations.get() + 1));
}

// SAFETY: every call forwards to the system allocator unchanged; the only extra
// work is bumping a thread-local counter, which never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Heap allocations made on this thread while `f` runs.
fn allocations_during(f: impl FnOnce()) -> u64 {
    let before = ALLOCATIONS.with(Cell::get);
    f();
    ALLOCATIONS.with(Cell::get) - before
}

struct Case {
    name: &'static str,
    source: &'static str,
    candidate: Expr,
    samples: Vec<Vec<u32>>,
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "identity",
            source: "contract identity(x: u32) -> u32 { ensures result == x; }",
            candidate: Expr::Arg(0),
            samples: vec![vec![0], vec![7], vec![u32::MAX]],
        },
        Case {
            name: "array read in requires and ensures",
            source: "contract first(values: [u32; 3]) -> u32 { requires values[0] <= 100; ensures result == values[0]; }",
            candidate: Expr::ArrayGet {
                elements: vec![Expr::Arg(0), Expr::Arg(1), Expr::Arg(2)],
                index: Box::new(Expr::Const(0)),
            },
            samples: vec![vec![1, 2, 3], vec![100, 0, 0], vec![200, 0, 0]],
        },
        Case {
            name: "array read out of bounds (rejected candidate)",
            source: "contract first(values: [u32; 3]) -> u32 { ensures result == values[0]; }",
            candidate: Expr::ArrayGet {
                elements: vec![Expr::Arg(0), Expr::Arg(1), Expr::Arg(2)],
                index: Box::new(Expr::Const(9)),
            },
            samples: vec![vec![1, 2, 3], vec![4, 5, 6]],
        },
        Case {
            name: "let in ensures",
            source: "contract twice(x: u32) -> u32 { ensures let y = x +% x in result == y; }",
            candidate: Expr::Add(Box::new(Expr::Arg(0)), Box::new(Expr::Arg(0))),
            samples: vec![vec![0], vec![5], vec![u32::MAX]],
        },
        Case {
            name: "checked subtraction below zero in the spec",
            source: "contract diff(x: u32, y: u32) -> u32 { ensures result == x -! y; }",
            candidate: Expr::Sub(Box::new(Expr::Arg(0)), Box::new(Expr::Arg(1))),
            samples: vec![vec![3, 5], vec![5, 3], vec![0, 1]],
        },
        Case {
            name: "division by zero in the spec",
            source: "contract quotient(x: u32, y: u32) -> u32 { ensures result == x / y; }",
            candidate: Expr::Const(0),
            samples: vec![vec![3, 0], vec![3, 1]],
        },
        Case {
            name: "array index out of bounds in the spec",
            source: "contract first(values: [u32; 3]) -> u32 { ensures result == values[5]; }",
            candidate: Expr::Const(0),
            samples: vec![vec![1, 2, 3]],
        },
        Case {
            name: "signed input",
            source: "contract same(x: i32) -> i32 { ensures result == x; }",
            candidate: Expr::Arg(0),
            samples: vec![vec![0], vec![u32::MAX]],
        },
    ]
}

#[test]
fn candidate_sample_checks_allocate_nothing() {
    let mut report = Vec::new();
    let mut total = 0;
    for case in cases() {
        let contract = parse(case.source).unwrap_or_else(|error| panic!("{}: {error}", case.name));
        let (offsets, _) = axiom_parser::verified_abi_layout(&contract.params).unwrap();
        let mut allocations = 0;
        for args in &case.samples {
            allocations += allocations_during(|| {
                std::hint::black_box(sample_matches(
                    &contract,
                    &case.candidate,
                    args,
                    None,
                    Some(&offsets),
                ));
            });
            allocations += allocations_during(|| {
                std::hint::black_box(sample_matches(
                    &contract,
                    &case.candidate,
                    args,
                    Some(true),
                    Some(&offsets),
                ));
            });
        }
        report.push(format!("{}: {allocations}", case.name));
        total += allocations;
    }
    eprintln!(
        "heap allocations per candidate/sample check:\n  {}",
        report.join("\n  ")
    );
    assert_eq!(total, 0, "the hot path allocates");
}

/// Bindings past the inline depth spill to a Vec. The spill path must still bind
/// names in the same order as the inline path, so shadowing and nesting stay exact.
#[test]
fn nested_lets_past_the_inline_depth_bind_like_the_inline_ones() {
    let mut source = String::from("contract chain(x: u32) -> u32 { ensures ");
    let mut previous = "x".to_string();
    for depth in 1..=12 {
        source.push_str(&format!("let a{depth} = {previous} +% 1 in "));
        previous = format!("a{depth}");
    }
    source.push_str(&format!("result == {previous}; }}"));
    let contract = parse(&source).unwrap();
    let (offsets, _) = axiom_parser::verified_abi_layout(&contract.params).unwrap();
    let twelve = Expr::Add(Box::new(Expr::Arg(0)), Box::new(Expr::Const(12)));
    let eleven = Expr::Add(Box::new(Expr::Arg(0)), Box::new(Expr::Const(11)));
    for value in [0, 5, u32::MAX - 12] {
        assert!(
            sample_matches(&contract, &twelve, &[value], None, Some(&offsets)),
            "x = {value}"
        );
        assert!(
            !sample_matches(&contract, &eleven, &[value], None, Some(&offsets)),
            "x = {value}"
        );
    }

    // Shadowing across the spill boundary: the innermost `a` wins.
    let shadow = parse(
        "contract shadow(x: u32) -> u32 { ensures let a = x in let a = a +% 1 in \
         let b = a +% 1 in let c = b +% 1 in let d = c +% 1 in let e = d +% 1 in \
         let f = e +% 1 in let g = f +% 1 in let h = g +% 1 in let i = h +% 1 in \
         let j = i +% 1 in let a = j +% 100 in result == a; }",
    )
    .unwrap();
    let (offsets, _) = axiom_parser::verified_abi_layout(&shadow.params).unwrap();
    let answer = Expr::Add(Box::new(Expr::Arg(0)), Box::new(Expr::Const(110)));
    assert!(sample_matches(&shadow, &answer, &[1], None, Some(&offsets)));
}
