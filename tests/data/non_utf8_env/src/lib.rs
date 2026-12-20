#[cfg(unix)]
#[test]
fn inherits_raw_bytes() {
    use std::os::unix::ffi::OsStrExt;

    let value = std::env::var_os("TEST_BYTES").expect("inherit TEST_BYTES");
    assert_eq!(value.as_bytes(), b"\xff");
}
