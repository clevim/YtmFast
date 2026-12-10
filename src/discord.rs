//! Pure-Rust Discord Rich Presence over the local IPC Unix socket / named pipe.
//! Zero extra crates and zero polling when disabled.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Presence {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub art_url: Option<String>,
    pub track_url: String,
    pub start_unix: Option<u64>,
    pub end_unix: Option<u64>,
}

enum Cmd {
    Set { app_id: String, presence: Option<Presence> },
    Stop,
}

pub struct Rpc {
    tx: Option<Sender<Cmd>>,
    last: Option<Presence>,
    last_app_id: String,
}

impl Rpc {
    pub fn new() -> Self {
        Self { tx: None, last: None, last_app_id: String::new() }
    }

    pub fn sync(&mut self, enabled: bool, app_id: &str, presence: Option<Presence>) {
        let app_id = app_id.trim();
        if !enabled || app_id.is_empty() {
            if let Some(tx) = self.tx.take() {
                tx.send(Cmd::Stop).ok();
            }
            self.last = None;
            self.last_app_id.clear();
            return;
        }
        if self.tx.is_some() && self.last == presence && self.last_app_id == app_id {
            return;
        }
        self.last = presence.clone();
        self.last_app_id = app_id.to_string();
        if let Some(tx) = &self.tx
            && tx.send(Cmd::Set { app_id: app_id.to_string(), presence: presence.clone() }).is_ok()
        {
            return;
        }
        let (tx, rx) = mpsc::channel();
        tx.send(Cmd::Set { app_id: app_id.to_string(), presence }).ok();
        self.tx = Some(tx);
        std::thread::spawn(move || worker(rx));
    }
}

impl Drop for Rpc {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            tx.send(Cmd::Stop).ok();
        }
    }
}

pub fn encode_frame(opcode: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&opcode.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn build_activity_json(pid: u32, nonce: u64, presence: Option<&Presence>) -> Value {
    let activity = match presence {
        Some(p) => {
            // Discord rejects `details` / `state` shorter than 2 chars.
            let details = if p.title.chars().count() < 2 { format!("{} ", p.title) } else { p.title.clone() };
            let state_raw = if p.artist.trim().is_empty() { "YouTube Music".to_string() } else { p.artist.clone() };
            let state = if state_raw.chars().count() < 2 { format!("{state_raw} ") } else { state_raw };

            let mut assets = serde_json::Map::new();
            assets.insert("large_image".into(), json!(p.art_url.as_deref().unwrap_or("ytmfast")));
            if let Some(album) = &p.album
                && album.chars().count() >= 2
            {
                assets.insert("large_text".into(), json!(album));
            }

            let mut act = serde_json::Map::new();
            act.insert("type".into(), json!(2)); // Listening
            act.insert("details".into(), json!(details));
            act.insert("state".into(), json!(state));
            act.insert("assets".into(), Value::Object(assets));
            if !p.track_url.is_empty() {
                act.insert("buttons".into(), json!([{ "label": "YouTube Music", "url": p.track_url }]));
            }
            if let Some(start) = p.start_unix {
                let mut ts = serde_json::Map::new();
                ts.insert("start".into(), json!(start));
                if let Some(end) = p.end_unix
                    && end > start
                {
                    ts.insert("end".into(), json!(end));
                }
                act.insert("timestamps".into(), Value::Object(ts));
            }
            Value::Object(act)
        }
        None => Value::Null,
    };
    json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": pid, "activity": activity },
        "nonce": format!("ytm-{nonce}"),
    })
}

fn ipc_paths() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Some(val) = std::env::var_os(var)
            && !val.is_empty()
        {
            let base = PathBuf::from(val);
            dirs.push(base.join("app/com.discordapp.Discord"));
            dirs.push(base.join("app/dev.vencord.Vesktop"));
            dirs.push(base.join("snap.discord"));
            dirs.push(base);
        }
    }
    dirs.push(PathBuf::from("/tmp"));
    let mut paths = Vec::new();
    for dir in dirs {
        for i in 0..10 {
            paths.push(dir.join(format!("discord-ipc-{i}")));
        }
    }
    paths
}

#[cfg(unix)]
type IpcStream = std::os::unix::net::UnixStream;
#[cfg(windows)]
type IpcStream = std::fs::File;

