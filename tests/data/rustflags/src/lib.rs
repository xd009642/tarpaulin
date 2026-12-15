//! Dumb doc test
//!
//! ```rust
//! #[cfg(not(all(boop, doc_mode = "a b")))]
//! panic!("Missing rustdoc flags");
//! ```
#![allow(dead_code)]

#[test]
fn ensure_rustflags_are_set() {
    let encoded_flags = env!("CARGO_ENCODED_RUSTFLAGS");

    assert!(encoded_flags.split('\x1f').any(|flag| flag == "-Ctarget-cpu=native"));
    assert!(encoded_flags.split('\x1f').any(|flag| flag == r#"--cfg=mode="a b""#));
}
