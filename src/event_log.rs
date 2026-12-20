#[cfg(ptrace_supported)]
use crate::breakpoint::BREAKPOINT_PC_OFFSET;
use crate::cargo::TestBinary;
use crate::config::Config;
#[cfg(ptrace_supported)]
use crate::process_handling::event_source::EventSource;
#[cfg(ptrace_supported)]
use crate::statemachine::ProcessInfo;
#[cfg(ptrace_supported)]
use crate::statemachine::TracerAction;
use crate::traces::Location;
#[cfg(ptrace_supported)]
use crate::traces::TraceMap;
use chrono::{DateTime, Local};
#[cfg(ptrace_supported)]
use nix::libc::*;
#[cfg(ptrace_supported)]
use nix::sys::{signal::Signal, wait::WaitStatus};
use serde::{Deserialize, Serialize};
use std::cell::{OnceCell, RefCell};
use std::collections::HashSet;
use std::fs::File;
use std::path::PathBuf;
use std::time::Instant;
use tracing::{info, warn};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct EventLog {
    events: RefCell<Vec<EventWrapper>>,
    #[serde(skip)]
    start: OnceCell<(Instant, f64)>,
    manifest_paths: HashSet<PathBuf>,
    #[serde(skip)]
    output_folder: Option<PathBuf>,
}

#[derive(Clone, Eq, PartialEq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Event {
    ConfigLaunch(String),
    BinaryLaunch(TestBinary),
    Trace(TraceEvent),
    Marker(Option<()>),
}

#[derive(Clone, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct EventWrapper {
    #[serde(flatten)]
    event: Event,
    // The time this was created in seconds
    created: f64,
}

#[derive(Clone, Default, Eq, PartialEq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TraceEvent {
    pid: Option<i64>,
    child: Option<i64>,
    signal: Option<String>,
    addr: Option<u64>,
    return_val: Option<i64>,
    location: Option<Location>,
    description: String,
}

impl TraceEvent {
    #[cfg(ptrace_supported)]
    pub(crate) fn new_from_action(action: &TracerAction<ProcessInfo>) -> Self {
        match action {
            TracerAction::TryContinue(t) => TraceEvent {
                pid: Some(t.pid.as_raw().into()),
                signal: t.signal.map(|x| x.to_string()),
                description: "Try continue child".to_string(),
                ..Default::default()
            },
            TracerAction::Continue(t) => TraceEvent {
                pid: Some(t.pid.as_raw().into()),
                signal: t.signal.map(|x| x.to_string()),
                description: "Continue child".to_string(),
                ..Default::default()
            },
            TracerAction::Step(t) => TraceEvent {
                pid: Some(t.pid.as_raw().into()),
                description: "Step child".to_string(),
                ..Default::default()
            },
            TracerAction::Detach(t) => TraceEvent {
                pid: Some(t.pid.as_raw().into()),
                description: "Detach child".to_string(),
                ..Default::default()
            },
            TracerAction::Nothing => TraceEvent {
                description: "Do nothing".to_string(),
                ..Default::default()
            },
        }
    }

    #[cfg(ptrace_supported)]
    pub(crate) fn new_from_wait(
        wait: &WaitStatus,
        offset: u64,
        traces: &TraceMap,
        source: &dyn EventSource,
    ) -> Self {
        let pid = wait.pid().map(|p| p.as_raw().into());
        let mut event = TraceEvent {
            pid,
            ..Default::default()
        };
        match wait {
            WaitStatus::Exited(_, i) => {
                event.description = "Exited".to_string();
                event.return_val = Some((*i).into());
            }
            WaitStatus::Signaled(_, sig, _) => {
                event.signal = Some(sig.to_string());
                event.description = "Signaled".to_string();
            }
            WaitStatus::Stopped(c, sig) => {
                event.signal = Some(sig.to_string());
                if *sig == Signal::SIGTRAP {
                    event.description = "Stopped".to_string();
                    event.addr = source
                        .current_instruction_pointer(*c)
                        .ok()
                        .map(|x| (x as u64).saturating_sub(BREAKPOINT_PC_OFFSET));
                    if let Some(addr) = event.addr {
                        event.location = traces.get_location(addr - offset);
                    }
                } else {
                    event.description = "Non-trace stop".to_string();
                }
            }
            WaitStatus::PtraceEvent(pid, sig, val) => {
                event.signal = Some(sig.to_string());
                match *val {
                    PTRACE_EVENT_CLONE => {
                        event.description = "Ptrace Clone".to_string();
                        if *sig == Signal::SIGTRAP {
                            event.child = source.get_event_data(*pid).ok().map(|x| x as i64);
                        }
                    }
                    PTRACE_EVENT_FORK => {
                        event.description = "Ptrace fork".to_string();
                        if *sig == Signal::SIGTRAP {
                            event.child = source.get_event_data(*pid).ok().map(|x| x as i64);
                        }
                    }
                    PTRACE_EVENT_VFORK => {
                        event.description = "Ptrace vfork".to_string();
                        if *sig == Signal::SIGTRAP {
                            event.child = source.get_event_data(*pid).ok().map(|x| x as i64);
                        }
                    }
                    PTRACE_EVENT_EXEC => {
                        event.description = "Ptrace exec".to_string();
                    }
                    PTRACE_EVENT_EXIT => {
                        event.description = "Ptrace exit".to_string();
                    }
                    _ => {
                        event.description = "Ptrace unknown event".to_string();
                    }
                }
            }
            WaitStatus::Continued(_) => {
                event.description = "Continued".to_string();
            }
            WaitStatus::StillAlive => {
                event.description = "StillAlive".to_string();
            }
            WaitStatus::PtraceSyscall(_) => {
                event.description = "PtraceSyscall".to_string();
            }
        }
        event
    }
}

