//! `niruamp eq-host`: the detached helper that owns the EQ filter.
//!
//! It runs while the EQ is on and not flat, also after the window closes.
//! It starts the filter-chain (`pipewire -c eq-filter.conf`), watches the
//! PipeWire graph through `pw-dump --monitor`, points every NPLAY stream at
//! the EQ sink through WirePlumber's `default` metadata and changes gains
//! live with `pw-cli set-param`. Every thread blocks (graph pipe, socket,
//! signals, the filter's exit): while nothing happens it never wakes.
//!
//! One instance per user (a lock in `$XDG_RUNTIME_DIR/niruamp`). Its
//! children die with it (`PR_SET_PDEATHSIG`), so even a SIGKILL leaves no
//! filter behind; WirePlumber then falls back to the default sink. On a
//! clean exit (flat, off, SIGTERM) it first moves the streams back, then
//! stops the filter.
use super::*;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// The stream's current `target.object` in the default metadata, unless it
/// is ours (left by a helper that was killed).
fn metadata_target(id: u32) -> Option<(String, String)> {
    let out = Command::new("pw-metadata")
        .args(["-n", "default", &id.to_string(), "target.object"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| parse_metadata_line(l, id, "target.object"))
        .find(|(v, _)| v != SINK_NAME)
}
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

enum Ev {
    Graph(Vec<Value>),
    MonitorEnd,
    Request(EqSettings, UnixStream),
    FilterEnd(String),
    Quit(i32),
}

#[derive(PartialEq)]
enum Phase {
    Starting,
    Running,
}

/// Makes a child die with this process (the spawning thread, which is the
/// main thread here) and gives it an empty signal mask.
fn tie_to_parent(cmd: &mut Command) {
    let parent = unsafe { libc::getpid() };
    unsafe {
        cmd.pre_exec(move || {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            if libc::getppid() != parent {
                // The parent died between fork and prctl.
                libc::_exit(1);
            }
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
}

fn log(msg: &str) {
    eprintln!("niruamp eq-host: {msg}");
}

fn quiet(cmd: &mut Command) -> Result<(), String> {
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

struct Host {
    tx: Sender<Ev>,
    settings: EqSettings,
    phase: Phase,
    filter_pid: Option<u32>,
    monitor_pid: Option<u32>,
    nodes: HashMap<u32, Value>,
    clients: HashMap<u32, Value>,
    eq_node: Option<(u32, u64)>,
    /// Streams this host pointed at the EQ.
    /// with the `target.object` each had before (restored on exit).
    moved: HashMap<u32, Option<(String, String)>>,
    /// Streams decided not to be NPLAY's (their props were complete).
    rejected: HashSet<u32>,
    wireplumber: bool,
    seen_graph: bool,
    pending: Vec<UnixStream>,
}

pub fn run() -> i32 {
    let dir = runtime_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log(&format!("cannot create {}: {e}", dir.display()));
        return 1;
    }
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let lock = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path())
    {
        Ok(f) => f,
        Err(e) => {
            log(&format!("cannot open the lock: {e}"));
            return 1;
        }
    };
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        log("already running");
        return 0;
    }
    // Signals are taken by one thread with sigwait: block them everywhere
    // before any thread exists. A closed client socket is an error, not a
    // signal.
    let mut sigs: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe {
        libc::sigemptyset(&mut sigs);
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut sigs, s);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &sigs, std::ptr::null_mut());
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let (tx, rx) = mpsc::channel::<Ev>();
    {
        let tx = tx.clone();
        let sigs = sigs;
        std::thread::Builder::new()
            .name("eq-signals".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let mut sig = 0;
                unsafe { libc::sigwait(&sigs, &mut sig) };
                let _ = tx.send(Ev::Quit(sig));
            })
            .ok();
    }
    let sock = socket_path();
    let _ = std::fs::remove_file(&sock);
    let listener = match UnixListener::bind(&sock) {
        Ok(l) => l,
        Err(e) => {
            log(&format!("cannot listen on {}: {e}", sock.display()));
            return 1;
        }
    };
    let _ = std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600));
    {
        let tx = tx.clone();
        std::thread::Builder::new()
            .name("eq-socket".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                for conn in listener.incoming() {
                    let Ok(conn) = conn else { continue };
                    conn.set_read_timeout(Some(Duration::from_secs(2))).ok();
                    let mut line = String::new();
                    let mut reader = BufReader::new(&conn).take(64 * 1024);
                    if reader.read_line(&mut line).is_err() {
                        continue;
                    }
                    let Ok(mut eq) = serde_json::from_str::<EqSettings>(line.trim()) else {
                        let _ = (&conn).write_all(b"{\"ok\":false,\"error\":\"bad request\"}\n");
                        continue;
                    };
                    eq.sanitize();
                    if tx.send(Ev::Request(eq, conn)).is_err() {
                        break;
                    }
                }
            })
            .ok();
    }
    let mut settings = crate::config::Preferences::load().eq;
    settings.sanitize();
    let mut host = Host {
        tx,
        settings,
        phase: Phase::Starting,
        filter_pid: None,
        monitor_pid: None,
        nodes: HashMap::new(),
        clients: HashMap::new(),
        eq_node: None,
        moved: HashMap::new(),
        rejected: HashSet::new(),
        wireplumber: false,
        seen_graph: false,
        pending: Vec::new(),
    };
    let code = host.main(rx);
    let _ = std::fs::remove_file(&sock);
    drop(lock);
    code
}

