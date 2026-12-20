use crate::config::{Config, types::TraceEngine};
use crate::path_utils::{fix_unc_path, is_coverable_file_path};
use crate::source_analysis::*;
use crate::traces::*;
use gimli::*;
use object::{Object, read::ObjectSection};
use rustc_demangle::demangle;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use tracing::{debug, error, trace, warn};

/// Describes a function as `low_pc`, `high_pc` and bool representing `is_test`.
type FuncDesc = (u64, u64, FunctionType, Option<String>);

struct TextSection {
    start: u64,
    size: u64,
}

impl TextSection {
    fn contains(&self, address: u64) -> bool {
        address
            .checked_sub(self.start)
            .is_some_and(|offset| offset < self.size)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum FunctionType {
    Generated,
    Test,
    Standard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd)]
pub enum LineType {
    /// Generated test main. Shouldn't be traced.
    TestMain,
    /// Entry of function known to be a test
    TestEntry(u64),
    /// Entry of function. May or may not be test
    FunctionEntry(u64),
    /// Standard statement
    Statement,
    /// Condition
    Condition,
    /// Unknown type
    Unknown,
    /// Unused meta-code
    UnusedGeneric,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SourceLocation {
    pub path: PathBuf,
    pub line: u64,
}

impl From<(PathBuf, usize)> for SourceLocation {
    fn from(other: (PathBuf, usize)) -> Self {
        Self {
            path: other.0,
            line: other.1 as u64,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TracerData {
    /// Currently used to find generated __test::main and remove from coverage,
    /// may have uses in future for finding conditions etc
    pub trace_type: LineType,
    /// Start address of the line
    pub address: Option<u64>,
    /// Length of the instruction
    pub length: u64,
    /// Function name
    pub fn_name: Option<String>,
}

fn generate_func_desc<R, Offset>(
    die: &DebuggingInformationEntry<R, Offset>,
    debug_str: &DebugStr<R>,
) -> Result<FuncDesc>
where
    R: Reader<Offset = Offset>,
    Offset: ReaderOffset,
{
    let mut func_type = FunctionType::Standard;
    let low = die.attr_value(DW_AT_low_pc);
    let high = die.attr_value(DW_AT_high_pc);
    let linkage = die.attr_value(DW_AT_linkage_name);
    let fn_name = die.attr_value(DW_AT_name);

    let fn_name: Option<String> = match fn_name {
        Some(AttributeValue::DebugStrRef(offset)) => debug_str
            .get_str(offset)
            .and_then(|r| r.to_string().map(|s| s.to_string()))
            .ok()
            .map(|r| demangle(r.as_ref()).to_string()),
        _ => None,
    };

    // Low is a program counter address so stored in an Addr
    let low = match low {
        Some(AttributeValue::Addr(x)) => x,
        _ => 0u64,
    };
    // High is an offset from the base pc, therefore is u64 data.
    let high = match high {
        Some(AttributeValue::Udata(x)) => x,
        _ => 0u64,
    };
    if let Some(AttributeValue::DebugStrRef(offset)) = linkage {
        let name = debug_str
            .get_str(offset)
            .and_then(|r| r.to_string().map(|s| s.to_string()))
            .unwrap_or_else(|_| "".into());
        let name = demangle(name.as_ref()).to_string();
        // Simplest test is whether it's in tests namespace.
        // Rust guidelines recommend all tests are in a tests module.
        func_type = if name.contains("tests::") {
            FunctionType::Test
        } else if name.contains("__test::main") {
            FunctionType::Generated
        } else {
            FunctionType::Standard
        };
    }
    Ok((low, high, func_type, fn_name))
}

/// Finds all function entry points and returns a vector
/// This will identify definite tests, but may be prone to false negatives.
fn get_entry_points<R, Offset>(
    debug_info: &UnitHeader<R, Offset>,
    debug_abbrev: &Abbreviations,
    debug_str: &DebugStr<R>,
) -> Vec<FuncDesc>
where
    R: Reader<Offset = Offset>,
    Offset: ReaderOffset,
{
    let mut result: Vec<FuncDesc> = Vec::new();
    let mut cursor = debug_info.entries(debug_abbrev);
    // skip compilation unit root.
    let _ = cursor.next_entry();
    while let Ok(Some(node)) = cursor.next_dfs() {
        // Function DIE
        if node.tag() == DW_TAG_subprogram {
            if let Ok(fd) = generate_func_desc(node, debug_str) {
                result.push(fd);
            }
        }
    }
    result
}

fn get_addresses_from_program<R, Offset>(
    prog: IncompleteLineProgram<R>,
    dwarf: &Dwarf<R>,
    entries: &[(u64, LineType, &Option<String>)],
    text: &TextSection,
    config: &Config,
    result: &mut HashMap<SourceLocation, Vec<TracerData>>,
) -> Result<()>
where
    R: Reader<Offset = Offset>,
    Offset: ReaderOffset,
{
    let project = config.root();
    let get_string = |attr| {
        let value = dwarf.attr_line_string(attr).ok()?;
        Some(value.to_string().ok()?.into_owned())
    };
    let (cprog, seq) = prog.sequences()?;
    for s in seq {
        let mut sm = cprog.resume_from(&s);
        while let Ok(Some((header, &ln_row))) = sm.next_row() {
            if ln_row.end_sequence() {
                break;
            }
            // If this row isn't useful move on
            if !ln_row.is_stmt() || ln_row.line().is_none() {
                continue;
            }
            // Linkers can leave DWARF rows for discarded code. Skip them before
            // creating a source location that would count as a missed line.
            let address = ln_row.address();
            if !text.contains(address) {
                continue;
            }
            if let Some(file) = ln_row.file(header) {
                let mut path = project.clone();
                if let Some(dir) = file.directory(header).and_then(get_string) {
                    path.push(dir);
                }
                if let Ok(p) = path.canonicalize() {
                    path = fix_unc_path(&p);
                }
                let line = ln_row.line().unwrap();
                if let Some(file) = get_string(file.path_name()) {
                    path.push(file);
                    if !path.is_file() {
                        // Not really a source file!
                        continue;
                    }
                    if is_coverable_file_path(&path, &project, &config.target_dir()) {
                        let (desc, fn_name) = entries
                            .iter()
                            .filter(|&&(addr, _, _)| addr == address)
                            .map(|&(_, t, fn_name)| (t, fn_name.clone()))
                            .next()
                            .unwrap_or((LineType::Unknown, None));
                        let loc = SourceLocation {
                            path,
                            line: line.into(),
                        };
                        if desc != LineType::TestMain {
                            let trace = TracerData {
                                address: Some(address),
                                trace_type: desc,
                                length: 1,
                                fn_name,
                            };
                            let tracerdata = result.entry(loc).or_default();
                            tracerdata.push(trace);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn logical_line_addresses(
    lines: impl IntoIterator<Item = (SourceLocation, Vec<TracerData>)>,
    analysis: &HashMap<PathBuf, LineAnalysis>,
) -> HashMap<SourceLocation, HashSet<u64>> {
    let mut addresses = HashMap::new();
    for (location, traces) in lines {
        let line = location.line as usize;
        if analysis.should_ignore(&location.path, &line) {
            continue;
        }
        let logical = SourceLocation::from(analysis.normalise(&location.path, line));
        addresses
            .entry(logical)
            .or_insert_with(HashSet::new)
            .extend(traces.into_iter().filter_map(|trace| trace.address));
    }
    addresses
}

fn get_line_addresses<'data>(
    endian: RunTimeEndian,
    obj: &'data impl object::read::Object<'data>,
    analysis: &HashMap<PathBuf, LineAnalysis>,
    config: &Config,
) -> Result<TraceMap> {
    let project = config.root();
    let io_err = |e| {
        error!("IO error parsing section: {e}");
        Error::Io
    };
    trace!("Reading object sections");
    let mut result = TraceMap::new();
    let dwarf = Dwarf::load(|id| {
        // Only read sections used for line tables and function entry points.
        let section = match id {
            SectionId::DebugInfo
            | SectionId::DebugAbbrev
            | SectionId::DebugStr
            | SectionId::DebugLine => Some(obj.section_by_name(id.name()).ok_or(Error::Io)?),
            // DWARF 5 may store directory and file names in a separate string table.
            SectionId::DebugLineStr => obj.section_by_name(id.name()),
            _ => None,
        };
        let data = section
            .map(|s| s.data())
            .transpose()
            .map_err(io_err)?
            .unwrap_or_default();
        Ok::<_, Error>(EndianSlice::new(data, endian))
    })?;

    trace!("Reading .text");
    let section = obj.section_by_name(".text").ok_or(Error::Io)?;
    let text = TextSection {
        start: section.address(),
        size: section.size(),
    };

    trace!("Reading DebugInfo units");
    let mut iter = dwarf.debug_info.units();
    while let Ok(Some(cu)) = iter.next() {
        let addr_size = cu.address_size();
        let abbr = match cu.abbreviations(&dwarf.debug_abbrev) {
            Ok(a) => a,
            _ => continue,
        };
        let entry_points = get_entry_points(&cu, &abbr, &dwarf.debug_str);
        let entries = entry_points
            .iter()
            .map(|(a, b, c, fn_name)| match c {
                FunctionType::Test => (*a, LineType::TestEntry(*b), fn_name),
                FunctionType::Standard => (*a, LineType::FunctionEntry(*b), fn_name),
                FunctionType::Generated => (*a, LineType::TestMain, fn_name),
            })
            .collect::<Vec<_>>();

        if let Ok(Some(root)) = cu.entries(&abbr).next_dfs() {
            let offset = match root.attr_value(DW_AT_stmt_list) {
                Some(AttributeValue::DebugLineRef(o)) => o,
                _ => continue,
            };
            let prog = dwarf.debug_line.program(offset, addr_size, None, None)?;
            let mut temp_map: HashMap<SourceLocation, Vec<TracerData>> = HashMap::new();

            if let Err(e) =
                get_addresses_from_program(prog, &dwarf, &entries, &text, config, &mut temp_map)
            {
                debug!("Potential issue reading test addresses {}", e);
            } else {
                let lines = temp_map
                    .into_iter()
                    .filter(|(k, _)| {
                        config.include_tests() || !k.path.starts_with(project.join("tests"))
                    })
                    .filter(|(k, _)| !(config.exclude_path(&k.path)))
                    .filter(|(k, _)| config.include_path(&k.path));

                let mut tracemap = TraceMap::new();
                for (location, addresses) in logical_line_addresses(lines, analysis) {
                    if location.line == 0 {
                        continue;
                    }
                    let rpath = config.strip_base_dir(&location.path);
                    for address in &addresses {
                        trace!(
                            "Adding trace at address 0x{:x} in {}:{}",
                            address,
                            rpath.display(),
                            location.line
                        );
                    }
                    if addresses.is_empty() {
                        trace!(
                            "Adding trace with no address at {}:{}",
                            rpath.display(),
                            location.line
                        );
                    }
                    tracemap.add_trace(&location.path, Trace::new(location.line, addresses, 1));
                }
                result.merge(&tracemap);
            }
        }
    }

    add_line_analysis(analysis, config, &mut result);
    Ok(result)
}

fn add_line_analysis(
    in_analysis: &HashMap<PathBuf, LineAnalysis>,
    in_config: &Config,
    in_out_trace: &mut TraceMap,
) {
    for (file, line_analysis) in in_analysis.iter() {
        if in_config.exclude_path(file) || !in_config.include_path(file) {
            continue;
        }
        for line in &line_analysis.cover {
            let line = *line as u64;
            if !in_out_trace.contains_location(file, line)
                && !line_analysis.should_ignore(line as usize)
            {
                let rpath = in_config.strip_base_dir(file);
                trace!(
                    "Adding trace for potentially uncoverable line in {}:{}",
                    rpath.display(),
                    line
                );
                in_out_trace.add_trace(file, Trace::new_stub(line));
            }
        }
    }
}

#[cfg(ptrace_supported)]
fn open_symbols_file(test: &Path) -> io::Result<File> {
    File::open(test)
}

/*
#[cfg(target_os = "macos")]
fn open_symbols_file(test: &Path) -> io::Result<File> {
    let d_sym = test.with_extension("dSYM");
    File::open(&d_sym)
}
*/

#[cfg(not(ptrace_supported))]
fn open_symbols_file(_test: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Other,
        "Symbol files aren't read on non-ptrace systems",
    ))
}

pub fn generate_tracemap(
    test: &Path,
    analysis: &HashMap<PathBuf, LineAnalysis>,
    config: &Config,
) -> io::Result<TraceMap> {
    trace!("Generating traces for {}", test.display());
    let file = match open_symbols_file(test) {
        Ok(s) => object::read::ReadCache::new(s),
        Err(e) if config.engine() != TraceEngine::Llvm => return Err(e),
        _ => {
            return Ok(TraceMap::new());
        }
    };
    let obj = object::File::parse(&file).map_err(|e| {
        error!("{}", e);
        io::Error::new(io::ErrorKind::InvalidData, "Unable to parse binary")
    })?;
    let endian = if obj.is_little_endian() {
        RunTimeEndian::Little
    } else {
        RunTimeEndian::Big
    };
    get_line_addresses(endian, &obj, analysis, config)
        .map_err(|e| {
            // They may be running with a stripped binary or doing something weird
            error!("Error parsing debug information from binary: {}", e);
            warn!("Stripping symbol information can prevent tarpaulin from working. If you want to do this pass `--engine=llvm`");
            io::Error::new(io::ErrorKind::InvalidData, "Error while parsing binary or DWARF info.")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each physical line can contribute breakpoints to the same statement.
    /// Ignore directives still apply to the original source lines.
    #[test]
    fn folded_lines_keep_all_distinct_addresses() {
        let path = PathBuf::from("src/lib.rs");
        let mut file = LineAnalysis::default();
        file.logical_lines.extend([(3, 2), (4, 2), (5, 2)]);
        file.ignore.insert(Lines::Line(3));
        let analysis = HashMap::from([(path.clone(), file)]);
        let location = |line| SourceLocation::from((path.clone(), line));
        let statement = |address| TracerData {
            address: Some(address),
            trace_type: LineType::Statement,
            length: 1,
            fn_name: None,
        };
        let lines = [
            (location(2), vec![statement(0x30)]),
            (location(3), vec![statement(0x40)]),
            (location(4), vec![statement(0x10), statement(0x20)]),
            (location(5), vec![statement(0x20), statement(0x24)]),
        ];
        let expected = HashMap::from([(location(2), HashSet::from([0x10, 0x20, 0x24, 0x30]))]);
        assert_eq!(logical_line_addresses(lines.clone(), &analysis), expected);
        assert_eq!(
            logical_line_addresses(lines.into_iter().rev(), &analysis),
            expected
        );
    }

    /// Only addresses in the half-open `.text` range can be used as breakpoints.
    #[test]
    fn text_section_filters_line_addresses() {
        let text = TextSection {
            start: 0x100,
            size: 0x10,
        };
        assert!(!text.contains(0));
        assert!(!text.contains(0xff));
        assert!(text.contains(0x100));
        assert!(text.contains(0x10f));
        assert!(!text.contains(0x110));
        assert!(!text.contains(0x1000));

        let zero_based = TextSection { start: 0, size: 16 };
        assert!(zero_based.contains(0));
        assert!(zero_based.contains(4));
        assert!(!zero_based.contains(0x1000));
    }
}
