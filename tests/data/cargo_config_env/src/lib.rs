use std::env;

pub fn add(left: u64, right: u64) -> u64 {
    assert!(env::var("REQUIRED_VAR").is_ok());
    left + right
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_works() {
        let result = add(2, 2);
        assert_eq!(result, 4);
    }

    /// Runtime values should match the environment Cargo supplied to rustc.
    #[test]
    fn cargo_env_precedence() {
        assert_eq!(env::var("DEFAULT_VAR").as_deref(), Ok(env!("DEFAULT_VAR")));
        assert_eq!(env::var("FORCED_VAR").as_deref(), Ok("configured"));
        assert_eq!(env::var("RUST_TEST_THREADS").as_deref(), Ok("2"));
    }
}
