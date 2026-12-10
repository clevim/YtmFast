//! ListenBrainz and Last.fm scrobbling with an owner-only persistent offline retry queue.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use rustypipe::model::TrackItem;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::settings::{Settings, make_private, read_json, scrobble_queue_path, write_json};

const MAX_QUEUED: usize = 200;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    ListenBrainz,
    LastFm,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct QueuedScrobble {
    pub service: Service,
    pub artist: String,
    pub track: String,
    pub album: Option<String>,
    pub duration: Option<u32>,
    pub timestamp: u64,
    pub track_url: String,
}

static QUEUE_LOCK: Mutex<()> = Mutex::new(());
static FLUSHING: AtomicBool = AtomicBool::new(false);

fn metadata_raw(artist: &str, track: &str, album: Option<&str>, duration: Option<u32>, track_url: &str) -> Value {
    let mut info = Map::new();
    info.insert("media_player".into(), json!("YtmFast"));
    info.insert("submission_client".into(), json!("YtmFast"));
    info.insert("submission_client_version".into(), json!(env!("CARGO_PKG_VERSION")));
    info.insert("music_service".into(), json!("music.youtube.com"));
    if !track_url.is_empty() {
        info.insert("origin_url".into(), json!(track_url));
    }
    if let Some(d) = duration {
        info.insert("duration_ms".into(), json!(u64::from(d) * 1000));
    }

    let mut meta = Map::new();
    meta.insert("artist_name".into(), json!(artist));
    meta.insert("track_name".into(), json!(track));
    if let Some(a) = album.filter(|s| !s.is_empty()) {
        meta.insert("release_name".into(), json!(a));
    }
    meta.insert("additional_info".into(), Value::Object(info));
    Value::Object(meta)
}

fn metadata(t: &TrackItem) -> Value {
    metadata_raw(&crate::ui::artists(t), &t.name, t.album.as_ref().map(|a| a.name.as_str()), t.duration, &crate::yt_url(t))
}

fn lb_post(token: &str, body: &Value) -> Result<(), ()> {
    let token = token.trim();
    if !crate::settings::valid_token(token) {
        return Ok(());
    }
    let Ok(bytes) = serde_json::to_vec(body) else { return Ok(()) };
    let mut req = ehttp::Request::post("https://api.listenbrainz.org/1/submit-listens", bytes);
    let auth = format!("Token {token}");
    req.headers = ehttp::Headers::new(&[("Content-Type", "application/json"), ("Authorization", &auth)]);
    ehttp::fetch_blocking(&req).ok().filter(|r| r.ok).map(|_| ()).ok_or(())
}

fn enqueue_failed(item: QueuedScrobble) {
    let _g = QUEUE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = scrobble_queue_path();
    let mut list: Vec<QueuedScrobble> = read_json(&path).unwrap_or_default();
    if list.len() >= MAX_QUEUED {
        let drop_n = list.len() - MAX_QUEUED + 1;
        list.drain(0..drop_n);
    }
    list.push(item);
    write_json(&path, &list);
    make_private(&path);
}

pub fn now_playing(s: &Settings, t: &TrackItem) {
    let token = s.listenbrainz_token.clone();
    let lb_ok = crate::settings::valid_token(token.trim());
    let lfm_ok = !s.lastfm_api_key.is_empty() && !s.lastfm_session_key.is_empty();
    if !lb_ok && !lfm_ok {
        return;
    }
    let artist = crate::ui::artists(t);
    let track = t.name.clone();
    let album = t.album.as_ref().map(|a| a.name.clone());
    let duration = t.duration;
    let body = json!({ "listen_type": "playing_now", "payload": [{ "track_metadata": metadata(t) }] });
    let s_clone = s.clone();
    std::thread::spawn(move || {
        if lb_ok {
            let _ = lb_post(&token, &body);
        }
        if lfm_ok {
            let _ = crate::lastfm::now_playing(&s_clone, &artist, &track, album.as_deref(), duration);
        }
    });
}

