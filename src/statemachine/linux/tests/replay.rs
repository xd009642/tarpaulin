//! Replay the wait side of one --dump-traces binary launch. Actions are outputs
//! of the state machine, so feeding them back would hard-code the bug under test.
use super::*;
use crate::process_handling::mock_event_source::ThreadStep;
use serde::Deserialize;
use std::collections::VecDeque;
use test_log::test;

#[derive(Deserialize)]
struct Dump {
    events: Vec<Record>,
}

#[derive(Deserialize)]
struct Record {
    #[serde(flatten)]
    event: Event,
}

/// Dumps omit startup, load addresses, unhit lines and the identity of exec images.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    root: i32,
    initial: String,
    #[serde(default)]
    count: bool,
    images: HashMap<String, Image>,
    #[serde(default)]
    execs: HashMap<i32, VecDeque<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Image {
    #[serde(default)]
    offset: u64,
    lines: HashMap<PathBuf, HashMap<u64, HashSet<u64>>>,
}

impl Image {
    fn map(&self) -> TraceMap {
        let mut map = TraceMap::new();
        for (file, lines) in &self.lines {
            for (&line, addresses) in lines {
                map.add_trace(file, Trace::new(line, addresses.clone(), 1));
            }
        }
        map
    }
}

impl Scenario {
    fn wait(&mut self, event: TraceEvent) -> Option<(Pid, ThreadStep)> {
        let pid = || i32::try_from(event.pid.expect("missing PID")).expect("invalid PID");
        let child = || {
            Pid::from_raw(
                i32::try_from(event.child.expect("missing child PID")).expect("invalid child PID"),
            )
        };
        let step = match event.description.as_str() {
            "Stopped" => ThreadStep::Breakpoint(event.addr.expect("trap with no address")),
            "Non-trace stop" => ThreadStep::Signal(
                event
                    .signal
                    .as_deref()
                    .expect("missing signal")
                    .parse()
                    .expect("unknown signal"),
            ),
            "Ptrace Clone" => ThreadStep::Clone(child()),
            "Ptrace fork" => ThreadStep::Fork(child()),
            "Ptrace vfork" => ThreadStep::Vfork(child()),
            "Ptrace exec" => {
                let name = self
                    .execs
                    .get_mut(&pid())
                    .and_then(VecDeque::pop_front)
                    .expect("missing image for exec");
                let image = &self.images[&name];
                ThreadStep::Exec(ExecImage::Project(image.map()), image.offset)
            }
            "Ptrace exit" => ThreadStep::PtraceExit,
            "Exited" => ThreadStep::Exit(
                i32::try_from(event.return_val.expect("missing exit code"))
                    .expect("invalid exit code"),
            ),
            "Step child" | "Continue child" | "Try continue child" | "Detach child"
            | "Do nothing" => return None,
            other => panic!("unsupported dump event {other}"),
        };
        Some((Pid::from_raw(pid()), step))
    }
}

fn load(dump: &str, metadata: &str) -> LinuxSimulation {
    let dump: Dump = serde_json::from_str(dump).expect("invalid trace dump");
    let mut scenario: Scenario = serde_json::from_str(metadata).expect("invalid image metadata");
    let mut batches = VecDeque::new();
    let mut batch = Vec::new();
    let mut launched = false;
    for record in dump.events {
        match record.event {
            Event::BinaryLaunch(_) => {
                assert!(!launched, "select one binary launch for replay");
                launched = true;
            }
            Event::ConfigLaunch(_) => {}
            Event::Marker(_) => {
                if !batch.is_empty() {
                    batches.push_back(std::mem::take(&mut batch));
                }
            }
            Event::Trace(trace) => batch.extend(scenario.wait(trace)),
        }
    }
    if !batch.is_empty() {
        batches.push_back(batch);
    }
    assert!(
        scenario.execs.values().all(VecDeque::is_empty),
        "unused exec images"
    );
    let image = &scenario.images[&scenario.initial];
    let tracemap = image.map();
    let parent_pid = Pid::from_raw(scenario.root);
    // Startup and initialisation, then one wait and one stop per batch.
    let max_steps = 2 + 2 * batches.len();
    LinuxSimulation {
        parent_pid,
        source: MockEventSource::from_batches(parent_pid, &tracemap, image.offset, batches),
        tracemap,
        max_steps,
        count: scenario.count,
    }
}

