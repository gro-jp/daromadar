//! The machinery on the fakes, on tokio's paused clock (spec 05 Tests: closed gate at startup, attempt gate, interrupt
//! ladder, profile lock, scrubbing, filesystem seam, `execute_turn_dropped_kills_and_reaps`).

use std::ffi::OsStr;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use daromadar_types::dispatch::{AttemptGate, GateState};
use daromadar_types::paths::{MapEnv, Os};
use daromadar_types::{Clock, ProviderId, SimulatedClock, TriggerOrigin};
use futures::FutureExt;
use tokio::sync::watch;
use tokio::time::Instant;

use super::*;
use crate::cli::env::{BaseEnv, child_env};
use crate::cli::profile::{ProfileLayout, ensure_profile_dirs, lock_path};
use crate::cli::turn_dir::{CHILD_PID, ChildPidRecord, STDERR_LOG, STREAM_LOG};
use crate::fakes::{
    FakeProcessInspector, MemProfileLocks, MemTurnDir, PatternLogScrubber, Reaction, Script,
    ScriptedSpawner, SignalRecord, TokioClock, TurnDirCall,
};
use crate::harness::TurnSignal;
use crate::types::{InputItem, SessionDirective, StopFact, ToolExposure, TurnInput, TurnLimits};

const T0: i64 = 1_767_225_600_000;
const TOKEN: &[u8] = b"dmcp_TOKEN_abcdef";
const INIT: &[u8] = b"{\"t\":\"init\"}\n";
const TEXT: &[u8] = b"{\"t\":\"text\",\"v\":\"hello\"}\n";
const RESULT_OK: &[u8] = b"{\"t\":\"result\",\"ok\":true}\n";
const INPUT: &[u8] = b"{\"type\":\"user\"}\n";

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A line protocol for these tests: `init` opens the gate, `text` emits a message, `result` is the terminal event,
/// `violation` and `refusal` stop the turn, `logged_out` records an init failure, `error_before_init` closes the
/// gate and ends, `panic` panics.
pub(crate) struct TestProtocol {
    base: BaseEnv,
    program: PathBuf,
    args: Option<Vec<std::ffi::OsString>>,
    input: Option<Vec<u8>>,
    result_ok: Option<bool>,
    stderr: Arc<Mutex<Vec<Vec<u8>>>>,
    facts: Arc<Mutex<Option<AttemptFacts>>>,
}

impl TestProtocol {
    /// Runs `program args` (the system module's tests run `/bin/sh -c <script>`).
    pub(crate) fn command(program: &str, args: &[&str]) -> TestProtocol {
        TestProtocol {
            base: BaseEnv::capture(
                Os::MacOs,
                &MapEnv::new().with("HOME", "/Users/o").with("USER", "o"),
            ),
            program: PathBuf::from(program),
            args: Some(args.iter().map(std::ffi::OsString::from).collect()),
            input: Some(INPUT.to_vec()),
            result_ok: None,
            stderr: Arc::default(),
            facts: Arc::default(),
        }
    }
}

impl CliProtocol for TestProtocol {
    fn plan(&mut self, req: &TurnRequest, turn_dir: &Path) -> Result<SpawnPlan, ProviderError> {
        let program = self.program.clone();
        let env = child_env(
            &self.base,
            &program,
            turn_dir,
            None,
            &[("CLAUDE_CONFIG_DIR", OsStr::new("/d/c"))],
        );
        let mut token_file = b"Bearer ".to_vec();
        token_file.extend_from_slice(TOKEN);
        let args = self
            .args
            .clone()
            .unwrap_or_else(|| vec!["-p".into(), req.role.clone().into()]);
        Ok(SpawnPlan {
            program,
            args,
            env,
            files: vec![
                GeneratedFile {
                    name: "settings.json".into(),
                    bytes: b"{}".to_vec(),
                    token_bearing: false,
                },
                GeneratedFile {
                    name: "mcp.json".into(),
                    bytes: token_file,
                    token_bearing: true,
                },
            ],
            input: self.input.clone(),
        })
    }

    fn on_stdout(&mut self, line: StdoutLine<'_>, cx: &mut Cx<'_>) {
        let StdoutLine::Json { value, .. } = line else {
            return;
        };
        match value["t"].as_str() {
            Some("init") => {
                cx.open_gate();
            }
            Some("text") if cx.init_passed() && cx.stop_cause().is_none() => {
                let text = value["v"].as_str().unwrap_or_default().to_owned();
                cx.emit(ProviderEvent::AssistantMessage { text });
            }
            Some("result") => {
                self.result_ok = Some(value["ok"] == true);
                cx.terminal();
            }
            Some("error_before_init") => {
                self.result_ok = Some(false);
                cx.close_gate();
                cx.terminal();
            }
            Some("violation") => cx.stop(StopCause::LockdownViolation, LadderKind::Kill),
            Some("refusal") => cx.stop(StopCause::Refusal, LadderKind::Graceful),
            Some("logged_out") => {
                cx.record_stop(StopCause::InitFailed(ProviderErrorClass::AuthRequired))
            }
            Some("panic") => panic!("adapter panic"),
            _ => {}
        }
        assert!(cx.now_ms() >= T0 || cx.gate_closed() || !cx.prompt_sent());
    }

    fn on_stderr(&mut self, line: &[u8], _cx: &mut Cx<'_>) {
        self.stderr.lock().unwrap().push(line.to_vec());
    }

    fn finish(self: Box<Self>, facts: &AttemptFacts) -> Result<TurnReceipt, ProviderError> {
        *self.facts.lock().unwrap() = Some(facts.clone());
        let result_end = self.result_ok.map(|ok| {
            if ok {
                TurnEnd::Completed
            } else {
                TurnEnd::ProviderError {
                    class: ProviderErrorClass::Unknown,
                    detail: "error result".into(),
                }
            }
        });
        let end = facts
            .machinery_end(self.result_ok == Some(true), result_end.clone())
            .or(result_end)
            .unwrap_or(TurnEnd::ProviderError {
                class: ProviderErrorClass::ProtocolError,
                detail: "no terminal event".into(),
            });
        let mut r = facts.receipt(end);
        if facts.init_passed {
            r.init_gate = InitGateOutcome::Passed;
        }
        Ok(r)
    }
}

#[derive(Default)]
pub(crate) struct Sink(Mutex<Vec<ProviderEvent>>);

