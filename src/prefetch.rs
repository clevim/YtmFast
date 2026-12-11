//! Next song's stream resolved ahead of time. mpv asks yt-dlp for each song as it starts (~2 s of
//! silence on every skip); here fast public streams resolve in-process via InnerTube (~150 ms) and
//! Premium/authenticated streams resolve in the background while the current song plays. An mpv
//! `on_load` hook hands over the ready link when that song loads, or promotes it directly into mpv's
//! playlist for 0 ms gapless transitions. Resolved links are kept on disk (owner-only) until shortly
//! before they expire, so a relaunch starts the last song at once.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, CString};
use std::sync::{Arc, Condvar, Mutex, mpsc::Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use libmpv2::Mpv;
use libmpv2_sys as sys;

use crate::settings::{Quality, Settings, make_private, read_json, state_dir, valid_proxy, write_json, ytdlp_cookie_file};

/// Stream links say when they expire (`expire=`, ~6 h out); one is used until this long before.
const MARGIN: u64 = 30 * 60;
/// For a link without an `expire`, how long it's trusted.
const FALLBACK_LIFE: u64 = 3600;
/// Links kept on disk at most (the queue ahead rarely needs more).
const KEEP: usize = 50;
const MAX_SWAPPED: usize = 64;
const MAX_YTDLP: usize = 2;
const MAX_DIRECT: usize = 3;
/// Ahead of mpv's own yt-dlp hook: lower runs first, and it has to see the song page before
/// yt-dlp rewrites it.
const PRIORITY: i32 = -1000;
const ON_LOAD: u64 = 0;
const ON_FAIL: u64 = 1;

fn default_quality() -> Quality {
    Quality::High
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct Ready {
    url: String,
    #[serde(default)]
    video_url: Option<String>,
    user_agent: String,
    /// Unix seconds after which the link isn't used.
    valid_until: u64,
    #[serde(default = "default_quality")]
    quality: Quality,
    #[serde(default)]
    premium: bool,
    #[serde(default)]
    loudness_db: Option<f32>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// When `url` stops being usable: its own `expire` minus a margin, or a short default.
fn valid_until(url: &str, now: u64) -> u64 {
    let expire = url.split(['?', '&']).find_map(|kv| kv.strip_prefix("expire=")?.parse::<u64>().ok());
    expire.map_or(now + FALLBACK_LIFE, |e| e.saturating_sub(MARGIN))
}

fn cache_file() -> std::path::PathBuf {
    state_dir().join("streams.json")
}

fn save(ready: &HashMap<String, Ready>) {
    let path = cache_file();
    write_json(&path, ready);
    make_private(&path);
}

fn spawn_saver() -> Sender<HashMap<String, Ready>> {
    let (tx, rx) = std::sync::mpsc::channel::<HashMap<String, Ready>>();
    std::thread::spawn(move || {
        while let Ok(mut latest) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                latest = newer;
            }
            save(&latest);
        }
    });
    tx
}

struct Shared {
    /// Video id -> resolved stream.
    ready: HashMap<String, Ready>,
    /// Ids being resolved right now.
    pending: HashSet<String>,
    /// Stream link handed to mpv -> (the song page it replaced, video id), restored if it fails.
    swapped: HashMap<String, (String, String)>,
    swapped_order: VecDeque<String>,
    quality: Quality,
    has_proxy: bool,
    active_ytdlp: usize,
    active_direct: usize,
}

impl Shared {
    fn new(ready: HashMap<String, Ready>, quality: Quality, has_proxy: bool) -> Self {
        Self {
            ready,
            pending: HashSet::new(),
            swapped: HashMap::new(),
            swapped_order: VecDeque::new(),
            quality,
            has_proxy,
            active_ytdlp: 0,
            active_direct: 0,
        }
    }

    fn insert_ready(&mut self, id: String, r: Ready) {
        self.ready.insert(id, r);
        while self.ready.len() > KEEP {
            let Some(k) = self.ready.iter().min_by_key(|(_, r)| r.valid_until).map(|(k, _)| k.clone()) else { break };
            self.ready.remove(&k);
        }
    }

    fn insert_swapped(&mut self, direct_url: String, page: String, id: String) {
        if !self.swapped.contains_key(&direct_url) {
            self.swapped_order.push_back(direct_url.clone());
        }
        self.swapped.insert(direct_url, (page, id));
        while self.swapped_order.len() > MAX_SWAPPED {
            if let Some(old) = self.swapped_order.pop_front() {
                self.swapped.remove(&old);
            }
        }
    }
}

pub struct Prefetch {
    state: Arc<(Mutex<Shared>, Condvar)>,
    saver: Sender<HashMap<String, Ready>>,
    tx: Sender<crate::Msg>,
    waker: crate::Waker,
}

struct Handle(*mut sys::mpv_handle);
// SAFETY: an mpv client handle may be used from any one thread; only the hook thread uses it.
unsafe impl Send for Handle {}

fn get_str(h: *mut sys::mpv_handle, name: &CStr) -> Option<String> {
    // SAFETY: valid handle; mpv returns a malloc'd string (or null) that we free.
    unsafe {
        let p = sys::mpv_get_property_string(h, name.as_ptr());
        if p.is_null() {
            return None;
        }
        let s = CStr::from_ptr(p).to_string_lossy().into_owned();
        sys::mpv_free(p.cast());
        Some(s)
    }
}

fn set_str(h: *mut sys::mpv_handle, name: &CStr, value: &str) {
    let Ok(v) = CString::new(value) else { return };
    // SAFETY: valid handle and NUL-terminated strings.
    unsafe {
        sys::mpv_set_property_string(h, name.as_ptr(), v.as_ptr());
    }
}

fn lock(state: &(Mutex<Shared>, Condvar)) -> std::sync::MutexGuard<'_, Shared> {
    state.0.lock().unwrap_or_else(|e| e.into_inner())
}

