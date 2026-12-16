use crate::RunError;
use crate::process_handling::event_source::*;
use crate::statemachine::TestState;
use crate::{Config, LineAnalysis, TraceMap};
use libc::c_long;
use nix::sys::signal::Signal;
use nix::sys::wait::{WaitPidFlag, WaitStatus};
use nix::unistd::Pid;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;

/// One logical step in a thread's execution.
/// Each Step produces a WaitStatus once the thread is continued/stepped to it.
#[derive(Debug)]
#[allow(dead_code)]
pub enum ThreadStep {
    /// Nothing happens in this step (can also use this before the TID has started)
    None,
    /// Hit a breakpoint at this address, fires SIGTRAP
    Breakpoint(u64),
    /// Fires a SIGTRAP from a single-step completing (no address change needed)
    Step,
    /// Thread receives an OS signal (forwarded signal scenario)
    Signal(Signal),
    /// Thread exits cleanly
    Exit(i32),
    /// Thread clones a new thread with given child pid
    Clone(Pid),
    /// Thread execs a new process (follow-exec scenario)
    Exec(ExecImage, u64),
    /// Thread has forked a child process
    Fork(Pid),
    Vfork(Pid),
    PtraceExit,
}

/// Describes one thread's complete execution sequence.
#[derive(Debug)]
pub struct ThreadScenario {
    pub pid: Pid,
    pub steps: VecDeque<ThreadStep>,
}

impl ThreadScenario {
    pub fn new(pid: Pid, steps: impl IntoIterator<Item = ThreadStep>) -> Self {
        Self {
            pid,
            steps: steps.into_iter().collect(),
        }
    }
}

/// Fluent builder for constructing mock scenarios.
///
/// Example:
/// ```
/// let source = MockEventSource::build()
///     .process(100)
///         .breakpoint(0xdead)
///         .breakpoint(0xbeef)
///         .exit(0)
///     .process(101)           // child spawned via clone from 100
///         .parent(100)
///         .breakpoint(0xdead) // same bp, races with parent
///         .exit(0)
///     .finish();
/// ```
pub struct MockBuilder {
    processes: Vec<(ThreadScenario, Option<Pid> /* parent */)>,
    current_pid: Option<Pid>,
    // Initial image before any fork or exec.
    image: HashMap<u64, c_long>,
}

impl MockBuilder {
    pub fn new() -> Self {
        Self {
            processes: Vec::new(),
            current_pid: None,
            image: HashMap::new(),
        }
    }

    /// Start describing a new process/thread with this pid.
    pub fn process(mut self, raw_pid: i32) -> Self {
        self.processes
            .push((ThreadScenario::new(Pid::from_raw(raw_pid), []), None));
        self.current_pid = Some(Pid::from_raw(raw_pid));
        self
    }

    /// Set this thread's parent pid (for get_ppid / follow-exec).
    pub fn parent(mut self, raw_pid: i32) -> Self {
        if let Some(last) = self.processes.last_mut() {
            last.1 = Some(Pid::from_raw(raw_pid));
        }
        self
    }

    /// Thread hits a breakpoint at addr.
    pub fn breakpoint(mut self, addr: u64) -> Self {
        self.push_step(ThreadStep::Breakpoint(addr));
        // pre-populate the image so read_address returns something non-zero
        self.image.entry(addr & !0x7).or_insert(0xDEAD_BEEF); // ends with INT3
        self
    }

    /// Thread receives a non-SIGTRAP signal.
    pub fn signal(mut self, sig: Signal) -> Self {
        self.push_step(ThreadStep::Signal(sig));
        self
    }

    /// Thread exits with this code.
    pub fn exit(mut self, code: i32) -> Self {
        self.push_step(ThreadStep::Exit(code));
        self
    }

    /// Thread clones a new child.
    #[allow(dead_code)]
    pub fn clone_child(mut self, child_raw_pid: i32) -> Self {
        self.push_step(ThreadStep::Clone(Pid::from_raw(child_raw_pid)));
        self
    }