impl EventLog {
    pub fn new(manifest_paths: HashSet<PathBuf>, config: &Config) -> Self {
        Self {
            events: RefCell::new(vec![]),
            start: OnceCell::from((Instant::now(), 0.0)),
            manifest_paths,
            output_folder: Some(config.output_dir()),
        }
    }

    fn push(&self, event: Event) {
        let mut events = self.events.borrow_mut();
        // Instants cannot be serialised. Resume from the last recorded timestamp.
        let (start, offset) = self.start.get_or_init(|| {
            (
                Instant::now(),
                events.last().map_or(0.0, |event| event.created),
            )
        });
        events.push(EventWrapper {
            event,
            created: offset + start.elapsed().as_secs_f64(),
        });
    }

    pub fn push_binary(&self, binary: TestBinary) {
        self.push(Event::BinaryLaunch(binary));
    }

    pub fn push_trace(&self, event: TraceEvent) {
        self.push(Event::Trace(event));
    }

    pub fn push_config(&self, name: String) {
        self.push(Event::ConfigLaunch(name));
    }

    pub fn push_marker(&self) {
        // Prevent back to back markers when we spend a lot of time waiting on events
        if self
            .events
            .borrow()
            .last()
            .filter(|x| matches!(x.event, Event::Marker(_)))
            .is_none()
        {
            self.push(Event::Marker(None));
        }
    }

    fn save_at(&mut self, timestamp: DateTime<Local>) {
        // Only a new recording has an output folder, and it is saved once.
        let Some(folder) = self.output_folder.take() else {
            return;
        };
        let stem = format!("tarpaulin_{}", timestamp.format("%Y%m%d%H%M%S"));
        let mut path = folder.join(format!("{stem}.json"));
        for suffix in 1.. {
            match File::create_new(&path) {
                Ok(output) => {
                    info!("Serializing tarpaulin debug log to {}", path.display());
                    if let Err(e) = serde_json::to_writer(output, self) {
                        warn!("Failed to serialise or write result: {e}");
                    }
                    return;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    path = folder.join(format!("{stem}_{suffix}.json"));
                }
                Err(e) => {
                    warn!("Failed to create log file {}: {e}", path.display());
                    return;
                }
            }
        }
    }
}

impl Drop for EventLog {
    fn drop(&mut self) {
        self.save_at(Local::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use rusty_fork::rusty_fork_test;

    /// New events on a restored log follow its existing timeline.
    #[test]
    fn append_after_deserialisation() {
        let log: EventLog = serde_json::from_str(
            r#"{"events":[{"ConfigLaunch":"first","created":42.0}],"manifest_paths":[]}"#,
        )
        .expect("read a recorded run");
        log.push_config("second".into());
        log.push_trace(TraceEvent::default());
        log.push_marker();
        log.push_marker();
        let events = log.events.borrow();
        assert_eq!(events.len(), 4);
        assert!(events.iter().map(|event| event.created).is_sorted());
    }

    rusty_fork_test! {
        // Inspecting an existing log must leave the working directory untouched.
        #[test]
        fn reading_a_log_does_not_write_one() {
            let dir = tempfile::tempdir().expect("create empty directory");
            std::env::set_current_dir(dir.path()).expect("enter temporary directory");
            let log: EventLog = serde_json::from_str(r#"{"events":[],"manifest_paths":[]}"#)
                .expect("read event log");
            drop(log);
            assert!(dir.path().read_dir().expect("list log files").next().is_none());
        }
    }

    /// Saving two logs with the same timestamp must preserve both recordings.
    #[test]
    fn preserve_logs_with_same_timestamp() {
        let dir = tempfile::tempdir().expect("create output directory");
        let mut config = Config::default();
        config.output_directory = Some(dir.path().to_owned());
        let mut log = EventLog::new(HashSet::new(), &config);
        log.push_config("original".into());
        let mut copy = log.clone();
        copy.push_config("copy".into());
        let timestamp = Local::now();
        log.save_at(timestamp);
        copy.save_at(timestamp);
        let contents = dir
            .path()
            .read_dir()
            .expect("list log files")
            .map(|entry| {
                std::fs::read_to_string(entry.expect("read entry").path()).expect("read log")
            })
            .collect::<Vec<_>>();
        assert_eq!(contents.len(), 2);
        assert!(
            contents
                .iter()
                .any(|s| s.contains("original") && !s.contains("copy"))
        );
        assert!(contents.iter().any(|s| s.contains("copy")));
    }
}