struct ActiveGuard {
    state: Arc<(Mutex<Shared>, Condvar)>,
    id: String,
    is_ytdlp: bool,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut sh = lock(&self.state);
        sh.pending.remove(&self.id);
        if self.is_ytdlp {
            sh.active_ytdlp = sh.active_ytdlp.saturating_sub(1);
        } else {
            sh.active_direct = sh.active_direct.saturating_sub(1);
        }
        self.state.1.notify_all();
    }
}

impl Prefetch {
    pub fn start(mpv: &Mpv, s: &Settings, tx: Sender<crate::Msg>, waker: crate::Waker) -> Option<Self> {
        // SAFETY: a second client on the same core; it lives in the hook thread until shutdown.
        let h = unsafe { sys::mpv_create_client(mpv.ctx.as_ptr(), c"ytmfast-prefetch".as_ptr()) };
        if h.is_null() {
            return None;
        }
        // SAFETY: valid handle, static hook/property names.
        unsafe {
            sys::mpv_hook_add(h, ON_LOAD, c"on_load".as_ptr(), PRIORITY);
            sys::mpv_hook_add(h, ON_FAIL, c"on_load_fail".as_ptr(), PRIORITY);
            for prop in [c"playlist-pos", c"pause", c"duration", c"video-params/w"] {
                sys::mpv_observe_property(h, 0, prop.as_ptr(), sys::mpv_format_MPV_FORMAT_NONE);
            }
        }
        let mut ready: HashMap<String, Ready> = read_json(&cache_file()).unwrap_or_default();
        let t = now();
        ready.retain(|_, r| r.valid_until > t && r.quality == s.quality);
        let state = Arc::new((Mutex::new(Shared::new(ready, s.quality, valid_proxy(s.proxy.trim()))), Condvar::new()));
        let saver = spawn_saver();
        let (st, h, sv, ev_tx, ev_waker) = (state.clone(), Handle(h), saver.clone(), tx.clone(), waker.clone());
        std::thread::spawn(move || {
            let h = h;
            loop {
                // SAFETY: valid handle; the event stays valid until the next wait on this handle.
                let ev = unsafe { &*sys::mpv_wait_event(h.0, -1.0) };
                if ev.event_id == sys::mpv_event_id_MPV_EVENT_SHUTDOWN {
                    break;
                }
                if matches!(
                    ev.event_id,
                    x if x == sys::mpv_event_id_MPV_EVENT_PROPERTY_CHANGE
                        || x == sys::mpv_event_id_MPV_EVENT_FILE_LOADED
                        || x == sys::mpv_event_id_MPV_EVENT_PLAYBACK_RESTART
                        || x == sys::mpv_event_id_MPV_EVENT_SEEK
                        || x == sys::mpv_event_id_MPV_EVENT_VIDEO_RECONFIG
                ) {
                    ev_tx.send(crate::Msg::Wake).ok();
                    ev_waker.wake();
                    continue;
                }
                if ev.event_id != sys::mpv_event_id_MPV_EVENT_HOOK {
                    continue;
                }
                // SAFETY: hook events carry an mpv_event_hook.
                let hook = unsafe { &*(ev.data as *const sys::mpv_event_hook) };
                let file = get_str(h.0, c"stream-open-filename").unwrap_or_default();
                if ev.reply_userdata == ON_LOAD {
                    if let Some(crate::ipc::Link::Track(id)) = crate::ipc::parse_link(&file) {
                        let mut sh = lock(&st);
                        let t = now();
                        let mut hit = sh.ready.get(&id).filter(|r| r.valid_until > t && r.quality == sh.quality).cloned();
                        if hit.is_none() && sh.pending.contains(&id) {
                            let deadline = Instant::now() + Duration::from_millis(600);
                            while sh.pending.contains(&id) {
                                let rem = deadline.saturating_duration_since(Instant::now());
                                if rem.is_zero() {
                                    break;
                                }
                                let (g, res) = st.1.wait_timeout(sh, rem).unwrap_or_else(|e| e.into_inner());
                                sh = g;
                                if res.timed_out() {
                                    break;
                                }
                            }
                            let t = now();
                            hit = sh.ready.get(&id).filter(|r| r.valid_until > t && r.quality == sh.quality).cloned();
                        }
                        if let Some(r) = hit {
                            if !r.user_agent.is_empty() {
                                set_str(h.0, c"file-local-options/user-agent", &r.user_agent);
                            }
                            set_str(h.0, c"stream-open-filename", &r.url);
                            sh.insert_swapped(r.url, file, id);
                        } else if !sh.has_proxy {
                            let quality = sh.quality;
                            drop(sh);
                            if let Some(d) = crate::audio::yt_player_direct(&id, quality) {
                                let valid_until = valid_until(&d.audio_url, now());
                                let r = Ready {
                                    url: d.audio_url.clone(),
                                    video_url: d.video_url,
                                    user_agent: d.user_agent.clone(),
                                    valid_until,
                                    quality,
                                    premium: false,
                                    loudness_db: d.loudness_db,
                                };
                                let mut sh = lock(&st);
                                sh.insert_ready(id.clone(), r);
                                sh.insert_swapped(d.audio_url.clone(), file, id);
                                let snap = sh.ready.clone();
                                drop(sh);
                                sv.send(snap).ok();
                                if !d.user_agent.is_empty() {
                                    set_str(h.0, c"file-local-options/user-agent", &d.user_agent);
                                }
                                set_str(h.0, c"stream-open-filename", &d.audio_url);
                            }
                        }
                    }
                } else {
                    let mut sh = lock(&st);
                    if let Some((page, id)) = sh.swapped.remove(&file) {
                        // The ready link didn't open (expired early, another network): forget it and
                        // give mpv the song page back, yt-dlp takes over.
                        sh.ready.remove(&id);
                        let snap = sh.ready.clone();
                        drop(sh);
                        sv.send(snap).ok();
                        set_str(h.0, c"stream-open-filename", &page);
                    }
                }
                // SAFETY: valid handle and the id of the hook being handled.
                unsafe {
                    sys::mpv_hook_continue(h.0, hook.id);
                }
            }
            // SAFETY: the client handle is ours and no longer used.
            unsafe { sys::mpv_destroy(h.0) };
        });
        Some(Self { state, saver, tx, waker })
    }