    pub fn fork_child(mut self, child_raw_pid: i32) -> Self {
        self.push_step(ThreadStep::Fork(Pid::from_raw(child_raw_pid)));
        self
    }

    pub fn exec(mut self, image: ExecImage, offset: u64) -> Self {
        self.push_step(ThreadStep::Exec(image, offset));
        self
    }

    pub fn delay(self) -> Self {
        self.noop()
    }

    /// Add a known address to the binary image (for read/write_address testing).
    #[allow(dead_code)]
    pub fn with_image_byte(mut self, addr: u64, value: c_long) -> Self {
        self.image.insert(addr, value);
        self
    }

    pub fn noop(mut self) -> Self {
        self.push_step(ThreadStep::None);
        self
    }

    pub fn finish(self) -> MockEventSource {
        MockEventSource::from_builder(self)
    }

    fn push_step(&mut self, step: ThreadStep) {
        if let Some(last) = self.processes.last_mut() {
            last.0.steps.push_back(step);
        }
    }
}

// ---------------------------------------------------------------------------
// Internal per-process state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum PidState {
    /// Waiting for continue_pid or single_step to advance it
    Stopped,
    /// Running; will produce its next step when next_events drains
    Running,
    /// No more steps, process has exited
    Dead,
    /// Doesn't yet exist
    NotCreatedYet,
}

#[derive(Debug)]
struct ProcessState {
    scenario: ThreadScenario,
    state: PidState,
    parent: Option<Pid>,
    instruction_pointer: u64,
    exec_image: Option<ExecImage>,
    offset: u64,
    group: Pid,
    memory: Rc<RefCell<HashMap<u64, c_long>>>,
    /// Steps that have fired but not yet drained by next_events
    pending_wait: Option<WaitStatus>,
    /// Event data returned by ptrace for fork/clone/exec events.
    pending_event_data: Option<c_long>,
}

impl ProcessState {
    fn new(
        scenario: ThreadScenario,
        state: PidState,
        parent: Option<Pid>,
        memory: Rc<RefCell<HashMap<u64, c_long>>>,
    ) -> Self {
        Self {
            group: scenario.pid,
            scenario,
            state,
            parent,
            instruction_pointer: 0,
            exec_image: None,
            offset: 0,
            memory,
            pending_wait: None,
            pending_event_data: None,
        }
    }
}

/// A fully in-process mock implementation of `EventSource`.
///
/// All mutable state is behind `RefCell` so it can satisfy the shared-borrow
/// signature of the real trait (`&self` receivers throughout).
#[derive(Debug)]
pub struct MockEventSource {
    inner: RefCell<MockInner>,
}

#[derive(Debug)]
struct MockInner {
    processes: HashMap<Pid, ProcessState>,
    /// Ordered so tests can assert on what the tracer did
    action_log: Vec<TraceAction>,
    // Recorded waits already include the stops following a single step.
    replay: Option<VecDeque<WaitBatch>>,
    children: HashMap<Pid, (Pid, Spawn)>,
}

type WaitBatch = Vec<(Pid, ThreadStep)>;

#[derive(Debug, Copy, Clone)]
enum Spawn {
    Fork,
    Vfork,
    Thread,
}

impl ThreadStep {
    fn spawn(&self) -> Option<(Pid, Spawn)> {
        match *self {
            Self::Fork(child) => Some((child, Spawn::Fork)),
            Self::Vfork(child) => Some((child, Spawn::Vfork)),
            Self::Clone(child) => Some((child, Spawn::Thread)),
            _ => None,
        }
    }
}

