use crate::config::Config;
use std::collections::HashMap;
use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tracing::{info, warn};

pub(super) const ACTIVE_WRAPPER_ENV: &str = "__TARPAULIN_ACTIVE_WRAPPER";

#[derive(Debug, Default)]
pub struct CargoConfigFields {
    pub rust_doc_flags: Vec<String>,
    pub rust_flags: Vec<String>,
    pub target_rust_flags: Vec<String>,
    pub env_vars: HashMap<String, String>,
    pub target_runner: Option<CargoTargetRunner>,
    // Keep the allowlist available to rustc wrappers and nested Cargo builds.
    pub(crate) local_packages_file: Option<tempfile::NamedTempFile>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CargoTargetRunner {
    pub path: PathBuf,
    pub args: Vec<OsString>,
}

fn resolve_value(path: &Path, name: &str, value: &cargo_config2::EnvConfigValue) -> Option<String> {
    if value.force || env::var(name).is_err() {
        if value.relative {
            Some(path.join(&value.value).display().to_string())
        } else {
            Some(value.value.as_os_str().to_string_lossy().to_string())
        }
    } else {
        None
    }
}

// https://doc.rust-lang.org/cargo/reference/config.html

fn target_env_key(target: &str, suffix: &str) -> String {
    let mut target = target.replace(['-', '.'], "_");
    target.make_ascii_uppercase();
    format!("CARGO_TARGET_{target}_{suffix}")
}

fn target_rustflags_env(target: &str) -> Option<Vec<String>> {
    env::var(target_env_key(target, "RUSTFLAGS"))
        .ok()
        .map(|flags| flags.split_whitespace().map(str::to_string).collect())
}

pub fn get_cargo_config(config: &Config) -> CargoConfigFields {
    let cargo_config = match cargo_config2::Config::load_with_cwd(config.root()) {
        Ok(c) => c,
        Err(e) => {
            warn!("Unable to read cargo configs: {}", e);
            return Default::default();
        }
    };

    let mut result = CargoConfigFields::default();
    if let Some(rust_flags) = cargo_config.build.rustflags.as_ref() {
        result.rust_flags = rust_flags.flags.clone();
    }
    if let Some(rust_flags) = cargo_config.build.rustdocflags.as_ref() {
        result.rust_doc_flags = rust_flags.flags.clone();
    }
    let root = config.root();
    for (key, value) in &cargo_config.env {
        if let Some(value) = resolve_value(&root, key.as_str(), value) {
            result.env_vars.insert(key.to_string(), value);
        }
    }
    let targets = cargo_config
        .build_target_for_config(config.target.as_deref())
        .unwrap_or_else(|e| {
            warn!("Unable to resolve Cargo build target: {}", e);
            Vec::new()
        });
    // A single CARGO_ENCODED_RUSTFLAGS cannot express different flags for multiple targets.
    if let [target] = targets.as_slice() {
        if env::var_os("RUSTFLAGS").is_some() || env::var_os("CARGO_ENCODED_RUSTFLAGS").is_some() {
            if let Some(rust_flags) = target_rustflags_env(target.triple()) {
                result.target_rust_flags = rust_flags;
            }
        } else {
            match cargo_config.rustflags(target) {
                // The resolver falls back to build.rustflags. Appending those again would
                // pass repeatable options such as -Clink-arg to the linker twice.
                Ok(Some(rust_flags)) if rust_flags.flags != result.rust_flags => {
                    result.target_rust_flags = rust_flags.flags;
                }
                Ok(_) => {}
                Err(e) => warn!("Unable to read target rustflags from cargo config: {}", e),
            }
        }
    }
    if let Some(target) = config
        .target
        .as_deref()
        .or_else(|| cargo_config.host_triple().ok())
    {
        match cargo_config.runner(target) {
            Ok(Some(runner)) => {
                info!("Will execute tests with {}", runner.path.display());
                result.target_runner = Some(CargoTargetRunner {
                    path: runner.path,
                    args: runner.args,
                });
            }
            Ok(None) => {}
            Err(e) => warn!("Unable to read target runner from cargo config: {}", e),
        }
    }

    result
}

pub(super) fn configure_coverage_wrapper(
    config: &Config,
    metadata: &cargo_metadata::Metadata,
    result: &mut CargoConfigFields,
) -> io::Result<()> {
    // A library caller's executable need not implement our compiler protocol.
    let Ok(executable) = env::var("__TARPAULIN_WRAPPER_EXE") else {
        return Ok(());
    };
    if config.engine() != crate::config::TraceEngine::Llvm || config.instrument_all {
        return Ok(());
    }
    let cargo_config =
        cargo_config2::Config::load_with_cwd(config.root()).map_err(io::Error::other)?;
    let configured_wrapper = cargo_config.build.rustc_wrapper.as_deref();
    let active_wrapper = env::var_os(ACTIVE_WRAPPER_ENV);
    // Nested coverage runs replace the outer Tarpaulin wrapper. Chaining to
    // it would make it read itself as the previous wrapper and recurse.
    let previous_wrapper = match (configured_wrapper, active_wrapper.as_deref()) {
        (Some(configured), Some(active)) if configured == Path::new(active) => {
            env::var("__TARPAULIN_PREVIOUS_WRAPPER").unwrap_or_default()
        }
        (configured, _) => configured
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    let directories: Vec<_> = metadata
        .packages
        .iter()
        .filter(|package| package.source.is_none())
        .map(|package| {
            package
                .manifest_path
                .parent()
                .expect("Cargo manifest has a parent directory")
                .as_str()
        })
        .collect();
    // A large workspace can exceed the OS limit for a single environment value.
    let mut packages_file = tempfile::Builder::new()
        .prefix("tarpaulin-packages-")
        .tempfile()?;
    packages_file.write_all(
        serde_json::to_string(&directories)
            .expect("package paths serialize to JSON")
            .as_bytes(),
    )?;
    result.env_vars.insert(
        "__TARPAULIN_LOCAL_PACKAGES_FILE".into(),
        packages_file.path().to_string_lossy().into_owned(),
    );
    result.local_packages_file = Some(packages_file);
    info!("Using RUSTC_WRAPPER for local-package coverage");
    result
        .env_vars
        .insert(ACTIVE_WRAPPER_ENV.into(), executable.clone());
    result.env_vars.insert("RUSTC_WRAPPER".into(), executable);
    result
        .env_vars
        .insert("__TARPAULIN_PREVIOUS_WRAPPER".into(), previous_wrapper);
    result.env_vars.insert(
        "__TARPAULIN_COVERAGE_FLAGS".into(),
        super::llvm_coverage_rustflag().trim().into(),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn make_temp_dir(prefix: &str) -> PathBuf {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after the unix epoch")
            .as_nanos();
        let dir = env::temp_dir().join(format!("{prefix}_{timestamp}"));
        fs::create_dir_all(&dir).expect("test should create temp dir");
        dir
    }

    fn target_runner_env_key(target: &str) -> String {
        target_env_key(target, "RUNNER")
    }

    fn target_rustflags_env_key(target: &str) -> String {
        target_env_key(target, "RUSTFLAGS")
    }

    fn temp_manifest_root(prefix: &str) -> PathBuf {
        let root = make_temp_dir(prefix);
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"runner_target_test\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        )
        .expect("test should write a cargo manifest");
        root
    }

    fn restore_env_var(key: &str, previous: Option<OsString>) {
        unsafe {
            match previous {
                Some(value) => env::set_var(key, value),
                None => env::remove_var(key),
            }
        }
    }

    #[test]
    fn target_runner_env_for_other_target_is_ignored() {
        let _lock = ENV_LOCK
            .lock()
            .expect("env test lock should not be poisoned");
        let root = temp_manifest_root("tarpaulin_other_target_runner");

        let runner_key = "CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER";
        let previous_runner = env::var_os(runner_key);
        unsafe {
            env::set_var(runner_key, "runner-for-the-wrong-target");
        }

        let mut matching_config = Config::default();
        matching_config.set_manifest(root.join("Cargo.toml"));
        matching_config.target = Some("wasm32-unknown-unknown".to_string());
        let matching_cargo_config = get_cargo_config(&matching_config);

        let mut other_config = Config::default();
        other_config.set_manifest(root.join("Cargo.toml"));
        other_config.target = Some("x86_64-unknown-linux-gnu".to_string());
        let other_cargo_config = get_cargo_config(&other_config);

        restore_env_var(runner_key, previous_runner);
        let _ = fs::remove_dir_all(root);

        let matching_runner = matching_cargo_config
            .target_runner
            .expect("runner env should resolve for its matching target");
        assert_eq!(
            matching_runner.path,
            PathBuf::from("runner-for-the-wrong-target")
        );
        assert_eq!(other_cargo_config.target_runner, None);
    }

    #[test]
    fn target_rustflags_env_for_matching_target_is_used() {
        let _lock = ENV_LOCK
            .lock()
            .expect("env test lock should not be poisoned");
        let root = temp_manifest_root("tarpaulin_target_rustflags");

        let rustflags_key = target_rustflags_env_key("wasm32-unknown-unknown");
        let previous_rustflags = env::var_os(&rustflags_key);
        unsafe {
            env::set_var(
                &rustflags_key,
                "-Zno-profiler-runtime --cfg=wasm_bindgen_unstable_test_coverage",
            );
        }

        let mut matching_config = Config::default();
        matching_config.set_manifest(root.join("Cargo.toml"));
        matching_config.target = Some("wasm32-unknown-unknown".to_string());
        let matching_cargo_config = get_cargo_config(&matching_config);

        let mut other_config = Config::default();
        other_config.set_manifest(root.join("Cargo.toml"));
        other_config.target = Some("x86_64-unknown-linux-gnu".to_string());
        let other_cargo_config = get_cargo_config(&other_config);

        restore_env_var(&rustflags_key, previous_rustflags);
        let _ = fs::remove_dir_all(root);

        assert_eq!(
            matching_cargo_config.target_rust_flags,
            vec![
                "-Zno-profiler-runtime".to_string(),
                "--cfg=wasm_bindgen_unstable_test_coverage".to_string()
            ]
        );
        assert!(other_cargo_config.target_rust_flags.is_empty());
    }

    #[test]
    fn target_rustflags_env_is_used_when_rustflags_env_is_set() {
        let _lock = ENV_LOCK
            .lock()
            .expect("env test lock should not be poisoned");
        let root = temp_manifest_root("tarpaulin_target_rustflags_with_rustflags");

        let rustflags_key = target_rustflags_env_key("wasm32-unknown-unknown");
        let previous_rustflags = env::var_os("RUSTFLAGS");
        let previous_target_rustflags = env::var_os(&rustflags_key);
        unsafe {
            env::set_var("RUSTFLAGS", "--cfg=from_global_rustflags");
            env::set_var(
                &rustflags_key,
                "-Zno-profiler-runtime --cfg=wasm_bindgen_unstable_test_coverage",
            );
        }

        let mut config = Config::default();
        config.set_manifest(root.join("Cargo.toml"));
        config.target = Some("wasm32-unknown-unknown".to_string());
        let cargo_config = get_cargo_config(&config);

        restore_env_var("RUSTFLAGS", previous_rustflags);
        restore_env_var(&rustflags_key, previous_target_rustflags);
        let _ = fs::remove_dir_all(root);

        assert_eq!(
            cargo_config.target_rust_flags,
            vec![
                "-Zno-profiler-runtime".to_string(),
                "--cfg=wasm_bindgen_unstable_test_coverage".to_string()
            ]
        );
    }

    #[test]
    fn host_target_runner_env_is_used_without_explicit_target() {
        let _lock = ENV_LOCK
            .lock()
            .expect("env test lock should not be poisoned");
        let root = temp_manifest_root("tarpaulin_host_target_runner");
        let cargo = cargo_config2::Config::load().expect("load Cargo config");
        let host = cargo
            .host_triple()
            .expect("Cargo should report a host target");
        let runner_key = target_runner_env_key(host);
        let previous_runner = env::var_os(&runner_key);
        unsafe {
            env::set_var(&runner_key, "runner-for-host-target");
        }

        let mut config = Config::default();
        config.set_manifest(root.join("Cargo.toml"));
        let cargo_config = get_cargo_config(&config);

        restore_env_var(&runner_key, previous_runner);
        let _ = fs::remove_dir_all(root);

        let runner = cargo_config
            .target_runner
            .expect("host target runner env should resolve without explicit target");
        assert_eq!(runner.path, PathBuf::from("runner-for-host-target"));
    }
}
