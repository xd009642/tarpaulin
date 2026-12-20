use crate::config::*;
use crate::errors::RunError;
use crate::path_utils::{fix_unc_path, get_source_walker};
use cargo_metadata::{
    CargoOpt, Message, Metadata, MetadataCommand, PackageId, diagnostic::DiagnosticLevel,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fs::{File, read_dir, remove_dir_all, remove_file};
use std::io;
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::LazyLock;
use tracing::{debug, error, info, trace, warn};
use walkdir::{DirEntry, WalkDir};

pub use config_file::{CargoConfigFields, CargoTargetRunner, get_cargo_config};

mod config_file;

const BUILD_PROFRAW: &str = "build_rs_cov.profraw";

pub(crate) const COVERAGE_WRAPPER_ENV: [&str; 6] = [
    "RUSTC_WORKSPACE_WRAPPER",
    "RUSTC_WRAPPER",
    config_file::ACTIVE_WRAPPER_ENV,
    "__TARPAULIN_COVERAGE_FLAGS",
    "__TARPAULIN_PREVIOUS_WRAPPER",
    "__TARPAULIN_LOCAL_PACKAGES_FILE",
];

cfg_if::cfg_if! {
    if #[cfg(target_os = "windows")] {
        pub const LD_PATH_VAR: &'static str ="PATH";
    } else if #[cfg(any(target_os = "macos", target_os = "ios"))] {
        pub const LD_PATH_VAR: &'static str = "DYLD_LIBRARY_PATH";
    } else {
        pub const LD_PATH_VAR: &'static str =  "LD_LIBRARY_PATH";
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
enum Channel {
    Stable,
    Beta,
    Nightly,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
struct CargoVersionInfo {
    major: usize,
    minor: usize,
    channel: Channel,
}

impl CargoVersionInfo {
    fn supports_llvm_cov(&self) -> bool {
        (self.minor >= 50 && self.channel == Channel::Nightly) || self.minor >= 60
    }
}

#[derive(Clone, Debug)]
pub struct CargoOutput {
    /// This contains all binaries we want to run to collect coverage from.
    pub test_binaries: Vec<TestBinary>,
    /// This covers binaries we don't want to run explicitly but may be called as part of tracing
    /// execution of other processes.
    pub binaries: Vec<PathBuf>,
    /// Env vars that will have been extracted from config files in .cargo
    pub cargo_config: Rc<CargoConfigFields>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
pub struct TestBinary {
    path: PathBuf,
    ty: Option<RunType>,
    cargo_dir: Option<PathBuf>,
    pkg_name: Option<String>,
    pkg_version: Option<String>,
    pkg_authors: Option<Vec<String>>,
    should_panic: bool,
    /// Linker paths used when linking the binary, this should be accessed via
    /// `Self::has_linker_paths` and `Self::ld_library_path` as there may be interaction with
    /// current environment. It's only made pub(crate) for the purpose of testing.
    pub(crate) linker_paths: Vec<PathBuf>,
    pub(crate) cargo_bin_exe_paths: Vec<(String, PathBuf)>,
    provides_cargo_bin_exe: bool,
    // Env vars grabbed from places like .cargo/config that may be project/workspace specific
    //pub env_vars: Vec<String>,
}

#[derive(Clone, Debug)]
struct DocTestBinaryMeta {
    prefix: String,
    line: usize,
}

impl TestBinary {
    pub fn new(path: PathBuf, ty: Option<RunType>) -> Self {
        Self {
            path,
            ty,
            pkg_name: None,
            pkg_version: None,
            pkg_authors: None,
            cargo_dir: None,
            should_panic: false,
            linker_paths: vec![],
            cargo_bin_exe_paths: vec![],
            provides_cargo_bin_exe: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn run_type(&self) -> Option<RunType> {
        self.ty
    }

    pub fn manifest_dir(&self) -> &Option<PathBuf> {
        &self.cargo_dir
    }

    pub fn pkg_name(&self) -> &Option<String> {
        &self.pkg_name
    }

    pub fn pkg_version(&self) -> &Option<String> {
        &self.pkg_version
    }

    pub fn pkg_authors(&self) -> &Option<Vec<String>> {
        &self.pkg_authors
    }

    pub fn has_linker_paths(&self) -> bool {
        !self.linker_paths.is_empty()
    }

    pub fn is_test_type(&self) -> bool {
        matches!(self.ty, None | Some(RunType::Tests))
    }

    /// Convert linker paths to an LD_LIBRARY_PATH.
    pub fn ld_library_path(&self) -> String {
        self.prepend_linker_paths(env::var(LD_PATH_VAR).ok().as_deref())
    }

    fn prepend_linker_paths(&self, inherited: Option<&str>) -> String {
        cfg_if::cfg_if! {
            if #[cfg(windows)] {
                const PATH_SEP: &str = ";";
            } else {
                const PATH_SEP: &str  = ":";
            }
        }

        let mut new_vals = self
            .linker_paths
            .iter()
            .map(|x| x.display().to_string())
            .collect::<Vec<String>>()
            .join(PATH_SEP);
        if let Some(ld) = inherited.filter(|path| !path.is_empty()) {
            new_vals.push_str(PATH_SEP);
            new_vals.push_str(ld);
        }
        new_vals
    }

    /// Should be `false` for normal tests and for doctests either `true` or
    /// `false` depending on the test attribute
    pub fn should_panic(&self) -> bool {
        self.should_panic
    }

    /// Convenience function to get the file name of the binary as a string, default string if the
    /// path has no filename as this should _never_ happen
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default()
    }
}

impl DocTestBinaryMeta {
    fn new<P: AsRef<Path>>(test: P) -> Option<Self> {
        if let Some(Component::Normal(folder)) = test.as_ref().components().nth_back(1) {
            let temp = folder.to_string_lossy();
            let file_end = temp.rfind("rs").map(|i| i + 2)?;
            let end = temp.rfind('_')?;
            if end > file_end + 1 {
                let line = temp[(file_end + 1)..end].parse::<usize>().ok()?;
                Some(Self {
                    prefix: temp[..file_end].to_string(),
                    line,
                })
            } else {
                None
            }
        } else {
            None
        }
    }
}

static CARGO_VERSION_INFO: LazyLock<Option<CargoVersionInfo>> = LazyLock::new(|| {
    let version_info =
        Regex::new(r"cargo (\d)\.(\d+)\.\d+([\-betanightly]*)(\.[[:alnum:]]+)?").unwrap();
    Command::new("cargo")
        .arg("--version")
        .output()
        .map(|x| {
            let s = String::from_utf8_lossy(&x.stdout);
            if let Some(cap) = version_info.captures(&s) {
                let major = cap[1].parse().unwrap();
                let minor = cap[2].parse().unwrap();
                // We expect a string like `cargo 1.50.0-nightly (a0f433460 2020-02-01)
                // the version number either has `-nightly` `-beta` or empty for stable
                let channel = match &cap[3] {
                    "-nightly" => Channel::Nightly,
                    "-beta" => Channel::Beta,
                    _ => Channel::Stable,
                };
                Some(CargoVersionInfo {
                    major,
                    minor,
                    channel,
                })
            } else {
                None
            }
        })
        .unwrap_or(None)
});

pub fn get_tests(config: &Config) -> Result<CargoOutput, RunError> {
    let mut cargo_config = get_cargo_config(config);
    if config.engine() == TraceEngine::Ptrace && cargo_config.target_runner.is_some() {
        warn!(
            "Target runner configured, but the ptrace engine does not support target runners. The runner will be ignored"
        );
    }
    if config.force_clean() {
        let cleanup_dir = if config.release {
            config.target_dir().join("release")
        } else {
            config.target_dir().join("debug")
        };
        info!("Cleaning project");
        if cleanup_dir.exists() {
            if let Err(e) = remove_dir_all(cleanup_dir) {
                error!("Cargo clean failed: {e}");
            }
        }
    }
    let man_binding = config.manifest();
    let manifest = man_binding.as_path().to_str().unwrap_or("Cargo.toml");
    let features = if config.all_features {
        CargoOpt::AllFeatures
    } else if config.no_default_features {
        CargoOpt::NoDefaultFeatures
    } else {
        CargoOpt::SomeFeatures(
            config
                .features
                .as_ref()
                .map(|x| {
                    x.split_ascii_whitespace()
                        .map(|x| x.to_string())
                        .collect::<Vec<String>>()
                })
                .unwrap_or_default(),
        )
    };
    let mut metadata = MetadataCommand::new();
    metadata.manifest_path(manifest).features(features);

    for (key, value) in cargo_config.env_vars.iter() {
        metadata.env(key, value);
    }

    let metadata = metadata
        .exec()
        .map_err(|e| RunError::Cargo(e.to_string()))?;

    config_file::configure_coverage_wrapper(config, &metadata, &mut cargo_config)
        .map_err(|e| RunError::Cargo(format!("Unable to configure coverage wrapper: {e}")))?;
    let cargo_config = Rc::new(cargo_config);
    let mut result = CargoOutput {
        test_binaries: vec![],
        binaries: vec![],
        cargo_config: cargo_config.clone(),
    };

    for ty in &config.run_types {
        run_cargo(
            &metadata,
            manifest,
            config,
            &cargo_config,
            Some(*ty),
            &mut result,
        )?;
    }
    if config.has_named_tests() {
        run_cargo(
            &metadata,
            manifest,
            config,
            &cargo_config,
            None,
            &mut result,
        )?;
    } else if config.run_types.is_empty() {
        let ty = if config.command == Mode::Test {
            Some(RunType::Tests)
        } else {
            None
        };
        run_cargo(&metadata, manifest, config, &cargo_config, ty, &mut result)?;
    }
    // Only matters for llvm cov and who knows, one day may not be needed
    let _ = remove_file(config.root().join(BUILD_PROFRAW));
    Ok(result)
}

fn run_cargo(
    metadata: &Metadata,
    manifest: &str,
    config: &Config,
    cargo_config: &CargoConfigFields,
    ty: Option<RunType>,
    result: &mut CargoOutput,
) -> Result<(), RunError> {
    let mut cmd = create_command(manifest, config, cargo_config, ty);
    if ty != Some(RunType::Doctests) {
        cmd.stdout(Stdio::piped());
    } else {
        clean_doctest_folder(config.doctest_dir());
        cmd.stdout(Stdio::null());
    }
    trace!("Running command {:?}", cmd);
    let mut child = cmd.spawn().map_err(|e| RunError::Cargo(e.to_string()))?;
    let update_from = result.test_binaries.len();
    let mut paths = match get_libdir(ty) {
        Some(path) => vec![path],
        None => vec![],
    };

    if ty != Some(RunType::Doctests) {
        let mut package_ids = vec![None; result.test_binaries.len()];
        let mut package_bin_paths: HashMap<PackageId, Vec<(String, PathBuf)>> = HashMap::new();
        let reader = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut error = None;
        for msg in Message::parse_stream(reader) {
            match msg {
                Ok(Message::CompilerArtifact(art)) => {
                    if let Some(path) = art.executable.as_ref() {
                        if !art.profile.test && config.command == Mode::Test {
                            if art.target.is_bin() {
                                package_bin_paths
                                    .entry(art.package_id.clone())
                                    .or_default()
                                    .push((
                                        art.target.name.clone(),
                                        fix_unc_path(path.as_std_path()),
                                    ));
                            }
                            result.binaries.push(PathBuf::from(path));
                            continue;
                        }
                        let mut test_binary = TestBinary::new(fix_unc_path(path.as_std_path()), ty);
                        let provide_cargo_bin_exe = art.target.is_test() || art.target.is_bench();
                        test_binary.provides_cargo_bin_exe = provide_cargo_bin_exe;
                        if provide_cargo_bin_exe {
                            if let Some(paths) = package_bin_paths.get(&art.package_id) {
                                test_binary.cargo_bin_exe_paths = paths.clone();
                            }
                        }
                        result.test_binaries.push(test_binary);
                        package_ids.push(Some(art.package_id.clone()));
                    }
                }
                Ok(Message::CompilerMessage(m)) => match m.message.level {
                    DiagnosticLevel::Error | DiagnosticLevel::Ice => {
                        let msg = if let Some(rendered) = m.message.rendered {
                            rendered
                        } else {
                            format!("{}: {}", m.target.name, m.message.message)
                        };
                        error = Some(RunError::TestCompile(msg));
                        break;
                    }
                    _ => {}
                },
                Ok(Message::BuildScriptExecuted(bs))
                    if !(bs.linked_libs.is_empty() && bs.linked_paths.is_empty()) =>
                {
                    let temp_paths = bs.linked_paths.iter().filter_map(|x| {
                        if x.as_std_path().exists() {
                            Some(x.as_std_path().to_path_buf())
                        } else if let Some(index) = x.as_str().find('=') {
                            Some(PathBuf::from(&x.as_str()[(index + 1)..]))
                        } else {
                            warn!("Couldn't resolve linker path: {}", x.as_str());
                            None
                        }
                    });
                    for p in temp_paths {
                        if !paths.contains(&p) {
                            paths.push(p);
                        }
                    }
                }
                Err(e) => {
                    error!("Error parsing cargo messages {e}");
                }
                _ => {}
            }
        }
        debug!("Linker paths: {:?}", paths);
        for bin in result.test_binaries.iter_mut().skip(update_from) {
            bin.linker_paths = paths.clone();
        }
        let status = child.wait().unwrap();
        if let Some(error) = error {
            return Err(error);
        }
        if !status.success() {
            return Err(RunError::Cargo("cargo run failed".to_string()));
        };
        for (res, package) in result
            .test_binaries
            .iter_mut()
            .zip(package_ids.iter())
            .filter(|(_, b)| b.is_some())
        {
            if let Some(package) = package {
                let package = &metadata[package];
                if res.provides_cargo_bin_exe {
                    if let Some(paths) = package_bin_paths.get(&package.id) {
                        res.cargo_bin_exe_paths = paths.clone();
                    }
                }
                res.cargo_dir = package
                    .manifest_path
                    .parent()
                    .map(|x| fix_unc_path(x.as_std_path()));
                res.pkg_name = Some(package.name.to_string());
                res.pkg_version = Some(package.version.to_string());
                res.pkg_authors = Some(package.authors.clone());
            }
        }
        child.wait().map_err(|e| RunError::Cargo(e.to_string()))?;
    } else {
        // need to wait for compiling to finish before getting doctests
        // also need to wait with output to ensure the stdout buffer doesn't fill up
        let out = child
            .wait_with_output()
            .map_err(|e| RunError::Cargo(e.to_string()))?;
        if !out.status.success() {
            error!("Building doctests failed");
            return Err(RunError::Cargo("Building doctest failed".to_string()));
        }
        let walker = WalkDir::new(config.doctest_dir()).into_iter();
        let dir_entries = walker
            .filter_map(Result::ok)
            .filter(|e| matches!(e.metadata(), Ok(ref m) if m.is_file() && m.len() != 0))
            .filter(|e| {
                let ext = e.path().extension();
                ext != Some(OsStr::new("pdb"))
                    && ext != Some(OsStr::new("rs"))
                    && ext != Some(OsStr::new("rlib"))
            })
            .filter(|e| {
                !e.path()
                    .components()
                    .any(|x| x.as_os_str().to_string_lossy().contains("dSYM"))
            })
            .collect::<Vec<_>>();

        let should_panics = get_attribute_candidates(&dir_entries, config, "should_panic");
        let no_runs = get_attribute_candidates(&dir_entries, config, "no_run");
        for dt in &dir_entries {
            let mut tb = TestBinary::new(fix_unc_path(dt.path()), ty);

            if let Some(meta) = DocTestBinaryMeta::new(dt.path()) {
                if no_runs
                    .get(&meta.prefix)
                    .map(|x| x.contains(&meta.line))
                    .unwrap_or(false)
                {
                    info!("Skipping no_run doctest: {}", dt.path().display());
                    continue;
                }
                if let Some(lines) = should_panics.get(&meta.prefix) {
                    tb.should_panic |= lines.contains(&meta.line);
                }
            }
            let mut current_dir = dt.path();
            loop {
                if current_dir.is_dir() && current_dir.join("Cargo.toml").exists() {
                    tb.cargo_dir = Some(fix_unc_path(current_dir));
                    break;
                }
                match current_dir.parent() {
                    Some(s) => {
                        current_dir = s;
                    }
                    None => break,
                }
            }
            result.test_binaries.push(tb);
        }
    }
    Ok(())
}

fn convert_to_prefix(p: &Path) -> Option<String> {
    let mut buffer = vec![];
    let mut p = Some(p);
    while let Some(path_temp) = p {
        // The only component of the path that should be lacking a filename is the final empty
        // parent of a relative path, which we don't want to include anyway.
        if let Some(name) = path_temp.file_name().and_then(|s| s.to_str()) {
            buffer.push(name.replace(['.', '-'], "_"));
        }
        p = path_temp.parent();
    }
    if buffer.is_empty() {
        None
    } else {
        buffer.reverse();
        Some(buffer.join("_"))
    }
}

fn is_prefix_match(prefix: &str, entry: &Path) -> bool {
    convert_to_prefix(entry).as_deref() == Some(prefix)
}

/// This returns a map of the string prefixes for the file in the doc test and a list of lines
/// which contain the string `should_panic` it makes no guarantees that all these lines are a
/// doctest attribute showing panic behaviour (but some of them will be)
///
/// Currently all doctest files take the pattern of `{name}_{line}_{number}` where name is the
/// path to the file with directory separators and dots replaced with underscores. Therefore
/// each name could potentially map to many files as `src_some_folder_foo_rs_1_1` could go to
/// `src/some/folder_foo.rs` or `src/some/folder/foo.rs` here we're going to work on a heuristic
/// that any matching file is good because we can't do any better
///
/// As of some point in June 2023 the naming convention has changed to include the package name in
/// the generated name which reduces collisions. Before it was done relative to the workspace
/// package folder not the workspace root.
///
/// # Deprecation
///
/// This function becomes unnecessary with merged doc tests. Once they've been a thing long enough
/// (so maybe when they hit stable?) delete this and you can tidy up the code for some wins.
fn get_attribute_candidates(
    tests: &[DirEntry],
    config: &Config,
    attribute: &str,
) -> HashMap<String, Vec<usize>> {
    let mut result = HashMap::new();
    let mut checked_files = HashSet::new();
    let root = config.root();
    for test in tests {
        if let Some(test_binary) = DocTestBinaryMeta::new(test.path()) {
            for dir_entry in get_source_walker(config) {
                let path = dir_entry.path();
                if path.is_file() {
                    if let Some(p) = path_relative_from(path, &root) {
                        if is_prefix_match(&test_binary.prefix, &p) && !checked_files.contains(path)
                        {
                            checked_files.insert(path.to_path_buf());
                            let lines = find_str_in_file(path, attribute).unwrap_or_default();
                            if !result.contains_key(&test_binary.prefix) {
                                result.insert(test_binary.prefix.clone(), lines);
                            } else if let Some(current_lines) = result.get_mut(&test_binary.prefix)
                            {
                                current_lines.extend_from_slice(&lines);
                            }
                        }
                    }
                }
            }
        } else if !test.path().to_string_lossy().contains("merged") {
            // Merged doctests don't need this work
            warn!(
                "Invalid characters in name of doctest {}",
                test.path().display()
            );
        }
    }
    result
}

fn find_str_in_file(file: &Path, value: &str) -> io::Result<Vec<usize>> {
    let f = File::open(file)?;
    let reader = BufReader::new(f);
    let lines = reader
        .lines()
        .enumerate()
        .filter(|(_, l)| l.as_ref().map(|x| x.contains(value)).unwrap_or(false))
        .map(|(i, _)| i + 1) // Move from line index to line number
        .collect();
    Ok(lines)
}

fn start_cargo_command(ty: Option<RunType>) -> Command {
    let mut test_cmd = Command::new("cargo");
    let bootstrap = matches!(env::var("RUSTC_BOOTSTRAP").as_deref(), Ok("1"));
    let override_toolchain = if cfg!(windows) {
        let rustup_home = env::var("RUSTUP_HOME").unwrap_or(".rustup".into());
        if env::var("PATH").unwrap_or_default().contains(&rustup_home) {
            // So the specific cargo we're using is in the path var so rustup toolchains won't
            // work. This only started happening recently so special casing it for older versions
            unsafe {
                env::remove_var("RUSTUP_TOOLCHAIN");
            }
            false
        } else {
            true
        }
    } else {
        true
    };
    if ty == Some(RunType::Doctests) {
        if override_toolchain {
            if let Some(toolchain) = env::var("RUSTUP_TOOLCHAIN")
                .ok()
                .filter(|t| t.starts_with("nightly") || bootstrap)
            {
                test_cmd.args([format!("+{toolchain}").as_str()]);
            } else if !bootstrap && !is_nightly() {
                test_cmd.args(["+nightly"]);
            }
        }
    } else {
        if override_toolchain {
            if let Ok(toolchain) = env::var("RUSTUP_TOOLCHAIN") {
                test_cmd.arg(format!("+{toolchain}"));
            }
        }
    }
    test_cmd
}

fn get_libdir(ty: Option<RunType>) -> Option<PathBuf> {
    let mut test_cmd = start_cargo_command(ty);
    test_cmd.env("RUSTC_BOOTSTRAP", "1");
    test_cmd.args(["rustc", "-Z", "unstable-options", "--print=target-libdir"]);

    let output = match test_cmd.output() {
        Ok(output) => String::from_utf8_lossy(&output.stdout).trim().to_string(),
        Err(e) => {
            debug!("Unable to run cargo rustc command: {}", e);
            warn!(
                "Unable to get target libdir proc macro crates in the workspace may not work. Consider adding `--exclude` to remove them from compilation"
            );
            return None;
        }
    };
    Some(PathBuf::from(output))
}

fn create_command(
    manifest_path: &str,
    config: &Config,
    cargo_config: &CargoConfigFields,
    ty: Option<RunType>,
) -> Command {
    let mut test_cmd = start_cargo_command(ty);
    if ty == Some(RunType::Doctests) {
        test_cmd.args(["test"]);
    } else {
        if config.command == Mode::Test {
            test_cmd.args(["test", "--no-run"]);
        } else {
            test_cmd.arg("build");
        }
    }
    test_cmd.args(["--message-format", "json", "--manifest-path", manifest_path]);
    if let Some(ty) = ty {
        match ty {
            RunType::Tests => test_cmd.arg("--tests"),
            RunType::Doctests => test_cmd.arg("--doc"),
            RunType::Benchmarks => test_cmd.arg("--benches"),
            RunType::Examples => test_cmd.arg("--examples"),
            RunType::AllTargets => test_cmd.arg("--all-targets"),
            RunType::Lib => test_cmd.arg("--lib"),
            RunType::Bins => test_cmd.arg("--bins"),
        };
    } else {
        // Bind selector values to their flags so Cargo cannot parse them as options
        // when accepting an empty selector (rust-lang/cargo#17684).
        for test in &config.test_names {
            test_cmd.arg(format!("--test={test}"));
        }
        for test in &config.bin_names {
            test_cmd.arg(format!("--bin={test}"));
        }
        for test in &config.example_names {
            test_cmd.arg(format!("--example={test}"));
        }
        for test in &config.bench_names {
            test_cmd.arg(format!("--bench={test}"));
        }
    }
    init_args(&mut test_cmd, config);
    setup_environment(&mut test_cmd, config, cargo_config);
    test_cmd
}

fn init_args(test_cmd: &mut Command, config: &Config) {
    if config.debug {
        test_cmd.arg("-vvv");
    } else if config.verbose {
        test_cmd.arg("-v");
    }
    if config.locked {
        test_cmd.arg("--locked");
    }
    if config.frozen {
        test_cmd.arg("--frozen");
    }
    if config.no_fail_fast {
        test_cmd.arg("--no-fail-fast");
    }
    if let Some(profile) = config.profile.as_ref() {
        test_cmd.arg("--profile");
        test_cmd.arg(profile);
    }
    if let Some(jobs) = config.jobs {
        test_cmd.arg("--jobs");
        test_cmd.arg(jobs.to_string());
    }
    if let Some(features) = config.features.as_ref() {
        test_cmd.arg("--features");
        test_cmd.arg(features);
    }
    if config.all_features {
        test_cmd.arg("--all-features");
    }
    if config.no_default_features {
        test_cmd.arg("--no-default-features");
    }
    if config.all {
        test_cmd.arg("--workspace");
    }
    if config.release {
        test_cmd.arg("--release");
    }
    config.packages.iter().for_each(|package| {
        test_cmd.arg(format!("--package={package}"));
    });
    config.exclude.iter().for_each(|package| {
        test_cmd.arg("--exclude");
        test_cmd.arg(package);
    });
    test_cmd.arg("--color");
    test_cmd.arg(config.color.to_string().to_ascii_lowercase());
    if let Some(target) = config.target.as_ref() {
        test_cmd.arg(format!("--target={target}"));
    }
    let args = vec![
        "--target-dir".to_string(),
        format!("{}", config.target_dir().display()),
    ];
    test_cmd.args(args);
    if config.offline {
        test_cmd.arg("--offline");
    }
    for feat in &config.unstable_features {
        test_cmd.arg(format!("-Z{feat}"));
    }
    if config.command == Mode::Test && !config.varargs.is_empty() {
        let mut args = vec!["--".to_string()];
        args.extend_from_slice(&config.varargs);
        test_cmd.args(args);
    }
}

/// Old doc tests that no longer exist or where the line have changed can persist so delete them to
/// avoid confusing the results
fn clean_doctest_folder<P: AsRef<Path>>(doctest_dir: P) {
    if let Ok(rd) = read_dir(doctest_dir.as_ref()) {
        rd.flat_map(Result::ok)
            .filter(|e| {
                e.path()
                    .components()
                    .next_back()
                    .map(|e| e.as_os_str().to_string_lossy().contains("rs"))
                    .unwrap_or(false)
            })
            .for_each(|e| {
                if let Err(err) = remove_dir_all(e.path()) {
                    warn!("Failed to delete {}: {}", e.path().display(), err);
                }
            });
    }
}

fn handle_llvm_flags(args: &mut Vec<String>, config: &Config) {
    if config.engine() == TraceEngine::Llvm {
        args.push(llvm_coverage_rustflag().trim().to_owned());
    } else if !config.no_dead_code {
        args.push("-Clink-dead-code".to_owned());
    }
}

pub fn rust_flags(config: &Config, cargo_config: &CargoConfigFields) -> String {
    rust_args(config, cargo_config, true).join(" ")
}

pub(crate) fn build_rust_args(config: &Config, cargo_config: &CargoConfigFields) -> Vec<String> {
    let wrapped = cargo_config
        .env_vars
        .contains_key("__TARPAULIN_COVERAGE_FLAGS");
    let mut args = rust_args(config, cargo_config, !wrapped);
    if wrapped {
        // Nested build systems can clear rustflags to opt out of instrumentation.
        args.push("--cfg=tarpaulin_instrumentation".to_owned());
    }
    args
}

// Only plain flag strings need splitting. Cargo config arrays already contain individual arguments.
fn split_flags(flags: &str) -> Vec<String> {
    flags.split_whitespace().map(str::to_owned).collect()
}

fn rust_args(config: &Config, cargo_config: &CargoConfigFields, instrument: bool) -> Vec<String> {
    let mut args = split_flags(config.rustflags.as_deref().unwrap_or_default());
    args.push("-Cdebuginfo=2".to_owned());
    args.push("-Cstrip=none".to_owned());
    if !config.avoid_cfg_tarpaulin {
        args.push("--cfg=tarpaulin".to_owned());
    }
    if config.release {
        args.push("-Cdebug-assertions=off".to_owned());
    }
    if instrument || config.engine() != TraceEngine::Llvm {
        handle_llvm_flags(&mut args, config);
    }
    if let Ok(flags) = env::var("RUSTFLAGS") {
        if config.no_dead_code {
            static DEAD_CODE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"\-C\s*link-dead-code").expect("valid link-dead-code regex")
            });
            args.extend(split_flags(&DEAD_CODE.replace_all(&flags, " ")));
        } else {
            args.extend(split_flags(&flags));
        }
    } else {
        args.extend_from_slice(&cargo_config.rust_flags);
    }
    args.extend_from_slice(&cargo_config.target_rust_flags);

    deduplicate_flags(args)
}

