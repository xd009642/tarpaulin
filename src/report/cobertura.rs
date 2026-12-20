#![allow(dead_code)]
/// The XML structure for a cobatura report is roughly as follows:
/// ```xml
/// <coverage lines-valid="5" lines-covered="0" line-rate="0.0" branches-valid="0"
/// branches-covered="0" branch-rate="0.0" version="1.9" timestamp="...">
///   <sources>
///     <source>PATH</source>
///     ...
///   </sources>
///
///   <packages>
///     <package name=".."  line-rate="0.0" branch-rate="0.0" complexity="0.0">
///       <classes>
///         <class name="Main" filename="main.rs" line-rate="0.0" branch-rate="0.0" complexity="0.0">
///           <methods>
///             <method name="main" signature="()" line-rate="0.0" branch-rate="0.0">
///               <lines>
///                 <line number="1" hits="5" branch="false"/>
///                 <line number="3" hits="2" branch="true">
///                   <conditions>
///                     <condition number="0" type="jump" coverage="50%"/>
///                     ...
///                   </conditions>
///                 </line>
///               </lines>
///             </method>
///             ...
///           </methods>
///
///           <lines>
///             <line number="10" hits="4" branch="false"/>
///           </lines>
///         </class>
///         ...
///       </classes>
///     </package>
///     ...
///   </packages>
/// </coverage>
/// ```
use std::collections::BTreeSet;
use std::error;
use std::fmt;
use std::fs::File;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use quick_xml::{
    Writer,
    events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event},
};

use chrono::offset::Utc;

use crate::config::Config;
use crate::traces::{CoverageStat, Trace, TraceMap, amount_coverable, amount_covered};

pub fn report(traces: &TraceMap, config: &Config) -> Result<(), Error> {
    let result = Report::render(config, traces)?;
    result.export(config)
}

#[derive(Debug)]
pub enum Error {
    Unknown,
    ExportError(std::io::Error),
}

impl error::Error for Error {}

impl fmt::Display for Error {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::ExportError(e) => write!(f, "Export Error {e}"),
            Error::Unknown => write!(f, "Unknown Error"),
        }
    }
}

#[derive(Debug)]
pub struct Report {
    timestamp: i64,
    lines_covered: usize,
    lines_valid: usize,
    line_rate: f64,
    branches_covered: usize,
    branches_valid: usize,
    branch_rate: f64,
    sources: Vec<PathBuf>,
    packages: Vec<Package>,
}

impl Report {
    pub fn render(config: &Config, traces: &TraceMap) -> Result<Self, Error> {
        let timestamp = Utc::now().timestamp();
        let sources = render_sources(config);
        let packages = render_packages(config, traces);
        let lines_covered = traces.total_covered();
        let lines_valid = traces.total_coverable();
        let line_rate = if lines_valid > 0 {
            lines_covered as f64 / lines_valid as f64
        } else {
            0.0
        };

        Ok(Report {
            timestamp,
            lines_covered,
            lines_valid,
            line_rate,
            branches_covered: 0,
            branches_valid: 0,
            branch_rate: 0.0,
            sources,
            packages,
        })
    }

    pub fn export(&self, config: &Config) -> Result<(), Error> {
        let file_path = config.output_dir().join("cobertura.xml");
        let mut file = File::create(file_path).map_err(|e| Error::ExportError(e))?;

        let mut writer = Writer::new(Cursor::new(vec![]));
        writer
            .write_event(Event::Decl(BytesDecl::new("1.0", None, None)))
            .map_err(Error::ExportError)?;

        let cov_tag = "coverage";
        let mut cov = BytesStart::new(cov_tag);
        cov.push_attribute(("lines-covered", self.lines_covered.to_string().as_ref()));
        cov.push_attribute(("lines-valid", self.lines_valid.to_string().as_ref()));
        cov.push_attribute(("line-rate", self.line_rate.to_string().as_ref()));
        cov.push_attribute((
            "branches-covered",
            self.branches_covered.to_string().as_ref(),
        ));
        cov.push_attribute(("branches-valid", self.branches_valid.to_string().as_ref()));
        cov.push_attribute(("branch-rate", self.branch_rate.to_string().as_ref()));
        cov.push_attribute(("complexity", "0"));
        cov.push_attribute(("version", "1.9"));

        let secs = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(s) => s.as_secs().to_string(),
            Err(_) => String::from("0"),
        };
        cov.push_attribute(("timestamp", secs.as_ref()));

