use crate::utils::get_test_path;
use cargo_tarpaulin::event_log::EventLog;
use cargo_tarpaulin::path_utils::*;
use cargo_tarpaulin::traces::TraceMap;
use cargo_tarpaulin::{
    args::TarpaulinCli,
    config::{Config, ConfigWrapper, Mode, OutputFile, RunType, TraceEngine},
};
use cargo_tarpaulin::{launch_tarpaulin, run};
use clap::Parser;
#[cfg(windows)]
use regex::Regex;
use rusty_fork::rusty_fork_test;
use std::collections::HashSet;
use std::ffi::OsStr;
#[cfg(windows)]
use std::io;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::{self, Command, Stdio};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs};
use test_log::test;

#[cfg(nightly)]
mod doc_coverage;
mod failure_thresholds;
mod failures;
mod line_coverage;
mod test_types;
mod utils;
mod workspaces;

/// Both invocation forms should identify the bad value for a recognised option.
#[test]
fn cli_identifies_invalid_timeout() {
    for subcommand in [None, Some("tarpaulin")] {
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-tarpaulin"))
            .env_remove("__TARPAULIN_COVERAGE_FLAGS")
            .args(subcommand)
            .args(["--timeout", "bad-timeout"])
            .output()
            .expect("run Tarpaulin with an invalid timeout");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(
            error.contains("--timeout") && error.contains("bad-timeout"),
            "{error}"
        );
    }
}

