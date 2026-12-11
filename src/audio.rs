//! Maps settings onto mpv properties. mpv/ffmpeg do the actual DSP.

use std::sync::atomic::{AtomicU64, Ordering};

use libmpv2::Mpv;
use serde_json::{Value, json};

use crate::settings::{EQ_FREQS, NormalizeMode, Quality, Repeat, Settings, cookie_file, data_dir, valid_proxy, write_private, ytdlp_cookie_file};

pub fn ytdl_format(q: Quality) -> &'static str {
    match q {
        Quality::High => "bestaudio/best",
        Quality::Normal => "bestaudio[abr<=130]/bestaudio/best",
        Quality::Low => "worstaudio/bestaudio[abr<=70]/best",
    }
}

/// Loudness compensation at full strength (volume 10% and below), per band: the ear loses bass and
/// treble at low levels (equal-loudness contours), so they come back as the volume goes down.
const LOUDNESS_DB: [f32; 10] = [9.0, 5.0, 2.0, 0.5, 0.0, 0.0, 1.0, 3.0, 3.5, 4.0];

/// How much loudness compensation applies at `volume` (0..100): none from 70% up.
pub fn loudness_amount(volume: f64) -> f32 {
    ((70.0 - volume) / 60.0).clamp(0.0, 1.0) as f32
}

/// mpv label of the equalizer's filter graph, for live `af-command` updates.
pub const EQ_LABEL: &str = "ytmeq";

/// The equalizer as (level in dB, firequalizer points), or None when it's off or flat.
pub fn eq_curve(s: &Settings, volume: f64) -> Option<(f32, String)> {
    if !s.eq_on {
        return None;
    }
    let k = if s.eq_loudness { loudness_amount(volume) } else { 0.0 };
    let bands: Vec<f32> = s.eq_bands_db.iter().zip(LOUDNESS_DB).map(|(g, l)| g + l * k).collect();
    // Loudness on keeps the filter in place even when flat, so volume changes only update it.
    if !s.eq_loudness && s.eq_preamp_db == 0.0 && bands.iter().all(|g| *g == 0.0) {
        return None;
    }
    // Headroom: the biggest boost comes off the level first, so boosted bands never clip and no
    // limiter has to squash the music.
    let gain = s.eq_preamp_db - bands.iter().cloned().fold(0.0, f32::max);
    let points: Vec<String> = EQ_FREQS.iter().zip(&bands).map(|(hz, g)| format!("entry({hz},{g:.1})")).collect();
    Some((gain, points.join(";")))
}

/// The `af` chain: equalizer, balance and loudness normalisation.
pub fn af_chain(s: &Settings, volume: f64) -> String {
    let mut f: Vec<String> = vec![];
    if let Some((gain, points)) = eq_curve(s, volume) {
        f.push(format!("volume={gain:.1}dB"));
        // One smooth curve through the ten points (linear-phase FIR). Separate peaking filters per
        // band overlap, and the close 12k/14k/16k bands stacked into a much deeper cut than set.
        f.push(format!("firequalizer=gain_entry='{points}'"));
        // Only a positive preamp with flat bands can still go over full scale.
        if gain > 0.0 {
            f.push("alimiter=limit=0.98:attack=5:release=200:level=disabled".into());
        }
    }
    if s.balance.abs() > 0.01 {
        f.push(format!("stereotools=balance_out={:.2}", s.balance));
    }
    if s.normalize_mode == NormalizeMode::Dynamic {
        f.push("dynaudnorm=f=250:g=15".into());
    }
    if f.is_empty() { String::new() } else { format!("@{EQ_LABEL}:lavfi=[{}]", f.join(",")) }
}

/// Follows the volume with the loudness curve without rebuilding the chain (no dropout).
/// `sent` remembers what the filter has; returns false when the chain needs a rebuild instead.
pub fn update_eq(mpv: &Mpv, s: &Settings, volume: f64, sent: &mut String) -> bool {
    let Some((gain, points)) = eq_curve(s, volume) else { return true };
    let lim = gain > 0.0;
    if !sent.is_empty() && sent.starts_with("true|") != lim {
        return false;
    }
    let key = format!("{lim}|{gain:.1}|{points}");
    if *sent == key {
        return true;
    }
    // The last argument names the filter inside the graph: mpv's default ("all") fails as soon as
    // one filter doesn't know the command.
    let ok = mpv.command("af-command", &[EQ_LABEL, "gain_entry", &points, "firequalizer"]).is_ok()
        && mpv.command("af-command", &[EQ_LABEL, "volume", &format!("{gain:.1}dB"), "volume"]).is_ok();
    if ok {
        *sent = key;
    }
    ok
}