    pub fn sync_settings(&self, s: &Settings) {
        let mut sh = lock(&self.state);
        sh.has_proxy = valid_proxy(s.proxy.trim());
        if sh.quality != s.quality {
            sh.quality = s.quality;
            sh.ready.clear();
            sh.swapped.clear();
            sh.swapped_order.clear();
            let snap = sh.ready.clone();
            drop(sh);
            self.saver.send(snap).ok();
        }
    }

    pub fn clear(&self) {
        let mut sh = lock(&self.state);
        sh.ready.clear();
        sh.swapped.clear();
        sh.swapped_order.clear();
        sh.pending.clear();
        self.state.1.notify_all();
        drop(sh);
        self.saver.send(HashMap::new()).ok();
    }

    pub fn get_ready(&self, id: &str, quality: Quality) -> Option<(String, String)> {
        let sh = lock(&self.state);
        let t = now();
        sh.ready
            .get(id)
            .filter(|r| r.valid_until > t && r.quality == quality)
            .map(|r| (r.url.clone(), r.user_agent.clone()))
    }

    pub fn get_video(&self, id: &str) -> Option<String> {
        let sh = lock(&self.state);
        let t = now();
        sh.ready.get(id).filter(|r| r.valid_until > t).and_then(|r| r.video_url.clone())
    }