/// `at`: Unix seconds when the song started. Failed submissions are stored locally for retry.
pub fn listen(s: &Settings, t: &TrackItem, at: u64) {
    let token = s.listenbrainz_token.clone();
    let lb_ok = crate::settings::valid_token(token.trim());
    let lfm_ok = !s.lastfm_api_key.is_empty() && !s.lastfm_session_key.is_empty();
    if !lb_ok && !lfm_ok {
        return;
    }
    let artist = crate::ui::artists(t);
    let track = t.name.clone();
    let album = t.album.as_ref().map(|a| a.name.clone());
    let duration = t.duration;
    let track_url = crate::yt_url(t);
    let body = json!({ "listen_type": "single", "payload": [{ "listened_at": at, "track_metadata": metadata(t) }] });
    let s_clone = s.clone();
    std::thread::spawn(move || {
        if lb_ok && lb_post(&token, &body).is_err() {
            enqueue_failed(QueuedScrobble {
                service: Service::ListenBrainz,
                artist: artist.clone(),
                track: track.clone(),
                album: album.clone(),
                duration,
                timestamp: at,
                track_url: track_url.clone(),
            });
        }
        if lfm_ok && crate::lastfm::scrobble(&s_clone, &artist, &track, album.as_deref(), at, duration).is_err() {
            enqueue_failed(QueuedScrobble {
                service: Service::LastFm,
                artist,
                track,
                album,
                duration,
                timestamp: at,
                track_url,
            });
        }
    });
}

/// Flushes any previously offline-queued scrobbles once connectivity returns.
pub fn flush_queue(s: &Settings) {
    let lb_ok = crate::settings::valid_token(s.listenbrainz_token.trim());
    let lfm_ok = !s.lastfm_api_key.is_empty() && !s.lastfm_session_key.is_empty();
    if (!lb_ok && !lfm_ok) || !scrobble_queue_path().exists() {
        return;
    }
    if FLUSHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let s = s.clone();
    std::thread::spawn(move || {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                FLUSHING.store(false, Ordering::Release);
            }
        }
        let _reset = Reset;
        let _g = QUEUE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = scrobble_queue_path();
        let list: Vec<QueuedScrobble> = read_json(&path).unwrap_or_default();
        if list.is_empty() {
            return;
        }
        let mut remaining = Vec::new();
        for item in list {
            let keep = match item.service {
                Service::ListenBrainz => {
                    if !lb_ok {
                        true
                    } else {
                        let meta = metadata_raw(&item.artist, &item.track, item.album.as_deref(), item.duration, &item.track_url);
                        let body = json!({ "listen_type": "single", "payload": [{ "listened_at": item.timestamp, "track_metadata": meta }] });
                        lb_post(&s.listenbrainz_token, &body).is_err()
                    }
                }
                Service::LastFm => {
                    if !lfm_ok {
                        true
                    } else {
                        crate::lastfm::scrobble(&s, &item.artist, &item.track, item.album.as_deref(), item.timestamp, item.duration).is_err()
                    }
                }
            };
            if keep {
                remaining.push(item);
            }
        }
        if remaining.is_empty() {
            std::fs::remove_file(&path).ok();
        } else {
            write_json(&path, &remaining);
            make_private(&path);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omits_missing_optional_fields() {
        let bare: TrackItem = serde_json::from_value(json!({
            "id": "abc123",
            "name": "Track",
            "duration": null,
            "cover": [],
            "artists": [{ "id": null, "name": "Artist" }],
            "artist_id": null,
            "album": null,
            "view_count": null,
            "track_type": "video",
            "track_nr": null,
            "by_va": false
        }))
        .unwrap();
        let m = metadata(&bare);
        assert!(m.get("release_name").is_none());
        assert!(m["additional_info"].get("duration_ms").is_none());

        let full: TrackItem = serde_json::from_value(json!({
            "id": "abc123",
            "name": "Track",
            "duration": 180,
            "cover": [],
            "artists": [{ "id": null, "name": "Artist" }],
            "artist_id": null,
            "album": { "id": "MPREb_1", "name": "Album" },
            "view_count": null,
            "track_type": "track",
            "track_nr": 1,
            "by_va": false
        }))
        .unwrap();
        let m2 = metadata(&full);
        assert_eq!(m2["release_name"], "Album");
        assert_eq!(m2["additional_info"]["duration_ms"], 180_000);
    }
}