        writer
            .write_event(Event::Start(cov))
            .map_err(Error::ExportError)?;

        self.export_header(&mut writer)
            .map_err(Error::ExportError)?;

        self.export_packages(&mut writer)
            .map_err(Error::ExportError)?;

        writer
            .write_event(Event::End(BytesEnd::new(cov_tag)))
            .map_err(Error::ExportError)?;

        let result = writer.into_inner().into_inner();
        file.write_all(&result).map_err(|e| Error::ExportError(e))
    }

    fn export_header<T: Write>(&self, writer: &mut Writer<T>) -> Result<(), std::io::Error> {
        let sources_tag = "sources";
        let source_tag = "source";
        writer.write_event(Event::Start(BytesStart::new(sources_tag)))?;
        for source in &self.sources {
            if let Some(path) = source.to_str() {
                writer.write_event(Event::Start(BytesStart::new(source_tag)))?;
                writer.write_event(Event::Text(BytesText::new(path)))?;
                writer.write_event(Event::End(BytesEnd::new(source_tag)))?;
            }
        }
        writer
            .write_event(Event::End(BytesEnd::new(sources_tag)))
            .map(|_| ())
    }

    fn export_packages<T: Write>(&self, writer: &mut Writer<T>) -> Result<(), std::io::Error> {
        let packages_tag = "packages";
        let pack_tag = "package";

        writer.write_event(Event::Start(BytesStart::new(packages_tag)))?;
        // Export the package
        for package in &self.packages {
            let mut pack = BytesStart::new(pack_tag);
            pack.push_attribute(("name", package.name.as_str()));
            pack.push_attribute(("line-rate", package.line_rate.to_string().as_ref()));
            pack.push_attribute(("branch-rate", package.branch_rate.to_string().as_ref()));
            pack.push_attribute(("complexity", package.complexity.to_string().as_ref()));

            writer.write_event(Event::Start(pack))?;
            self.export_classes(&package.classes, writer)?;
            writer.write_event(Event::End(BytesEnd::new(pack_tag)))?;
        }

        writer
            .write_event(Event::End(BytesEnd::new(packages_tag)))
            .map(|_| ())
    }

    fn export_classes<T: Write>(
        &self,
        classes: &[Class],
        writer: &mut Writer<T>,
    ) -> Result<(), std::io::Error> {
        let classes_tag = "classes";
        let class_tag = "class";
        let methods_tag = "methods";

        writer.write_event(Event::Start(BytesStart::new(classes_tag)))?;
        for class in classes {
            let mut c = BytesStart::new(class_tag);
            c.push_attribute(("name", class.name.as_ref()));
            c.push_attribute(("filename", class.file_name.as_ref()));
            c.push_attribute(("line-rate", class.line_rate.to_string().as_ref()));
            c.push_attribute(("branch-rate", class.branch_rate.to_string().as_ref()));
            c.push_attribute(("complexity", class.complexity.to_string().as_ref()));

            writer.write_event(Event::Start(c))?;
            writer.write_event(Event::Empty(BytesStart::new(methods_tag)))?;
            self.export_lines(&class.lines, writer)?;
            writer.write_event(Event::End(BytesEnd::new(class_tag)))?;
        }
        writer
            .write_event(Event::End(BytesEnd::new(classes_tag)))
            .map(|_| ())
    }

    fn export_lines<T: Write>(
        &self,
        lines: &[Line],
        writer: &mut Writer<T>,
    ) -> Result<(), std::io::Error> {
        let lines_tag = "lines";
        let line_tag = "line";

        writer.write_event(Event::Start(BytesStart::new(lines_tag)))?;
        for line in lines {
            let mut l = BytesStart::new(line_tag);
            match line {
                Line::Plain { number, hits } => {
                    l.push_attribute(("number", number.to_string().as_ref()));
                    l.push_attribute(("hits", hits.to_string().as_ref()));
                }
                Line::Branch { .. } => {}
            }
            writer.write_event(Event::Empty(l))?;
        }
        writer
            .write_event(Event::End(BytesEnd::new(lines_tag)))
            .map(|_| ())
    }
}

