//! Regular YouTube (www.youtube.com), beside YouTube Music: its InnerTube API as the
//! website's `WEB` client calls it. Videos come back as [`Track`]s marked `video`, so
//! the player, the queue and SponsorBlock take them as they take a music video.

use serde_json::{Value, json};

use crate::model::{Link, Thumb, Track};

/// The website's client version. YouTube takes an older one for a long while.
const VERSION: &str = "2.20261201.00.00";
/// Accepts YouTube's cookie consent, so anonymous requests get content, not a consent page.
const CONSENT: &str = "SOCS=CAISAiAD";

/// What a page of regular YouTube lists.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Feed {
    /// The account's recommendations (signed in: signed out, YouTube has none).
    Home,
    /// New videos from the channels the account subscribes to.
    Subscriptions,
    Search(String),
}

impl Feed {
    /// Whether only the signed-in account has it.
    pub fn personal(&self) -> bool {
        !matches!(self, Feed::Search(_))
    }
}

/// A page of videos found, and the token for the page after it.
#[derive(Debug, Default, PartialEq)]
pub struct Found {
    pub videos: Vec<Track>,
    pub more: Option<String>,
}

/// Videos for `query`, or the page after an earlier one by its `token`.
pub async fn search(http: &reqwest::Client, query: &str, token: Option<&str>, hl: &str, gl: &str) -> anyhow::Result<Found> {
    let mut body = json!({"context": {"client": {"clientName": "WEB", "clientVersion": VERSION, "hl": hl, "gl": gl}}});
    match token {
        Some(t) => body["continuation"] = t.into(),
        // Videos only: no channels, playlists or Shorts shelves.
        None => {
            body["query"] = query.into();
            body["params"] = "EgIQAQ%3D%3D".into();
        }
    }
    let resp: Value = http
        .post("https://www.youtube.com/youtubei/v1/search?prettyPrint=false")
        .header("Origin", "https://www.youtube.com")
        .header("Cookie", CONSENT)
        .header("X-YouTube-Client-Name", "1")
        .header("X-YouTube-Client-Version", VERSION)
        .timeout(std::time::Duration::from_secs(12))
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(found(&resp))
}

/// The account's Home or Subscriptions, or the page after an earlier one by its `token`.
pub async fn feed(api: &crate::ytmapi::Api, feed: &Feed, token: Option<&str>) -> anyhow::Result<Found> {
    let body = match (token, feed) {
        (Some(t), _) => json!({"continuation": t}),
        (None, Feed::Subscriptions) => json!({"browseId": "FEsubscriptions"}),
        (None, _) => json!({"browseId": "FEwhat_to_watch"}),
    };
    Ok(found(&api.call_youtube_signed_in("browse", body).await?))
}

/// The videos anywhere in a search answer (a first page or a continuation), in order.
fn found(resp: &Value) -> Found {
    let mut out = Found::default();
    walk(resp, &mut out);
    out
}

fn walk(v: &Value, out: &mut Found) {
    match v {
        Value::Object(o) => {
            if let Some(r) = o.get("videoRenderer") {
                out.videos.extend(video(r));
            } else if let Some(l) = o.get("lockupViewModel") {
                out.videos.extend(lockup(l));
            } else if let Some(t) = o.get("continuationItemRenderer").and_then(|c| c["continuationEndpoint"]["continuationCommand"]["token"].as_str()) {
                out.more = Some(t.to_owned());
            } else {
                o.values().for_each(|v| walk(v, out));
            }
        }
        Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
        _ => {}
    }
}

