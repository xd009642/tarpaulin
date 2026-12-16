use crate::utils::get_test_path;
use cargo_tarpaulin::{
    config::{Config, Mode, TraceEngine},
    errors::RunError,
};
use cargo_tarpaulin::{launch_tarpaulin, run};
use rusty_fork::rusty_fork_test;
use std::env;
use test_log::test;

rusty_fork_test! {

#[test]
fn error_if_build_script_fails() {
    let mut config = Config::default();
    let test_dir = get_test_path("build_script_fail");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    config.set_clean(false);

    let result = launch_tarpaulin(&config, &None);

    assert!(result.is_err());

    if let Err(RunError::Cargo(_)) = result {
    } else {
        panic!("Expected a Cargo error");
    }
}

#[test]
fn error_if_compilation_fails() {
    let mut config = Config::default();
    let test_dir = get_test_path("compile_fail");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    config.set_clean(false);

    let result = launch_tarpaulin(&config, &None);

    assert!(result.is_err());

    if let Err(RunError::TestCompile(_)) = result {
    } else {
        panic!("Expected a TestCompile error");
    }
}

#[test]
fn error_if_test_fails() {
    let mut config = Config::default();
    let test_dir = get_test_path("failing_test");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    config.set_clean(false);

    let result = run(&[config]);

    assert!(result.is_err());

    if let Err(RunError::TestFailed) = result {
    } else {
        panic!("Expected a TestFailed error: {:?}", result);
    }
}

/// A failing test must not discard the passing test's coverage from the same binary.
#[test]
fn llvm_no_fail_fast_keeps_coverage_from_failing_binary() {
    let project = get_test_path("failing_test");
    let profiles = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create profile directory");
    let mut config = Config::default();
    config.set_manifest(project.join("Cargo.toml"));
    config.set_engine(TraceEngine::Llvm);
    config.set_clean(false);
    config.set_profraw_folder(profiles.path().to_owned());
    config.no_fail_fast = true;

    let (traces, status) = launch_tarpaulin(&config, &None).expect("collect LLVM coverage");
    assert_ne!(status, 0, "the failing test must still fail the run");
    assert!(
        traces.covered_in_path(&project.join("src/lib.rs")) > 0,
        "only the passing test calls increment"
    );
}

/// A successful test that exceeds the configured LLVM timeout must fail coverage collection.
#[test]
fn llvm_test_timeout() {
    let mut config = Config::default();
    let test_dir = get_test_path("llvm_timeout");
    env::set_current_dir(&test_dir).expect("change to timeout fixture directory");
    config.set_manifest(test_dir.join("Cargo.toml"));
    config.set_engine(TraceEngine::Llvm);
    config.set_clean(false);
    config.test_timeout = std::time::Duration::from_secs(1);

    let result = launch_tarpaulin(&config, &None);
    assert!(matches!(result, Err(RunError::TestRuntime(_))), "{result:?}");
}

#[test]
fn issue_610() {
    let mut config = Config::default();
    let test_dir = get_test_path("issue_610");
    config.test_names.insert("foo".to_string());
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    config.set_clean(false);
    config.set_include_tests(true);

    let result = run(&[config.clone()]);
    assert!(result.is_ok());

    config.test_names.clear();
    config.command = Mode::Build;
    let result = run(&[config]);
    assert!(result.is_err());
}

}