/// `web_music,android` clients (`android` alone fails now and then): the default one's audio-only URLs answer 403 without a PO token. Skips HLS/DASH.
/// (`player_skip=webpage,configs` breaks yt-dlp 2026.12: "new_player_ytcfg".)
pub const YTDL_EXTRACTOR_ARGS: &str = "youtube:player_client=web_music,android;skip=hls,dash,translated_subs";
/// Anonymous-only extractor args: skips `initial_data` too for maximum speed on public streams.
pub const YTDL_ANON_EXTRACTOR_ARGS: &str = "youtube:player_client=web_music,android;skip=hls,dash,translated_subs";

pub struct DirectStreams {
    pub audio_url: String,
    pub video_url: Option<String>,
    pub user_agent: String,
    pub loudness_db: Option<f32>,
}

/// Safe `volume-gain` offset derived from YouTube's `loudnessDb` metadata.
pub fn loudness_gain_db(loudness_db: Option<f32>, mode: NormalizeMode) -> f64 {
    if mode != NormalizeMode::LoudnessDb {
        return 0.0;
    }
    match loudness_db {
        Some(db) if db.is_finite() => (-f64::from(db)).clamp(-12.0, 6.0),
        _ => 0.0,
    }
}

/// Fetches only `loudnessDb` when the direct stream cache doesn't already have it (e.g. Premium/yt-dlp tracks).
pub fn fetch_loudness_db(id: &str) -> Option<f32> {
    yt_player_direct(id, Quality::High).and_then(|d| d.loudness_db)
}

const VISIONOS_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

fn parse_player_streams(v: &Value, quality: Quality, ua: &str) -> Option<DirectStreams> {
    if v["playabilityStatus"]["status"].as_str() != Some("OK") {
        return None;
    }
    let formats = v["streamingData"]["adaptiveFormats"].as_array()?;
    let mut audios: Vec<(u64, bool, &str)> = vec![];
    let mut videos: Vec<(u64, u64, &str)> = vec![];
    for f in formats {
        let Some(mime) = f["mimeType"].as_str() else { continue };
        let Some(url) = f["url"].as_str().filter(|u| u.starts_with("https://")) else { continue };
        let bitrate = f["bitrate"].as_u64().unwrap_or(0);
        if mime.starts_with("audio/") {
            audios.push((bitrate, mime.contains("opus"), url));
        } else if mime.starts_with("video/") && !mime.contains("av01") {
            let h = f["height"].as_u64().unwrap_or(9999);
            if h <= 720 {
                videos.push((h, bitrate, url));
            }
        }
    }
    let audio_url = match quality {
        Quality::High => audios.iter().max_by_key(|(b, opus, _)| (*b, *opus)),
        Quality::Normal => audios
            .iter()
            .filter(|(b, _, _)| *b <= 135_000)
            .max_by_key(|(b, opus, _)| (*b, *opus))
            .or_else(|| audios.iter().min_by_key(|(b, opus, _)| (*b, std::cmp::Reverse(*opus)))),
        Quality::Low => audios
            .iter()
            .filter(|(b, _, _)| *b <= 75_000)
            .min_by_key(|(b, opus, _)| (*b, std::cmp::Reverse(*opus)))
            .or_else(|| audios.iter().min_by_key(|(b, opus, _)| (*b, std::cmp::Reverse(*opus)))),
    }?
    .2
    .to_string();
    let video_url = videos.iter().max_by_key(|(h, b, _)| (*h, *b)).map(|(_, _, u)| (*u).to_string());
    let loudness_db = v["playerConfig"]["audioConfig"]["loudnessDb"].as_f64().filter(|x| x.is_finite()).map(|x| x as f32);
    Some(DirectStreams { audio_url, video_url, user_agent: ua.to_string(), loudness_db })
}