/// A Tarpaulin run inside an instrumented test must preserve the user wrapper
/// and instrument its own project without chaining back to the outer Tarpaulin.
#[test]
#[cfg(ptrace_supported)]
fn llvm_cli_preserves_user_wrapper_in_nested_run() {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};

    let binary = Path::new(env!("CARGO_BIN_EXE_cargo-tarpaulin"));
    let scratch = tempfile::tempdir_in(binary.parent().expect("Tarpaulin binary has a parent"))
        .expect("create nested coverage fixture");
    let root = scratch.path().canonicalize().expect("resolve fixture path");
    let nested_binary = root.join("nested-tarpaulin");
    fs::hard_link(binary, &nested_binary).expect("give nested Tarpaulin a distinct path");
    let project = root.join("project");
    let nested = root.join("nested");
    for (name, directory) in [("project", &project), ("nested", &nested)] {
        fs::create_dir_all(directory.join("src")).expect("create fixture source directory");
        fs::write(
            directory.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[workspace]\n"
            ),
        )
        .expect("write fixture manifest");
    }
    fs::write(
        project.join("src/lib.rs"),
        r#"
#[test]
fn run_nested_coverage() {
    let binary = std::env::var_os("NESTED_TARPAULIN").expect("nested binary");
    // Direct CLI options must not be mistaken for a compiler in wrapper mode.
    let version = std::process::Command::new(&binary)
        .arg("--version")
        .output().expect("read nested Tarpaulin version");
    assert!(version.status.success(), "{version:?}");
    let status = std::process::Command::new(binary)
        .args(["tarpaulin", "--engine", "llvm", "--no-run", "--offline", "--ignore-config"])
        .current_dir("../nested")
        .status().expect("run nested Tarpaulin");
    assert!(status.success());
}
"#,
    )
    .expect("write outer test");
    fs::write(nested.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n")
        .expect("write nested source");
    let wrapper = root.join("user-wrapper");
    let log = root.join("wrapper.log");
    fs::write(
        &wrapper,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$WRAPPER_LOG\"\nexec \"$@\"\n",
    )
    .expect("write compiler wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
        .expect("make compiler wrapper executable");

    let mut child = Command::new(binary)
        .args([
            "tarpaulin",
            "--engine",
            "llvm",
            "--offline",
            "--ignore-config",
            "--timeout",
            "30",
        ])
        .current_dir(project)
        .env("NESTED_TARPAULIN", nested_binary)
        .env("TMPDIR", &root)
        .env("RUSTC_WRAPPER", wrapper)
        .env("WRAPPER_LOG", &log)
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .process_group(0)
        .spawn()
        .expect("start outer Tarpaulin");
    let group = Pid::from_raw(i32::try_from(child.id()).expect("child PID fits in pid_t"));
    let status = child.wait().expect("wait for outer Tarpaulin");
    if !status.success() {
        // The outer test timeout kills the test binary. Kill its remaining
        // descendants so a looping compiler wrapper cannot survive.
        let _ = killpg(group, Signal::SIGKILL);
    }
    assert!(status.success(), "outer Tarpaulin exited with {status}");

    let log = fs::read_to_string(log).expect("read compiler wrapper log");
    assert!(
        log.lines()
            .any(|line| line.contains("--crate-name nested")
                && line.contains("-Cinstrument-coverage")),
        "the user wrapper must receive an instrumented nested compilation: {log}"
    );
}

/// Local dependency coverage must survive moving a crate outside the workspace.
/// User wrappers remain chained; unrelated nested builds can clear our flags.
/// Toggling --instrument-all must rebuild registry crates with the chosen policy.
#[test]
#[cfg(unix)]
fn llvm_cli_instruments_local_packages() {
    use std::os::unix::fs::PermissionsExt;

    for (workspace_members, sibling) in [(true, false), (false, true), (true, true)] {
        let root = unique_temp_dir("tarpaulin local instrumentation");
        fs::create_dir_all(&root).expect("create instrumentation fixture root");
        // macOS temporary directories can be symlinked. Cargo retains that path
        // while LLVM resolves it, so use the same physical root for both.
        let root = root
            .canonicalize()
            .expect("resolve instrumentation fixture root");
        let project = root.join("project");
        let dependency = if sibling {
            root.join("dependency")
        } else {
            project.join("member")
        };
        let nested = project.join("nested");
        for directory in [&project, &dependency, &nested] {
            fs::create_dir_all(directory.join("src")).expect("create fixture source directory");
        }
        let workspace = if workspace_members {
            "[workspace]\nmembers = [\"member\"]\n"
        } else {
            ""
        };
        let dependency_path = if sibling { "../dependency" } else { "member" };
        fs::write(project.join("Cargo.toml"), format!(
            "[package]\nname=\"app\"\nversion=\"0.1.0\"\nedition=\"2024\"\n{workspace}[lib]\nname=\"shared_name\"\n[dependencies]\nlocal={{package=\"local-dependency\",path=\"{dependency_path}\"}}\ncfg-if=\"1\"\n"
        )).expect("write project manifest");
        fs::write(dependency.join("Cargo.toml"), "[package]\nname=\"local-dependency\"\nversion=\"0.1.0\"\nedition=\"2024\"\n[lib]\nname=\"shared_name\"\n")
            .expect("write dependency manifest");
        fs::write(
            dependency.join("src/lib.rs"),
            "pub fn answer() -> u32 { 42 }\n",
        )
        .expect("write dependency source");
        if workspace_members && sibling {
            let member = project.join("member");
            fs::create_dir_all(member.join("src")).expect("create member source directory");
            fs::write(
                member.join("Cargo.toml"),
                "[package]\nname=\"member\"\nversion=\"0.1.0\"\nedition=\"2024\"\n",
            )
            .expect("write member manifest");
            fs::write(member.join("src/lib.rs"), "pub fn member() {}\n")
                .expect("write member source");
        }
        fs::write(
            nested.join("Cargo.toml"),
            "[package]\nname=\"nested\"\nversion=\"0.1.0\"\nedition=\"2024\"\n[workspace]\n",
        )
        .expect("write nested manifest");
        fs::write(nested.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n")
            .expect("write nested source");
        fs::write(
            project.join("src/lib.rs"),
            r#"pub fn answer() -> u32 { local::answer() }
#[test]
fn check() {
    assert_eq!(answer(), 42);
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("nested/Cargo.toml");
    assert!(std::process::Command::new("cargo").args(["build", "--offline", "--manifest-path"])
        .arg(manifest).env_remove("RUSTFLAGS").env_remove("CARGO_ENCODED_RUSTFLAGS")
        .status().expect("run nested Cargo build").success());
    let dependency = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("__LOCAL_PATH__/Cargo.toml");
    assert!(std::process::Command::new("cargo").args(["build", "--offline", "--manifest-path"])
        .arg(dependency).arg("--target-dir").arg("nested/target/cleared-flags")
        .env_remove("RUSTFLAGS").env_remove("CARGO_ENCODED_RUSTFLAGS")
        .status().expect("build local dependency without coverage flags").success());
}
"#.replace("__LOCAL_PATH__", dependency_path),
        )
        .expect("write project source");
        for (name, log) in [("outer", "OUTER_LOG"), ("inner", "INNER_LOG")] {
            let path = root.join(name);
            fs::write(&path, format!("#!/bin/sh\nprintf '%s\\t%s\\n' \"$CARGO_MANIFEST_DIR\" \"$*\" >> \"${log}\"\nexec \"$@\"\n")).expect("write compiler recorder");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
                .expect("make recorder executable");
        }
        let outer_log = root.join("outer.log");
        let inner_log = root.join("inner.log");
        for (iteration, (user_flag, instrument_all)) in [
            ("--cfg=first_configuration", false),
            ("--cfg=second_configuration", false),
            ("--cfg=second_configuration", true),
            ("--cfg=second_configuration", false),
        ]
        .into_iter()
        .enumerate()
        {
            fs::write(&outer_log, "").expect("clear outer log");
            fs::write(&inner_log, "").expect("clear inner log");
            let output = Command::new(env!("CARGO_BIN_EXE_cargo-tarpaulin"))
                .args([
                    "tarpaulin",
                    "--engine",
                    "llvm",
                    "--skip-clean",
                    "--offline",
                    "--out",
                    "Lcov",
                ])
                .args(instrument_all.then_some("--instrument-all"))
                .arg("--manifest-path")
                .arg(project.join("Cargo.toml"))
                .arg("--output-dir")
                .arg(&root)
                .env("CARGO_NET_OFFLINE", "true")
                .env("RUSTFLAGS", user_flag)
                .env_remove("CARGO_ENCODED_RUSTFLAGS")
                .env("RUSTC_WRAPPER", root.join("outer"))
                .env("RUSTC_WORKSPACE_WRAPPER", root.join("inner"))
                .env("OUTER_LOG", &outer_log)
                .env("INNER_LOG", &inner_log)
                .output()
                .expect("run Tarpaulin CLI");
            let diagnostics = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output.status.success(), "{diagnostics}");
            assert!(
                diagnostics.contains("Using RUSTC_WRAPPER for local-package coverage")
                    == !instrument_all,
                "{diagnostics}"
            );
            let outer = fs::read_to_string(&outer_log).expect("read outer log");
            let inner = fs::read_to_string(&inner_log).expect("read inner log");
            let dependency_log = if sibling { &outer } else { &inner };
            let invocations: Vec<_> = dependency_log
                .lines()
                .filter(|line| {
                    line.starts_with(dependency.to_str().expect("UTF-8 fixture path"))
                        && line.contains("--crate-name shared_name")
                        && line.contains(user_flag)
                })
                .collect();
            assert!(
                iteration == 3 || !invocations.is_empty(),
                "dependency must compile for a new configuration: {dependency_log}"
            );
            for invocation in invocations {
                assert!(invocation.contains("-Cinstrument-coverage"), "{invocation}");
                assert!(invocation.contains(user_flag), "{invocation}");
            }
            let registry: Vec<_> = outer
                .lines()
                .filter(|line| line.contains("--crate-name cfg_if"))
                .collect();
            assert!(
                iteration == 3 || !registry.is_empty(),
                "registry dependency must compile for a new configuration: {outer}"
            );
            assert!(
                registry
                    .iter()
                    .all(|line| line.contains("instrument-coverage") == instrument_all),
                "{outer}"
            );
            let app = inner.lines().find(|line| {
                line.starts_with(project.to_str().expect("UTF-8 fixture path"))
                    && line.contains("--crate-name shared_name")
            });
            // Returning to a previous flag set can reuse Cargo's cached artifacts.
            assert!(
                iteration == 3 || app.is_some(),
                "user wrapper must run for app: {inner}"
            );
            if let Some(app) = app {
                assert!(app.contains("-Cinstrument-coverage"), "{app}");
            }
            if user_flag == "--cfg=first_configuration" {
                let cleared = inner
                    .lines()
                    .find(|line| {
                        line.starts_with(dependency.to_str().expect("UTF-8 fixture path"))
                            && line.contains("--crate-name shared_name")
                            && !line.contains(user_flag)
                    })
                    .expect("local dependency must recompile after clearing flags");
                assert!(!cleared.contains("instrument-coverage"), "{cleared}");

                let nested_invocation = inner
                    .lines()
                    .find(|line| line.contains("--crate-name nested"))
                    .expect("nested Cargo must preserve user wrapper");
                assert!(
                    !nested_invocation.contains("instrument-coverage"),
                    "{nested_invocation}"
                );
            }
            let lcov = fs::read_to_string(root.join("lcov.info")).expect("read coverage report");
            assert!(
                lcov.lines()
                    .filter_map(|line| line.strip_prefix("DA:1,"))
                    .any(|hits| hits.parse::<u64>().expect("numeric LCOV count") > 0),
                "{diagnostics}\nLCOV:\n{lcov}"
            );
        }
        fs::remove_dir_all(root).expect("remove fixture");
    }
}

pub(crate) fn set_env_var<K: AsRef<OsStr>, V: AsRef<OsStr>>(key: K, value: V) {
    unsafe {
        env::set_var(key, value);
    }
}

pub(crate) fn remove_env_var<K: AsRef<OsStr>>(key: K) {
    unsafe {
        env::remove_var(key);
    }
}

pub fn check_percentage_with_cli_args(
    minimum_coverage: f64,
    has_lines: bool,
    args: &[String],
) -> TraceMap {
    let restore_dir = env::current_dir().unwrap();
    let args = TarpaulinCli::parse_from(args);

    let mut configs = ConfigWrapper::from(args.config).0;
    let mut res = TraceMap::new();
    for config in &mut configs {
        config.set_clean(false);
        let (t, _) = launch_tarpaulin(config, &None).unwrap();
        res.merge(&t);
    }
    res.dedup();
    env::set_current_dir(restore_dir).unwrap();
    if has_lines {
        assert!(
            res.coverage_percentage() >= minimum_coverage,
            "Assertion failed {} >= {}",
            res.coverage_percentage(),
            minimum_coverage
        );
        assert!(res.total_coverable() > 0);
    }
    res
}

pub fn run_config(project_name: &str, mut config: Config) {
    config.test_timeout = Duration::from_secs(60);
    let restore_dir = env::current_dir().unwrap();
    let test_dir = get_test_path(project_name);
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    env::set_current_dir(config.root()).unwrap();
    config.set_clean(false);

    run(&[config]).unwrap();

    env::set_current_dir(restore_dir).unwrap();
}

pub fn check_percentage_with_config(
    project_name: &str,
    minimum_coverage: f64,
    has_lines: bool,
    mut config: Config,
) -> TraceMap {
    config.test_timeout = Duration::from_secs(60);
    let restore_dir = env::current_dir().unwrap();
    let test_dir = get_test_path(project_name);
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    config.set_clean(false);

    // Note to contributors. If an integration test fails, uncomment this to be able to see the
    // tarpaulin logs
    //cargo_tarpaulin::setup_logging(true, true, false);
    let event_log = if config.dump_traces {
        let mut paths = HashSet::new();
        paths.insert(config.manifest());
        Some(EventLog::new(paths, &config))
    } else {
        None
    };

    let (res, ret) = launch_tarpaulin(&config, &event_log).unwrap();
    assert_eq!(ret, 0);

    env::set_current_dir(restore_dir).unwrap();
    if has_lines {
        assert!(res.total_coverable() > 0);
        assert!(
            res.coverage_percentage() >= minimum_coverage,
            "Assertion failed {} >= {}",
            res.coverage_percentage(),
            minimum_coverage
        );
    } else {
        assert_eq!(res.total_coverable(), 0);
    }
    res
}

pub fn check_percentage(project_name: &str, minimum_coverage: f64, has_lines: bool) -> TraceMap {
    let mut config = Config::default();
    config.set_include_tests(true);
    config.set_clean(false);
    config.dump_traces = true;
    check_percentage_with_config(project_name, minimum_coverage, has_lines, config)
}

fn host_target() -> String {
    let output = Command::new("rustc")
        .arg("-vV")
        .output()
        .expect("rustc -vV should run to discover the host target");
    assert!(output.status.success(), "rustc -vV should succeed");
    let stdout = String::from_utf8(output.stdout).expect("rustc -vV should print utf8");
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .expect("rustc -vV should print a host target")
        .to_string()
}

fn target_runner_env_key(target: &str) -> String {
    target_env_key(target, "RUNNER")
}

fn target_rustflags_env_key(target: &str) -> String {
    target_env_key(target, "RUSTFLAGS")
}

fn target_env_key(target: &str, suffix: &str) -> String {
    let mut target = target.replace(['-', '.'], "_");
    target.make_ascii_uppercase();
    format!("CARGO_TARGET_{target}_{suffix}")
}

fn command_succeeds(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn nightly_wasm_target_installed() -> bool {
    let output = match Command::new("rustup")
        .args(["+nightly", "target", "list", "--installed"])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return false,
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line == "wasm32-unknown-unknown")
}

fn unique_temp_dir(prefix: &str) -> std::path::PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time should be after the unix epoch")
        .as_nanos();
    env::temp_dir().join(format!("{prefix}_{}_{}", process::id(), timestamp))
}