/// A fork notification can arrive after the child's first stop. The child must
/// still use the parent's symbols, even when its sibling stops in the same batch.
#[test]
fn interleaved_child_stops() {
    let metadata = r#"{"root":10,"initial":"main","images":{"main":{
        "offset":4096,"lines":{"src/main.rs":{"2":[8],"3":[16],"4":[24]}}
    }}}"#;
    use serde_json::json;
    let fork = json!({"Trace":{"description":"Ptrace fork","pid":10,"child":11}});
    let mut batches = vec![
        vec![json!({"Trace":{"description":"Ptrace Clone","pid":10,"child":12}})],
        vec![
            json!({"Trace":{"description":"Non-trace stop","pid":12,"signal":"SIGSTOP"}}),
            json!({"Trace":{"description":"Non-trace stop","pid":11,"signal":"SIGSTOP"}}),
        ],
        vec![
            json!({"Trace":{"description":"Stopped","pid":12,"addr":4112}}),
            json!({"Trace":{"description":"Stopped","pid":11,"addr":4104}}),
        ],
        vec![
            json!({"Trace":{"description":"Stopped","pid":11,"addr":4108}}),
            json!({"Trace":{"description":"Stopped","pid":12,"addr":4116}}),
        ],
        vec![json!({"Trace":{"description":"Exited","pid":11,"return_val":0}})],
        vec![json!({"Trace":{"description":"Exited","pid":12,"return_val":0}})],
        vec![json!({"Trace":{"description":"Exited","pid":10,"return_val":0}})],
    ];
    // Try each batch boundary up to and including the first pair of traps.
    for index in 0..=3 {
        batches.insert(index, vec![fork.clone()]);
        let events: Vec<_> = batches
            .iter()
            .flat_map(|batch| batch.iter().cloned().chain([json!({"Marker":null})]))
            .collect();
        batches.remove(index);
        let dump = json!({"events": events}).to_string();
        let result = load(&dump, metadata).run();
        assert_eq!(result.covered_hits(8), 1);
        assert_eq!(result.covered_hits(16), 1);
        assert_eq!(
            result.tracemap.get_trace(24).expect("unhit line").stats,
            CoverageStat::Line(0)
        );
        let stepped: Vec<_> = result
            .actions()
            .into_iter()
            .filter_map(|a| match a {
                TraceAction::SingleStep(pid) => Some(pid.as_raw()),
                _ => None,
            })
            .collect();
        assert_eq!(stepped, [12, 11]);
    }
}

#[cfg(target_arch = "x86_64")]
mod captures {
    use super::{SimulationResult, load};
    use crate::traces::CoverageStat;
    use test_log::test;

    fn replace() -> SimulationResult {
        load(
            include_str!("fixtures/replace.json"),
            include_str!("fixtures/replace.images.json"),
        )
        .run()
    }

    fn chain() -> SimulationResult {
        load(
            include_str!("fixtures/chain.json"),
            include_str!("fixtures/chain.images.json"),
        )
        .run()
    }

    fn count() -> SimulationResult {
        load(
            include_str!("fixtures/count.json"),
            include_str!("fixtures/count.images.json"),
        )
        .run()
    }

    fn hits(result: &SimulationResult, line: u64) -> u64 {
        let stat = &result
            .tracemap
            .all_traces()
            .find(|trace| trace.line == line)
            .expect("missing source line")
            .stats;
        let CoverageStat::Line(hits) = stat else {
            panic!("expected line coverage")
        };
        *hits
    }