impl MockInner {
    // A child can stop before the parent reports its creation. Inherit the
    // image on the first event from either side, before the child can exec.
    fn observe(&mut self, pid: Pid) {
        let Some((parent, spawn)) = self.children.remove(&pid) else {
            return;
        };
        let parent = &self.processes[&parent];
        let offset = parent.offset;
        let group = parent.group;
        let ppid = parent.parent;
        let memory = match spawn {
            Spawn::Fork => Rc::new(RefCell::new(parent.memory.borrow().clone())),
            Spawn::Vfork | Spawn::Thread => parent.memory.clone(),
        };
        // Scripts supply their own steps and may deliberately omit PPID metadata.
        // A replay only knows the child's identity from its spawn event.
        let child = if self.replay.is_some() {
            self.processes.entry(pid).or_insert_with(|| {
                ProcessState::new(
                    ThreadScenario::new(pid, []),
                    PidState::Running,
                    Some(group),
                    memory,
                )
            })
        } else {
            let child = self
                .processes
                .get_mut(&pid)
                .expect("missing child scenario");
            child.memory = memory;
            child
        };
        child.offset = offset;
        if matches!(spawn, Spawn::Thread) {
            child.group = group;
            child.parent = ppid;
        }
    }

    fn process_for_step(&mut self, pid: Pid, step: &ThreadStep) -> &mut ProcessState {
        self.observe(pid);
        if let Some((child, _)) = step.spawn() {
            self.observe(child);
        }
        self.processes
            .get_mut(&pid)
            .unwrap_or_else(|| panic!("undeclared PID {pid}"))
    }

    fn advance(&mut self, pid: Pid) {
        let step = self
            .processes
            .get_mut(&pid)
            .expect("missing scenario")
            .scenario
            .steps
            .pop_front()
            .unwrap_or(ThreadStep::Exit(0));
        if matches!(step, ThreadStep::None) {
            return;
        }
        let proc = self.process_for_step(pid, &step);
        MockEventSource::apply_state(pid, step, proc);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TraceAction {
    ContinuePid(Pid, Option<Signal>),
    SingleStep(Pid),
    WriteAddress(Pid, u64, c_long),
    ReadAddress(Pid, u64),
    SetInstructionPointer(Pid, u64),
    DetachChild(Pid),
}

impl fmt::Display for MockEventSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.inner.borrow();

        writeln!(f, "Processes")?;
        for (pid, state) in inner.processes.iter() {
            writeln!(
                f,
                "pid: {}. parent: {:?}. state: {:?}. Pending status: {:?}",
                pid, state.parent, state.state, state.pending_wait
            )?;
            write!(f, "\t")?;
            for step in &state.scenario.steps {
                write!(f, "{:?}, ", step)?;
            }
            write!(f, "\n")?;
        }

        Ok(())
    }
}

impl MockEventSource {
    pub fn build() -> MockBuilder {
        MockBuilder::new()
    }

    fn from_builder(builder: MockBuilder) -> Self {
        let mut processes = HashMap::new();
        let memory = Rc::new(RefCell::new(builder.image));
        let mut children = HashMap::new();
        for (scenario, parent) in builder.processes {
            let pid = scenario.pid;
            for (child, spawn) in scenario.steps.iter().filter_map(ThreadStep::spawn) {
                assert!(
                    children.insert(child, (pid, spawn)).is_none(),
                    "duplicate child {child}"
                );
            }
            let state = match scenario.steps.front() {
                Some(&ThreadStep::None) => PidState::NotCreatedYet,
                Some(_) => PidState::Stopped,
                None => panic!("Scenario empty!"),
            };
            processes.insert(
                pid,
                ProcessState::new(scenario, state, parent, memory.clone()),
            );
        }
        MockEventSource {
            inner: RefCell::new(MockInner {
                processes,
                action_log: Vec::new(),
                children,
                replay: None,
            }),
        }
    }

    fn memory_for(map: &TraceMap, offset: u64) -> HashMap<u64, c_long> {
        map.all_traces()
            .flat_map(|trace| &trace.address)
            .map(|addr| (crate::breakpoint::align_address(addr + offset), 0))
            .collect()
    }