rusty_fork_test! {

#[test]
fn incorrect_manifest_path() {
    let mut config = Config::default();
    let mut invalid = config.manifest();
    invalid.push("__invalid_dir__");
    config.set_manifest(invalid);
    config.set_clean(false);
    let launch = launch_tarpaulin(&config, &None);
    assert!(launch.is_err());
}

#[test]
fn proc_macro_link() {
    let mut config = Config::default();
    config.test_timeout = Duration::from_secs(60);
    config.set_clean(false);
    let test_dir = get_test_path("proc_macro");
    config.set_manifest(test_dir.join("Cargo.toml"));
    assert!(launch_tarpaulin(&config, &None).is_ok());
}

#[test]
fn array_coverage() {
    check_percentage("arrays", 1.0f64, true);
}

#[test]
fn lets_coverage() {
    check_percentage("lets", 1.0f64, true);
}

#[test]
fn picking_up_shared_objects() {
    // Need a project which uses a build script and adds a library to the linker directives.
    check_percentage("sqlite-sys-test", 1.0f64, true);
}

// Just for linux if we have ptrace as default
#[test]
fn llvm_sanity_test() {
    let mut config = Config::default();
    config.set_engine(TraceEngine::Llvm);
    config.follow_exec = true;
    config.set_include_tests(true);
    config.set_clean(false);

    check_percentage_with_config("structs", 1.0f64, true, config.clone());
    check_percentage_with_config("ifelse", 1.0f64, true, config.clone());
    check_percentage_with_config("returns", 1.0f64, true, config.clone());
    check_percentage_with_config("follow_exe", 1.0f64, true, config);
}

/// LLVM test processes must inherit environment values byte for byte on Unix.
#[test]
#[cfg(unix)]
fn llvm_preserves_non_utf8_environment() {
    use std::os::unix::ffi::OsStrExt;

    set_env_var("TEST_BYTES", OsStr::from_bytes(b"\xff"));
    let mut config = Config::default();
    config.set_engine(TraceEngine::Llvm);
    config.set_include_tests(true);
    check_percentage_with_config("non_utf8_env", 1.0, true, config);
}

/// Explicitly exercises the ptrace engine on platforms where it is available, even if the
/// platform's default engine is LLVM.
#[test]
#[cfg(ptrace_supported)]
fn ptrace_sanity_test() {
    let mut config = Config::default();
    config.set_engine(TraceEngine::Ptrace);
    config.set_include_tests(true);
    config.set_clean(false);

    check_percentage_with_config("structs", 1.0f64, true, config);
}

/// Exercises ptrace handling for a project binary spawned by a test.
#[test]
#[cfg(ptrace_supported)]
fn ptrace_follow_exec_sanity_test() {
    let mut config = Config::default();
    config.set_engine(TraceEngine::Ptrace);
    config.follow_exec = true;
    config.set_include_tests(true);
    config.set_clean(false);

    check_percentage_with_config("follow_exe", 1.0f64, true, config);
}

#[test]
fn llvm_respects_feature_gated_modules() {
    let mut config = Config::default();
    config.set_engine(TraceEngine::Llvm);
    config.set_include_tests(true);
    config.set_clean(false);

    let without_feature = check_percentage_with_config(
        "feature_gated_module",
        1.0f64,
        true,
        config.clone(),
    );
    let root = get_test_path("feature_gated_module");
    assert!(!without_feature.contains_file(&root.join("src/optional.rs")));

    config.features = Some("optional".to_string());
    let with_feature = check_percentage_with_config(
        "feature_gated_module",
        0.4f64,
        true,
        config.clone(),
    );
    assert!(with_feature.contains_file(&root.join("src/optional.rs")));

    config.features = Some("feature_a".to_string());
    let with_transitive_feature =
        check_percentage_with_config("feature_gated_module", 0.2f64, true, config);
    assert!(with_transitive_feature.contains_file(&root.join("src/transitive.rs")));
}

#[test]
fn llvm_uses_configured_target_runner() {
    let temp_dir = unique_temp_dir("tarpaulin_target_runner");
    fs::create_dir_all(&temp_dir).expect("test should create its temp directory");

    let runner_manifest = get_test_path("target_runner").join("Cargo.toml");
    let runner_target_dir = temp_dir.join("runner_target");
    let runner_build = Command::new("cargo")
        .args(["build", "--manifest-path"])
        .arg(&runner_manifest)
        .arg("--target-dir")
        .arg(&runner_target_dir)
        .status()
        .expect("runner fixture should build");
    assert!(runner_build.success(), "runner fixture build should succeed");

    let runner = runner_target_dir
        .join("debug")
        .join(format!("target_runner{}", env::consts::EXE_SUFFIX));
    assert!(runner.is_file(), "runner fixture binary should exist");

    let host = host_target();
    let runner_env = target_runner_env_key(&host);
    let previous_runner = env::var_os(&runner_env);
    let previous_marker = env::var_os("TARPAULIN_RUNNER_MARKER");
    let marker = temp_dir.join("runner.marker");

    set_env_var(&runner_env, &runner);
    set_env_var("TARPAULIN_RUNNER_MARKER", &marker);

    let mut config = Config::default();
    config.set_engine(TraceEngine::Llvm);
    config.set_include_tests(true);
    config.set_clean(false);
    config.target = Some(host);
    check_percentage_with_config("simple_project", 0.5f64, true, config);

    match previous_runner {
        Some(value) => set_env_var(&runner_env, value),
        None => remove_env_var(&runner_env),
    }
    match previous_marker {
        Some(value) => set_env_var("TARPAULIN_RUNNER_MARKER", value),
        None => remove_env_var("TARPAULIN_RUNNER_MARKER"),
    }

    assert!(marker.is_file(), "target runner should write its marker");
    let _ = fs::remove_dir_all(temp_dir);
}

#[cfg_attr(not(ptrace_supported), test)]
#[should_panic]
fn ptrace_not_unsupported_system() {
    let config = Config::default();
    config.set_engine(TraceEngine::Ptrace);

    run_config("simple_project", config);
}

#[test]
fn struct_expr_coverage() {
    check_percentage("structs", 1.0f64, true);
}

#[test]
fn ifelse_expr_coverage() {
    check_percentage("ifelse", 1.0f64, true);
}

#[test]
fn returns_expr_coverage() {
    check_percentage("returns", 1.0f64, true);
}

#[test]
fn loops_expr_coverage() {
    check_percentage("loops", 1.0f64, true);
}

#[test]
fn loops_assigns_coverage() {
    check_percentage("assigns", 1.0f64, true);
}

#[test]
fn paths_coverage() {
    check_percentage("paths", 1.0f64, true);
}

#[test]
fn futures_coverage() {
    check_percentage("futures", 1.0f64, true);
}

#[test]
fn breaks_expr_coverage() {
    check_percentage("breaks", 0.95f64, true);
}

#[test]
fn continues_expr_coverage() {
    check_percentage("continues", 1.0f64, true);
}

#[test]
fn boxes_coverage() {
    check_percentage("boxes", 1.0f64, true);
}

#[test]
fn method_calls_expr_coverage() {
    check_percentage("method_calls", 1.0f64, true);
}

#[test]
fn config_file_coverage() {
    let test_dir = get_test_path("configs");
    let mut args = vec![
        "tarpaulin".to_string(),
        "--include-tests".to_string(),
        "--root".to_string(),
        test_dir.display().to_string(),
    ];
    check_percentage_with_cli_args(1.0f64, true, &args);
    args.push("--ignore-config".to_string());
    check_percentage_with_cli_args(0.0f64, true, &args);
}

#[test]
fn issue_966_follow_exec() {
    let test_dir = get_test_path("follow_exec_issue966");
    let args = vec![
        "tarpaulin".to_string(),
        "--include-tests".to_string(),
        "--root".to_string(),
        test_dir.display().to_string(),
        "--post-test-delay".to_string(),
        10.to_string(),
    ];
    check_percentage_with_cli_args(1.0f64, true, &args);
}

#[test]
fn rustflags_config_coverage() {
    let test_dir = get_test_path("multiple_rustflags");
    let mut args = vec![
        "tarpaulin".to_string(),
        "--include-tests".to_string(),
        "--root".to_string(),
        test_dir.display().to_string(),
    ];
    check_percentage_with_cli_args(1.0f64, true, &args);
    args.push("--ignore-config".to_string());
    check_percentage_with_cli_args(0.0f64, false, &args);
}

#[test]
fn match_expr_coverage() {
    check_percentage("matches", 1.0f64, true);
}

#[test]
fn cargo_run_coverage() {
    let mut config = Config::default();
    config.command = Mode::Build;
    config.set_clean(false);
    check_percentage_with_config("run_coverage", 1.0f64, true, config);
}

#[test]
//#[cfg(not(windows))] // TODO fix
fn examples_coverage() {
    let test = "example_test";
    check_percentage(test, 0.0f64, true);

    let mut config = Config::default();
    config.run_types = vec![RunType::Examples];
    config.set_clean(false);
    config.set_include_tests(true);
    check_percentage_with_config(test, 1.0f64, true, config.clone());

    config.run_types.clear();
    config.example_names.insert("say_hello".to_string());
    check_percentage_with_config(test, 1.0f64, true, config);
}

#[test]
fn access_env_var() {
    // This test is mainly to check that expected environment variables are present
    // using `CARGO_BIN_EXE_<name>` to test
    let test = "env_var";
    check_percentage(test, 1.0f64, true);
}

#[test]
fn cargo_bin_exe_runtime_env() {
    let mut config = Config::default();
    config.set_include_tests(true);
    config.set_clean(false);
    run_config("cargo_bin_exe_runtime", config);
}

/// The only test eligible for coverage has `cfg_attr(tarpaulin, ignore)`.
/// The other two functions are excluded by their cfg attributes in both runs.
#[test]
fn tarpaulin_attrs() {
    check_percentage("tarpaulin_attrs", 0.0, false);

    let mut config = Config::default();
    config.set_include_tests(true);
    config.run_ignored = true;
    check_percentage_with_config("tarpaulin_attrs", 1.0, true, config);
}

#[test]
#[cfg(nightly)]
fn tarpaulin_tool_attr() {
    check_percentage("tool_attr", 0.0f64, false);
}

#[test]
#[cfg(nightly)]
fn filter_with_inner_attributes() {
    check_percentage("filter_inner_modules", 0.0f64, false);
}

#[test]
fn cargo_home_filtering() {
    let new_home =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/HttptestAndReqwest/new_home");
    let previous = env::var("CARGO_HOME");

    let mut config = Config::default();
    config.test_timeout = Duration::from_secs(60);
    config.set_clean(false);
    config.set_include_tests(true);
    let restore_dir = env::current_dir().unwrap();
    let test_dir = get_test_path("HttptestAndReqwest");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);

    set_env_var("CARGO_HOME", new_home.display().to_string());
    let run = launch_tarpaulin(&config, &None);
    let _ = fs::remove_dir_all(&new_home);
    match previous {
        Ok(s) => set_env_var("CARGO_HOME", s),
        Err(_) => {
            remove_env_var("CARGO_HOME");
        }
    }
    let (res, _) = run.unwrap();

    env::set_current_dir(restore_dir).unwrap();

    assert_eq!(res.iter().count(), 1);
}