impl Host {
    fn main(&mut self, rx: Receiver<Ev>) -> i32 {
        if let Err(e) = self.start_monitor() {
            return self.fail(&format!("cannot watch PipeWire (pw-dump): {e}"));
        }
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            let ev = if self.phase == Phase::Starting {
                let left = deadline.saturating_duration_since(Instant::now());
                match rx.recv_timeout(left) {
                    Ok(ev) => ev,
                    Err(_) => {
                        return self.fail(
                            "the EQ filter did not appear within 6 s (is PipeWire's filter-chain module installed?)",
                        )
                    }
                }
            } else {
                // Running: block until something happens.
                match rx.recv() {
                    Ok(ev) => ev,
                    Err(_) => return self.shutdown(0),
                }
            };
            match ev {
                Ev::Graph(objects) => {
                    if let Some(code) = self.graph(objects) {
                        return code;
                    }
                }
                Ev::MonitorEnd => {
                    log("PipeWire went away");
                    return self.shutdown(0);
                }
                Ev::FilterEnd(why) => {
                    self.filter_pid = None;
                    return self.fail(&format!("the filter-chain process ended ({why})"));
                }
                Ev::Quit(sig) => {
                    log(&format!("signal {sig}: restoring the streams"));
                    return self.shutdown(0);
                }
                Ev::Request(eq, mut conn) => {
                    self.settings = eq;
                    if !self.settings.active() {
                        // Answered after the streams are back.
                        self.pending.push(conn);
                        return self.shutdown(0);
                    }
                    if self.phase == Phase::Starting {
                        self.pending.push(conn);
                        continue;
                    }
                    self.apply_params();
                    self.reply(&mut conn, true, "");
                }
            }
        }
    }

    fn reply(&self, conn: &mut UnixStream, ok: bool, error: &str) {
        let r = HostReply {
            ok,
            active: ok && self.settings.active() && self.phase == Phase::Running,
            streams: self.moved.len(),
            error: error.to_string(),
        };
        if let Ok(mut line) = serde_json::to_string(&r) {
            line.push('\n');
            let _ = conn.write_all(line.as_bytes());
        }
    }

    fn start_monitor(&mut self) -> Result<(), String> {
        let mut cmd = Command::new("pw-dump");
        cmd.args(["--monitor", "--no-colors"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        tie_to_parent(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        self.monitor_pid = Some(child.id());
        let out = child.stdout.take().ok_or("no pipe")?;
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("eq-graph".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                // pw-dump prints one JSON array per batch of changes.
                let stream =
                    serde_json::Deserializer::from_reader(BufReader::new(out)).into_iter::<Value>();
                for batch in stream {
                    match batch {
                        Ok(Value::Array(objects)) => {
                            if tx.send(Ev::Graph(objects)).is_err() {
                                break;
                            }
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                let _ = child.wait();
                let _ = tx.send(Ev::MonitorEnd);
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn start_filter(&mut self) -> Result<(), String> {
        let path = runtime_dir().join("eq-filter.conf");
        std::fs::write(&path, filter_config(&self.settings))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let mut cmd = Command::new("pipewire");
        cmd.arg("-c")
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        tie_to_parent(&mut cmd);
        let mut child: Child = cmd.spawn().map_err(|e| e.to_string())?;
        self.filter_pid = Some(child.id());
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("eq-filter".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let why = match child.wait() {
                    Ok(s) => s.to_string(),
                    Err(e) => e.to_string(),
                };
                let _ = tx.send(Ev::FilterEnd(why));
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Takes one batch from pw-dump. Returns an exit code to stop.
    fn graph(&mut self, objects: Vec<Value>) -> Option<i32> {
        for obj in objects {
            let Some(id) = obj.get("id").and_then(Value::as_u64).map(|v| v as u32) else {
                continue;
            };
            let info = obj.get("info");
            if info.is_none_or(Value::is_null) {
                self.nodes.remove(&id);
                self.clients.remove(&id);
                self.moved.remove(&id);
                self.rejected.remove(&id);
                if self.eq_node.is_some_and(|(n, _)| n == id) {
                    self.eq_node = None;
                }
                continue;
            }
            let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
            let Some(props) = info.and_then(|i| i.get("props")).cloned() else {
                continue;
            };
            if kind.ends_with(":Client") {
                if props
                    .get("application.name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.starts_with("WirePlumber"))
                {
                    self.wireplumber = true;
                }
                self.clients.insert(id, props);
            } else if kind.ends_with(":Node") {
                self.nodes.insert(id, props);
            }
        }
        if !self.seen_graph {
            // The first batch is the whole graph.
            self.seen_graph = true;
            if !self.wireplumber {
                return Some(
                    self.fail(
                        "WirePlumber is not running: the EQ needs it to route NPLAY's streams",
                    ),
                );
            }
            if let Some((id, _)) = self.find_eq_node() {
                // A filter from an earlier helper that was not cleaned up
                // cannot exist (it dies with its helper), so this one is
                // foreign: refuse rather than share it.
                let _ = id;
                return Some(self.fail("another niruamp_eq node exists already"));
            }
            if let Err(e) = self.start_filter() {
                return Some(self.fail(&format!("cannot start the filter (pipewire -c): {e}")));
            }
        }
        if self.eq_node.is_none() {
            self.eq_node = self.find_eq_node();
            if self.eq_node.is_some() && self.phase == Phase::Starting {
                self.phase = Phase::Running;
                log("filter ready");
                // The filter was written with the start settings; a request
                // that came meanwhile may differ.
                self.apply_params();
            }
        }
        if self.phase == Phase::Running {
            if self.eq_node.is_none() {
                return Some(self.fail("the EQ sink disappeared"));
            }
            self.route();
            let mut pending = std::mem::take(&mut self.pending);
            for conn in &mut pending {
                self.reply(conn, true, "");
            }
            if !self.settings.active() {
                return Some(self.shutdown(0));
            }
        }
        None
    }

    fn find_eq_node(&self) -> Option<(u32, u64)> {
        self.nodes.iter().find_map(|(&id, p)| {
            let name = p.get("node.name").and_then(Value::as_str)?;
            if name != SINK_NAME {
                return None;
            }
            let serial = p.get("object.serial").and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })?;
            Some((id, serial))
        })
    }

    /// Points every new NPLAY stream at the EQ.
    fn route(&mut self) {
        if self.eq_node.is_none() {
            return;
        }
        let candidates: Vec<u32> = self
            .nodes
            .iter()
            .filter(|(id, p)| {
                !self.moved.contains_key(id)
                    && !self.rejected.contains(id)
                    && p.get("media.class").and_then(Value::as_str) == Some("Stream/Output/Audio")
            })
            .map(|(id, _)| *id)
            .collect();
        for id in candidates {
            let node = &self.nodes[&id];
            let client = node
                .get("client.id")
                .and_then(Value::as_u64)
                .and_then(|c| self.clients.get(&(c as u32)));
            // A stream the application sent to a chosen device keeps it.
            let pinned = node.get("target.object").is_some() || node.get("node.target").is_some();
            if !pinned && is_nplay_stream(node, client, ancestors) {
                // The target is the sink's name, not its serial: WirePlumber
                // links by name too, but its state-stream script can only
                // remember serials, so the move is never stored as the
                // role's default target (which would pull other players'
                // streams into the EQ).
                let before = metadata_target(id);
                match quiet(Command::new("pw-metadata").args([
                    "-n",
                    "default",
                    &id.to_string(),
                    "target.object",
                    SINK_NAME,
                    "Spa:String",
                ])) {
                    Ok(()) => {
                        log(&format!("stream {id} -> {SINK_NAME}"));
                        self.moved.insert(id, before);
                    }
                    Err(e) => log(&format!("cannot move stream {id}: {e}")),
                }
            } else if pinned || client.is_some() || node.get("application.process.id").is_some() {
                // Complete props and not NPLAY's: never look again.
                self.rejected.insert(id);
            }
        }
    }

    fn apply_params(&mut self) {
        let Some((id, _)) = self.eq_node else {
            return;
        };
        if let Err(e) = quiet(Command::new("pw-cli").args([
            "set-param",
            &id.to_string(),
            "Props",
            &params_pod(&self.settings),
        ])) {
            log(&format!("cannot set the gains: {e}"));
        }
    }

    /// Moves the streams back to the default sink (their own choice), then
    /// stops the filter and the watch.
    fn restore(&mut self) {
        let moved: Vec<_> = self.moved.drain().collect();
        for (id, before) in moved {
            if !self.nodes.contains_key(&id) {
                continue;
            }
            let id_s = id.to_string();
            let done = match &before {
                // Its own earlier target (a device the user chose) is put back.
                Some((value, kind)) => quiet(Command::new("pw-metadata").args([
                    "-n",
                    "default",
                    &id_s,
                    "target.object",
                    value,
                    kind,
                ])),
                None => quiet(Command::new("pw-metadata").args([
                    "-n",
                    "default",
                    "-d",
                    &id_s,
                    "target.object",
                ])),
            };
            match done {
                Ok(()) => log(&format!("stream {id} restored")),
                Err(e) => log(&format!("cannot restore stream {id}: {e}")),
            }
        }
        for pid in [self.filter_pid.take(), self.monitor_pid.take()]
            .into_iter()
            .flatten()
        {
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        }
    }

    fn shutdown(&mut self, code: i32) -> i32 {
        self.restore();
        let mut pending = std::mem::take(&mut self.pending);
        for conn in &mut pending {
            self.reply(conn, true, "");
        }
        code
    }

    fn fail(&mut self, msg: &str) -> i32 {
        log(msg);
        let mut pending = std::mem::take(&mut self.pending);
        for conn in &mut pending {
            self.reply(conn, false, msg);
        }
        self.restore();
        1
    }
}
