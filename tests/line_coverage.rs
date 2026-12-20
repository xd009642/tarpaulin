use crate::utils::get_test_path;
use cargo_tarpaulin::config::Config;
use cargo_tarpaulin::launch_tarpaulin;
use cargo_tarpaulin::traces::CoverageStat;
use rusty_fork::rusty_fork_test;
use std::env;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use test_log::test;

/// DWARF 5 line strings must resolve to the same source lines as DWARF 4.
#[cfg(ptrace_supported)]
#[test]
fn dwarf_versions_trace_the_same_lines() {
    use cargo_tarpaulin::source_analysis::SourceAnalysis;
    use cargo_tarpaulin::test_loader::generate_tracemap;
    use std::collections::BTreeSet;

    let project = get_test_path("simple_project");
    let mut config = Config::default();
    config.set_manifest(project.join("Cargo.toml"));
    let analysis = SourceAnalysis::get_analysis(&config);
    let binary = Path::new(env!("CARGO_BIN_EXE_cargo-tarpaulin"));
    let scratch = tempfile::tempdir_in(binary.parent().expect("Tarpaulin binary has a parent"))
        .expect("create directory for test binaries");
    let traced_lines = |version| {
        let executable = scratch.path().join(format!("dwarf{version}"));
        let status = Command::new("rustc")
            .current_dir(&project)
            .args(["--test", "src/lib.rs", "-Cdebuginfo=2"])
            .arg(format!("-Cdwarf-version={version}"))
            .arg("-o")
            .arg(&executable)
            .status()
            .expect("compile test binary");
        assert!(status.success(), "DWARF {version} build failed");
        let map = generate_tracemap(&executable, &analysis.lines, &config)
            .expect("read test binary's line table");
        map.get_child_traces(&project.join("src/lib.rs"))
            .filter(|trace| !trace.address.is_empty())
            .map(|trace| trace.line)
            .collect::<BTreeSet<_>>()
    };
    let dwarf4 = traced_lines(4);
    assert!(!dwarf4.is_empty(), "no traced lines in src/lib.rs");
    assert_eq!(traced_lines(5), dwarf4);
}

/// Both LLVM instrumentation modes must report the same coverage for a project without dependencies.
#[test]
fn simple_project_coverage_matches_with_instrument_all() {
    let binary = Path::new(env!("CARGO_BIN_EXE_cargo-tarpaulin"));
    let scratch = tempfile::tempdir_in(binary.parent().expect("Tarpaulin binary has a parent"))
        .expect("create coverage test directory");
    let project = get_test_path("simple_project");
    let collect_coverage = |mode: &str, flag: Option<&str>| {
        // Build each mode independently so neither can reuse the other's instrumentation.
        let output_dir = scratch.path().join(mode);
        let output = Command::new(binary)
            .args([
                "tarpaulin",
                "--engine",
                "llvm",
                "--ignore-config",
                "--offline",
                "--count",
                "--out",
                "Lcov",
            ])
            .args(flag)
            .arg("--target-dir")
            .arg(output_dir.join("target"))
            .arg("--output-dir")
            .arg(&output_dir)
            .current_dir(&project)
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .output()
            .expect("run Tarpaulin CLI");
        assert!(
            output.status.success(),
            "{mode} exited with {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        lcov::Report::from_file(output_dir.join("lcov.info")).expect("read LCOV report")
    };

    let instrument_all = collect_coverage("instrument-all", Some("--instrument-all"));
    assert!(
        instrument_all
            .sections
            .values()
            .any(|section| section.lines.values().any(|line| line.count > 0))
    );
    assert_eq!(collect_coverage("default", None), instrument_all);
}

rusty_fork_test! {

#[test]
fn simple_project_coverage() {
    let mut config = Config::default();
    config.set_clean(false);
    config.set_include_tests(true);
    config.test_timeout = Duration::from_secs(60);
    let restore_dir = env::current_dir().unwrap();
    let test_dir = get_test_path("simple_project");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir.clone();
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);

    let (res, ret) = launch_tarpaulin(&config, &None).unwrap();
    assert_eq!(ret, 0);
    env::set_current_dir(restore_dir).unwrap();
    let unused_file = test_dir.join("src/unused.rs");
    let unused_hits = res.covered_in_path(&unused_file);
    let unused_lines = res.coverable_in_path(&unused_file);
    assert_eq!(unused_hits, 0);
    assert_eq!(unused_lines, 3);
    let unused_hits = res
        .get_child_traces(&unused_file)
        .map(|x| x.line)
        .collect::<Vec<_>>();

    assert_eq!(unused_hits.len(), 3);
    assert!(unused_hits.contains(&4));
    assert!(unused_hits.contains(&5));
    assert!(unused_hits.contains(&6));

    let lib_file = test_dir.join("src/lib.rs");
    let lib_traces = res.get_child_traces(&lib_file);
    for l in lib_traces {
        if l.line == 6 {
            assert_eq!(CoverageStat::Line(0), l.stats);
        } else if l.line == 8 {
            assert!(matches!(l.stats, CoverageStat::Line(c) if c > 0 ));
        }
    }
}

#[test]
fn debug_info_0() {
    // From issue #601
    let mut config = Config::default();
    config.set_clean(false);
    config.set_include_tests(true);
    let restore_dir = env::current_dir().unwrap();
    let test_dir = get_test_path("simple_project");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    let backup_flag = env::var("RUSTFLAGS").ok();
    crate::set_env_var("RUSTFLAGS", "-Cdebuginfo=0");
    let (res, ret) = launch_tarpaulin(&config, &None).unwrap();
    match backup_flag {
        None => crate::remove_env_var("RUSTFLAGS"),
        Some(s) => crate::set_env_var("RUSTFLAGS", s),
    };
    assert_eq!(ret, 0);
    assert!(!res.is_empty());
    env::set_current_dir(restore_dir).unwrap();
}

#[test]
fn test_threads_1() {
    let mut config = Config::default();
    config.set_clean(false);
    config.set_include_tests(true);
    let restore_dir = env::current_dir().unwrap();
    let test_dir = get_test_path("simple_project");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir.clone();
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    config.varargs.push("--test-threads".to_string());
    config.varargs.push("1".to_string());

    let (res, ret) = launch_tarpaulin(&config, &None).unwrap();
    assert_eq!(ret, 0);
    assert!(!res.is_empty());
    env::set_current_dir(restore_dir).unwrap();

    let lib_file = test_dir.join("src/lib.rs");
    let lib_traces = res.get_child_traces(&lib_file);
    for l in lib_traces {
        if l.line == 6 {
            assert_eq!(CoverageStat::Line(0), l.stats);
        } else if l.line == 8 {
            assert!(matches!(l.stats, CoverageStat::Line(c) if c > 0 ));
        }
    }
}

}