#[test]
fn rustflags_handling() {
    remove_env_var("RUSTFLAGS");
    check_percentage("rustflags", 1.0f64, true);
    set_env_var("RUSTFLAGS", "--cfg=foo");
    let mut config = Config::default();
    config.set_clean(false);

    let restore_dir = env::current_dir().unwrap();
    let test_dir = get_test_path("rustflags");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);

    let res = launch_tarpaulin(&config, &None);
    env::set_current_dir(&restore_dir).unwrap();
    remove_env_var("RUSTFLAGS");
    assert!(res.is_err() || res.unwrap().1 != 0);

    let (_, ret) = launch_tarpaulin(&config, &None).unwrap();
    env::set_current_dir(&restore_dir).unwrap();
    assert_eq!(ret, 0);
}

/// Cargo selects host rustflags by default and uses build flags as a fallback.
#[test]
fn host_rustflags_without_explicit_target() {
    use cargo_tarpaulin::cargo::{get_cargo_config, rust_flags};

    remove_env_var("RUSTFLAGS");
    remove_env_var("CARGO_ENCODED_RUSTFLAGS");
    remove_env_var("CARGO_BUILD_TARGET");
    remove_env_var("CARGO_BUILD_RUSTFLAGS");
    let host = host_target();
    remove_env_var(target_rustflags_env_key(&host));
    let dir = tempfile::tempdir().expect("create host rustflags project");
    let manifest = dir.path().join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname = 'host_flags'\nversion = '0.1.0'\n[lib]\npath = 'lib.rs'\n[workspace]\n",
    )
    .expect("write manifest");
    fs::write(dir.path().join("lib.rs"), "").expect("write library");
    fs::create_dir(dir.path().join(".cargo")).expect("create Cargo config directory");
    let path = dir.path().join(".cargo/config.toml");
    let host_flags = format!("[target.{host}]\nrustflags = ['--cfg=from_host']\n");
    fs::write(&path, &host_flags).expect("write host rustflags");

    let mut config = Config::default();
    config.set_manifest(manifest);
    let flags = |config: &Config| rust_flags(config, &get_cargo_config(config));
    assert!(flags(&config).contains("--cfg=from_host"));
    config.target = Some(host);
    assert!(flags(&config).contains("--cfg=from_host"));
    config.target = Some("wasm32-unknown-unknown".to_owned());
    assert!(!flags(&config).contains("--cfg=from_host"));

    config.target = None;
    fs::write(&path, format!("[build]\ntarget = 'wasm32-unknown-unknown'\n{host_flags}"))
        .expect("configure cross-compilation");
    assert!(!flags(&config).contains("--cfg=from_host"));

    fs::write(path, "[build]\nrustflags = ['-Clink-arg=example.o']\n")
        .expect("write build rustflags");
    assert_eq!(flags(&config).matches("-Clink-arg=example.o").count(), 1);
}