    pub fn get_loudness(&self, id: &str) -> Option<f32> {
        let sh = lock(&self.state);
        sh.ready.get(id).and_then(|r| r.loudness_db)
    }

    pub fn set_loudness(&self, id: &str, db: f32) {
        let mut sh = lock(&self.state);
        if let Some(r) = sh.ready.get_mut(id) {
            r.loudness_db = Some(db);
        }
    }

    pub fn register_direct(&self, direct_url: String, page_url: String, id: String) {
        let mut sh = lock(&self.state);
        sh.insert_swapped(direct_url, page_url, id);
    }

    /// Resolves `id`'s stream in the background unless it's already ready or under way.
    /// When `logged_in` is true, uses authenticated `yt-dlp` so YouTube Premium 256 kbps is preserved.
    pub fn want(&self, s: &Settings, id: &str, logged_in: bool) {
        {
            let mut sh = lock(&self.state);
            let t = now();
            sh.ready.retain(|_, r| r.valid_until > t);
            let have = sh.ready.get(id).is_some_and(|r| r.quality == s.quality && (!logged_in || r.premium));
            if have || sh.active_ytdlp >= MAX_YTDLP || !sh.pending.insert(id.to_string()) {
                return;
            }
            sh.active_ytdlp += 1;
        }
        let (state, saver, tx, waker, id, s) = (
            self.state.clone(),
            self.saver.clone(),
            self.tx.clone(),
            self.waker.clone(),
            id.to_string(),
            s.clone(),
        );
        std::thread::spawn(move || {
            let _guard = ActiveGuard { state: state.clone(), id: id.clone(), is_ytdlp: true };
            let got = if logged_in {
                resolve(&s, &id, true).map(|(u, ua)| (u, None, ua, true, None))
            } else if !valid_proxy(s.proxy.trim()) {
                crate::audio::yt_player_direct(&id, s.quality)
                    .map(|d| (d.audio_url, d.video_url, d.user_agent, false, d.loudness_db))
                    .or_else(|| resolve(&s, &id, false).map(|(u, ua)| (u, None, ua, false, None)))
            } else {
                resolve(&s, &id, false).map(|(u, ua)| (u, None, ua, false, None))
            };
            let snap = if let Some((url, video_url, user_agent, premium, loudness_db)) = got {
                let mut sh = lock(&state);
                let valid_until = valid_until(&url, now());
                let prev_video = sh.ready.get(&id).and_then(|r| r.video_url.clone());
                let prev_loudness = sh.ready.get(&id).and_then(|r| r.loudness_db);
                sh.insert_ready(
                    id.clone(),
                    Ready {
                        url,
                        video_url: video_url.or(prev_video),
                        user_agent,
                        valid_until,
                        quality: s.quality,
                        premium,
                        loudness_db: loudness_db.or(prev_loudness),
                    },
                );
                Some(sh.ready.clone())
            } else {
                None
            };
            if let Some(snap) = snap {
                saver.send(snap).ok();
                tx.send(crate::Msg::StreamReady(id)).ok();
                waker.wake();
            }
        });
    }