pub fn rustdoc_flags(config: &Config, cargo_config: &CargoConfigFields) -> String {
    rustdoc_args(config, cargo_config).join(" ")
}

fn rustdoc_args(config: &Config, cargo_config: &CargoConfigFields) -> Vec<String> {
    let mut args = split_flags("-Cdebuginfo=2 --cfg=tarpaulin -Cstrip=none -Zunstable-options");
    let supplied = env::var("RUSTDOCFLAGS")
        .map(|flags| split_flags(&flags))
        .unwrap_or_else(|_| cargo_config.rust_doc_flags.clone());
    let mut supplied_args = supplied.into_iter();
    while let Some(arg) = supplied_args.next() {
        if arg == "--persist-doctests" {
            supplied_args.next();
        } else if !arg.starts_with("--persist-doctests=") {
            args.push(arg);
        }
    }
    handle_llvm_flags(&mut args, config);
    let mut args = deduplicate_flags(args);
    args.push("--persist-doctests".to_owned());
    args.push(config.doctest_dir().to_string_lossy().into_owned());
    args
}

fn deduplicate_flags(flags: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    let mut flags = flags.into_iter();
    while let Some(mut flag) = flags.next() {
        // Keep separate values with their options. Two paths such as native=a and
        // native=b would otherwise share the same deduplication key.
        if matches!(flag.as_str(), "-L" | "-l" | "--check-cfg") {
            result.push(flag);
            result.extend(flags.next());
            continue;
        }

        // Compare separate option/value pairs with their joined spelling, e.g. -C opt-level=2.
        if matches!(flag.as_str(), "--cfg" | "-C" | "-Z" | "-W" | "-A" | "-D")
            && let Some(value) = flags.next()
        {
            if flag == "--cfg" {
                flag.push('=');
            }
            flag.push_str(&value);
        }

        let key = if flag.starts_with("--cfg") {
            flag.as_str()
        } else {
            flag.split_once('=').map_or(flag.as_str(), |(key, _)| key)
        };
        // Order and even exact repeats can matter when enabling and disabling features.
        if key.starts_with("-L")
            || key.starts_with("-l")
            || matches!(key, "--check-cfg" | "-Clink-arg" | "-Ctarget-feature")
            || seen.insert(key.to_owned())
        {
            result.push(flag);
        }
    }
    result
}