/// Cargo config can supply multiple linker arguments with the same rustc flag.
#[test]
#[cfg(target_os = "linux")]
fn repeated_link_args_from_cargo_config() {
    // An outer tarpaulin run supplies RUSTFLAGS, which would override the fixture's
    // Cargo config. This test runs in its own rusty-fork process.
    remove_env_var("RUSTFLAGS");
    remove_env_var("CARGO_ENCODED_RUSTFLAGS");
    let config = Config::default();
    config.set_engine(TraceEngine::Llvm);
    check_percentage_with_config("repeated_link_args", 1.0, true, config);
}

#[test]
fn follow_exes_down() {
    let mut config = Config::default();
    config.follow_exec = true;
    config.set_clean(false);
    config.set_include_tests(true);
    check_percentage_with_config("follow_exe", 1.0f64, true, config);
}

#[test]
fn handle_module_level_exclude_attrs() {
    check_percentage("crate_level_ignores", 1.0f64, true);
}

#[test]
fn module_name_clashes() {
    // Make sure the exclusions are correct
    let mut config = Config::default();
    config.set_include_tests(false);
    config.set_clean(false);
    let map = check_percentage_with_config("module_name_clashes", 1.0f64, true, config);

    println!("{:?}", map.files());

    let root = get_test_path("module_name_clashes");

    assert!(map.contains_file(&root.join("src/foo/overhere.rs")));
    assert!(map.contains_file(&root.join("src/foo/boo.rs")));
    assert!(!map.contains_file(&root.join("src/foo/bar/overhere/boo.rs")));
}

