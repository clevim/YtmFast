//! Reads a playlist from the raw `browse` page. rustypipe 0.11 can't parse the page YouTube Music
//! now serves for many saved playlists (the header moved into `musicEditablePlaylistDetailHeaderRenderer`),
//! so `music_playlist` fails with "no contents" / "items from different albums". Fallback only.

use rustypipe::client::{ClientType, RustyPipeQuery};
use rustypipe::error::Error;
use rustypipe::model::{Thumbnail, TrackItem};
use serde_json::{Value, json};

pub struct Head {
    pub name: String,
    pub cover: Vec<Thumbnail>,
}

/// Streams the playlist: `on_page(head, tracks)` gets the header with the first page only;
/// return false to stop. Stops after `max` tracks.
pub async fn load(q: &RustyPipeQuery, id: &str, max: usize, mut on_page: impl FnMut(Option<Head>, Vec<TrackItem>) -> bool) -> Result<(), Error> {
    let raw = q.raw(ClientType::DesktopMusic, "browse", &json!({ "browseId": format!("VL{id}") })).await?;
    let page: Value = serde_json::from_str(&raw).unwrap_or_default();
    // Only the playlist's own shelf: the page's other continuation tokens belong to "related".
    let shelf = find(&page, "musicPlaylistShelfRenderer").ok_or_else(|| no_content(id))?;
    let mut tracks = vec![];
    let mut token = None;
    collect(shelf, &mut tracks, &mut token);
    let name = find(&page, "musicResponsiveHeaderRenderer")
        .and_then(|h| h.get("title"))
        .map(runs)
        .filter(|s| !s.is_empty())
        .or_else(|| page["microformat"]["microformatDataRenderer"]["title"].as_str().map(String::from))
        .unwrap_or_default();
    let cover = find(&page, "musicResponsiveHeaderRenderer").map(|h| thumbs(&h["thumbnail"])).unwrap_or_default();
    let mut seen = tracks.len();
    if !on_page(Some(Head { name, cover }), tracks) {
        return Ok(());
    }
    while seen < max {
        let Some(t) = token.take() else { break };
        let raw = q.raw(ClientType::DesktopMusic, "browse", &json!({ "continuation": t })).await?;
        let page: Value = serde_json::from_str(&raw).unwrap_or_default();
        let mut tracks = vec![];
        collect(&page, &mut tracks, &mut token);
        if tracks.is_empty() {
            break;
        }
        seen += tracks.len();
        if !on_page(None, tracks) {
            break;
        }
    }
    Ok(())
}

fn no_content(id: &str) -> Error {
    Error::Extraction(rustypipe::error::ExtractionError::NotFound { id: id.into(), msg: "no playlist shelf".into() })
}

fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).or_else(|| m.values().find_map(|x| find(x, key))),
        Value::Array(a) => a.iter().find_map(|x| find(x, key)),
        _ => None,
    }
}

fn runs(v: &Value) -> String {
    v["runs"].as_array().map(|r| r.iter().filter_map(|x| x["text"].as_str()).collect()).unwrap_or_default()
}

fn thumbs(v: &Value) -> Vec<Thumbnail> {
    find(v, "thumbnails").and_then(|t| serde_json::from_value(t.clone()).ok()).unwrap_or_default()
}

/// Every track row under `v` in order, plus the first continuation token.
fn collect(v: &Value, out: &mut Vec<TrackItem>, token: &mut Option<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                match k.as_str() {
                    "musicResponsiveListItemRenderer" => out.extend(track(x)),
                    "continuationCommand" => {
                        if let Some(t) = x["token"].as_str() {
                            token.get_or_insert_with(|| t.into());
                        }
                    }
                    "nextContinuationData" => {
                        if let Some(t) = x["continuation"].as_str() {
                            token.get_or_insert_with(|| t.into());
                        }
                    }
                    _ => collect(x, out, token),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect(x, out, token)),
        _ => {}
    }
}

fn track(r: &Value) -> Option<TrackItem> {
    let id = r["playlistItemData"]["videoId"].as_str()?;
    let col = |i: usize| &r["flexColumns"][i]["musicResponsiveListItemFlexColumnRenderer"]["text"];
    let name = runs(col(0));
    let artist_runs = col(1)["runs"].as_array().cloned().unwrap_or_default();
    let mut artists: Vec<Value> = artist_runs
        .iter()
        .filter_map(|x| {
            let ep = x["navigationEndpoint"]["browseEndpoint"].as_object()?;
            let page = ep.get("browseEndpointContextSupportedConfigs")?["browseEndpointContextMusicConfig"]["pageType"].as_str()?;
            matches!(page, "MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_USER_CHANNEL").then(|| json!({ "id": ep["browseId"], "name": x["text"] }))
        })
        .collect();
    if artists.is_empty() {
        let text = runs(col(1));
        if !text.is_empty() {
            artists.push(json!({ "id": null, "name": text }));
        }
    }
    let artist_id = artists.first().and_then(|a| a["id"].as_str()).map(String::from);
    let album = col(2)["runs"][0]["navigationEndpoint"]["browseEndpoint"]["browseId"]
        .as_str()
        .map(|aid| json!({ "id": aid, "name": runs(col(2)) }));
    let video = find(&col(0)["runs"], "musicVideoType").and_then(Value::as_str).is_some_and(|t| t != "MUSIC_VIDEO_TYPE_ATV");
    serde_json::from_value(json!({
        "id": id,
        "name": name,
        "duration": duration(&r["fixedColumns"][0]["musicResponsiveListItemFixedColumnRenderer"]["text"]),
        "cover": thumbs(&r["thumbnail"]),
        "artists": artists,
        "artist_id": artist_id,
        "album": album,
        "view_count": null,
        "track_type": if video { "video" } else { "track" },
        "track_nr": null,
        "by_va": false,
    }))
    .ok()
}

/// "3:12" / "1:02:03" in seconds.
fn duration(v: &Value) -> Option<u32> {
    runs(v).split(':').try_fold(0u32, |acc, p| Some(acc * 60 + p.trim().parse::<u32>().ok()?))
}
