//! NIRULINK session handoff (`nirux handoff HOST`): what NIRUAMP plays comes
//! over to the machine you sit at, at the same second.
//!
//! NIRUAMP is a front end: the state lives in its NPLAY service. NIRUAMP
//! answers the NIRULINK app contract on its own socket
//! (`nirulink_contract`) and passes each request on to NPLAY 2.1's
//! `handoff.dump`, `handoff.restore` and `handoff.done`. A state handed over
//! at start (`NIRULINK_RESTORE`) goes to the service once it is connected.
//! An older NPLAY without these methods simply makes the window come back
//! as layout only.

use crate::nirulink_contract::{self as contract, Done, Dump, Restore};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const APP: &str = "niruamp";

/// One request to the NPLAY service on a connection of its own.
pub fn rpc(socket: &Path, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
    let deadline = Instant::now() + timeout;
    let mut s = UnixStream::connect(socket).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for req in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "client": {"name": "niruamp-handoff", "version": env!("CARGO_PKG_VERSION")},
            "protocol_versions": [1]}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": method, "params": params}),
    ] {
        out.extend_from_slice(&serde_json::to_vec(&req).map_err(|e| e.to_string())?);
        out.push(b'\n');
    }
    s.write_all(&out).map_err(|e| e.to_string())?;
    let mut r = BufReader::new(s);
    let mut line = String::new();
    loop {
        if Instant::now() > deadline {
            return Err("NPLAY did not answer in time".into());
        }
        line.clear();
        if r.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Err("NPLAY closed the connection".into());
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if v.get("id").and_then(Value::as_u64) != Some(2) {
            continue;
        }
        if let Some(e) = v.get("error") {
            return Err(e
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("NPLAY refused")
                .to_string());
        }
        return Ok(v.get("result").cloned().unwrap_or(Value::Null));
    }
}

struct Proxy {
    socket: PathBuf,
}

impl contract::Handler for Proxy {
    fn dump(&self) -> Dump {
        let state = rpc(
            &self.socket,
            "handoff.dump",
            json!({}),
            contract::DUMP_BUDGET,
        )
        .ok()
        .and_then(|v| Dump::from_value(&v));
        match state {
            Some(mut d) => {
                d.app = APP.into();
                d
            }
            // Nothing to hand over: an empty dump makes it layout only.
            None => Dump {
                app: APP.into(),
                ..Default::default()
            },
        }
    }

    fn restore(&self, r: Restore) -> Result<Vec<u32>, String> {
        restore(&self.socket, &r).map(|_| Vec::new())
    }

    fn done(&self, d: &Done) {
        let _ = rpc(
            &self.socket,
            "handoff.done",
            json!({"target": d.target, "pause": d.pause}),
            Duration::from_secs(2),
        );
    }
}

/// Hand a state to the NPLAY service.
pub fn restore(socket: &Path, r: &Restore) -> Result<(), String> {
    let mut req = r.to_request();
    req["app"] = json!("nplay");
    rpc(socket, "handoff.restore", req, Duration::from_secs(10)).map(|_| ())
}

/// Answer handoff requests for as long as NIRUAMP runs, and put a state
/// handed over at start in place (off the UI thread).
pub fn start(socket: &Path, handed: Option<Restore>) -> Option<contract::Server> {
    if let Some(r) = handed {
        let socket = socket.to_path_buf();
        let _ = std::thread::Builder::new()
            .name("niruamp-handoff".into())
            .spawn(move || {
                if let Err(e) = restore(&socket, &r) {
                    eprintln!(
                        "niruamp: the handoff from {} was not restored: {e}",
                        r.source
                    );
                }
            });
    }
    contract::serve(Arc::new(Proxy {
        socket: socket.to_path_buf(),
    }))
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nirulink_contract::Handler;
    use std::os::unix::net::UnixListener;
    use std::sync::Mutex;

    /// A fake NPLAY 2.1 service: answers initialize and the handoff methods,
    /// and records what it was asked.
    fn fake(path: &Path, seen: Arc<Mutex<Vec<Value>>>) {
        let l = UnixListener::bind(path).unwrap();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(s) = s else { break };
                let mut w = s.try_clone().unwrap();
                let r = BufReader::new(s);
                for line in r.lines() {
                    let Ok(line) = line else { break };
                    let v: Value = serde_json::from_str(&line).unwrap();
                    let m = v["method"].as_str().unwrap_or("").to_string();
                    seen.lock().unwrap().push(v.clone());
                    let result = match m.as_str() {
                        "initialize" => json!({"protocol_version": 1}),
                        "handoff.dump" => json!({"v": 1, "app": "nplay",
                            "windows": [{"wid": 0, "state": {"position": 42.0, "playing": true}}],
                            "paths": [{"path": "~/Music/a.flac"}]}),
                        "handoff.restore" | "handoff.done" => json!({"ok": true}),
                        _ => {
                            let e = json!({"jsonrpc": "2.0", "id": v["id"], "error": {"code": -32601, "message": "method not found"}});
                            writeln!(w, "{e}").unwrap();
                            continue;
                        }
                    };
                    // A notification first, as a live service may send one.
                    writeln!(
                        w,
                        "{}",
                        json!({"jsonrpc": "2.0", "method": "state.changed", "params": {}})
                    )
                    .unwrap();
                    writeln!(
                        w,
                        "{}",
                        json!({"jsonrpc": "2.0", "id": v["id"], "result": result})
                    )
                    .unwrap();
                }
            }
        });
    }

    #[test]
    fn requests_pass_through_to_nplay() {
        let dir = std::env::temp_dir().join(format!("niruamp-handoff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("control.sock");
        let seen = Arc::new(Mutex::new(Vec::new()));
        fake(&sock, seen.clone());
        let p = Proxy {
            socket: sock.clone(),
        };
        let d = p.dump();
        assert_eq!(d.app, "niruamp");
        assert_eq!(d.windows[0].state["position"], 42.0);
        assert_eq!(d.paths, vec!["~/Music/a.flac"]);
        let r = Restore {
            app: APP.into(),
            source: "void3".into(),
            state: json!({"position": 42.0}),
            ..Default::default()
        };
        p.restore(r).unwrap();
        p.done(&Done {
            target: "othala".into(),
            pause: true,
        });
        let seen = seen.lock().unwrap();
        let restore = seen
            .iter()
            .find(|v| v["method"] == "handoff.restore")
            .unwrap();
        assert_eq!(restore["params"]["app"], "nplay");
        assert_eq!(restore["params"]["state"]["position"], 42.0);
        assert_eq!(restore["params"]["source"], "void3");
        let done = seen.iter().find(|v| v["method"] == "handoff.done").unwrap();
        assert_eq!(done["params"]["pause"], true);
        // No service: an empty dump (layout only), never a hang.
        let gone = Proxy {
            socket: dir.join("missing.sock"),
        };
        assert!(gone.dump().windows.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
