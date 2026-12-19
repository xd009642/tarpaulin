use crate::config::Config;
use crate::errors::RunError;
use crate::traces::{CoverageStat, TraceMap};
use std::fs::File;
use std::io::Write;

pub fn export(coverage_data: &TraceMap, config: &Config) -> Result<(), RunError> {
    let file_path = config.output_dir().join("lcov.info");
    let file = match File::create(file_path) {
        Ok(k) => k,
        Err(e) => return Err(RunError::Lcov(format!("File is not writeable: {e}"))),
    };

    write_lcov(file, coverage_data)
}

fn write_lcov(mut file: impl Write, coverage_data: &TraceMap) -> Result<(), RunError> {
    for (path, traces) in coverage_data.iter() {
        if traces.is_empty() {
            continue;
        }
        writeln!(file, "TN:")?;
        writeln!(file, "SF:{}", path.display())?;

        let mut fns: Vec<String> = vec![];
        let mut fnda: Vec<String> = vec![];
        let mut da: Vec<(u64, u64)> = vec![];

        let mut functions: Vec<_> = coverage_data
            .get_functions(path)
            .map(|f| ((f.start, f.end), &f.name))
            .collect();
        functions.sort_unstable();
        let mut functions = functions.into_iter().peekable();

        for trace in traces {
            // Traces are sorted, so functions ending before this line have no
            // remaining traces to match.
            while functions
                .peek()
                .is_some_and(|((_, end), _)| *end < trace.line)
            {
                functions.next();
            }

            if let Some(&((start, end), _)) = functions.peek()
                && (start..=end).contains(&trace.line)
            {
                let fn_hits = match trace.stats {
                    CoverageStat::Line(hits) => hits,
                    _ => {
                        return Err(RunError::Lcov(
                            "Function doesn't have hits number".to_string(),
                        ));
                    }
                };

                while let Some((_, name)) = functions.next_if(|(range, _)| *range == (start, end)) {
                    fns.push(format!("FN:{},{}", trace.line, name));
                    fnda.push(format!("FNDA:{fn_hits},{name}"));
                }
            }

            if let CoverageStat::Line(hits) = trace.stats {
                da.push((trace.line, hits));
            }
        }

        for fn_line in &fns {
            writeln!(file, "{fn_line}",)?;
        }

        writeln!(file, "FNF:{}", fns.len())?;

        for fnda_line in fnda {
            writeln!(file, "{fnda_line}")?;
        }

        for (line, hits) in &da {
            writeln!(file, "DA:{line},{hits}")?;
        }

        writeln!(file, "LF:{}", da.len())?;
        writeln!(
            file,
            "LH:{}",
            da.iter().filter(|(_, hits)| *hits != 0).count()
        )?;

        // TODO: add support for branching
        // BRDA (BRDA:<line number>,<block number>,<branch number>,<hits>)
        // BRF (branches found)
        // BRH (branches hit)
        // More at http://ltp.sourceforge.net/coverage/lcov/geninfo.1.php

        writeln!(file, "end_of_record")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source_analysis::Function;
    use crate::traces::*;
    use lcov::{Reader, record::Record};
    use std::collections::HashMap;
    use std::io::Cursor;
    use std::path::{Path, PathBuf};

    /// Separate functions on one source line share its hit count.
    #[test]
    fn functions_sharing_a_line() {
        let path = Path::new("lib.rs");
        let mut traces = TraceMap::new();
        let mut trace = Trace::new_stub(3);
        trace.stats = CoverageStat::Line(4);
        traces.add_trace(path, trace);
        let functions = ["f", "g"]
            .into_iter()
            .map(|name| Function {
                name: name.into(),
                start: 3,
                end: 3,
            })
            .collect();
        traces.set_functions(HashMap::from([(path.to_path_buf(), functions)]));
        let mut data = Vec::new();
        write_lcov(&mut data, &traces).expect("write LCOV report");
        let records = Reader::new(data.as_slice())
            .collect::<Result<Vec<_>, _>>()
            .expect("parse LCOV report");
        assert!(records.contains(&Record::FunctionsFound { found: 2 }));
        for name in ["f", "g"] {
            assert!(records.contains(&Record::FunctionName {
                name: name.into(),
                start_line: 3
            }));
            assert!(records.contains(&Record::FunctionData {
                name: name.into(),
                count: 4
            }));
        }
    }

    /// Keep the source record readable when the path contains invalid UTF-8.
    #[cfg(unix)]
    #[test]
    fn non_utf8_source_path() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let mut map = TraceMap::new();
        let path = Path::new(OsStr::from_bytes(b"src/\xff.rs"));
        map.add_trace(path, Trace::new_stub(1));
        let mut data = Vec::new();
        write_lcov(&mut data, &map).expect("write LCOV report");
        let records = Reader::new(data.as_slice())
            .collect::<Result<Vec<_>, _>>()
            .expect("parse LCOV report");
        assert!(records.contains(&Record::SourceFile {
            path: "src/�.rs".into()
        }));
    }

    /// Functions without traces must not hide later functions. A zero-hit
    /// trace still counts, including on the last line of a function.
    #[test]
    fn reports_functions_after_untraced_functions() {
        let path = Path::new("lib.rs");
        let mut traces = TraceMap::new();
        for (line, hits) in [(12, 3), (24, 0)] {
            let mut trace = Trace::new_stub(line);
            trace.stats = CoverageStat::Line(hits);
            traces.add_trace(path, trace);
        }
        let functions = [
            ("empty", 1, 3),
            ("excluded", 5, 8),
            ("called", 10, 20),
            ("uncalled", 22, 24),
        ]
        .into_iter()
        .map(|(name, start, end)| Function {
            name: name.into(),
            start,
            end,
        })
        .collect();
        traces.set_functions(HashMap::from([(path.to_path_buf(), functions)]));

        let mut data = Vec::new();
        write_lcov(&mut data, &traces).expect("write LCOV report");
        let records = Reader::new(data.as_slice())
            .collect::<Result<Vec<_>, _>>()
            .expect("parse LCOV report");
        for (name, start_line, count) in [("called", 12, 3), ("uncalled", 24, 0)] {
            assert!(records.contains(&Record::FunctionName {
                name: name.into(),
                start_line,
            }));
            assert!(records.contains(&Record::FunctionData {
                name: name.into(),
                count,
            }));
        }
        assert!(records.contains(&Record::FunctionsFound { found: 2 }));
    }

    #[test]
    fn generate_valid_lcov() {
        let mut traces = TraceMap::new();
        traces.add_trace(
            Path::new("foo.rs"),
            Trace {
                line: 4,
                stats: CoverageStat::Line(1),
                address: Default::default(),
                length: 0,
            },
        );
        traces.add_trace(
            Path::new("foo.rs"),
            Trace {
                line: 5,
                stats: CoverageStat::Line(0),
                address: Default::default(),
                length: 0,
            },
        );

        traces.add_trace(
            Path::new("bar.rs"),
            Trace {
                line: 14,
                stats: CoverageStat::Line(9),
                address: Default::default(),
                length: 0,
            },
        );

        let mut functions = HashMap::new();
        functions.insert(
            PathBuf::from("bar.rs"),
            vec![Function {
                name: "baz".to_string(),
                start: 14,
                end: 20,
            }],
        );
        traces.set_functions(functions);

        let mut data = vec![];
        let cursor = Cursor::new(&mut data);

        write_lcov(cursor, &traces).unwrap();

        let reader = Reader::new(data.as_slice());
        let mut items = 0;
        let mut files_seen = 0;

        let mut current_source = PathBuf::new();
        for item in reader {
            let record = item.unwrap();

            match record {
                Record::SourceFile { path } => {
                    current_source = path.clone();
                    // We know files are presented sorted
                    if files_seen == 0 {
                        assert_eq!(path, Path::new("bar.rs"));
                    } else if files_seen == 1 {
                        assert_eq!(path, Path::new("foo.rs"));
                    } else {
                        panic!("Too many files");
                    }

                    files_seen += 1;
                }
                Record::EndOfRecord => {
                    current_source = PathBuf::new();
                }
                Record::FunctionName { name, start_line } => {
                    assert_eq!(name, "baz");
                    assert_eq!(start_line, 14);
                }
                Record::LineData {
                    line,
                    count,
                    checksum: _,
                } => {
                    if current_source == Path::new("bar.rs") {
                        assert_eq!(line, 14);
                        assert_eq!(count, 9);
                    } else if current_source == Path::new("foo.rs") {
                        assert!((line == 4 && count == 1) || (line == 5 && count == 0));
                    } else {
                        panic!("Line data not attached to file");
                    }
                }
                Record::LinesFound { found } => {
                    if current_source == Path::new("bar.rs") {
                        assert_eq!(found, 1);
                    } else if current_source == Path::new("foo.rs") {
                        assert_eq!(found, 2);
                    } else {
                        panic!("Lines found not attached to file");
                    }
                }
                Record::LinesHit { hit } => {
                    if current_source == Path::new("bar.rs") {
                        assert_eq!(hit, 1);
                    } else if current_source == Path::new("foo.rs") {
                        assert_eq!(hit, 1);
                    } else {
                        panic!("Lines found not attached to file");
                    }
                }
                _ => {}
            }

            items += 1;
        }
        assert!(items > 0);
    }
}