#[test]
#[cfg(unix)]
fn handle_forks() {
    let mut config = Config::default();
    config.set_clean(false);
    config.set_include_tests(true);
    config.post_test_delay = Some(Duration::from_secs(10));
    // Some false negatives on more recent compilers so lets just aim for above a reasonable threshold and 0 return code
    check_percentage_with_config("fork-test", 0.78f64, true, config);
}

#[test]
fn no_test_args() {
    let test_dir = get_test_path("no_test_args");
    let args = vec![
        "tarpaulin".to_string(),
        "--root".to_string(),
        test_dir.display().to_string(),
        "--implicit-test-threads".to_string(),
        "--include-tests".to_string(),
    ];
    check_percentage_with_cli_args(1.0, true, &args);
}

#[test]
fn dot_rs_in_dir_name() {
    // issue #857
    let mut config = Config::default();
    config.set_clean(false);
    config.set_include_tests(true);

    let restore_dir = env::current_dir().unwrap();
    let test_dir = get_test_path("not_a_file.rs");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);

    let (res, _ret) = launch_tarpaulin(&config, &None).unwrap();
    env::set_current_dir(&restore_dir).unwrap();

    assert_eq!(res.files().len(), 1);

    for dir in get_source_walker(&config) {
        assert!(dir.path().is_file());
    }
}