    pub fn from_batches(
        root: Pid,
        map: &TraceMap,
        offset: u64,
        batches: VecDeque<WaitBatch>,
    ) -> Self {
        let mut builder = Self::build().process(root.as_raw()).signal(Signal::SIGTRAP);
        builder.image = Self::memory_for(map, offset);
        // Linux can report a child's first stop before its parent's fork/clone event.
        // Make the relationship visible to /proc queries from the first stop.
        let mut children = HashMap::new();
        for (pid, step) in batches.iter().flatten() {
            if let Some((child, spawn)) = step.spawn() {
                assert!(
                    children.insert(child, (*pid, spawn)).is_none(),
                    "duplicate child {child}"
                );
            }
        }
        let mut source = builder.finish();
        let inner = source.inner.get_mut();
        inner.processes.get_mut(&root).expect("missing root").offset = offset;
        inner.children = children;
        inner.replay = Some(batches);
        source
    }

    pub fn assert_replay_complete(&self) {
        if let Some(batches) = &self.inner.borrow().replay {
            assert!(
                batches.is_empty(),
                "{} unconsumed wait batches",
                batches.len()
            );
        }
    }

    fn replay_batch(inner: &mut MockInner, batch: WaitBatch, queue: &mut Vec<WaitStatus>) {
        for (pid, step) in batch {
            let proc = inner.process_for_step(pid, &step);
            assert_eq!(
                proc.state,
                PidState::Running,
                "wait for a non-running process {pid}"
            );
            Self::apply_state(pid, step, proc);
            queue.push(
                proc.pending_wait
                    .take()
                    .expect("recorded step must produce a wait"),
            );
        }
    }

    fn apply_state(pid: Pid, step: ThreadStep, proc: &mut ProcessState) {
        proc.pending_event_data = None;
        match step {
            ThreadStep::None => {}
            ThreadStep::Breakpoint(addr) => {
                proc.instruction_pointer = addr + crate::breakpoint::BREAKPOINT_PC_OFFSET;
                proc.state = PidState::Stopped;
                proc.pending_wait = Some(WaitStatus::Stopped(pid, Signal::SIGTRAP));
            }
            ThreadStep::Step => {
                proc.state = PidState::Stopped;
                proc.pending_wait = Some(WaitStatus::Stopped(pid, Signal::SIGTRAP));
            }
            ThreadStep::Signal(sig) => {
                proc.state = PidState::Stopped;
                proc.pending_wait = Some(WaitStatus::Stopped(pid, sig));
            }
            ThreadStep::Exit(code) => {
                proc.state = PidState::Dead;
                proc.pending_wait = Some(WaitStatus::Exited(pid, code));
            }
            ThreadStep::Clone(child_pid) => {
                // The clone event itself is a ptrace stop on the parent
                proc.state = PidState::Stopped;
                proc.pending_event_data = Some(child_pid.as_raw().into());
                proc.pending_wait = Some(WaitStatus::PtraceEvent(
                    pid,
                    Signal::SIGTRAP,
                    nix::libc::PTRACE_EVENT_CLONE as i32,
                ));
            }
            ThreadStep::Exec(image, offset) => {
                let memory = match &image {
                    ExecImage::Project(map) => Self::memory_for(map, offset),
                    _ => HashMap::new(),
                };
                proc.group = pid;
                proc.memory = Rc::new(RefCell::new(memory));
                proc.exec_image = Some(image);
                proc.offset = offset;
                proc.state = PidState::Stopped;
                proc.pending_event_data = Some(pid.as_raw().into());
                proc.pending_wait = Some(WaitStatus::PtraceEvent(
                    pid,
                    Signal::SIGTRAP,
                    nix::libc::PTRACE_EVENT_EXEC as i32,
                ));
            }
            ThreadStep::Fork(new_pid) | ThreadStep::Vfork(new_pid) => {
                let event = if matches!(step, ThreadStep::Vfork(_)) {
                    libc::PTRACE_EVENT_VFORK
                } else {
                    libc::PTRACE_EVENT_FORK
                };
                proc.state = PidState::Stopped;
                proc.pending_event_data = Some(new_pid.as_raw().into());
                proc.pending_wait = Some(WaitStatus::PtraceEvent(pid, Signal::SIGTRAP, event));
            }
            ThreadStep::PtraceExit => {
                proc.state = PidState::Stopped;
                proc.pending_wait = Some(WaitStatus::PtraceEvent(
                    pid,
                    Signal::SIGTRAP,
                    libc::PTRACE_EVENT_EXIT,
                ));
            }
        }
    }

