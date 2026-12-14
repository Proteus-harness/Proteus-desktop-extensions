#![allow(dead_code)]

#[cfg(feature = "markdown-render")]
include!(concat!(env!("OUT_DIR"), "/renderer.rs"));

#[cfg(not(feature = "markdown-render"))]
#[path = "../../../packages/tps/src/sample.rs"]
mod sample;

#[cfg(not(feature = "markdown-render"))]
fn evaluate(input: &[u8]) -> Vec<u8> {
    let row = sample::latest(serde_json::from_slice(input).unwrap(), None)
        .unwrap()
        .unwrap();
    serde_json::to_vec(&(row.model.label(), sample::decimal(row.rate()))).unwrap()
}

// Single-threaded benchmark ABI. Pointers stay valid until the next call.
use std::cell::RefCell;
thread_local! {
    static INPUT: RefCell<Vec<u8>> = RefCell::default();
    static OUTPUT: RefCell<Vec<u8>> = RefCell::default();
}

#[unsafe(no_mangle)]
pub extern "C" fn reserve(len: usize) -> *mut u8 {
    INPUT.with_borrow_mut(|input| {
        input.resize(len, 0);
        input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn execute(count: u32) -> usize {
    INPUT.with_borrow(|input| {
        OUTPUT.with_borrow_mut(|output| {
            for _ in 0..count {
                *output = std::hint::black_box(evaluate(std::hint::black_box(input)));
            }
            output.len()
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn result_ptr() -> *const u8 {
    OUTPUT.with_borrow(|output| output.as_ptr())
}