/// Fast in-process InnerTube `/youtubei/v1/player` lookup (~100-250 ms, no subprocess).
/// Returns direct HTTPS audio and optional 720p non-AV1 video URLs for public tracks.
pub fn yt_player_direct(id: &str, quality: Quality) -> Option<DirectStreams> {
    let body = json!({
        "context": {
            "client": {
                "clientName": "VISIONOS",
                "clientVersion": "1.02",
                "deviceMake": "Apple",
                "deviceModel": "RealityDevice17,1",
                "userAgent": VISIONOS_UA,
                "osName": "visionOS",
                "osVersion": "26.5.23O471",
                "hl": "en",
            }
        },
        "videoId": id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    let mut req = ehttp::Request::post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false", serde_json::to_vec(&body).ok()?);
    req.headers = ehttp::Headers::new(&[
        ("Content-Type", "application/json"),
        ("User-Agent", VISIONOS_UA),
        ("X-YouTube-Client-Name", "101"),
        ("X-YouTube-Client-Version", "1.02"),
    ]);
    let resp = ehttp::fetch_blocking(&req).ok().filter(|r| r.ok)?;
    let v: Value = serde_json::from_slice(&resp.bytes).ok()?;
    parse_player_streams(&v, quality, VISIONOS_UA)
}

pub fn ytdl_raw_options(s: &Settings) -> String {
    // Anonymous: the saved login's cookies make yt-dlp fail ("Requested format is not available").
    let mut o = vec![
        "ignore-config=".into(),
        "no-write-subs=".into(),
        "no-write-auto-subs=".into(),
        // %N% = length-prefixed value: mpv splits this list on commas, and the value has some.
        format!("extractor-args=%{}%{YTDL_ANON_EXTRACTOR_ARGS}", YTDL_ANON_EXTRACTOR_ARGS.len()),
    ];
    if valid_proxy(s.proxy.trim()) {
        o.push(format!("proxy={}", s.proxy.trim()));
    }
    o.join(",")
}

/// Fresh atomic copy of the login for yt-dlp (it rewrites whatever jar it's given).
pub fn refresh_ytdlp_cookies() {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let copy = ytdlp_cookie_file();
    match std::fs::read(cookie_file()) {
        Ok(bytes) => {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = data_dir().join(format!(".cookies-ytdlp-{}-{n}.tmp", std::process::id()));
            if write_private(&tmp, &bytes).is_ok() {
                if std::fs::rename(&tmp, &copy).is_err() {
                    std::fs::remove_file(&tmp).ok();
                }
            } else {
                std::fs::remove_file(&tmp).ok();
            }
        }
        Err(_) => drop(std::fs::remove_file(&copy)),
    }
}

pub fn apply_ytdl(mpv: &Mpv, s: &Settings) {
    mpv.set_property("ytdl-format", ytdl_format(s.quality)).ok();
    mpv.set_property("ytdl-raw-options", ytdl_raw_options(s)).ok();
    mpv.set_property("http-proxy", if valid_proxy(s.proxy.trim()) { s.proxy.trim() } else { "" }).ok();
}

pub fn set_video_tuning(mpv: &Mpv, video_on: bool) {
    mpv.set_property("cache-secs", if video_on { "60" } else { "360" }).ok();
    mpv.set_property("demuxer-lavf-probesize", if video_on { "0" } else { "65536" }).ok();
    mpv.set_property("demuxer-lavf-analyzeduration", if video_on { "0" } else { "0.5" }).ok();
}

pub fn apply_playback(mpv: &Mpv, s: &Settings, video_on: bool) {
    mpv.set_property("gapless-audio", if s.gapless { "yes" } else { "weak" }).ok();
    mpv.set_property("demuxer-max-bytes", format!("{}MiB", s.buffer_mb.max(8))).ok();
    // Already-played audio kept for seeking back (mpv's default is 50 MiB); beyond it a seek refetches.
    mpv.set_property("demuxer-max-back-bytes", "8MiB").ok();
    set_video_tuning(mpv, video_on);
    mpv.set_property("loop-playlist", if s.repeat == Repeat::All { "inf" } else { "no" }).ok();
    mpv.set_property("loop-file", if s.repeat == Repeat::One { "inf" } else { "no" }).ok();
    mpv.set_property("speed", s.speed.clamp(0.5, 2.0).to_string()).ok();
}

pub fn apply_dsp(mpv: &Mpv, s: &Settings, volume: f64) {
    mpv.set_property("audio-device", s.audio_device.as_str()).ok();
    mpv.set_property("audio-channels", if s.mono { "mono" } else { "auto-safe" }).ok();
    mpv.set_property("af", af_chain(s, volume)).ok();
}

/// Shared mpv initializer for both the main player and the crossfade helper.
pub fn init_mpv(client_name: &str, volume: Option<f64>, video_capable: bool) -> libmpv2::Result<Mpv> {
    Mpv::with_initializer(|i| {
        i.set_property("vid", "no")?;
        if video_capable {
            i.set_property("vo", "libmpv")?;
            i.set_property("prefetch-playlist", "yes")?;
            i.set_property("hwdec", "auto-safe")?;
        } else {
            i.set_property("video", "no")?;
        }
        i.set_property("ytdl", "yes")?;
        // Debug aid: YTMFAST_MPV_LOG=/path writes mpv's verbose log there.
        if let Some(f) = std::env::var_os("YTMFAST_MPV_LOG") {
            i.set_property("log-file", f.to_string_lossy().to_string())?;
            i.set_property("msg-level", "all=v")?;
        }
        i.set_property("idle", "yes")?;
        i.set_property("audio-client-name", client_name)?;
        i.set_property("volume-max", 100.0)?;
        i.set_property("stream-lavf-o", "reconnect=1,reconnect_streamed=1,reconnect_delay_max=2,multiple_requests=1")?;
        i.set_property("cache-pause-wait", 0.3)?;
        i.set_property("audio-buffer", 0.1)?;
        i.set_property("hr-seek", "yes")?;
        i.set_property("demuxer-mkv-probe-start-time", "no")?;
        i.set_property("demuxer-lavf-probesize", 65536i64)?;
        i.set_property("demuxer-lavf-analyzeduration", 0.5)?;
        let ytdlp = crate::settings::ytdlp();
        if ytdlp.components().count() > 1 && !ytdlp.to_string_lossy().contains([',', '=']) {
            i.set_property("script-opts", format!("ytdl_hook-ytdl_path={}", ytdlp.display()))?;
        }
        // Built-in Lua scripts each run their own interpreter thread; only ytdl_hook is used.
        for (k, v) in [
            ("osc", "no"),
            ("load-stats-overlay", "no"),
            ("load-console", "no"),
            ("load-auto-profiles", "no"),
            ("load-select", "no"),
            ("load-positioning", "no"),
            ("load-commands", "no"),
            ("input-default-bindings", "no"),
            ("input-vo-keyboard", "no"),
        ] {
            i.set_property(k, v).ok();
        }
        if let Some(v) = volume {
            i.set_property("volume", v)?;
        }
        Ok(())
    })
}

/// Every audio setting onto mpv, rebuilding the filter chain (a brief dropout if it changed).
pub fn apply(mpv: &Mpv, s: &Settings) {
    apply_ytdl(mpv, s);
    apply_playback(mpv, s, false);
    let vol = mpv.get_property::<f64>("volume").unwrap_or(s.volume);
    apply_dsp(mpv, s, vol);
}

/// The video view adds only the picture to the song already playing; the audio stream keeps going
/// untouched. 720p, no AV1: light to download and to decode (in hardware where possible).
const VIDEO_ONLY: &str = "bestvideo[height<=?720][vcodec!^=av01]/best[height<=?720]";

fn ytdlp_video(s: &Settings, page_url: &str, cookies: bool, extractor_args: &str) -> Option<String> {
    let mut cmd = crate::settings::command(crate::settings::ytdlp());
    cmd.args(["--ignore-config", "--no-warnings", "--quiet", "--no-playlist", "-f", VIDEO_ONLY, "--extractor-args", extractor_args, "-g"]);
    if cookies && ytdlp_cookie_file().exists() {
        cmd.arg("--cookies").arg(ytdlp_cookie_file());
    }
    if valid_proxy(s.proxy.trim()) {
        cmd.args(["--proxy", s.proxy.trim()]);
    }
    let out = cmd.arg(page_url).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    let url = String::from_utf8_lossy(&out.stdout).lines().next()?.trim().to_string();
    url.starts_with("https://").then_some(url)
}

/// Direct URL of a track's video stream, using in-process InnerTube first, then yt-dlp. Blocking.
pub fn video_url(s: &Settings, page_url: &str) -> Option<String> {
    if !valid_proxy(s.proxy.trim())
        && let Some(crate::ipc::Link::Track(id)) = crate::ipc::parse_link(page_url)
        && let Some(u) = yt_player_direct(&id, s.quality).and_then(|d| d.video_url)
    {
        return Some(u);
    }
    ytdlp_video(s, page_url, false, YTDL_ANON_EXTRACTOR_ARGS).or_else(|| {
        ytdlp_cookie_file().exists().then(|| ytdlp_video(s, page_url, true, YTDL_EXTRACTOR_ARGS)).flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_chains() {
        let mut s = Settings::default();
        assert_eq!(af_chain(&s, 100.0), "");
        s.eq_on = true;
        s.eq_bands_db[0] = 3.0;
        s.eq_preamp_db = -2.0;
        s.normalize_mode = NormalizeMode::Dynamic;
        // Boost: headroom equal to it (plus the preamp), one curve, no limiter.
        let curve = |g0: &str| format!("firequalizer=gain_entry='entry(60,{g0});entry(170,0.0);entry(310,0.0);entry(600,0.0);entry(1000,0.0);entry(3000,0.0);entry(6000,0.0);entry(12000,0.0);entry(14000,0.0);entry(16000,0.0)'");
        assert_eq!(af_chain(&s, 100.0), format!("@ytmeq:lavfi=[volume=-5.0dB,{},dynaudnorm=f=250:g=15]", curve("3.0")));
        // Cuts only: level untouched, no limiter.
        s.eq_bands_db[0] = -3.0;
        s.eq_preamp_db = 0.0;
        s.normalize_mode = NormalizeMode::Off;
        assert_eq!(af_chain(&s, 100.0), format!("@ytmeq:lavfi=[volume=0.0dB,{}]", curve("-3.0")));
        // Positive preamp, flat bands: the limiter guards full scale.
        s.eq_bands_db[0] = 0.0;
        s.eq_preamp_db = 3.0;
        assert_eq!(af_chain(&s, 100.0), format!("@ytmeq:lavfi=[volume=3.0dB,{},alimiter=limit=0.98:attack=5:release=200:level=disabled]", curve("0.0")));
        // Loudness: nothing at 70%+, full bass/treble lift at 10%.
        s.eq_preamp_db = 0.0;
        s.eq_loudness = true;
        assert_eq!(loudness_amount(80.0), 0.0);
        assert_eq!(loudness_amount(10.0), 1.0);
        let (gain, points) = eq_curve(&s, 10.0).unwrap();
        assert_eq!(gain, -9.0);
        assert!(points.starts_with("entry(60,9.0);entry(170,5.0)"));
        assert_eq!(eq_curve(&s, 90.0).unwrap().0, 0.0);
    }

    #[test]
    fn parse_player_streams_selects_formats() {
        let ok = json!({
            "playabilityStatus": { "status": "OK" },
            "streamingData": {
                "adaptiveFormats": [
                    { "mimeType": "audio/webm; codecs=\"opus\"", "bitrate": 160000, "url": "https://rr.example/opus160" },
                    { "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "bitrate": 129000, "url": "https://rr.example/aac128" },
                    { "mimeType": "audio/webm; codecs=\"opus\"", "bitrate": 52000, "url": "https://rr.example/opus50" },
                    { "mimeType": "video/mp4; codecs=\"av01.0.05M.08\"", "height": 720, "bitrate": 1500000, "url": "https://rr.example/av1" },
                    { "mimeType": "video/mp4; codecs=\"avc1.64001f\"", "height": 720, "bitrate": 1200000, "url": "https://rr.example/h264_720" },
                    { "mimeType": "video/mp4; codecs=\"avc1.640028\"", "height": 1080, "bitrate": 2400000, "url": "https://rr.example/h264_1080" }
                ]
            }
        });
        let hi = parse_player_streams(&ok, Quality::High, "UA").unwrap();
        assert_eq!(hi.audio_url, "https://rr.example/opus160");
        assert_eq!(hi.video_url.as_deref(), Some("https://rr.example/h264_720"));
        let norm = parse_player_streams(&ok, Quality::Normal, "UA").unwrap();
        assert_eq!(norm.audio_url, "https://rr.example/aac128");
        let low = parse_player_streams(&ok, Quality::Low, "UA").unwrap();
        assert_eq!(low.audio_url, "https://rr.example/opus50");

        let unplayable = json!({ "playabilityStatus": { "status": "LOGIN_REQUIRED" }, "streamingData": ok["streamingData"] });
        assert!(parse_player_streams(&unplayable, Quality::High, "UA").is_none());

        let cipher_only = json!({
            "playabilityStatus": { "status": "OK" },
            "streamingData": { "adaptiveFormats": [{ "mimeType": "audio/webm; codecs=\"opus\"", "bitrate": 160000, "signatureCipher": "s=..." }] }
        });
        assert!(parse_player_streams(&cipher_only, Quality::High, "UA").is_none());
    }
}