fn setup_environment(cmd: &mut Command, config: &Config, cargo_config: &CargoConfigFields) {
    // https://github.com/rust-lang/rust/issues/107447
    cmd.env("LLVM_PROFILE_FILE", config.root().join(BUILD_PROFRAW));
    cmd.env("TARPAULIN", "1");
    for key in COVERAGE_WRAPPER_ENV {
        if let Some(value) = cargo_config.env_vars.get(key) {
            cmd.env(key, value);
        }
    }
    // Cargo splits RUSTFLAGS on whitespace, so pass each flag as an encoded argument.
    cmd.env_remove("RUSTFLAGS");
    cmd.env(
        "CARGO_ENCODED_RUSTFLAGS",
        build_rust_args(config, cargo_config).join("\x1f"),
    );
    let rustdoc_args = rustdoc_args(config, cargo_config);
    trace!("Setting rustdoc flags: {:?}", rustdoc_args);
    // Cargo splits RUSTDOCFLAGS on whitespace, including whitespace in path arguments.
    cmd.env_remove("RUSTDOCFLAGS");
    cmd.env("CARGO_ENCODED_RUSTDOCFLAGS", rustdoc_args.join("\x1f"));
    if let Ok(bootstrap) = env::var("RUSTC_BOOTSTRAP") {
        cmd.env("RUSTC_BOOTSTRAP", bootstrap);
    }
}