fn render_sources(config: &Config) -> Vec<PathBuf> {
    vec![config.get_base_dir()]
}

#[derive(Debug)]
struct Package {
    name: String,
    line_rate: f64,
    branch_rate: f64,
    complexity: f64,
    classes: Vec<Class>,
}

fn render_packages(config: &Config, traces: &TraceMap) -> Vec<Package> {
    let dirs: BTreeSet<&Path> = traces
        .files()
        .into_iter()
        .filter_map(|x| x.parent())
        .collect();

    dirs.into_iter()
        .map(|x| render_package(config, traces, x))
        .collect()
}

fn render_package(config: &Config, traces: &TraceMap, pkg: &Path) -> Package {
    let name = config.strip_base_dir(pkg).to_string_lossy().into_owned();

    let files = traces.iter().filter(|(file, _)| file.parent() == Some(pkg));
    let package_traces = files.clone().flat_map(|(_, traces)| traces);
    let coverable = amount_coverable(package_traces.clone());
    let line_rate = if coverable > 0 {
        amount_covered(package_traces) as f64 / coverable as f64
    } else {
        0.0
    };

    Package {
        name,
        line_rate,
        branch_rate: 0.0,
        complexity: 0.0,
        classes: files
            .filter_map(|(file, traces)| render_class(config, traces, file))
            .collect(),
    }
}

#[derive(Debug)]
struct Class {
    name: String,
    file_name: String,
    line_rate: f64,
    branch_rate: f64,
    complexity: f64,
    lines: Vec<Line>,
    methods: Vec<Method>,
}

// TODO: Cobertura distinguishes between lines outside methods, and methods
// (which also contain lines). As there is currently no way to get traces from
// a particular function only, all traces are put into lines, and the vector
// of methods is empty.
//
// Until this is fixed, the render_method function will panic if called, as it
// cannot be properly implemented.
//
fn render_class(config: &Config, traces: &[Trace], file: &Path) -> Option<Class> {
    let name = file
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();

    let file_name = config.strip_base_dir(file).to_string_lossy().into_owned();
    let coverable = amount_coverable(traces.iter());
    if coverable == 0 {
        None
    } else {
        let covered = amount_covered(traces.iter()) as f64;
        let line_rate = covered / coverable as f64;
        let lines = traces.iter().map(render_line).collect();

        Some(Class {
            name,
            file_name,
            line_rate,
            branch_rate: 0.0,
            complexity: 0.0,
            lines,
            methods: vec![],
        })
    }
}

/// So I don't currently export out methods for cobertura. This may change in future easily enough
/// though so leaving the type here as a potential stub.
#[derive(Debug)]
struct Method {
    name: String,
    signature: String,
    line_rate: f64,
    branch_rate: f64,
    lines: Vec<Line>,
}

#[derive(Debug)]
enum Line {
    Plain {
        number: usize,
        hits: usize,
    },

    Branch {
        number: usize,
        hits: usize,
        conditions: Vec<Condition>,
    },
}

fn render_line(trace: &Trace) -> Line {
    match &trace.stats {
        CoverageStat::Line(hits) => Line::Plain {
            number: trace.line as usize,
            hits: *hits as usize,
        },

        // TODO: Branches in cobertura are given a fresh number as a label,
        // which would require having some form of context when rendering.
        //
        _ => panic!("Not currently supported"),
    }
}

#[derive(Debug)]
struct Condition {
    number: usize,
    cond_type: ConditionType,
    coverage: f64,
}