    /// Test helper: get a snapshot of all tracer actions so far.
    pub fn action_log(&self) -> Vec<TraceAction> {
        self.inner.borrow().action_log.clone()
    }

    /// Test helper: how many times was this address written with INT3?
    #[allow(dead_code)]
    pub fn breakpoint_set_count(&self, addr: u64) -> usize {
        self.inner
            .borrow()
            .action_log
            .iter()
            .filter(|a| {
                matches!(a, TraceAction::WriteAddress(_, a2, v)
                if *a2 == addr && (*v & 0xff) == 0xcc)
            })
            .count()
    }
}

// ---------------------------------------------------------------------------
// EventSource implementation
// ---------------------------------------------------------------------------

impl EventSource for MockEventSource {
    fn request_trace(&self) -> nix::Result<()> {
        Ok(())
    }

    fn exec_image(
        &self,
        pid: Pid,
        _analysis: &HashMap<PathBuf, LineAnalysis>,
        _config: &Config,
    ) -> ExecImage {
        self.inner
            .borrow_mut()
            .processes
            .get_mut(&pid)
            .and_then(|proc| proc.exec_image.take())
            .unwrap_or(ExecImage::Unavailable)
    }

    fn get_offset(&self, pid: Pid, _config: &Config) -> u64 {
        self.inner.borrow().processes[&pid].offset
    }

    fn trace_children(&self, _pid: Pid) -> nix::Result<()> {
        Ok(())
    }

    fn waitpid(&self, pid: Pid, options: Option<WaitPidFlag>) -> nix::Result<WaitStatus> {
        println!("Waiting (pid={}): {:?}", pid, options);
        println!("{:?}", self);
        assert_eq!(pid, Pid::from_raw(0));
        assert!(matches!(options, None | Some(WaitPidFlag::WNOHANG)));

        let mut inner = self.inner.borrow_mut();
        for proc in inner.processes.values_mut() {
            if let Some(status) = proc.pending_wait.take() {
                return Ok(status);
            }
        }
        Ok(WaitStatus::StillAlive)
    }

    fn next_events(&self, wait_queue: &mut Vec<WaitStatus>) -> Result<Option<TestState>, RunError> {
        let mut inner = self.inner.borrow_mut();
        if let Some(replay) = &mut inner.replay {
            let batch = replay
                .pop_front()
                .expect("replay exhausted before test completion");
            Self::replay_batch(&mut inner, batch, wait_queue);
            return Ok(Some(TestState::Stopped));
        }

        let ready: Vec<_> = inner
            .processes
            .iter()
            .filter(|(_, proc)| {
                proc.pending_wait.is_none()
                    && matches!(proc.state, PidState::NotCreatedYet | PidState::Running)
            })
            .map(|(&pid, _)| pid)
            .collect();
        for pid in ready {
            inner.advance(pid);
        }
        let mut result = None;
        for proc in inner.processes.values_mut() {
            if let Some(status) = proc.pending_wait.take() {
                if !matches!(status, WaitStatus::StillAlive) {
                    result = Some(TestState::Stopped);
                }
                wait_queue.push(status);
            }
        }
        println!("Wait queue {:?}", wait_queue);
        Ok(result)
    }

    fn get_event_data(&self, pid: Pid) -> nix::Result<c_long> {
        println!("Get event data(pid={})", pid);
        self.inner
            .borrow()
            .processes
            .get(&pid)
            .and_then(|p| p.pending_event_data)
            .ok_or(nix::errno::Errno::EINVAL)
    }

