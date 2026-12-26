//! The native helper process (gabay-native.exe): one line per request, one per reply or event. Port of electron/native.ts.
use crate::log;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

pub enum Event {
    /// The helper is up: send it the current settings.
    Ready,
    Line(String, String),
    /// It ended: forget whatever it had reported.
    Gone,
}

static STDIN: Mutex<Option<ChildStdin>> = Mutex::new(None);
static CHILD: Mutex<Option<Child>> = Mutex::new(None);
static STOPPED: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicU32 = AtomicU32::new(1);
static EVENTS: OnceLock<Sender<Event>> = OnceLock::new();

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn pending() -> &'static Mutex<HashMap<u32, Sender<Value>>> {
    static P: OnceLock<Mutex<HashMap<u32, Sender<Value>>>> = OnceLock::new();
    P.get_or_init(Default::default)
}

pub fn running() -> bool {
    lock(&STDIN).is_some()
}

/// Keeps the helper running. `on` gets its events one at a time, on a thread of its own, so it may call the helper.
pub fn start(on: impl Fn(Event) + Send + 'static) {
    let (tx, rx) = channel();
    let _ = EVENTS.set(tx);
    std::thread::spawn(move || rx.into_iter().for_each(on));
    std::thread::spawn(|| {
        // Restart after a crash, at most 5 times in 10 minutes so a broken helper can't loop.
        let mut restarts: Vec<Instant> = vec![];
        while !STOPPED.load(SeqCst) {
            run_once();
            restarts.retain(|t| t.elapsed() < Duration::from_secs(600));
            if STOPPED.load(SeqCst) || restarts.len() >= 5 {
                return;
            }
            restarts.push(Instant::now());
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn tell(e: Event) {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.send(e);
    }
}

fn run_once() {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const BELOW_NORMAL: u32 = 0x4000; // never compete with a game for CPU
    let Some(exe) = std::env::current_exe().ok().map(|p| p.with_file_name("gabay-native.exe")) else { return };
    let made = Command::new(exe)
        .arg(std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL)
        .spawn();
    let mut child = match made {
        Ok(c) => c,
        Err(e) => return log("helper", &format!("could not start: {}", e.kind())),
    };
    let Some(out) = child.stdout.take() else { return };
    *lock(&STDIN) = child.stdin.take();
    *lock(&CHILD) = Some(child);
    tell(Event::Ready);
    for line in BufReader::new(out).lines() {
        let Ok(line) = line else { break };
        let (kind, rest) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
        if kind != "r" {
            tell(Event::Line(kind.into(), rest.into()));
            continue;
        }
        let Some((id, json)) = rest.split_once(' ') else { continue };
        let waiter = id.parse().ok().and_then(|id: u32| lock(pending()).remove(&id));
        if let (Some(tx), Ok(v)) = (waiter, serde_json::from_str(json)) {
            let _ = tx.send(v); // a malformed reply drops the waiter, which then reads as null
        }
    }
    *lock(&STDIN) = None;
    lock(pending()).clear();
    let code = lock(&CHILD).take().and_then(|mut c| c.wait().ok()).and_then(|s| s.code());
    if !STOPPED.load(SeqCst) {
        log("helper", &format!("exited with code {code:?}"));
    }
    tell(Event::Gone);
}

/// One request; Null when the helper isn't there or doesn't answer in 8 s. `arg` must already be validated.
pub fn call(cmd: &str, arg: &str) -> Value {
    if arg.contains(['\r', '\n']) {
        return Value::Null;
    }
    let id = NEXT.fetch_add(1, SeqCst);
    let (tx, rx) = channel();
    lock(pending()).insert(id, tx);
    let line = if arg.is_empty() { format!("{id} {cmd}\n") } else { format!("{id} {cmd} {arg}\n") };
    let sent = lock(&STDIN).as_mut().is_some_and(|s| s.write_all(line.as_bytes()).and_then(|()| s.flush()).is_ok());
    let reply = if sent { rx.recv_timeout(Duration::from_secs(8)).ok() } else { None };
    lock(pending()).remove(&id);
    reply.unwrap_or(Value::Null)
}

pub fn yes(cmd: &str, arg: &str) -> bool {
    call(cmd, arg) == Value::Bool(true)
}

/// Closing its input tells the helper to give back the taskbar and the reserved space; give it a moment to do so.
pub fn stop() {
    STOPPED.store(true, SeqCst);
    *lock(&STDIN) = None;
    let child = lock(&CHILD).take();
    if let Some(mut c) = child {
        for _ in 0..30 {
            if !matches!(c.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = c.kill();
    }
}