impl ProviderEventSink for Sink {
    fn emit(&self, event: ProviderEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Sink {
    pub(crate) fn events(&self) -> Vec<ProviderEvent> {
        self.0.lock().unwrap().clone()
    }
}

struct Rig {
    spawner: ScriptedSpawner,
    insp: FakeProcessInspector,
    fs: MemTurnDir,
    locks: MemProfileLocks,
    m: CliMachinery,
    stderr: Arc<Mutex<Vec<Vec<u8>>>>,
    facts: Arc<Mutex<Option<AttemptFacts>>>,
}

fn rig_with(max: u32, clock: Arc<dyn Clock>, timings: CliTimings) -> Rig {
    rig_on(max, clock, timings, |fs| Arc::new(fs))
}

/// A rig whose machinery sees `wrap(fs)` as its turn dir; [`Rig::fs`] is the tree below it.
fn rig_on(
    max: u32,
    clock: Arc<dyn Clock>,
    timings: CliTimings,
    wrap: impl FnOnce(MemTurnDir) -> Arc<dyn TurnDir>,
) -> Rig {
    let spawner = ScriptedSpawner::new();
    let fs = MemTurnDir::new();
    let locks = MemProfileLocks::new();
    let insp = FakeProcessInspector::new("boot-1").with_any_process();
    let ports = CliPorts {
        spawner: Arc::new(spawner.clone()),
        turn_dir: wrap(fs.clone()),
        locks: Arc::new(locks.clone()),
        inspector: Arc::new(insp.clone()),
        scrubber: Arc::new(PatternLogScrubber::new(&[TOKEN])),
        clock,
    };
    let cfg = CliConfig {
        provider: ProviderId::claude(),
        kind: ProviderKind::ClaudeCli,
        reports_tool_inventory: true,
        data_dir: "/d".into(),
        max_concurrent_turns: max,
        lock_mode: LockMode::Shared,
        timings,
    };
    Rig {
        spawner,
        insp,
        fs,
        locks,
        m: CliMachinery::new(ports, cfg),
        stderr: Arc::default(),
        facts: Arc::default(),
    }
}

fn new_rig(max: u32) -> Rig {
    rig_with(max, Arc::new(TokioClock::new(T0)), CliTimings::default())
}

impl Rig {
    fn protocol(&self) -> Box<dyn CliProtocol> {
        Box::new(TestProtocol {
            base: BaseEnv::capture(
                Os::MacOs,
                &MapEnv::new().with("HOME", "/Users/o").with("USER", "o"),
            ),
            program: PathBuf::from("/v/claude"),
            args: None,
            input: Some(INPUT.to_vec()),
            result_ok: None,
            stderr: Arc::clone(&self.stderr),
            facts: Arc::clone(&self.facts),
        })
    }

    fn protocol_without_input(&self) -> Box<dyn CliProtocol> {
        Box::new(TestProtocol {
            base: BaseEnv::capture(Os::MacOs, &MapEnv::new()),
            program: PathBuf::from("/v/agy"),
            args: None,
            input: None,
            result_ok: None,
            stderr: Arc::clone(&self.stderr),
            facts: Arc::clone(&self.facts),
        })
    }

    fn facts(&self) -> AttemptFacts {
        self.facts.lock().unwrap().clone().unwrap()
    }

    fn lock_holders(&self) -> (u32, bool) {
        self.locks
            .holders(&lock_path(Path::new("/d"), &ProviderId::claude()))
    }
}

pub(crate) struct Req {
    pub(crate) req: TurnRequest,
    signal: watch::Sender<TurnSignal>,
    pub(crate) gate: AttemptGate,
    pub(crate) turn: TurnAttemptRef,
}

/// A request of turn `turn_no`, deadline `deadline_after_ms` after `T0` (the system tests pass a real clock's now).
pub(crate) fn request_at(turn_no: u32, start_ms: i64, deadline_after_ms: i64) -> Req {
    let mut r = request(turn_no, deadline_after_ms);
    r.req.limits.deadline_ms = start_ms + deadline_after_ms;
    r
}

pub(crate) fn request(turn_no: u32, deadline_after_ms: i64) -> Req {
    let ids = daromadar_types::SeededIdGen::new(u64::from(turn_no));
    let (signal, control) = watch::channel(TurnSignal::default());
    let gate = AttemptGate::waiting();
    let run_id = daromadar_types::RunId::from(uuid::Uuid::from_u128(7));
    let req = TurnRequest {
        workspace_id: daromadar_types::WorkspaceId::generate(&ids),
        run_id,
        turn_id: daromadar_types::TurnId::generate(&ids),
        turn_no,
        attempt: 1,
        trigger: TriggerOrigin::Interactive,
        role: "general".into(),
        model: None,
        effort: None,
        system_prompt: "rules".into(),
        input: TurnInput::Replay {
            items: vec![InputItem::UserText("hi".into())],
        },
        session: SessionDirective::Fresh {
            session_uuid: uuid::Uuid::nil(),
        },
        tools: ToolExposure::None,
        output_schema: None,
        prior_usage_snapshot: None,
        limits: TurnLimits {
            deadline_ms: T0 + deadline_after_ms,
            idle_timeout_ms: 300_000,
            startup_timeout_ms: 25_000,
            max_model_requests: 25,
            max_output_tokens: 8_192,
        },
        control,
        gate: gate.clone(),
        trace: daromadar_types::TraceContext::parse_traceparent(
            "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01",
        )
        .unwrap(),
    };
    Req {
        req,
        signal,
        gate,
        turn: TurnAttemptRef {
            run_id,
            turn_no,
            attempt: 1,
        },
    }
}

fn turn(turn_no: u32) -> Req {
    request(turn_no, 1_800_000)
}

/// Claude's order: nothing before the prompt, then init, text, result, and an exit 0 about 0.4 s later.
fn claude_like() -> Script {
    Script::new()
        .wait_stdin_line()
        .stdout(50, INIT)
        .stdout(10, TEXT)
        .stdout(10, RESULT_OK)
        .exit(400, 0)
}

/// A child that only prints init and then runs until a signal ends it.
fn init_then_hang() -> Script {
    Script::new().wait_stdin_line().stdout(50, INIT).hang()
}

fn signals(s: &[SignalRecord]) -> Vec<Signal> {
    s.iter().map(|r| r.signal).collect()
}

fn end(r: &Result<TurnReceipt, ProviderError>) -> TurnEnd {
    r.as_ref().unwrap().end.clone()
}

fn timeout_end(e: &TurnEnd) -> bool {
    matches!(
        e,
        TurnEnd::ProviderError {
            class: ProviderErrorClass::Timeout,
            ..
        }
    )
}

#[tokio::test(start_paused = true)]
async fn fake_cli_is_spawned_framed_and_reaped() {
    let rig = new_rig(1);
    rig.spawner.push(
        Script::new()
            .wait_stdin_line()
            .stderr(0, b"note one\nnote two\n")
            .stdout(50, INIT)
            .stdout(10, TEXT)
            .stdout(10, RESULT_OK)
            .exit(400, 0),
    );
    let r = turn(1);
    let gate = r.gate.clone();
    rig.spawner.observe_gate(&gate);
    let sink = Sink::default();
    let start = Instant::now();
    let fs = rig.fs.clone();
    let check_running = async {
        tokio::time::sleep(ms(30)).await;
        let pid_file = fs
            .files_under(Path::new("/d/run"))
            .into_iter()
            .find(|p| p.ends_with(CHILD_PID))
            .unwrap();
        let record = ChildPidRecord::parse(&fs.read(&pid_file).unwrap()).unwrap();
        assert_eq!((record.pid, record.pgid), (1000, 1000));
        assert_eq!(record.boot_id, "boot-1");
        assert_eq!(record.start_time, "start-1000");
        assert_eq!(record.binary, Path::new("/v/claude"));
        let dir = pid_file.parent().unwrap().to_path_buf();
        assert_eq!(fs.mode(&dir), Some(0o700));
        assert_eq!(fs.mode(&dir.join("tmp")), Some(0o700));
        assert_eq!(fs.mode(&dir.join("mcp.json")), Some(0o600));
        assert_eq!(rig.lock_holders(), (1, false));
        assert_eq!(rig.m.busy_slots(), 1);
        dir
    };
    let (receipt, dir) = tokio::join!(rig.m.execute(r.req, rig.protocol(), &sink), check_running);
    let receipt = receipt.unwrap();
    assert_eq!(receipt.end, TurnEnd::Completed);
    assert!(receipt.prompt_sent);
    assert_eq!(receipt.init_gate, InitGateOutcome::Passed);
    assert_eq!(
        receipt.exit,
        Some(ExitInfo {
            code: Some(0),
            signal: None
        })
    );
    assert_eq!(receipt.timings.spawned_at_ms, Some(T0));
    assert_eq!(receipt.timings.first_output_at_ms, Some(T0 + 50));
    assert_eq!(receipt.timings.ended_at_ms, T0 + 470);
    assert_eq!(Instant::now() - start, ms(470));
    assert!(rig.spawner.signals().is_empty());
    assert_eq!(rig.spawner.stdin(0), INPUT);
    let spec = &rig.spawner.spawns()[0];
    assert_eq!(spec.cwd, dir);
    assert!(spec.new_process_group && !spec.inherit_stdio);
    assert_eq!(spec.env[OsStr::new("TMPDIR")], dir.join("tmp").as_os_str());
    let events = rig.m.config().provider.clone();
    assert_eq!(events, ProviderId::claude());
    let evs = sink.events();
    assert_eq!(
        evs[0],
        ProviderEvent::Spawned {
            pid: Some(1000),
            argv_digest: spawn::argv_digest(
                Path::new("/v/claude"),
                &["-p".into(), "general".into()]
            )
        }
    );
    assert_eq!(
        evs[1..],
        [
            ProviderEvent::GatePassed,
            ProviderEvent::AssistantMessage {
                text: "hello".into()
            }
        ]
    );
    assert_eq!(gate.state(), GateState::Closed);
    assert_eq!(rig.stderr.lock().unwrap().len(), 2);
    // step 9: lock, slot, generated files (token-bearing first), child.pid; the logs stay
    assert_eq!(rig.lock_holders(), (0, false));
    assert_eq!(rig.m.busy_slots(), 0);
    let removed: Vec<PathBuf> = rig
        .fs
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            TurnDirCall::RemoveAll(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(
        removed,
        [
            dir.join("mcp.json"),
            dir.join("settings.json"),
            dir.join(CHILD_PID)
        ]
    );
    let mut left = rig.fs.files_under(&dir);
    left.sort();
    assert_eq!(left, [dir.join(STDERR_LOG), dir.join(STREAM_LOG)]);
    let stream = rig.fs.read(&dir.join(STREAM_LOG)).unwrap();
    assert!(stream.starts_with(INIT) && stream.ends_with(RESULT_OK));
    assert_eq!(rig.fs.mode(&dir.join(STREAM_LOG)), Some(0o600));
    let facts = rig.facts();
    assert!(facts.spawned && facts.terminal_seen && facts.init_passed && facts.cause.is_none());
    assert_eq!(
        argv_digest(Path::new("/v/claude"), &[]),
        spawn::argv_digest(Path::new("/v/claude"), &[])
    );
}

#[tokio::test(start_paused = true)]
async fn token_never_reaches_the_logs_also_split_across_reads() {
    let rig = new_rig(1);
    let mut first = b"{\"t\":\"text\",\"v\":\"".to_vec();
    first.extend_from_slice(&TOKEN[..6]);
    let mut second = TOKEN[6..].to_vec();
    second.extend_from_slice(b"\"}\n");
    let mut err = b"warn ".to_vec();
    err.extend_from_slice(TOKEN);
    err.push(b'\n');
    rig.spawner.push(
        Script::new()
            .wait_stdin_line()
            .stdout(10, INIT)
            .stdout(10, &first)
            .stdout(10, &second)
            .stderr(0, &err[..9])
            .stderr(10, &err[9..])
            .stdout(10, RESULT_OK)
            .exit(10, 0),
    );
    let r = turn(1);
    let sink = Sink::default();
    rig.m.execute(r.req, rig.protocol(), &sink).await.unwrap();
    let token = String::from_utf8_lossy(TOKEN).into_owned();
    let mut logs = 0;
    for f in rig.fs.files_under(Path::new("/d/run")) {
        let text = String::from_utf8_lossy(&rig.fs.read(&f).unwrap()).into_owned();
        assert!(!text.contains(&token), "{f:?}");
        assert!(text.contains("[REDACTED]"));
        logs += 1;
    }
    assert_eq!(logs, 2);
}

#[tokio::test(start_paused = true)]
async fn execute_turn_dropped_kills_and_reaps() {
    let rig = new_rig(1);
    rig.spawner.push(init_then_hang().on_term(Reaction::Ignore));
    let r = turn(1);
    let gate = r.gate.clone();
    let sink = Sink::default();
    let mut fut = Box::pin(rig.m.execute(r.req, rig.protocol(), &sink));
    tokio::select! {
        _ = &mut fut => panic!("the attempt ended by itself"),
        () = tokio::time::sleep(ms(100)) => {}
    }
    assert_eq!(gate.state(), GateState::Open);
    let dropped_at = Instant::now();
    drop(fut);
    assert_eq!(rig.m.interrupt(r.turn, InterruptKind::Kill).await, Ok(true));
    assert_eq!(gate.state(), GateState::Closed);
    let s = rig.spawner.signals();
    assert_eq!(signals(&s), [Signal::Term, Signal::Kill]);
    assert_eq!(s[0].at, dropped_at);
    assert_eq!(s[1].at - dropped_at, ms(5_000));
    assert_eq!(Instant::now() - dropped_at, ms(5_000));
    assert_eq!(rig.lock_holders(), (0, false));
    assert_eq!(rig.m.busy_slots(), 0);
    assert!(
        rig.fs
            .files_under(Path::new("/d/run"))
            .iter()
            .all(|p| !p.ends_with(CHILD_PID))
    );
    assert_eq!(
        rig.m.interrupt(r.turn, InterruptKind::Kill).await,
        Ok(false)
    );
}

/// A turn dir whose writes run `delay` later in a task of their own, like `FsTurnDir`'s blocking writes: dropping
/// the future that waits for one does not stop it.
struct DetachedWrites {
    fs: MemTurnDir,
    delay: Duration,
}

#[async_trait::async_trait]
impl TurnDir for DetachedWrites {
    async fn create(&self, path: &Path) -> std::io::Result<()> {
        self.fs.create(path).await
    }

    async fn ensure_dir(&self, path: &Path) -> std::io::Result<()> {
        self.fs.ensure_dir(path).await
    }

    async fn write_private(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let (fs, path, bytes, delay) = (
            self.fs.clone(),
            path.to_path_buf(),
            bytes.to_vec(),
            self.delay,
        );
        let write = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            fs.write_private(&path, &bytes).await
        });
        write.await.unwrap()
    }

    async fn remove_all(&self, path: &Path) -> std::io::Result<()> {
        self.fs.remove_all(path).await
    }

    async fn child_pid_files(&self, run_root: &Path) -> std::io::Result<Vec<(PathBuf, Vec<u8>)>> {
        self.fs.child_pid_files(run_root).await
    }

    async fn codex_home_entries(
        &self,
        codex_home: &Path,
    ) -> std::io::Result<Vec<(OsString, crate::ports::EntryType)>> {
        self.fs.codex_home_entries(codex_home).await
    }
}

#[tokio::test(start_paused = true)]
async fn execute_turn_dropped_during_a_file_write_leaves_no_file() {
    // settings.json is written from 0 to 10 ms, mcp.json (the token) from 10 to 20 ms; the drop comes at 15 ms
    let rig = rig_on(
        1,
        Arc::new(TokioClock::new(T0)),
        CliTimings::default(),
        |fs| Arc::new(DetachedWrites { fs, delay: ms(10) }),
    );
    let r = turn(1);
    let sink = Sink::default();
    let mut fut = Box::pin(rig.m.execute(r.req, rig.protocol(), &sink));
    tokio::select! {
        _ = &mut fut => panic!("the attempt ended by itself"),
        () = tokio::time::sleep(ms(15)) => {}
    }
    let files = rig.fs.files_under(Path::new("/d/run"));
    assert_eq!(files.len(), 1);
    assert!(files[0].ends_with("settings.json"));
    drop(fut);
    assert_eq!(rig.m.interrupt(r.turn, InterruptKind::Kill).await, Ok(true));
    // long after the write ended: the token file was written once and removed afterwards
    tokio::time::sleep(ms(100)).await;
    assert!(rig.fs.files_under(Path::new("/d/run")).is_empty());
    let writes = rig
        .fs
        .calls()
        .into_iter()
        .filter(|c| matches!(c, TurnDirCall::WritePrivate(p) if p.ends_with("mcp.json")))
        .count();
    assert_eq!(writes, 1);
    assert!(rig.spawner.spawns().is_empty());
    assert_eq!(rig.lock_holders(), (0, false));
    assert_eq!(rig.m.busy_slots(), 0);
}

#[tokio::test(start_paused = true)]
async fn adapter_panic_is_raised_and_the_child_reaped() {
    let rig = new_rig(1);
    rig.spawner.push(
        init_then_hang()
            .stdout(10, b"{\"t\":\"panic\"}\n")
            .on_term(Reaction::Ignore),
    );
    let r = turn(1);
    let sink = Sink::default();
    let caught = AssertUnwindSafe(rig.m.execute(r.req, rig.protocol(), &sink))
        .catch_unwind()
        .await;
    assert!(caught.is_err());
    let at = Instant::now();
    assert_eq!(rig.m.interrupt(r.turn, InterruptKind::Kill).await, Ok(true));
    assert_eq!(Instant::now() - at, ms(5_000));
    assert_eq!(
        signals(&rig.spawner.signals()),
        [Signal::Term, Signal::Kill]
    );
    assert_eq!(r.gate.state(), GateState::Closed);
    assert_eq!(rig.lock_holders(), (0, false));
    assert_eq!(rig.m.busy_slots(), 0);
}

#[tokio::test(start_paused = true)]
async fn closed_gate_and_latch_during_the_slot_wait() {
    let rig = new_rig(1);
    rig.spawner.push(init_then_hang());
    let first = turn(1);
    let second = turn(2);
    let third = turn(3);
    let (s1, s2, s3) = (Sink::default(), Sink::default(), Sink::default());
    let gate2 = second.gate.clone();
    let control = async {
        tokio::time::sleep(ms(1_000)).await;
        assert_eq!(rig.m.busy_slots(), 1);
        gate2.close();
        assert_eq!(
            rig.m.interrupt(third.turn, InterruptKind::Kill).await,
            Ok(true)
        );
        tokio::time::sleep(ms(1_000)).await;
        rig.m.interrupt(first.turn, InterruptKind::Kill).await
    };
    let (r1, r2, r3, c) = tokio::join!(
        rig.m.execute(first.req, rig.protocol(), &s1),
        rig.m.execute(second.req, rig.protocol(), &s2),
        rig.m.execute(third.req, rig.protocol(), &s3),
        control
    );
    assert_eq!(c, Ok(true));
    let r2 = r2.unwrap();
    assert_eq!(
        r2.end,
        TurnEnd::Interrupted {
            kind: InterruptKind::Graceful
        }
    );
    assert!(!r2.prompt_sent);
    assert_eq!(r2.init_gate, InitGateOutcome::NotReached);
    assert_eq!(r2.timings.spawned_at_ms, None);
    assert_eq!(
        end(&r3),
        TurnEnd::Interrupted {
            kind: InterruptKind::Kill
        }
    );
    assert_eq!(
        end(&r1),
        TurnEnd::Interrupted {
            kind: InterruptKind::Kill
        }
    );
    assert_eq!(rig.spawner.spawns().len(), 1);
    assert!(s2.events().is_empty() && s3.events().is_empty());
    assert_eq!(rig.m.busy_slots(), 0);
    assert_eq!(rig.lock_holders(), (0, false));
}

#[tokio::test(start_paused = true)]
async fn closed_gate_during_the_lock_wait_and_busy_after_slot_wait() {
    let timings = CliTimings {
        slot_wait_ms: 2_000,
        ..CliTimings::default()
    };
    let rig = rig_with(1, Arc::new(TokioClock::new(T0)), timings);
    let held = rig
        .locks
        .hold(
            &lock_path(Path::new("/d"), &ProviderId::claude()),
            LockMode::Exclusive,
        )
        .unwrap();
    let r = turn(1);
    let gate = r.gate.clone();
    let sink = Sink::default();
    let start = Instant::now();
    let closer = async {
        tokio::time::sleep(ms(600)).await;
        assert_eq!(rig.m.busy_slots(), 1);
        gate.close();
    };
    let (res, ()) = tokio::join!(rig.m.execute(r.req, rig.protocol(), &sink), closer);
    assert_eq!(
        end(&res),
        TurnEnd::Interrupted {
            kind: InterruptKind::Graceful
        }
    );
    assert_eq!(Instant::now() - start, ms(600));
    assert_eq!(rig.m.busy_slots(), 0);

    let r = turn(2);
    let busy = rig
        .m
        .execute(r.req, rig.protocol(), &sink)
        .await
        .unwrap_err();
    assert_eq!(busy.class, ProviderErrorClass::Busy);
    assert_eq!(Instant::now() - start, ms(2_600));
    assert!(rig.spawner.spawns().is_empty());
    assert_eq!(rig.m.busy_slots(), 0);
    drop(held);
    assert!(rig.m.wait_idle(10).await);
}

#[tokio::test(start_paused = true)]
async fn closed_gate_between_the_waits_and_the_spawn() {
    let rig = new_rig(1);
    let r = turn(1);
    let gate = r.gate.clone();
    rig.fs.on_call(move |c| {
        if matches!(c, TurnDirCall::Create(p) if p.ends_with("tmp")) {
            gate.close();
        }
    });
    let sink = Sink::default();
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await.unwrap();
    assert_eq!(
        res.end,
        TurnEnd::Interrupted {
            kind: InterruptKind::Graceful
        }
    );
    assert!(rig.spawner.spawns().is_empty());
    assert_eq!(rig.lock_holders(), (0, false));
    assert_eq!(rig.m.busy_slots(), 0);
    assert!(rig.fs.files_under(Path::new("/d/run")).is_empty());
}

#[tokio::test(start_paused = true)]
async fn closed_gate_between_the_spawn_and_the_prompt() {
    let rig = new_rig(1);
    rig.spawner.push(claude_like());
    let r = turn(1);
    let gate = r.gate.clone();
    rig.spawner.observe_gate(&gate);
    let g = gate.clone();
    rig.spawner.on_spawn(move || g.close());
    let sink = Sink::default();
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await.unwrap();
    assert_eq!(
        res.end,
        TurnEnd::Interrupted {
            kind: InterruptKind::Kill
        }
    );
    assert!(!res.prompt_sent);
    assert!(rig.spawner.stdin(0).is_empty());
    let s = rig.spawner.signals();
    assert_eq!(signals(&s), [Signal::Term]);
    assert_eq!(s[0].gate, Some(GateState::Closed));
    assert_eq!(rig.lock_holders(), (0, false));
    assert!(
        rig.fs
            .files_under(Path::new("/d/run"))
            .iter()
            .all(|p| !p.ends_with("mcp.json"))
    );
}

#[tokio::test(start_paused = true)]
async fn latched_interrupt_during_the_lock_wait() {
    let rig = new_rig(1);
    let held = rig
        .locks
        .hold(
            &lock_path(Path::new("/d"), &ProviderId::claude()),
            LockMode::Exclusive,
        )
        .unwrap();
    let r = turn(1);
    let turn_ref = r.turn;
    let sink = Sink::default();
    let start = Instant::now();
    let stopper = async {
        tokio::time::sleep(ms(600)).await;
        assert_eq!(rig.m.busy_slots(), 1);
        rig.m.interrupt(turn_ref, InterruptKind::Kill).await
    };
    let (res, stopped) = tokio::join!(rig.m.execute(r.req, rig.protocol(), &sink), stopper);
    assert_eq!(stopped, Ok(true));
    let res = res.unwrap();
    // the latched kind, because no signal was sent
    assert_eq!(
        res.end,
        TurnEnd::Interrupted {
            kind: InterruptKind::Kill
        }
    );
    assert!(!res.prompt_sent);
    assert_eq!(res.init_gate, InitGateOutcome::NotReached);
    assert_eq!(res.timings.spawned_at_ms, None);
    assert_eq!(Instant::now() - start, ms(600));
    assert!(rig.spawner.spawns().is_empty());
    assert!(
        !rig.fs
            .calls()
            .iter()
            .any(|c| matches!(c, TurnDirCall::Create(_)))
    );
    assert!(sink.events().is_empty());
    assert_eq!(rig.m.busy_slots(), 0);
    drop(held);
    assert_eq!(rig.lock_holders(), (0, false));
}

#[tokio::test(start_paused = true)]
async fn latched_interrupt_between_the_waits_and_the_spawn() {
    let rig = new_rig(1);
    let r = turn(1);
    let (m, turn_ref) = (rig.m.clone(), r.turn);
    rig.fs.on_call(move |c| {
        if matches!(c, TurnDirCall::Create(p) if p.ends_with("tmp")) {
            // a running, not orphaned attempt: `interrupt` awaits nothing
            let latched = m.interrupt(turn_ref, InterruptKind::Kill).now_or_never();
            assert_eq!(latched, Some(Ok(true)));
        }
    });
    let sink = Sink::default();
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await.unwrap();
    assert_eq!(
        res.end,
        TurnEnd::Interrupted {
            kind: InterruptKind::Kill
        }
    );
    assert!(!res.prompt_sent);
    assert_eq!(res.init_gate, InitGateOutcome::NotReached);
    assert_eq!(res.timings.spawned_at_ms, None);
    assert_eq!(r.gate.state(), GateState::Closed);
    assert!(rig.spawner.spawns().is_empty());
    assert!(sink.events().is_empty());
    assert_eq!(rig.lock_holders(), (0, false));
    assert_eq!(rig.m.busy_slots(), 0);
    assert!(rig.fs.files_under(Path::new("/d/run")).is_empty());
}

#[tokio::test(start_paused = true)]
async fn latched_interrupt_between_the_spawn_and_the_prompt() {
    let rig = new_rig(1);
    rig.spawner.push(claude_like());
    let r = turn(1);
    rig.spawner.observe_gate(&r.gate);
    let (m, turn_ref) = (rig.m.clone(), r.turn);
    rig.spawner.on_spawn(move || {
        let latched = m
            .interrupt(turn_ref, InterruptKind::Graceful)
            .now_or_never();
        assert_eq!(latched, Some(Ok(true)));
    });
    let sink = Sink::default();
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await.unwrap();
    // before the prompt every stop uses the `Kill` ladder, and a sent SIGTERM makes the kind `Kill`
    assert_eq!(
        res.end,
        TurnEnd::Interrupted {
            kind: InterruptKind::Kill
        }
    );
    assert!(!res.prompt_sent);
    assert_eq!(res.init_gate, InitGateOutcome::NotReached);
    assert!(rig.spawner.stdin(0).is_empty());
    let s = rig.spawner.signals();
    assert_eq!(signals(&s), [Signal::Term]);
    assert_eq!(s[0].gate, Some(GateState::Closed));
    assert_eq!(rig.lock_holders(), (0, false));
    assert_eq!(rig.m.busy_slots(), 0);
    assert!(
        rig.fs
            .files_under(Path::new("/d/run"))
            .iter()
            .all(|p| !p.ends_with("mcp.json") && !p.ends_with(CHILD_PID))
    );
}

#[tokio::test(start_paused = true)]
async fn two_turns_share_the_lock_and_release_it_after_the_reap() {
    let rig = new_rig(2);
    rig.spawner.push(init_then_hang().on_term(Reaction::Ignore));
    rig.spawner.push(init_then_hang().on_term(Reaction::Ignore));
    let (a, b) = (turn(1), turn(2));
    let (sa, sb) = (Sink::default(), Sink::default());
    let control = async {
        tokio::time::sleep(ms(500)).await;
        assert_eq!(rig.lock_holders(), (2, false));
        assert_eq!(rig.m.busy_slots(), 2);
        assert!(!rig.m.wait_idle(100).await);
        let stops = async {
            let killed = rig.m.interrupt(a.turn, InterruptKind::Kill);
            let watch = async {
                tokio::time::sleep(ms(4_900)).await;
                // SIGTERM sent, SIGKILL not yet: the child is not reaped, so both still hold the lock and a slot
                assert_eq!(rig.lock_holders(), (2, false));
                tokio::time::sleep(ms(200)).await;
                assert_eq!(rig.lock_holders(), (1, false));
                assert_eq!(rig.m.busy_slots(), 1);
            };
            let (k, ()) = tokio::join!(killed, watch);
            assert_eq!(k, Ok(true));
            rig.m.interrupt(b.turn, InterruptKind::Kill).await
        };
        // the drain of `Router::hold(id, true)` (§12.4): it ends when the last slot is released, not before
        let drain = async {
            let idle = rig.m.wait_idle(60_000).await;
            (idle, Instant::now())
        };
        let (stopped, (idle, idle_at)) = tokio::join!(stops, drain);
        let kills: Vec<Instant> = rig
            .spawner
            .signals()
            .iter()
            .filter(|s| s.signal == Signal::Kill)
            .map(|s| s.at)
            .collect();
        assert_eq!(kills.len(), 2);
        assert!(idle);
        assert!(kills[0] < idle_at);
        assert_eq!(idle_at, kills[1]);
        assert_eq!(rig.m.busy_slots(), 0);
        stopped
    };
    let (ra, rb, c) = tokio::join!(
        rig.m.execute(a.req, rig.protocol(), &sa),
        rig.m.execute(b.req, rig.protocol(), &sb),
        control
    );
    assert_eq!(c, Ok(true));
    for r in [ra, rb] {
        assert_eq!(
            end(&r),
            TurnEnd::Interrupted {
                kind: InterruptKind::Kill
            }
        );
    }
    assert_eq!(rig.lock_holders(), (0, false));
    assert!(rig.m.wait_idle(0).await);
}

#[tokio::test(start_paused = true)]
async fn ladders_close_the_gate_first_with_exact_timings() {
    for (kind, expected) in [
        (
            InterruptKind::Graceful,
            vec![
                (Signal::Int, 0),
                (Signal::Term, 15_000),
                (Signal::Kill, 20_000),
            ],
        ),
        (
            InterruptKind::Kill,
            vec![(Signal::Term, 0), (Signal::Kill, 5_000)],
        ),
    ] {
        let rig = new_rig(1);
        rig.spawner.push(
            init_then_hang()
                .on_int(Reaction::Ignore)
                .on_term(Reaction::Ignore),
        );
        let r = turn(1);
        rig.spawner.observe_gate(&r.gate);
        let sink = Sink::default();
        let at = async {
            tokio::time::sleep(ms(1_000)).await;
            let at = Instant::now();
            assert_eq!(rig.m.interrupt(r.turn, kind).await, Ok(true));
            at
        };
        let (res, at) = tokio::join!(rig.m.execute(r.req, rig.protocol(), &sink), at);
        let s = rig.spawner.signals();
        let got: Vec<(Signal, u64)> = s
            .iter()
            .map(|x| (x.signal, u64::try_from((x.at - at).as_millis()).unwrap()))
            .collect();
        assert_eq!(got, expected, "{kind:?}");
        assert!(s.iter().all(|x| x.gate == Some(GateState::Closed)));
        assert_eq!(
            end(&res),
            TurnEnd::Interrupted {
                kind: InterruptKind::Kill
            }
        );
        assert_eq!(rig.facts().cause, Some(StopCause::Interrupted));
    }
}

#[tokio::test(start_paused = true)]
async fn graceful_before_init_is_kill_and_graceful_after_init_ends_graceful() {
    let rig = new_rig(1);
    rig.spawner.push(Script::new().wait_stdin_line().hang());
    let r = turn(1);
    let sink = Sink::default();
    let stop = async {
        tokio::time::sleep(ms(1_000)).await;
        rig.m.interrupt(r.turn, InterruptKind::Graceful).await
    };
    let (res, _) = tokio::join!(rig.m.execute(r.req, rig.protocol(), &sink), stop);
    assert_eq!(signals(&rig.spawner.signals()), [Signal::Term]);
    assert_eq!(
        end(&res),
        TurnEnd::Interrupted {
            kind: InterruptKind::Kill
        }
    );

    let rig = new_rig(1);
    rig.spawner
        .push(init_then_hang().on_int(Reaction::exit_with(
            100,
            b"{\"t\":\"result\",\"ok\":false}\n",
            0,
        )));
    let r = turn(1);
    let stop = async {
        tokio::time::sleep(ms(1_000)).await;
        rig.m.interrupt(r.turn, InterruptKind::Graceful).await
    };
    let (res, _) = tokio::join!(rig.m.execute(r.req, rig.protocol(), &sink), stop);
    assert_eq!(signals(&rig.spawner.signals()), [Signal::Int]);
    assert_eq!(
        end(&res),
        TurnEnd::Interrupted {
            kind: InterruptKind::Graceful
        }
    );
    assert!(rig.facts().terminal_seen);
}

#[tokio::test(start_paused = true)]
async fn interrupt_unknown_is_false_and_queued_is_true() {
    let rig = new_rig(1);
    assert_eq!(
        rig.m.interrupt(turn(9).turn, InterruptKind::Kill).await,
        Ok(false)
    );
    rig.spawner.push(init_then_hang());
    let (first, queued) = (turn(1), turn(2));
    let sink = Sink::default();
    let control = async {
        tokio::time::sleep(ms(100)).await;
        let q = rig.m.interrupt(queued.turn, InterruptKind::Graceful).await;
        let f = rig.m.interrupt(first.turn, InterruptKind::Kill).await;
        (q, f)
    };
    let (_, rq, (q, f)) = tokio::join!(
        rig.m.execute(first.req, rig.protocol(), &sink),
        rig.m.execute(queued.req, rig.protocol(), &sink),
        control
    );
    assert_eq!((q, f), (Ok(true), Ok(true)));
    assert_eq!(
        end(&rq),
        TurnEnd::Interrupted {
            kind: InterruptKind::Graceful
        }
    );
    assert_eq!(rig.spawner.spawns().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn idle_timer_counts_inflight_dispatches_but_not_held_calls() {
    // a call held for an open gate is not in flight: inflight stays 0 and the idle stop comes
    let rig = new_rig(1);
    rig.spawner.push(init_then_hang());
    let r = turn(1);
    let start = Instant::now();
    let sink = Sink::default();
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
    assert!(timeout_end(&end(&res)));
    assert_eq!(rig.facts().cause, Some(StopCause::Idle));
    let s = rig.spawner.signals();
    assert_eq!(signals(&s), [Signal::Int]);
    assert_eq!(s[0].at - start, ms(300_050));

    // an in-flight dispatch suspends the timer; it counts again from the moment the dispatch ends
    let rig = new_rig(1);
    rig.spawner.push(init_then_hang());
    let r = turn(1);
    let tx = r.signal.clone();
    let start = Instant::now();
    let drive = async {
        tokio::time::sleep(ms(100)).await;
        tx.send_replace(TurnSignal {
            inflight_calls: 1,
            ..TurnSignal::default()
        });
        tokio::time::sleep(ms(500_000)).await;
        assert!(rig.spawner.signals().is_empty());
        tx.send_replace(TurnSignal::default());
    };
    let (res, ()) = tokio::join!(rig.m.execute(r.req, rig.protocol(), &sink), drive);
    assert!(timeout_end(&end(&res)));
    assert_eq!(rig.spawner.signals()[0].at - start, ms(800_100));
}

#[tokio::test(start_paused = true)]
async fn pause_grace_interrupts_a_model_that_keeps_going() {
    let rig = new_rig(1);
    rig.spawner.push(init_then_hang());
    let r = turn(1);
    let tx = r.signal.clone();
    let start = Instant::now();
    let sink = Sink::default();
    let pause = async {
        tokio::time::sleep(ms(1_000)).await;
        tx.send_replace(TurnSignal {
            paused: true,
            ..TurnSignal::default()
        });
    };
    let (res, ()) = tokio::join!(rig.m.execute(r.req, rig.protocol(), &sink), pause);
    assert_eq!(
        end(&res),
        TurnEnd::Interrupted {
            kind: InterruptKind::Graceful
        }
    );
    assert_eq!(rig.spawner.signals()[0].at - start, ms(31_000));

    // a model that ends its turn within the grace is not signalled and completes
    let rig = new_rig(1);
    rig.spawner.push(
        Script::new()
            .wait_stdin_line()
            .stdout(10, INIT)
            .stdout(5_000, RESULT_OK)
            .exit(100, 0),
    );
    let r = turn(1);
    r.signal.send_replace(TurnSignal {
        asked_user: true,
        ..TurnSignal::default()
    });
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
    assert_eq!(end(&res), TurnEnd::Completed);
    assert!(rig.spawner.signals().is_empty());
}

#[tokio::test(start_paused = true)]
async fn startup_limit_kills_and_the_deadline_stops_gracefully() {
    let rig = new_rig(1);
    rig.spawner.push(
        Script::new()
            .wait_stdin_line()
            .stdout(1_000, b"{\"t\":\"other\"}\nnot json\n")
            .hang(),
    );
    let r = turn(1);
    let start = Instant::now();
    let sink = Sink::default();
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
    let receipt = res.as_ref().unwrap();
    assert!(timeout_end(&receipt.end));
    assert_eq!(receipt.init_gate, InitGateOutcome::NotReached);
    assert!(receipt.prompt_sent);
    let s = rig.spawner.signals();
    assert_eq!(signals(&s), [Signal::Term]);
    assert_eq!(s[0].at - start, ms(25_000));
    assert_eq!(r.gate.state(), GateState::Closed);
    assert_eq!(rig.facts().cause, Some(StopCause::Startup));

    let rig = new_rig(1);
    rig.spawner.push(init_then_hang());
    let r = request(1, 60_000);
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
    assert!(timeout_end(&end(&res)));
    assert_eq!(rig.facts().cause, Some(StopCause::Deadline));
    let s = rig.spawner.signals();
    assert_eq!(signals(&s), [Signal::Int]);
}

#[tokio::test(start_paused = true)]
async fn init_already_buffered_when_the_startup_timer_fires_passes() {
    let rig = new_rig(1);
    rig.spawner.push(
        Script::new()
            .wait_stdin_line()
            .stdout(25_000, INIT)
            .stdout(10, RESULT_OK)
            .exit(10, 0),
    );
    let r = turn(1);
    let sink = Sink::default();
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
    assert_eq!(end(&res), TurnEnd::Completed);
    assert!(rig.spawner.signals().is_empty());
}

#[tokio::test(start_paused = true)]
async fn gate_closed_by_the_runtime_after_the_prompt() {
    // without interrupt(..): no signal, the process ends by itself, `Interrupted`
    let rig = new_rig(1);
    rig.spawner.push(init_then_hang().exit(5_000, 0));
    let r = turn(1);
    let gate = r.gate.clone();
    let sink = Sink::default();
    let closer = async {
        tokio::time::sleep(ms(1_000)).await;
        gate.close();
    };
    let (res, ()) = tokio::join!(rig.m.execute(r.req, rig.protocol(), &sink), closer);
    assert_eq!(
        end(&res),
        TurnEnd::Interrupted {
            kind: InterruptKind::Graceful
        }
    );
    assert!(rig.spawner.signals().is_empty());

    // closed at token expiry, after the deadline on the wall clock (the machine slept): the deadline stop
    let clock = Arc::new(SimulatedClock::new(T0));
    let rig = rig_with(
        1,
        Arc::clone(&clock) as Arc<dyn Clock>,
        CliTimings::default(),
    );
    rig.spawner.push(init_then_hang());
    let r = request(1, 60_000);
    let gate = r.gate.clone();
    let closer = async {
        tokio::time::sleep(ms(1_000)).await;
        clock.advance_ms(61_000);
        gate.close();
    };
    let (res, ()) = tokio::join!(rig.m.execute(r.req, rig.protocol(), &sink), closer);
    assert!(timeout_end(&end(&res)));
    assert_eq!(signals(&rig.spawner.signals()), [Signal::Int]);
}

#[tokio::test(start_paused = true)]
async fn causes_follow_the_precedence_and_emit_stop_facts() {
    let rig = new_rig(1);
    rig.spawner.push(
        init_then_hang()
            .stdout(10, b"{\"t\":\"refusal\"}\n")
            .stdout(10, b"{\"t\":\"violation\"}\n")
            .on_int(Reaction::Ignore)
            .on_term(Reaction::Ignore),
    );
    let r = turn(1);
    let sink = Sink::default();
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
    assert!(matches!(
        end(&res),
        TurnEnd::ProviderError {
            class: ProviderErrorClass::LockdownViolation,
            ..
        }
    ));
    assert_eq!(
        signals(&rig.spawner.signals()),
        [Signal::Int, Signal::Term, Signal::Kill]
    );
    let facts: Vec<StopFact> = sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            ProviderEvent::StopFact(f) => Some(f),
            _ => None,
        })
        .collect();
    assert_eq!(facts, [StopFact::Refusal, StopFact::LockdownViolation]);

    // an init failure without a violation reads on; the result ends it, the cause decides the end
    let rig = new_rig(1);
    rig.spawner.push(
        Script::new()
            .wait_stdin_line()
            .stdout(10, b"{\"t\":\"logged_out\"}\n")
            .stdout(10, RESULT_OK)
            .exit(10, 0),
    );
    let r = turn(1);
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
    assert!(matches!(
        end(&res),
        TurnEnd::ProviderError {
            class: ProviderErrorClass::AuthRequired,
            ..
        }
    ));
    assert!(rig.spawner.signals().is_empty());
}

#[tokio::test(start_paused = true)]
async fn lingering_process_after_the_result_is_reaped_with_kill() {
    // after the result the exit is awaited 10 s; the end stays the result's
    let rig = new_rig(1);
    rig.spawner.push(init_then_hang().stdout(10, RESULT_OK));
    let r = turn(1);
    let start = Instant::now();
    let sink = Sink::default();
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
    assert_eq!(end(&res), TurnEnd::Completed);
    let s = rig.spawner.signals();
    assert_eq!(signals(&s), [Signal::Term]);
    assert_eq!(s[0].at - start, ms(10_060));
    assert_eq!(rig.facts().cause, Some(StopCause::ReapAfterResult));

    // a deadline that passes during that wait does not replace the result's end
    let rig = new_rig(1);
    rig.spawner
        .push(init_then_hang().stdout(10, RESULT_OK).pid(4242));
    let r = request(1, 5_000);
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
    assert_eq!(end(&res), TurnEnd::Completed);
    assert_eq!(rig.facts().cause, Some(StopCause::ReapAfterResult));
    assert_eq!(rig.spawner.signals()[0].pid, Some(4242));

    // an interrupt after the result only reaps: the result's end stands
    let rig = new_rig(1);
    rig.spawner.push(init_then_hang().stdout(10, RESULT_OK));
    let r = turn(1);
    let stop = async {
        tokio::time::sleep(ms(1_000)).await;
        rig.m.interrupt(r.turn, InterruptKind::Graceful).await
    };
    let (res, stopped) = tokio::join!(rig.m.execute(r.req, rig.protocol(), &sink), stop);
    assert_eq!(stopped, Ok(true));
    assert_eq!(end(&res), TurnEnd::Completed);
    assert_eq!(signals(&rig.spawner.signals()), [Signal::Term]);
    assert_eq!(rig.facts().cause, Some(StopCause::ReapAfterResult));

    // an error result before init: the gate closes without a signal, and a lingering process is reaped at the
    // startup limit at the latest
    let rig = new_rig(1);
    rig.spawner.push(
        Script::new()
            .wait_stdin_line()
            .stdout(20_000, b"{\"t\":\"error_before_init\"}\n")
            .hang(),
    );
    let r = turn(1);
    let gate = r.gate.clone();
    let start = Instant::now();
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
    assert!(matches!(
        end(&res),
        TurnEnd::ProviderError {
            class: ProviderErrorClass::Unknown,
            ..
        }
    ));
    assert_eq!(gate.state(), GateState::Closed);
    let s = rig.spawner.signals();
    assert_eq!(s[0].at - start, ms(25_000));
}

#[tokio::test(start_paused = true)]
async fn exits_without_a_terminal_event_are_process_failures() {
    for script in [
        Script::new().wait_stdin_line().stdout(10, INIT).exit(10, 1),
        Script::new()
            .wait_stdin_line()
            .stdout(10, INIT)
            .exit(10, 143),
    ] {
        let rig = new_rig(1);
        rig.spawner.push(script);
        let r = turn(1);
        let sink = Sink::default();
        let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
        assert!(matches!(
            end(&res),
            TurnEnd::ProviderError {
                class: ProviderErrorClass::ProcessFailed,
                ..
            }
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn stream_protocol_errors_kill() {
    let rig = new_rig(1);
    let junk = "x\n".repeat(101);
    rig.spawner
        .push(init_then_hang().stdout(10, junk.as_bytes()));
    let r = turn(1);
    let sink = Sink::default();
    let res = rig.m.execute(r.req, rig.protocol(), &sink).await;
    assert!(matches!(
        end(&res),
        TurnEnd::ProviderError {
            class: ProviderErrorClass::ProtocolError,
            ..
        }
    ));
    assert_eq!(signals(&rig.spawner.signals()), [Signal::Term]);
}

#[tokio::test(start_paused = true)]
async fn spawn_and_turn_file_failures_return_errors_and_release() {
    let rig = new_rig(1);
    rig.spawner.fail_next(std::io::ErrorKind::NotFound);
    let sink = Sink::default();
    let err = rig
        .m
        .execute(turn(1).req, rig.protocol(), &sink)
        .await
        .unwrap_err();
    assert_eq!(err.class, ProviderErrorClass::ProcessFailed);
    assert_eq!(err.detail, "spawn failed: entity not found");
    assert_eq!(rig.lock_holders(), (0, false));
    assert_eq!(rig.m.busy_slots(), 0);
    assert!(
        rig.fs
            .files_under(Path::new("/d/run"))
            .iter()
            .all(|p| !p.ends_with("mcp.json"))
    );

    rig.fs
        .fail_write("mcp.json", std::io::ErrorKind::StorageFull);
    let err = rig
        .m
        .execute(turn(2).req, rig.protocol(), &sink)
        .await
        .unwrap_err();
    assert_eq!(err.class, ProviderErrorClass::ProcessFailed);
    assert!(err.detail.starts_with("turn file:"));
    assert!(rig.spawner.spawns().is_empty());
    assert!(rig.fs.files_under(Path::new("/d/run")).is_empty());

    rig.spawner.push(claude_like());
    rig.fs
        .fail_write(CHILD_PID, std::io::ErrorKind::StorageFull);
    let err = rig
        .m
        .execute(turn(3).req, rig.protocol(), &sink)
        .await
        .unwrap_err();
    assert!(err.detail.starts_with("turn file:"));
    assert_eq!(signals(&rig.spawner.signals()), [Signal::Term]);
    assert_eq!(rig.lock_holders(), (0, false));
}

#[tokio::test(start_paused = true)]
async fn no_call_reads_under_the_profile_tree() {
    let rig = new_rig(1);
    let layout = ProfileLayout::of(Path::new("/d"), &ProviderId::claude()).unwrap();
    ensure_profile_dirs(&rig.fs, &layout).await.unwrap();
    rig.spawner.push(claude_like());
    let sink = Sink::default();
    rig.m
        .execute(turn(1).req, rig.protocol(), &sink)
        .await
        .unwrap();
    rig.fs.assert_no_read_under(Path::new("/d/providers"));
    assert!(
        rig.fs
            .calls()
            .iter()
            .any(|c| matches!(c, TurnDirCall::EnsureDir(_)))
    );
}

#[tokio::test(start_paused = true)]
async fn startup_limit_runs_from_the_spawn_without_an_input_line() {
    let rig = new_rig(1);
    rig.spawner.push(Script::new().hang());
    let start = Instant::now();
    let sink = Sink::default();
    let res = rig
        .m
        .execute(turn(1).req, rig.protocol_without_input(), &sink)
        .await;
    assert!(timeout_end(&end(&res)));
    assert!(res.as_ref().unwrap().prompt_sent);
    assert_eq!(rig.facts().cause, Some(StopCause::Startup));
    assert_eq!(rig.spawner.signals()[0].at - start, ms(25_000));
    assert!(rig.spawner.stdin(0).is_empty());
}

#[tokio::test(start_paused = true)]
async fn child_identity_failure_fails_closed_and_a_gone_child_writes_no_record() {
    let rig = new_rig(1);
    rig.spawner.push(claude_like());
    rig.insp.fail_boot_id();
    let sink = Sink::default();
    let err = rig
        .m
        .execute(turn(1).req, rig.protocol(), &sink)
        .await
        .unwrap_err();
    assert_eq!(err.class, ProviderErrorClass::ProcessFailed);
    assert!(err.detail.starts_with("child identity:"));
    assert_eq!(signals(&rig.spawner.signals()), [Signal::Term]);
    assert!(rig.spawner.stdin(0).is_empty());
    assert_eq!(rig.lock_holders(), (0, false));

    let rig = new_rig(1);
    rig.spawner.push(claude_like().pid(77));
    rig.insp.signal_group(77, Signal::Kill).await.unwrap();
    let res = rig.m.execute(turn(1).req, rig.protocol(), &sink).await;
    assert_eq!(end(&res), TurnEnd::Completed);
    let wrote_pid = rig
        .fs
        .calls()
        .iter()
        .any(|c| matches!(c, TurnDirCall::WritePrivate(p) if p.ends_with(CHILD_PID)));
    assert!(!wrote_pid);
}

#[test]
fn spawn_plan_debug_hides_values_and_input() {
    let plan = SpawnPlan {
        program: "/v/claude".into(),
        args: vec!["-p".into()],
        env: [("CLAUDE_CODE_OAUTH_TOKEN".into(), "sk-secret".into())].into(),
        files: Vec::new(),
        input: Some(b"the prompt".to_vec()),
    };
    let text = format!("{plan:?}");
    assert!(text.contains("CLAUDE_CODE_OAUTH_TOKEN") && text.contains("input_len: Some(10)"));
    assert!(!text.contains("sk-secret") && !text.contains("the prompt"));
    assert!(format!("{:?}", new_rig(1).m).contains("CliMachinery"));
}