    fn continue_pid(&self, pid: Pid, signal: Option<Signal>) -> nix::Result<()> {
        println!("Continue(pid={}) signal: {:?}", pid, signal);
        let mut inner = self.inner.borrow_mut();
        inner.action_log.push(TraceAction::ContinuePid(pid, signal));
        let replay = inner.replay.is_some();

        if let Some(proc) = inner.processes.get_mut(&pid)
            && proc.state == PidState::Stopped
        {
            proc.state = PidState::Running;
            // Only the initial SIGTRAP precedes the recorded batches.
            if !replay || !proc.scenario.steps.is_empty() {
                inner.advance(pid);
            }
        }

        Ok(())
    }

    fn single_step(&self, pid: Pid) -> nix::Result<()> {
        println!("Stepping(pid={})", pid);
        let mut inner = self.inner.borrow_mut();
        inner.action_log.push(TraceAction::SingleStep(pid));
        let replay = inner.replay.is_some();
        if let Some(proc) = inner.processes.get_mut(&pid) {
            if proc.state == PidState::Stopped {
                proc.state = PidState::Running;
                if !replay {
                    proc.scenario.steps.push_front(ThreadStep::Step);
                    inner.advance(pid);
                }
            } else {
                panic!("Cannot step a process that isn't stopped");
            }
        }
        Ok(())
    }

    fn detach_child(&self, pid: Pid) -> nix::Result<()> {
        println!("Detach(pid={})", pid);
        let mut inner = self.inner.borrow_mut();
        inner.action_log.push(TraceAction::DetachChild(pid));
        if let Some(proc) = inner.processes.get_mut(&pid) {
            proc.state = PidState::Dead;
        }
        Ok(())
    }

    fn current_instruction_pointer(&self, pid: Pid) -> nix::Result<c_long> {
        println!("Read RIP(pid={})", pid);
        let inner = self.inner.borrow();
        Ok(inner
            .processes
            .get(&pid)
            .map(|p| p.instruction_pointer as c_long)
            .unwrap_or(0))
    }

    fn set_current_instruction_pointer(&self, pid: Pid, addr: u64) -> nix::Result<c_long> {
        println!("Write RIP(pid={}) address: {}", pid, addr);
        let mut inner = self.inner.borrow_mut();
        inner
            .action_log
            .push(TraceAction::SetInstructionPointer(pid, addr));
        let old = inner
            .processes
            .get(&pid)
            .map(|p| p.instruction_pointer as c_long)
            .unwrap_or(0);
        if let Some(proc) = inner.processes.get_mut(&pid) {
            proc.instruction_pointer = addr;
        }
        Ok(old)
    }

    fn write_address(&self, pid: Pid, addr: u64, data: c_long) -> nix::Result<()> {
        println!("write address(pid={}), *{}={}", pid, addr, data);
        let mut inner = self.inner.borrow_mut();
        inner
            .action_log
            .push(TraceAction::WriteAddress(pid, addr, data));
        inner.processes[&pid].memory.borrow_mut().insert(addr, data);
        Ok(())
    }

    fn read_address(&self, pid: Pid, addr: u64) -> nix::Result<c_long> {
        println!("Read address(pid={}), {}", pid, addr);
        let mut inner = self.inner.borrow_mut();
        inner.action_log.push(TraceAction::ReadAddress(pid, addr));
        inner.processes[&pid]
            .memory
            .borrow()
            .get(&addr)
            .copied()
            .map(Ok)
            .unwrap_or(Err(nix::errno::Errno::EIO))
    }