/// Taking the output of cargo version command return true if it's known to be a nightly channel
/// false otherwise.
fn is_nightly() -> bool {
    if let Some(version) = CARGO_VERSION_INFO.as_ref() {
        version.channel == Channel::Nightly
    } else {
        false
    }
}

pub fn supports_llvm_coverage() -> bool {
    if let Some(version) = CARGO_VERSION_INFO.as_ref() {
        version.supports_llvm_cov()
    } else {
        false
    }
}

pub fn llvm_coverage_rustflag() -> &'static str {
    match CARGO_VERSION_INFO.as_ref() {
        Some(v) if v.minor >= 60 => " -Cinstrument-coverage ",
        _ => " -Zinstrument-coverage ",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty inherited search path must not add the working directory.
    #[test]
    fn empty_library_path_adds_no_search_entry() {
        let mut binary = TestBinary::new(PathBuf::from("test"), None);
        binary.linker_paths.push(PathBuf::from("native"));
        assert_eq!(binary.prepend_linker_paths(None), "native");
        assert_eq!(binary.prepend_linker_paths(Some("")), "native");
        let path = binary.prepend_linker_paths(Some("other"));
        assert_eq!(
            env::split_paths(&path).collect::<Vec<_>>(),
            [PathBuf::from("native"), PathBuf::from("other")]
        );
    }

    /// Selector values must not become Cargo options, on Unix or Windows (cargo#17684).
    #[test]
    fn cargo_selectors_cannot_inject_options() {
        let manifest =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/simple_project/Cargo.toml");
        for selector in ["package", "test", "bin", "example", "bench", "target"] {
            let mut config = Config::default();
            config.offline = true;
            let names = ["--help".to_string()];
            match selector {
                "package" => {
                    config.packages = vec!["simple_project".to_string(), "--help".to_string()]
                }
                "test" => config.test_names = names.into(),
                "bin" => config.bin_names = names.into(),
                "example" => config.example_names = names.into(),
                "bench" => config.bench_names = names.into(),
                "target" => config.target = Some("--help".to_string()),
                _ => unreachable!("all selectors are listed above"),
            }
            let output = create_command(
                manifest.to_str().expect("fixture path should be UTF-8"),
                &config,
                &CargoConfigFields::default(),
                None,
            )
            .output()
            .expect("Cargo should run");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                !output.status.success() && stderr.contains("--help"),
                "--{selector} should reject --help as a value instead of printing help: {output:?}"
            );
        }
    }

    #[test]
    fn old_doctest_name_handling() {
        let dtbm = DocTestBinaryMeta::new("src_some_folder_foo_rs_3_1/rust_out").unwrap();
        assert_eq!(dtbm.line, 3);
        assert_eq!(dtbm.prefix, "src_some_folder_foo_rs");

        assert!(is_prefix_match(
            &dtbm.prefix,
            &Path::new("src/some_folder/foo.rs")
        ));

        let no_run = line!() as usize;
        assert!(
            find_str_in_file(&Path::new(file!()), "no_run")
                .unwrap()
                .contains(&no_run)
        );
    }

    #[test]
    fn can_get_libdir() {
        let path = get_libdir(Some(RunType::Tests)).unwrap();
        assert!(path.exists(), "{} doesn't exist", path.display());
    }

    #[test]
    #[cfg(not(any(windows, target_os = "macos")))]
    fn check_dead_code_flags() {
        let mut config = Config::default();
        let cargo_config = get_cargo_config(&config);
        config.set_engine(TraceEngine::Ptrace);
        assert!(rustdoc_flags(&config, &cargo_config).contains("link-dead-code"));
        assert!(rust_flags(&config, &cargo_config).contains("link-dead-code"));

        config.no_dead_code = true;
        assert!(!rustdoc_flags(&config, &cargo_config).contains("link-dead-code"));
        assert!(!rust_flags(&config, &cargo_config).contains("link-dead-code"));
    }

    /// Cargo must receive the doctest directory as one argument even when its path has spaces.
    #[test]
    fn doctest_directory_with_spaces_is_one_encoded_rustdoc_argument() {
        let mut config = Config::default();
        config.set_target_dir(PathBuf::from("target with spaces"));
        let mut cmd = Command::new("cargo");
        setup_environment(&mut cmd, &config, &CargoConfigFields::default());
        let encoded = cmd
            .get_envs()
            .find(|(key, _)| *key == "CARGO_ENCODED_RUSTDOCFLAGS")
            .and_then(|(_, value)| value)
            .expect("Cargo should receive encoded rustdoc flags")
            .to_str()
            .expect("test rustdoc flags should be UTF-8");
        let args: Vec<_> = encoded.split('\x1f').collect();
        let path_index = args
            .iter()
            .position(|arg| *arg == "--persist-doctests")
            .expect("encoded rustdoc flags should contain --persist-doctests");
        assert_eq!(args[path_index + 1], config.doctest_dir().to_string_lossy());
        assert_eq!(args.len(), path_index + 2);
    }

    /// Cargo receives each rustc flag as a separate encoded argument.
    #[test]
    fn rustflags_are_encoded_for_cargo() {
        let config = Config::default();
        let link_arg = "-Clink-arg=path with spaces/object.o";
        let cargo_config = CargoConfigFields {
            target_rust_flags: vec![link_arg.to_owned()],
            ..Default::default()
        };
        let mut cmd = Command::new("cargo");
        setup_environment(&mut cmd, &config, &cargo_config);

        let encoded = cmd
            .get_envs()
            .find(|(key, _)| *key == "CARGO_ENCODED_RUSTFLAGS")
            .and_then(|(_, value)| value)
            .expect("Cargo should receive encoded rustc flags")
            .to_str()
            .expect("test rustc flags should be UTF-8");
        let args: Vec<_> = encoded.split('\x1f').collect();
        assert!(args.contains(&"-Cdebuginfo=2"));
        assert!(args.contains(&"-Cstrip=none"));
        assert!(args.contains(&"--cfg=tarpaulin"));
        assert!(args.contains(&link_arg));
        assert!(
            cmd.get_envs()
                .any(|(key, value)| key == "RUSTFLAGS" && value.is_none())
        );
    }

    #[test]
    fn target_rustflags_are_merged_with_config_rustflags() {
        let mut config = Config::default();
        config.rustflags = Some("--cfg=from_config".to_string());
        let cargo_config = CargoConfigFields {
            target_rust_flags: vec![
                "-Zno-profiler-runtime".to_string(),
                "--cfg=target_specific".to_string(),
            ],
            ..Default::default()
        };
        let flags = rust_flags(&config, &cargo_config);

        assert!(flags.contains("--cfg=from_config"));
        assert!(flags.contains("-Zno-profiler-runtime"));
        assert!(flags.contains("--cfg=target_specific"));
    }

    #[test]
    fn llvm_cov_compatible_version() {
        let version = CargoVersionInfo {
            major: 1,
            minor: 50,
            channel: Channel::Nightly,
        };
        assert!(version.supports_llvm_cov());
        let version = CargoVersionInfo {
            major: 1,
            minor: 60,
            channel: Channel::Stable,
        };
        assert!(version.supports_llvm_cov());
    }

    #[test]
    fn llvm_cov_incompatible_version() {
        let mut version = CargoVersionInfo {
            major: 1,
            minor: 48,
            channel: Channel::Stable,
        };
        assert!(!version.supports_llvm_cov());
        version.channel = Channel::Beta;
        assert!(!version.supports_llvm_cov());
        version.minor = 50;
        assert!(!version.supports_llvm_cov());
        version.minor = 58;
        version.channel = Channel::Stable;
        assert!(!version.supports_llvm_cov());
    }

    /// Repeated rustc and rustdoc options must keep their values in argument order.
    #[test]
    fn repeatable_flags_keep_their_values() {
        for flags in [
            "-L native=/opt/a -L native=/opt/b",
            "-Lnative=/opt/a -Lnative=/opt/b",
            "-l foo -l bar",
            "-lstatic=foo -lstatic=bar",
            "--check-cfg cfg(a) --check-cfg cfg(b)",
            "--check-cfg=cfg(a) --check-cfg=cfg(b)",
            "-Ctarget-feature=+avx -Ctarget-feature=+fma",
            "-Ctarget-feature=+avx -Ctarget-feature=-avx -Ctarget-feature=+avx",
        ] {
            let args = split_flags(flags);
            assert_eq!(deduplicate_flags(args.clone()), args);
        }
        assert_eq!(
            deduplicate_flags(split_flags("-C target-feature=+avx -C target-feature=+fma")),
            ["-Ctarget-feature=+avx", "-Ctarget-feature=+fma"]
        );
    }

    #[test]
    fn no_duplicate_flags() {
        let dedup = |flags: &str| deduplicate_flags(split_flags(flags)).join(" ");
        assert_eq!(dedup("--cfg=tarpaulin --cfg tarpaulin"), "--cfg=tarpaulin");
        assert_eq!(
            dedup("-Clink-dead-code -Zinstrument-coverage -C link-dead-code"),
            "-Clink-dead-code -Zinstrument-coverage"
        );
        assert_eq!(
            dedup("-Clink-dead-code -Zinstrument-coverage -Zinstrument-coverage"),
            "-Clink-dead-code -Zinstrument-coverage"
        );
        assert_eq!(
            dedup("-Clink-dead-code -Zinstrument-coverage -Cinstrument-coverage"),
            "-Clink-dead-code -Zinstrument-coverage -Cinstrument-coverage"
        );

        assert_eq!(
            dedup("--cfg=tarpaulin --cfg tarpauline --cfg=tarp"),
            "--cfg=tarpaulin --cfg=tarpauline --cfg=tarp"
        );
        assert_eq!(
            dedup("-C link-arg=-Wl,--defsym=FIRST=11 -C link-arg=-Wl,--defsym=SECOND=22"),
            "-Clink-arg=-Wl,--defsym=FIRST=11 -Clink-arg=-Wl,--defsym=SECOND=22"
        );
    }
}