    /// Fast speculative prefetch (hover-dwell or track-0 preview) via in-process InnerTube.
    /// Never downgrades an existing valid/Premium cache entry.
    pub fn want_fast(&self, s: &Settings, id: &str) {
        if valid_proxy(s.proxy.trim()) {
            return;
        }
        {
            let mut sh = lock(&self.state);
            let t = now();
            if sh.ready.get(id).is_some_and(|r| r.valid_until > t && r.quality == s.quality)
                || sh.active_direct >= MAX_DIRECT
                || !sh.pending.insert(id.to_string())
            {
                return;
            }
            sh.active_direct += 1;
        }
        let (state, saver, id, quality) = (self.state.clone(), self.saver.clone(), id.to_string(), s.quality);
        std::thread::spawn(move || {
            let _guard = ActiveGuard { state: state.clone(), id: id.clone(), is_ytdlp: false };
            if let Some(d) = crate::audio::yt_player_direct(&id, quality) {
                let mut sh = lock(&state);
                if !sh.ready.get(&id).is_some_and(|r| r.valid_until > now() && r.quality == quality) {
                    let valid_until = valid_until(&d.audio_url, now());
                    sh.insert_ready(
                        id,
                        Ready {
                            url: d.audio_url,
                            video_url: d.video_url,
                            user_agent: d.user_agent,
                            valid_until,
                            quality,
                            premium: false,
                            loudness_db: d.loudness_db,
                        },
                    );
                    let snap = sh.ready.clone();
                    drop(sh);
                    saver.send(snap).ok();
                }
            }
        });
    }
}

/// yt-dlp for one song: the audio stream link and the User-Agent it must be fetched with.
fn resolve(s: &Settings, id: &str, with_cookies: bool) -> Option<(String, String)> {
    let mut cmd = crate::settings::command(crate::settings::ytdlp());
    let extractor_args = if with_cookies { crate::audio::YTDL_EXTRACTOR_ARGS } else { crate::audio::YTDL_ANON_EXTRACTOR_ARGS };
    cmd.args(["--ignore-config", "--no-warnings", "--quiet", "--no-playlist", "-f", crate::audio::ytdl_format(s.quality)]);
    cmd.args(["--extractor-args", extractor_args]);
    cmd.args(["-O", "%(url)s", "-O", "%(http_headers.User-Agent)s"]);
    if with_cookies && ytdlp_cookie_file().exists() {
        cmd.arg("--cookies").arg(ytdlp_cookie_file());
    }
    if valid_proxy(s.proxy.trim()) {
        cmd.args(["--proxy", s.proxy.trim()]);
    }
    cmd.arg(format!("https://music.youtube.com/watch?v={id}"));
    let out = cmd.stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let url = lines.next()?.trim().to_string();
    let ua = lines.next().unwrap_or("").trim();
    let ua = if ua == "NA" { "" } else { ua };
    url.starts_with("https://").then(|| (url, ua.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_lifetime() {
        assert_eq!(valid_until("https://x/videoplayback?a=1&expire=1000000&b=2", 5), 1000000 - MARGIN);
        assert_eq!(valid_until("https://x/no-expiry", 100), 100 + FALLBACK_LIFE);
    }

    #[test]
    fn swapped_is_bounded() {
        let mut sh = Shared::new(HashMap::new(), Quality::High, false);
        for i in 0..80 {
            sh.insert_swapped(format!("https://rr/{i}"), format!("https://music.youtube.com/watch?v=id{i}"), format!("id{i}"));
        }
        assert_eq!(sh.swapped.len(), MAX_SWAPPED);
        assert!(!sh.swapped.contains_key("https://rr/0"));
        assert!(sh.swapped.contains_key("https://rr/79"));
    }
}
