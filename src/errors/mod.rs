#![cfg(not(tarpaulin_include))]
use crate::report::cobertura;
use std::fmt::{self, Display, Formatter};

/// Error states that could be returned from tarpaulin
#[derive(Debug)]
pub enum RunError {
    /// Error in cargo manifests
    Manifest(String),
    /// Cargo failed to run
    Cargo(String),
    /// Error trying to resolve package configuration in manifest
    Packages(String),
    /// Failure when attempting to launch test
    TestLaunch(String),
    /// Tests failed to compile
    TestCompile(String),
    /// Test failed during run
    TestRuntime(String),
    TestFailed,
    /// Failed to parse
    Parse(std::io::Error),
    /// Failed to get test coverage
    TestCoverage(String),
    Trace(String),
    CovReport(String),
    OutFormat(String),
    IO(std::io::Error),
    StateMachine(String),
    #[cfg(ptrace_supported)]
    NixError(nix::Error),
    Html(String),
    Markdown(String),
    XML(cobertura::Error),
    Lcov(String),
    Json(String),
    Internal,
    /// Tuple of actual coverage and threshold
    BelowThreshold(f64, f64),
    /// Error relating to tracing engine selected
    Engine(String),
}

impl Display for RunError {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            Self::Manifest(e) => write!(f, "Failed to parse Cargo.toml! Error: {e}"),
            Self::Cargo(e) => write!(f, "Cargo failed to run! Error: {e}"),
            Self::Packages(e) => write!(f, "Failed to resolve package in manifest! Error: {e}"),
            Self::TestLaunch(e) => write!(f, "Failed to launch test: {e}"),
            Self::TestCompile(e) => write!(f, "Failed to compile tests!\n{e}"),
            Self::TestRuntime(e) => write!(f, "Failed to run tests: {e}"),
            Self::TestFailed => write!(f, "Test failed during run"),
            Self::Parse(e) => write!(f, "Error while parsing: {e}"),
            Self::TestCoverage(e) => write!(f, "Failed to get test coverage! Error: {e}"),
            // TODO: Better error message!
            Self::Trace(e) => write!(f, "Failed to trace! Error: {e}"),
            Self::CovReport(e) => write!(f, "Failed to report coverage! Error: {e}"),
            Self::OutFormat(e) => write!(f, "{e}"),
            Self::IO(e) => write!(f, "{e}"),
            Self::StateMachine(e) => write!(f, "Error running test: {e}"),
            #[cfg(ptrace_supported)]
            Self::NixError(e) => write!(f, "{e}"),
            Self::Html(e) => write!(f, "Failed to generate HTML report! Error: {e}"),
            Self::Markdown(e) => write!(f, "Failed to generate Markdown report! Error: {e}"),
            Self::XML(e) => write!(f, "Failed to generate XML report! Error: {e}"),
            Self::Lcov(e) => write!(f, "Failed to generate Lcov report! Error: {e}"),
            Self::Json(e) => write!(f, "Failed to generate JSON report! Error: {e}"),
            Self::Internal => write!(f, "Tarpaulin experienced an internal error"),
            Self::BelowThreshold(a, e) => {
                let actual = format!("{a:.2}");
                let limit = format!("{e:.2}");
                f.write_str("Coverage is below the failure threshold ")?;
                if actual == limit {
                    write!(f, "{a}% < {e}%")
                } else {
                    write!(f, "{actual}% < {limit}%")
                }
            }
            Self::Engine(s) => write!(f, "Engine error: {s}"),
        }
    }
}

impl From<std::io::Error> for RunError {
    fn from(e: std::io::Error) -> Self {
        RunError::IO(e)
    }
}

#[cfg(ptrace_supported)]
impl From<nix::Error> for RunError {
    fn from(e: nix::Error) -> Self {
        RunError::NixError(e)
    }
}

impl From<cobertura::Error> for RunError {
    fn from(e: cobertura::Error) -> Self {
        RunError::XML(e)
    }
}

impl From<serde_json::error::Error> for RunError {
    fn from(e: serde_json::error::Error) -> Self {
        RunError::Json(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rounding must not hide why coverage fell below the threshold.
    #[test]
    fn threshold_display() {
        for (actual, limit) in [(79.996, 80.0), (80.0, 80.0001)] {
            let message = RunError::BelowThreshold(actual, limit).to_string();
            assert!(
                message.contains(&format!("{actual}% < {limit}%")),
                "{message}"
            );
        }

        let message = RunError::BelowThreshold(79.9, 80.0).to_string();
        assert!(message.contains("79.90% < 80.00%"));
    }
}
