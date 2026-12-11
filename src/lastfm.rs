//! Last.fm scrobbling & Desktop auth flow without extra dependencies.

use serde_json::Value;

use crate::settings::Settings;

const ENDPOINT: &str = "https://ws.audioscrobbler.com/2.0/";

/// Standard RFC 1321 MD5 implementation (~70 lines), needed only by Last.fm's `api_sig`.
pub fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (0x6745_2301u32, 0xefcd_ab89u32, 0x98ba_dcfeu32, 0x1032_5476u32);
    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            let b = &chunk[i * 4..i * 4 + 4];
            *w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = tmp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for word in [a0, b0, c0, d0] {
        for byte in word.to_le_bytes() {
            out += &format!("{byte:02x}");
        }
    }
    out
}

pub fn api_sig(params: &[(&str, &str)], secret: &str) -> String {
    let mut sorted: Vec<(&str, &str)> = params.iter().copied().filter(|(k, _)| *k != "format" && *k != "callback").collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let mut s = String::new();
    for (k, v) in sorted {
        s += k;
        s += v;
    }
    s += secret;
    md5_hex(s.as_bytes())
}

fn form_encode(params: &[(&str, &str)]) -> Vec<u8> {
    let mut out = String::new();
    for (i, (k, v)) in params.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        pct_encode(k, &mut out);
        out.push('=');
        pct_encode(v, &mut out);
    }
    out.into_bytes()
}

fn pct_encode(input: &str, out: &mut String) {
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
}

fn signed_post(params: &[(&str, &str)], secret: &str) -> Result<Value, String> {
    let sig = api_sig(params, secret);
    let mut body_params = params.to_vec();
    body_params.push(("api_sig", &sig));
    body_params.push(("format", "json"));
    let mut req = ehttp::Request::post(ENDPOINT, form_encode(&body_params));
    req.headers = ehttp::Headers::new(&[("Content-Type", "application/x-www-form-urlencoded")]);
    let resp = ehttp::fetch_blocking(&req).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_slice(&resp.bytes).map_err(|e| e.to_string())?;
    if let Some(err) = v["message"].as_str() {
        return Err(err.to_string());
    }
    if !resp.ok {
        return Err(format!("HTTP {}", resp.status));
    }
    Ok(v)
}

pub fn get_token(api_key: &str, api_secret: &str) -> Result<String, String> {
    let v = signed_post(&[("api_key", api_key.trim()), ("method", "auth.getToken")], api_secret.trim())?;
    v["token"].as_str().map(str::to_string).ok_or_else(|| "missing token".into())
}

pub fn auth_url(api_key: &str, token: &str) -> String {
    format!("https://www.last.fm/api/auth/?api_key={}&token={}", api_key.trim(), token.trim())
}

pub fn get_session(api_key: &str, api_secret: &str, token: &str) -> Result<(String, String), String> {
    let v = signed_post(
        &[("api_key", api_key.trim()), ("method", "auth.getSession"), ("token", token.trim())],
        api_secret.trim(),
    )?;
    let sk = v["session"]["key"].as_str().ok_or_else(|| "missing session key".to_string())?.to_string();
    let name = v["session"]["name"].as_str().unwrap_or_default().to_string();
    Ok((sk, name))
}

pub fn now_playing(s: &Settings, artist: &str, track: &str, album: Option<&str>, duration: Option<u32>) -> Result<(), String> {
    if s.lastfm_api_key.is_empty() || s.lastfm_api_secret.is_empty() || s.lastfm_session_key.is_empty() {
        return Ok(());
    }
    let dur_str = duration.map(|d| d.to_string());
    let mut p = vec![
        ("api_key", s.lastfm_api_key.as_str()),
        ("artist", artist),
        ("method", "track.updateNowPlaying"),
        ("sk", s.lastfm_session_key.as_str()),
        ("track", track),
    ];
    if let Some(a) = album.filter(|x| !x.is_empty()) {
        p.push(("album", a));
    }
    if let Some(d) = &dur_str {
        p.push(("duration", d.as_str()));
    }
    signed_post(&p, &s.lastfm_api_secret).map(|_| ())
}

pub fn scrobble(
    s: &Settings,
    artist: &str,
    track: &str,
    album: Option<&str>,
    timestamp: u64,
    duration: Option<u32>,
) -> Result<(), String> {
    if s.lastfm_api_key.is_empty() || s.lastfm_api_secret.is_empty() || s.lastfm_session_key.is_empty() {
        return Ok(());
    }
    let ts_str = timestamp.to_string();
    let dur_str = duration.map(|d| d.to_string());
    let mut p = vec![
        ("api_key", s.lastfm_api_key.as_str()),
        ("artist", artist),
        ("method", "track.scrobble"),
        ("sk", s.lastfm_session_key.as_str()),
        ("timestamp", ts_str.as_str()),
        ("track", track),
    ];
    if let Some(a) = album.filter(|x| !x.is_empty()) {
        p.push(("album", a));
    }
    if let Some(d) = &dur_str {
        p.push(("duration", d.as_str()));
    }
    signed_post(&p, &s.lastfm_api_secret).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(md5_hex(b"abcdefghijklmnopqrstuvwxyz"), "c3fcd3d76192e4007dfb496cca67e13b");
    }

    #[test]
    fn api_sig_sorts_keys_and_ignores_format() {
        let sig = api_sig(&[("track", "Hey"), ("format", "json"), ("artist", "Pixies")], "sec");
        assert_eq!(sig, md5_hex(b"artistPixiestrackHeysec"));
    }
}