#[test]
#[cfg(unix)]
#[cfg(not(tarpaulin))]
fn kill_used_in_test() {
    let mut config = Config::default();
    if config.engine() == TraceEngine::Llvm {
        println!("Tests using signals are not supported");
        return;
    }

    config.follow_exec = true;
    config.set_clean(false);
    config.set_include_tests(true);
    // Currently 2 false negatives, but if it was only covering the integration test max coverage
    // is 75% so this is high enough to prove it works
    check_percentage_with_config("kill_proc", 0.9f64, true, config);
}


#[test]
fn doc_test_bootstrap() {
    let mut config = Config::default();
    config.verbose = true;
    config.set_clean(false);
    config.test_timeout = Duration::from_secs(60);
    let test_dir = get_test_path("doc_coverage");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);

    config.run_types = vec![RunType::Doctests];

    set_env_var("RUSTC_BOOTSTRAP", "1");

    let (_res, ret) = launch_tarpaulin(&config, &None).unwrap();
    assert_eq!(ret, 0);
}

#[test]
#[cfg(windows)]
fn sanitised_paths() {
    let test_dir = get_test_path("assigns");
    let report_dir = test_dir.join("reports");
    let mut config = Config::default();
    config.set_engine(TraceEngine::Llvm);
    config.set_include_tests(true);
    config.set_clean(false);
    config.generate.push(OutputFile::Lcov);
    config.generate.push(OutputFile::Html);
    config.generate.push(OutputFile::Xml);
    config.generate.push(OutputFile::Json);
    let _ = fs::remove_dir_all(&report_dir);
    let _ = fs::create_dir(&report_dir);
    config.output_directory = Some(report_dir.clone());

    config.test_timeout = Duration::from_secs(60);
    let restore_dir = env::current_dir().unwrap();
    let test_dir = get_test_path("assigns");
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    env::set_current_dir(format!(r#"\\?\{}"#, config.root().display())).unwrap();
    config.set_manifest(PathBuf::from(format!(r#"\\?\{}"#, config.manifest().display())));
    config.set_clean(false);

    println!("{:#?}", config);
    run(&[config]).unwrap();

    env::set_current_dir(restore_dir).unwrap();

    println!("Look at reports");
    let mut count = 0;
    let bad_path_regex = Regex::new(r#"\\\\\?\\\w:\\"#).unwrap();
    for entry in fs::read_dir(&report_dir).unwrap() {
        let entry = entry.unwrap().path();
        if !entry.is_dir() {
            count += 1;
            println!("Checking: {}", entry.display());
            let f = fs::File::open(entry).unwrap();
            if let Ok(s) = io::read_to_string(f) {
                assert!(!s.is_empty());
                assert!(bad_path_regex.find(&s).is_none());
            } else {
                println!("Not unicode");
            }
        }
    }
    assert_eq!(count, 4);
}

#[test]
fn output_dir_workspace() {
    let test_dir = get_test_path("workspace");
    let report_dir = test_dir.join("reports");
    let mut config = Config::default();
    config.set_engine(TraceEngine::Llvm);
    config.set_include_tests(true);
    config.set_clean(false);
    config.dump_traces = true;
    config.generate.push(OutputFile::Lcov);
    config.generate.push(OutputFile::Html);
    config.generate.push(OutputFile::Xml);
    config.generate.push(OutputFile::Json);
    config.generate.push(OutputFile::Markdown);
    let _ = fs::remove_dir_all(&report_dir);
    let _ = fs::create_dir(&report_dir);
    config.output_directory = Some(report_dir.clone());

    config.test_timeout = Duration::from_secs(60);

    run_config("workspace", config);

    let mut output = HashSet::new();
    for entry in fs::read_dir(&report_dir).unwrap() {
        let entry = entry.unwrap().path();
        if !entry.is_dir() {
            let file_name = entry.file_name().unwrap().to_string_lossy().to_string();
            output.insert(file_name);
        }
    }
    println!("{:?}", output);
    assert!(output.remove("cobertura.xml"));
    assert!(output.remove("lcov.info"));
    assert!(output.remove("tarpaulin-report.html"));
    assert!(output.remove("tarpaulin-report.json"));
    assert!(output.remove("tarpaulin-report.md"));
    assert_eq!(output.len(), 1);

    for event_log in &output {
        let events = report_dir.join(event_log);
        let log = fs::read(events).unwrap();
        // We can deserialize event log so it must be good
        serde_json::from_slice::<EventLog>(log.as_slice()).unwrap();
    }
}

#[test]
fn stripped_crate() {
    let mut config = Config::default();
    config.verbose = true;
    config.set_clean(false);
    config.test_timeout = Duration::from_secs(60);

    check_percentage_with_config("stripped", 0.9, true, config);
}


#[test]
fn workspace_no_fail_fast() {
    let mut config = Config::default();
    config.set_clean(false);
    config.set_include_tests(true);
    config.no_fail_fast = true;

    let test_dir = get_test_path("workspace_with_fail_tests");
    env::set_current_dir(&test_dir).unwrap();
    let mut manifest = test_dir;
    manifest.push("Cargo.toml");
    config.set_manifest(manifest);
    config.packages = vec!["bar".to_string(), "foo".to_string()];
    let result = launch_tarpaulin(&config, &None);
    let (result, ret) = result.expect("Test failed");
    let files = result.files();
    assert!(files.iter().any(|f| f.ends_with("foo/src/lib.rs")));
    assert!(ret != 0);
}

#[test]
fn warning_flags_in_config() {
    check_percentage("config_warnings", 1.0f64, true);
}

#[test]
fn cargo_config_env_section() {
    set_env_var("DEFAULT_VAR", "inherited");
    set_env_var("FORCED_VAR", "inherited");
    set_env_var("RUST_TEST_THREADS", "3");
    check_percentage("cargo_config_env", 1.0f64, true);
}

#[test]
fn workspace_default_members() {
    let mut config = Config::default();
    config.set_clean(false);
    config.set_include_tests(true);

    let only_default = check_percentage_with_config("default_members", 1.0f64, true, config.clone());

    let files = only_default.files();
    assert_eq!(files.len(), 1);
    assert!(files[0].ends_with(Path::new("workspace_1/src/lib.rs")));

    config.all= true;

    let all = check_percentage_with_config("default_members", 1.0f64, true, config);

    let files = all.files();
    assert_eq!(files.len(), 2);
    // We use a BTreeMap so they'll be alphabetically ordered
    assert!(files[0].ends_with(Path::new("workspace_1/src/lib.rs")));
    assert!(files[1].ends_with(Path::new("workspace_2/src/lib.rs")));
}

}

#[test]
fn llvm_wasm_coverage_uses_target_runner_and_target_rustflags() {
    const WASM_TARGET: &str = "wasm32-unknown-unknown";

    if !command_succeeds("wasm-bindgen-test-runner", &["--version"]) {
        eprintln!("skipping wasm coverage integration test: wasm-bindgen-test-runner not found");
        return;
    }
    if !nightly_wasm_target_installed() {
        eprintln!("skipping wasm coverage integration test: nightly wasm32 target not installed");
        return;
    }

    let output_dir = unique_temp_dir("tarpaulin_wasm_coverage");
    fs::create_dir_all(&output_dir).expect("test should create report output directory");

    let test_dir = get_test_path("wasm_coverage");
    let cargo_tarpaulin = env::var_os("CARGO_BIN_EXE_cargo-tarpaulin")
        .expect("cargo should expose the cargo-tarpaulin binary path to integration tests");
    let output = Command::new(cargo_tarpaulin)
        .arg("tarpaulin")
        .args(["--engine", "llvm"])
        .args(["--target", WASM_TARGET])
        .arg("--manifest-path")
        .arg(test_dir.join("Cargo.toml"))
        .args(["--out", "Lcov"])
        .arg("--output-dir")
        .arg(&output_dir)
        .arg("--skip-clean")
        .env(target_runner_env_key(WASM_TARGET), "wasm-bindgen-test-runner")
        .env(
            target_rustflags_env_key(WASM_TARGET),
            "-Zno-profiler-runtime -Clink-args=--no-gc-sections --cfg=wasm_bindgen_unstable_test_coverage",
        )
        .env("RUSTUP_TOOLCHAIN", "nightly")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .output()
        .expect("wasm tarpaulin run should start");

    assert!(
        output.status.success(),
        "wasm tarpaulin run should succeed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let lcov = fs::read_to_string(output_dir.join("lcov.info"))
        .expect("wasm tarpaulin run should write lcov output");
    let source = test_dir.join("src/lib.rs");
    assert!(
        lcov.contains(&format!("SF:{}", source.display())),
        "lcov output should include the wasm fixture source file"
    );
    assert!(lcov.contains("DA:1,1"));
    assert!(lcov.contains("DA:2,1"));
    assert!(lcov.contains("DA:5,0"));
    assert!(lcov.contains("DA:6,0"));

    let _ = fs::remove_dir_all(output_dir);
}