fn connect(app_id: &str) -> Option<IpcStream> {
    #[cfg(unix)]
    let mut stream = {
        let found = ipc_paths().into_iter().find_map(|p| std::os::unix::net::UnixStream::connect(&p).ok())?;
        found.set_read_timeout(Some(Duration::from_secs(2))).ok();
        found.set_write_timeout(Some(Duration::from_secs(2))).ok();
        found
    };
    #[cfg(windows)]
    let mut stream = {
        use std::fs::OpenOptions;
        (0..10).find_map(|i| OpenOptions::new().read(true).write(true).open(format!(r"\\.\pipe\discord-ipc-{i}")).ok())?
    };

    let hs = serde_json::to_vec(&json!({ "v": 1, "client_id": app_id })).ok()?;
    stream.write_all(&encode_frame(0, &hs)).ok()?;
    // Drain Discord's READY handshake reply.
    let mut hdr = [0u8; 8];
    stream.read_exact(&mut hdr).ok()?;
    let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    if len <= 64 * 1024 {
        let mut buf = vec![0u8; len];
        let _ = stream.read_exact(&mut buf);
    }
    Some(stream)
}

fn send_presence(stream: &mut IpcStream, nonce: u64, presence: Option<&Presence>) -> bool {
    let payload = build_activity_json(std::process::id(), nonce, presence);
    let Ok(bytes) = serde_json::to_vec(&payload) else { return false };
    if stream.write_all(&encode_frame(1, &bytes)).is_err() {
        return false;
    }
    let mut hdr = [0u8; 8];
    if stream.read_exact(&mut hdr).is_err() {
        return false;
    }
    let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    if len <= 64 * 1024 {
        let mut buf = vec![0u8; len];
        let _ = stream.read_exact(&mut buf);
    }
    true
}

fn worker(rx: Receiver<Cmd>) {
    let mut stream: Option<(String, IpcStream)> = None;
    let mut last_fail: Option<Instant> = None;
    let mut nonce: u64 = 1;

    while let Ok(mut cmd) = rx.recv() {
        // Coalesce bursty updates (quick skips/seeks) so we only send the latest state.
        while let Ok(newer) = rx.try_recv() {
            cmd = newer;
        }
        let Cmd::Set { app_id, presence } = cmd else { break };

        if stream.as_ref().is_some_and(|(id, _)| id != &app_id) {
            stream = None;
            last_fail = None;
        }
        if stream.is_none() {
            if let Some(t) = last_fail
                && t.elapsed() < Duration::from_secs(5)
            {
                continue;
            }
            if let Some(s) = connect(&app_id) {
                stream = Some((app_id.clone(), s));
                last_fail = None;
            } else {
                last_fail = Some(Instant::now());
                continue;
            }
        }
        if let Some((_, ref mut s)) = stream {
            nonce += 1;
            if !send_presence(s, nonce, presence.as_ref()) {
                stream = None;
                last_fail = Some(Instant::now());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_ipc_frame_header_and_payload() {
        let frame = encode_frame(1, b"abc");
        assert_eq!(frame.len(), 11);
        assert_eq!(&frame[0..4], &[1, 0, 0, 0]);
        assert_eq!(&frame[4..8], &[3, 0, 0, 0]);
        assert_eq!(&frame[8..], b"abc");
    }

    #[test]
    fn builds_listening_activity_and_clear_payload() {
        let p = Presence {
            title: "Track Name".into(),
            artist: "Artist".into(),
            album: Some("Album".into()),
            art_url: Some("https://example.com/art.jpg".into()),
            track_url: "https://music.youtube.com/watch?v=123".into(),
            start_unix: Some(1000),
            end_unix: Some(1180),
        };
        let v = build_activity_json(42, 7, Some(&p));
        assert_eq!(v["cmd"], "SET_ACTIVITY");
        assert_eq!(v["args"]["pid"], 42);
        assert_eq!(v["args"]["activity"]["type"], 2);
        assert_eq!(v["args"]["activity"]["details"], "Track Name");
        assert_eq!(v["args"]["activity"]["timestamps"]["end"], 1180);

        let cleared = build_activity_json(42, 8, None);
        assert!(cleared["args"]["activity"].is_null());
    }
}