// Condition types
#[derive(Debug)]
enum ConditionType {
    Jump,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traces::*;
    use std::collections::HashSet;
    use std::path::PathBuf;

    /// A Unix path can have non-UTF-8 bytes in both its directory and its file name.
    #[cfg(unix)]
    #[test]
    fn non_utf8_source_path() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let mut map = TraceMap::new();
        let file = Path::new(OsStr::from_bytes(b"src\xff/lib\xfe.rs"));
        map.add_trace(file, Trace::new_stub(1));

        let report = Report::render(&Config::default(), &map).expect("render non-UTF-8 path");
        let package = &report.packages[0];
        assert_eq!(package.name, "src�");
        assert_eq!(package.classes[0].name, "lib�");
        assert_eq!(package.classes[0].file_name, "src�/lib�.rs");
    }

    /// Keep package order stable across exports, as for the classes in each package.
    #[test]
    fn packages_follow_directory_order() {
        let mut map = TraceMap::new();
        for n in (0..16).rev() {
            map.add_trace(Path::new(&format!("src/mod{n}/lib.rs")), Trace::new_stub(1));
        }
        let report = Report::render(&Config::default(), &map).expect("render packages");
        assert!(
            report
                .packages
                .iter()
                .map(|p| Path::new(&p.name))
                .is_sorted()
        );
    }

    /// Empty files count as zero coverage even when they form a package.
    #[test]
    fn no_coverable_lines() {
        let mut map = TraceMap::new();
        map.add_file(Path::new("src/empty.rs"));
        let report = Report::render(&Config::default(), &map).expect("render empty report");
        assert_eq!(report.line_rate, 0.0);
    }

    /// A package counts lines across its own classes, regardless of nested packages.
    #[test]
    fn package_line_rate_only_counts_direct_classes() {
        let mut map = TraceMap::new();
        let mut hit = Trace::new_stub(1);
        hit.stats = CoverageStat::Line(3);
        map.add_trace(Path::new("src/lib.rs"), hit);
        for file in ["src/other.rs", "src/a/b.rs"] {
            map.add_trace(Path::new(file), Trace::new_stub(1));
            map.add_trace(Path::new(file), Trace::new_stub(2));
        }

        let report = Report::render(&Config::default(), &map).expect("render Cobertura report");
        let package = |dir: &str| {
            report
                .packages
                .iter()
                .find(|pkg| Path::new(&pkg.name) == Path::new(dir))
                .expect("directory should have a package")
        };
        assert_eq!(package("src").classes.len(), 2);
        assert_eq!(package("src").line_rate, 1.0 / 3.0);
        assert_eq!(package("src/a").line_rate, 0.0);
        assert_eq!(report.line_rate, 1.0 / 5.0);
    }

    #[test]
    fn package_coverage() {
        let mut config = Config::default();
        config.set_manifest(PathBuf::from("fake/Cargo.toml"));
        let mut map = TraceMap::new();

        map.add_file(&PathBuf::from("fake/examples/foo.rs"));

        let empty_trace = Trace::new_stub(2);
        let mut address = HashSet::new();
        address.insert(2);
        let hit_trace = Trace::new(3, address, 1);

        let source_file = PathBuf::from("fake/src/lib.rs");

        map.add_trace(&source_file, empty_trace);
        map.add_trace(&source_file, hit_trace);

        let report = Report::render(&config, &map).unwrap();
        assert_eq!(report.lines_covered, 0);
        assert_eq!(report.lines_valid, 2);
        assert_eq!(report.line_rate, 0.0);
        assert_eq!(report.packages.len(), 2);
        assert_eq!(report.sources.len(), 1);

        map.increment_hit(2);

        let report = Report::render(&config, &map).unwrap();
        assert_eq!(report.lines_covered, 1);
        assert_eq!(report.lines_valid, 2);
        assert_eq!(report.line_rate, 0.5);
        assert_eq!(report.packages.len(), 2);
        assert_eq!(report.sources.len(), 1);
    }
}
