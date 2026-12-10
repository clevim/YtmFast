//! SponsorBlock segment lookup so non-music intros/outros/skits can be skipped automatically.

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub category: String,
    pub uuid: String,
}

pub fn parse_segments(body: &[u8]) -> Vec<Segment> {
    let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let mut out: Vec<Segment> = items
        .into_iter()
        .filter_map(|v| {
            let seg = v["segment"].as_array()?;
            let start = seg.first()?.as_f64()?;
            let end = seg.get(1)?.as_f64()?;
            if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start + 0.5 {
                return None;
            }
            let category = v["category"].as_str().unwrap_or("sponsor").to_string();
            let uuid = v["UUID"].as_str().unwrap_or_default().to_string();
            Some(Segment { start, end, category, uuid })
        })
        .collect();
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

/// Queries SponsorBlock's public API for non-music segments on `video_id`.
pub fn fetch(video_id: &str) -> Vec<Segment> {
    if video_id.is_empty() || !video_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Vec::new();
    }
    let url = format!(
        "https://sponsor.ajay.app/api/skipSegments?videoID={video_id}&categories=%5B%22music_offtopic%22,%22sponsor%22,%22intro%22,%22outro%22%5D"
    );
    let req = ehttp::Request::get(url);
    let Ok(resp) = ehttp::fetch_blocking(&req) else {
        return Vec::new();
    };
    if !resp.ok {
        return Vec::new();
    }
    parse_segments(&resp.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_sorts_valid_segments() {
        let json = br#"[
            {"segment":[42.5,58.0],"UUID":"u2","category":"music_offtopic"},
            {"segment":[0.0,0.2],"UUID":"tiny","category":"intro"},
            {"segment":[3.0,12.5],"UUID":"u1","category":"intro"}
        ]"#;
        let segs = parse_segments(json);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].uuid, "u1");
        assert_eq!(segs[0].start, 3.0);
        assert_eq!(segs[1].uuid, "u2");
        assert_eq!(segs[1].end, 58.0);
    }
}
