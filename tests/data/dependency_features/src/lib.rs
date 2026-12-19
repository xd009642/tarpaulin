#[cfg(feature = "std")]
mod local {
    fn f() {}
}
#[cfg(feature = "other")]
mod dep {
    fn f() {}
}
