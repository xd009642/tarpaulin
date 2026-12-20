use crate::config::Config;
use crate::errors::*;
use crate::traces::{Trace, TraceMap};
use serde::Serialize;
use std::{fs, io::Write};

#[derive(Serialize)]
struct SourceFile {
    path: Vec<String>,
    content: String,
    traces: Vec<Trace>,
    covered: usize,
    coverable: usize,
}

#[derive(Serialize)]
pub struct CoverageReport {
    files: Vec<SourceFile>,
    coverage: f64,
    covered: usize,
    coverable: usize,
}

impl From<&TraceMap> for Vec<SourceFile> {
    fn from(coverage_data: &TraceMap) -> Self {
        coverage_data
            .iter()
            .map(|(path, traces)| SourceFile {
                path: path
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().to_string())
                    .collect(),
                content: fs::read_to_string(path).unwrap_or_else(|error| {
                    tracing::warn!(
                        "Cannot include source text for {} in JSON report: {error}",
                        path.display()
                    );
                    String::new()
                }),
                traces: traces.clone(),
                covered: coverage_data.covered_in_path(path),
                coverable: coverage_data.coverable_in_path(path),
            })
            .collect()
    }
}

impl From<&TraceMap> for CoverageReport {
    fn from(coverage_data: &TraceMap) -> Self {
        CoverageReport {
            files: Vec::<SourceFile>::from(coverage_data),
            coverage: 100.0 * coverage_data.coverage_percentage(),
            covered: coverage_data.total_covered(),
            coverable: coverage_data.total_coverable(),
        }
    }
}

type JsonStringResult = Result<String, serde_json::error::Error>;

impl From<&TraceMap> for JsonStringResult {
    fn from(val: &TraceMap) -> Self {
        serde_json::to_string(&CoverageReport::from(val))
    }
}

pub fn export(coverage_data: &TraceMap, config: &Config) -> Result<(), RunError> {
    let file_path = config.output_dir().join("tarpaulin-report.json");
    let report: JsonStringResult = coverage_data.into();
    fs::File::create(file_path)?
        .write_all(report?.as_bytes())
        .map_err(RunError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file removed after the test run must still account for its share of the totals.
    #[test]
    fn include_missing_source() {
        let dir = tempfile::tempdir().expect("create source directory");
        let present = dir.path().join("present.rs");
        fs::write(&present, "fn f() {}\n").expect("create source file");
        let mut map = TraceMap::new();
        map.add_trace(&present, Trace::new_stub(1));
        let mut hit = Trace::new_stub(2);
        hit.stats = crate::traces::CoverageStat::Line(1);
        map.add_trace(&dir.path().join("removed.rs"), hit);

        let report = CoverageReport::from(&map);
        assert_eq!(report.files.len(), 2);
        assert_eq!(
            report.files.iter().map(|f| f.covered).sum::<usize>(),
            report.covered
        );
        assert_eq!(
            report.files.iter().map(|f| f.coverable).sum::<usize>(),
            report.coverable
        );
        assert!(report.files.iter().any(|f| f.content == "fn f() {}\n"));
    }
}
