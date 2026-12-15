use crate::utils::get_test_path;
use cargo_tarpaulin::run;
use cargo_tarpaulin::{
    config::{Config, OutputFile, TraceEngine},
    errors::RunError,
};
use rusty_fork::rusty_fork_test;
use std::{env, fs, path::PathBuf};
use test_log::test;

rusty_fork_test! {

#[test]
fn coverage_below_threshold() {
    let mut config = Config::default();
    let test_dir = get_test_path("simple_project");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    config.fail_under = Some(100.0);
    config.set_clean(false);
    config.set_include_tests(true);
    config.set_profraw_folder(PathBuf::from("coverage_below_threshold"));

    let result = run(&[config]);

    assert!(result.is_err());

    if let Err(RunError::BelowThreshold(a, e)) = result {
        assert!(a < e);
    } else {
        panic!("Wrong error type {}", result.unwrap_err());
    }
}

#[test]
fn coverage_above_threshold() {
    let mut config = Config::default();
    let test_dir = get_test_path("simple_project");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    config.fail_under = Some(30.0);
    config.set_clean(false);
    config.set_include_tests(true);
    config.set_profraw_folder(PathBuf::from("coverage_above_threshold"));

    let result = run(&[config]);

    assert!(result.is_ok());
}

/// A section's failure must survive a later section with a passing or absent threshold.
#[test]
fn threshold_failure_is_independent_of_section_order() {
    let project = get_test_path("simple_project");
    env::set_current_dir(&project).expect("enter simple_project fixture");
    let section = |name: &str, limit| {
        let mut config = Config::default();
        config.name = name.to_owned();
        config.set_manifest(project.join("Cargo.toml"));
        config.set_engine(TraceEngine::Llvm);
        config.set_clean(false);
        config.post_test_delay = None;
        config.set_profraw_folder(PathBuf::from(format!("threshold_order_{name}")));
        config.fail_under = limit;
        config
    };

    for (a, b) in [(None, Some(100.0)), (Some(100.0), None), (Some(100.0), Some(1.0))] {
        let result = run(&[section("a", a), section("b", b), section("report", None)]);
        assert!(
            matches!(result, Err(RunError::BelowThreshold(_, 100.0))),
            "expected the 100% threshold to fail for {a:?}, {b:?}, got {result:?}"
        );
    }
}

#[test]
fn report_coverage_fail() {
    let mut config = Config::default();
    let test_dir = get_test_path("simple_project");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir.clone();
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    config.fail_under = Some(10.0);
    config.set_clean(false);
    config.set_include_tests(true);
    config.set_profraw_folder(PathBuf::from("report_coverage_fail"));

    let mut report = Config::default();
    report.name = "report".to_string();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    report.set_manifest(manifest);
    report.fail_under = Some(99.0);

    let result = run(&[config, report]);

    assert!(result.is_err());
    if let Err(RunError::BelowThreshold(a, e)) = result {
        assert!(a < e);
        assert_eq!(e as usize, 99);
    } else {
        panic!("Wrong error type {}", result.unwrap_err());
    }
}

#[test]
fn report_generated_when_coverage_config_fails_threshold() {
    let mut config = Config::default();
    let test_dir = get_test_path("simple_project");
    env::set_current_dir(&test_dir).unwrap();
    let manifest = test_dir.join("Cargo.toml");
    config.set_manifest(manifest.clone());
    config.fail_under = Some(100.0);
    config.set_clean(false);
    config.set_include_tests(true);
    config.set_profraw_folder(PathBuf::from(
        "report_generated_when_coverage_config_fails_threshold",
    ));

    let report_dir = test_dir.join("reports_fail_under");
    let _ = fs::remove_dir_all(&report_dir);

    let mut report = Config::default();
    report.name = "report".to_string();
    report.set_manifest(manifest);
    report.set_clean(false);
    report.output_directory = Some(report_dir.clone());
    report.generate.push(OutputFile::Html);

    let result = run(&[config, report]);

    assert!(matches!(result, Err(RunError::BelowThreshold(_, 100.0))));
    assert!(report_dir.join("tarpaulin-report.html").exists());

    fs::remove_dir_all(&report_dir)
        .expect("failed to remove generated fail-under report directory");
}

}