/// One found video. A live stream (no length) isn't one this app plays.
fn video(r: &Value) -> Option<Track> {
    let duration = clock(r["lengthText"]["simpleText"].as_str()?)?;
    let owner = &r["ownerText"]["runs"][0];
    let thumbs = r["thumbnail"]["thumbnails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Some(Thumb { url: t["url"].as_str()?.to_owned(), width: t["width"].as_u64()? as u32, height: t["height"].as_u64()? as u32 }))
        .collect();
    Some(Track {
        id: r["videoId"].as_str()?.to_owned(),
        title: r["title"]["runs"].as_array()?.iter().filter_map(|run| run["text"].as_str()).collect(),
        // The channel, by name only: its page isn't one YouTube Music has.
        artists: owner["text"].as_str().map(|name| Link { name: name.to_owned(), id: None }).into_iter().collect(),
        duration: Some(duration),
        thumbs,
        plays: r["viewCountText"]["simpleText"].as_str().and_then(count),
        video: true,
        youtube: true,
        ..Default::default()
    })
}

/// One video as feeds list them now (a "lockup"). Playlists, courses and live streams
/// (no length on the thumbnail) aren't videos to play.
fn lockup(l: &Value) -> Option<Track> {
    if l["contentType"] != "LOCKUP_CONTENT_TYPE_VIDEO" {
        return None;
    }
    let image = &l["contentImage"]["thumbnailViewModel"];
    let duration = image["overlays"]
        .as_array()?
        .iter()
        .flat_map(|o| o["thumbnailBottomOverlayViewModel"]["badges"].as_array().into_iter().flatten())
        .find_map(|b| clock(b["thumbnailBadgeViewModel"]["text"].as_str()?))?;
    let meta = &l["metadata"]["lockupMetadataViewModel"];
    let rows = &meta["metadata"]["contentMetadataViewModel"]["metadataRows"];
    let part = |row: usize| rows[row]["metadataParts"][0]["text"]["content"].as_str();
    let thumbs = image["image"]["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Some(Thumb { url: t["url"].as_str()?.to_owned(), width: t["width"].as_u64()? as u32, height: t["height"].as_u64()? as u32 }))
        .collect();
    Some(Track {
        id: l["contentId"].as_str()?.to_owned(),
        title: meta["title"]["content"].as_str()?.to_owned(),
        artists: part(0).map(|name| Link { name: name.to_owned(), id: None }).into_iter().collect(),
        duration: Some(duration),
        thumbs,
        plays: part(1).and_then(count),
        video: true,
        youtube: true,
        ..Default::default()
    })
}

/// "2:29" or "1:02:03" in seconds.
fn clock(s: &str) -> Option<u32> {
    s.split(':').try_fold(0u32, |secs, part| Some(secs.checked_mul(60)? + part.trim().parse::<u32>().ok()?))
}

/// "2,729,652 views" or "644K views" as a number.
fn count(s: &str) -> Option<u64> {
    let s = s.trim();
    let end = s.find(|c: char| !(c.is_ascii_digit() || matches!(c, ',' | '.'))).unwrap_or(s.len());
    let (number, rest) = s.split_at(end);
    let scale = match rest.chars().next() {
        Some('K') => 1e3,
        Some('M') => 1e6,
        Some('B') => 1e9,
        // Written out in full: its commas group thousands.
        _ => return number.replace([',', '.'], "").parse().ok(),
    };
    Some((number.replace(',', ".").parse::<f64>().ok()? * scale) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_and_counts() {
        assert_eq!(clock("2:29"), Some(149));
        assert_eq!(clock("1:02:03"), Some(3723));
        assert_eq!(clock("LIVE"), None);
        assert_eq!(count("2,729,652 views"), Some(2_729_652));
        assert_eq!(count("No views"), None);
        assert_eq!(count("644K views"), Some(644_000));
        assert_eq!(count("1.2M views"), Some(1_200_000));
    }

    #[test]
    fn a_feed_lists_lockups() {
        let lockup = |kind: &str, badge: &str| json!({"richItemRenderer": {"content": {"lockupViewModel": {
            "contentId": "meEXag1XCFw",
            "contentType": kind,
            "contentImage": {"thumbnailViewModel": {
                "image": {"sources": [{"url": "https://i.ytimg.com/vi/meEXag1XCFw/hq720.jpg", "width": 720, "height": 404}]},
                "overlays": [{"thumbnailBottomOverlayViewModel": {"badges": [{"thumbnailBadgeViewModel": {"text": badge}}]}}],
            }},
            "metadata": {"lockupMetadataViewModel": {
                "title": {"content": "Why Everyone's Switching to Rust"},
                "metadata": {"contentMetadataViewModel": {"metadataRows": [
                    {"metadataParts": [{"text": {"content": "ForrestKnight"}}]},
                    {"metadataParts": [{"text": {"content": "644K views"}}, {"text": {"content": "3 weeks ago"}}]},
                ]}},
            }},
        }}}});
        let resp = json!({"contents": [lockup("LOCKUP_CONTENT_TYPE_VIDEO", "14:44"), lockup("LOCKUP_CONTENT_TYPE_PLAYLIST", "12 videos"), lockup("LOCKUP_CONTENT_TYPE_VIDEO", "LIVE")]});
        let f = found(&resp);
        assert_eq!(f.videos.len(), 1);
        let v = &f.videos[0];
        assert_eq!((v.id.as_str(), v.duration, v.plays, v.artist_line().as_str()), ("meEXag1XCFw", Some(884), Some(644_000), "ForrestKnight"));
    }

    #[test]
    fn videos_and_the_next_page() {
        let resp = json!({"contents": {"sections": [
            {"itemSectionRenderer": {"contents": [
                {"videoRenderer": {
                    "videoId": "5C_HPTJg5ek",
                    "title": {"runs": [{"text": "Rust in 100 Seconds"}]},
                    "ownerText": {"runs": [{"text": "Fireship"}]},
                    "lengthText": {"simpleText": "2:29"},
                    "viewCountText": {"simpleText": "2,729,652 views"},
                    "thumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/vi/5C_HPTJg5ek/hq720.jpg", "width": 360, "height": 202}]},
                }},
                // Live: no length.
                {"videoRenderer": {"videoId": "live", "title": {"runs": [{"text": "Live"}]}}},
            ]}},
            {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "next"}}}},
        ]}});
        let f = found(&resp);
        assert_eq!(f.more.as_deref(), Some("next"));
        assert_eq!(f.videos.len(), 1);
        let v = &f.videos[0];
        assert_eq!((v.id.as_str(), v.title.as_str(), v.duration, v.plays, v.video), ("5C_HPTJg5ek", "Rust in 100 Seconds", Some(149), Some(2_729_652), true));
        assert_eq!(v.artist_line(), "Fireship");
        assert_eq!(v.thumbs[0].width, 360);
    }
}