    fn get_tids(&self, pid: Pid) -> Box<dyn Iterator<Item = Pid> + '_> {
        println!("Get TIDs(pid={})", pid);
        // Fork children are separate processes. Only threads appear under /proc/PID/task.
        let inner = self.inner.borrow();
        let tasks: Vec<Pid> = inner
            .processes
            .values()
            .filter(|p| p.group == pid)
            .filter(|p| p.state != PidState::Dead)
            .map(|p| p.scenario.pid)
            .collect();
        // Can't return a borrow, collect eagerly
        Box::new(tasks.into_iter())
    }

    fn get_ppid(&self, pid: Pid) -> Option<Pid> {
        println!("Get parent process id(pid={})", pid);
        self.inner.borrow().processes.get(&pid)?.parent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestHandle;
    use crate::statemachine::TestState;
    use crate::statemachine::linux::{LinuxData, create_state_machine};
    use crate::traces::{CoverageStat, Trace, TraceMap};
    use std::path::Path;
    use std::rc::Rc;

    fn run_to_completion(test_state: &mut TestState, data: &mut LinuxData<'_>, config: &Config) {
        for i in 0..100 {
            println!("Step {}", i);
            *test_state = test_state.step(data, config).unwrap();
            if test_state.is_finished() {
                return;
            }
        }
        panic!("Test didn't end in 100 steps. Unexpectedly long simulation");
    }

    /// A clone shares the current image while a fork inherits a snapshot, even after exec.
    #[test]
    fn children_inherit_the_exec_image() {
        let parent = Pid::from_raw(100);
        let child = Pid::from_raw(101);
        let config = Config::with_manifest("Cargo.toml".into());
        for shared in [true, false] {
            let mut map = TraceMap::new();
            map.add_trace(Path::new("src/app.rs"), Trace::new(1, [8].into(), 1));
            let builder = MockEventSource::build()
                .process(100)
                .exec(ExecImage::Project(map), 4096);
            let builder = if shared {
                builder.clone_child(101)
            } else {
                builder.fork_child(101)
            };
            let source = builder
                .process(101)
                .parent(100)
                .delay()
                .signal(Signal::SIGSTOP)
                .finish();

            source.continue_pid(parent, None).expect("run to exec");
            source.next_events(&mut Vec::new()).expect("wait for exec");
            source.write_address(parent, 4104, 42).expect("patch image");
            source.continue_pid(parent, None).expect("spawn child");
            source.next_events(&mut Vec::new()).expect("wait for child");
            assert_eq!(source.get_tids(parent).any(|tid| tid == child), shared);
            assert_eq!(source.read_address(child, 4104), Ok(42));
            assert_eq!(source.get_offset(child, &config), 4096);
            source.write_address(child, 4104, 7).expect("patch child");
            assert_eq!(
                source.read_address(parent, 4104),
                Ok(if shared { 7 } else { 42 })
            );
        }
    }

    #[test]
    fn breakpoint_stop_reports_arch_specific_program_counter() {
        let source = MockEventSource::build()
            .process(100)
            .breakpoint(1000)
            .exit(0)
            .finish();
        let pid = Pid::from_raw(100);

        source
            .continue_pid(pid, None)
            .expect("process should continue to the first breakpoint");
        let pc = source
            .current_instruction_pointer(pid)
            .expect("mock process should have an instruction pointer");

        assert_eq!(pc as u64, 1000 + crate::breakpoint::BREAKPOINT_PC_OFFSET);
    }

    #[test]
    fn simple_mock_continuation() {
        // let (mut state, mut data) =
        //     create_state_machine(test, &mut traces, analysis, config, logger);

        let source = MockEventSource::build()
            .process(100)
            .signal(Signal::SIGTRAP)
            .breakpoint(1000)
            .exit(0)
            .finish();

        source.continue_pid(Pid::from_raw(100), None).unwrap();

        let mut tracemap = TraceMap::new();
        tracemap.add_file(&Path::new("src/lib.rs"));
        let addresses = [1000u64].iter().copied().collect();
        tracemap.add_trace(&Path::new("src/main.rs"), Trace::new(5, addresses, 1));

        let test_handle = TestHandle::Id(Pid::from_raw(100));
        let analysis = HashMap::new();
        let config = Config::with_manifest("Cargo.toml".into());
        let (mut test_state, mut linux_data) =
            create_state_machine(test_handle, &mut tracemap, &analysis, &config, &None);

        linux_data.event_source = Rc::new(source);

        run_to_completion(&mut test_state, &mut linux_data, &config);

        let stat = tracemap
            .all_traces()
            .find(|x| x.line == 5 && x.address.contains(&1000))
            .unwrap();

        assert_eq!(stat.stats, CoverageStat::Line(1));
    }
}