    /// Each capture includes real step completions. Replaying one must neither
    /// fabricate a second stop nor skip the final batch.
    #[test]
    fn replay_captured_runs() {
        let root = replace();
        assert_eq!(hits(&root, 10), 1);
        assert_eq!(hits(&root, 11), 0);
        let child = chain();
        assert_eq!(hits(&child, 18), 1);
        assert!(hits(&child, 7) > 0);
        assert_eq!(hits(&count(), 3), 1);
    }

    /// The original main enters exec. Only the replacement can print line 6.
    #[test]
    #[ignore = "root exit discards its exec image"]
    fn replacement_coverage_survives_root_exit() {
        let result = replace();
        assert_eq!(hits(&result, 9), 1);
        assert_eq!(hits(&result, 6), 1);
    }

    /// The child prints line 9 before its second exec. The parent waits on line 14.
    #[test]
    fn child_coverage_survives_another_exec() {
        let result = chain();
        assert_eq!(hits(&result, 14), 1);
        assert_eq!(hits(&result, 9), 1);
    }

    /// A single-step trap inside visit must leave its entry armed for the next call.
    #[test]
    fn count_rearms_visit_after_single_step() {
        let result = count();
        assert_eq!(hits(&result, 2), 1);
        assert!(
            result.source.breakpoint_set_count(0x55555559aff0) >= 2,
            "visit entry never rearmed"
        );
    }
}

/// The parent alone hits address 8, which also occurs in both child images.
/// The child's final exit can arrive before or after the parent's hit.
#[test]
fn retired_child_breakpoints_do_not_receive_parent_hits() {
    use serde_json::json;

    let metadata = r#"{
        "root":10, "initial":"parent",
        "execs":{"11":["first","second"]},
        "images":{
            "parent":{"lines":{"parent.rs":{"1":[8]}}},
            "first":{"lines":{"first.rs":{"2":[8],"3":[16]}}},
            "second":{"lines":{"second.rs":{"4":[8],"5":[24]}}}
        }
    }"#;
    for child_exits_first in [false, true] {
        let mut waits = vec![
            json!({"description":"Ptrace fork","pid":10,"child":11}),
            json!({"description":"Non-trace stop","pid":11,"signal":"SIGSTOP"}),
            json!({"description":"Ptrace exec","pid":11}),
            json!({"description":"Stopped","pid":11,"addr":16}),
            json!({"description":"Stopped","pid":11,"addr":20}),
            json!({"description":"Ptrace exec","pid":11}),
            json!({"description":"Stopped","pid":11,"addr":24}),
            json!({"description":"Stopped","pid":11,"addr":28}),
        ];
        let before_parent_hit = waits.len();
        waits.extend([
            json!({"description":"Stopped","pid":10,"addr":8}),
            json!({"description":"Stopped","pid":10,"addr":12}),
            json!({"description":"Exited","pid":10,"return_val":0}),
        ]);
        let exit_index = if child_exits_first {
            before_parent_hit
        } else {
            waits.len()
        };
        waits.insert(
            exit_index,
            json!({"description":"Exited","pid":11,"return_val":0}),
        );
        let events: Vec<_> = waits
            .into_iter()
            .flat_map(|wait| [json!({"Trace":wait}), json!({"Marker":null})])
            .collect();
        let dump = json!({"events":events}).to_string();
        let result = load(&dump, metadata).run();
        let lines: HashMap<_, _> = result
            .tracemap
            .all_traces()
            .map(|trace| (trace.line, trace.stats.clone()))
            .collect();
        assert_eq!(lines.get(&1), Some(&CoverageStat::Line(1)));
        assert_eq!(lines.get(&2), Some(&CoverageStat::Line(0)));
        assert_eq!(lines.get(&3), Some(&CoverageStat::Line(1)));
        assert_eq!(lines.get(&4), Some(&CoverageStat::Line(0)));
        assert_eq!(lines.get(&5), Some(&CoverageStat::Line(1)));
    }
}
