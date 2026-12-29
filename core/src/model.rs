//! What Apollo shows: videos, channels, a video's details and the streams to play.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Video {
    /// YouTube's 11-character video id.
    pub id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: String,
    /// Seconds; None for a live stream or when not known.
    pub duration: Option<u64>,
    pub views: Option<u64>,
    /// Upload date as YYYYMMDD, when known (a channel's RSS feed and a video's page say; yt-dlp's channel listing does not).
    pub published: Option<String>,
    /// The exact upload time (unix seconds), when known: a channel's RSS feed gives it, and the feed is newest-first by it.
    #[serde(default)]
    pub published_at: Option<u64>,
    pub thumbnail: Option<String>,
    #[serde(default)]
    pub live: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    /// The channel id (UC + 22 characters).
    pub id: String,
    pub name: String,
    pub avatar: Option<String>,
    pub followers: Option<u64>,
}

/// `a`, or the other's text where this one is empty.
fn text(a: String, other: &str) -> String {
    if a.is_empty() {
        other.into()
    } else {
        a
    }
}

impl Video {
    /// These facts, and what they lack from the other's.
    pub fn or(self, other: &Video) -> Video {
        Video {
            title: text(self.title, &other.title),
            channel: text(self.channel, &other.channel),
            channel_id: text(self.channel_id, &other.channel_id),
            duration: self.duration.or(other.duration),
            views: self.views.or(other.views),
            published: self.published.or_else(|| other.published.clone()),
            published_at: self.published_at.or(other.published_at),
            thumbnail: self.thumbnail.or_else(|| other.thumbnail.clone()),
            ..self
        }
    }
}

/// How wide the picture is that every video has (hqdefault: 480 x 360, black above and below).
const PLAIN_WIDTH: f32 = 480.0;

/// The address of a video's picture for a place `width` pixels wide: where the plain one would be enlarged, the sharp one (hq720:
/// 1280 x 720, about ten times the bytes). Not every video has that (`plain_picture`).
pub fn picture_for(url: &str, width: f32) -> std::borrow::Cow<'_, str> {
    match url.strip_suffix("/hqdefault.jpg") {
        Some(video) if width > PLAIN_WIDTH => format!("{video}/hq720.jpg").into(),
        _ => url.into(),
    }
}

/// What stands in for a sharp picture that is not there.
pub fn plain_picture(url: &str) -> Option<String> {
    url.strip_suffix("/hq720.jpg").map(|video| format!("{video}/hqdefault.jpg"))
}

impl Channel {
    /// These facts, and what they lack from the other's.
    pub fn or(self, other: &Channel) -> Channel {
        Channel {
            id: self.id,
            name: text(self.name, &other.name),
            avatar: self.avatar.or_else(|| other.avatar.clone()),
            followers: self.followers.or(other.followers),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    pub start: f64,
    pub title: String,
}

/// What to play: a picture stream and, when YouTube sends them apart (above 720p), a sound stream.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Streams {
    pub video: Option<String>,
    pub audio: Option<String>,
    pub height: Option<u32>,
    /// The User-Agent and Referer yt-dlp reports for these streams: YouTube issued them for that client, and a player that asks with
    /// other headers can be refused (403). Every yt-dlp front end passes them on (mpv does).
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub referer: Option<String>,
    /// yt-dlp's format names and sizes for the two streams, and the video's page: the player has yt-dlp fetch them (YouTube refuses
    /// other clients' requests for these addresses).
    #[serde(default)]
    pub video_format: Option<String>,
    #[serde(default)]
    pub audio_format: Option<String>,
    #[serde(default)]
    pub video_size: Option<u64>,
    #[serde(default)]
    pub audio_size: Option<u64>,
    #[serde(default)]
    pub page: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Details {
    pub video: Video,
    pub description: String,
    pub likes: Option<u64>,
    pub followers: Option<u64>,
    pub chapters: Vec<Chapter>,
    pub streams: Streams,
}

/// "12:05", "1:02:33", "LIVE".
pub fn duration_text(v: &Video) -> String {
    if v.live {
        return "LIVE".into();
    }
    match v.duration {
        Some(s) if s >= 3600 => format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
        Some(s) => format!("{}:{:02}", s / 60, s % 60),
        None => String::new(),
    }
}

/// "756K views", "4.3M", "1,204".
pub fn count_text(n: u64) -> String {
    match n {
        n if n >= 1_000_000_000 => format!("{:.1}B", n as f64 / 1e9).replace(".0B", "B"),
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
        n if n >= 10_000 => format!("{}K", n / 1000),
        n if n >= 1_000 => format!("{},{:03}", n / 1000, n % 1000),
        n => n.to_string(),
    }
}

/// A plain YouTube video id: 11 characters of letters, digits, `-` and `_`. Anything else is never passed on.
pub fn valid_video_id(id: &str) -> bool {
    id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// A channel id: `UC` and 22 characters of the same set.
pub fn valid_channel_id(id: &str) -> bool {
    id.len() == 24 && id.starts_with("UC") && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_place_gets_the_sharp_picture() {
        let plain = "https://i.ytimg.com/vi/3lJ5oT_JviI/hqdefault.jpg";
        assert_eq!(picture_for(plain, 330.0), plain, "a card in the grid");
        let sharp = picture_for(plain, 1100.0);
        assert_eq!(sharp, "https://i.ytimg.com/vi/3lJ5oT_JviI/hq720.jpg");
        assert_eq!(plain_picture(&sharp).as_deref(), Some(plain));
        // (what a video's own page gives is its widest already)
        for other in ["https://i.ytimg.com/vi/3lJ5oT_JviI/maxresdefault.jpg", "https://yt3.ggpht.com/a=s176"] {
            assert_eq!((picture_for(other, 1100.0).as_ref(), plain_picture(other)), (other, None));
        }
    }

    #[test]
    fn texts() {
        let mut v = Video { duration: Some(474), ..Default::default() };
        assert_eq!(duration_text(&v), "7:54");
        v.duration = Some(3753);
        assert_eq!(duration_text(&v), "1:02:33");
        v.live = true;
        assert_eq!(duration_text(&v), "LIVE");
        assert_eq!(count_text(756_582), "756K");
        assert_eq!(count_text(4_300_000), "4.3M");
        assert_eq!(count_text(2_000_000), "2M");
        assert_eq!(count_text(1_204), "1,204");
    }

    #[test]
    fn ids() {
        assert!(valid_video_id("3lJ5oT_JviI"));
        assert!(!valid_video_id("--exec=evil") && !valid_video_id("3lJ5oT_Jvi") && !valid_video_id("3lJ5oT JviI"));
        assert!(valid_channel_id("UC0vBXGSyV14uvJ4hECDOl0Q"));
        assert!(!valid_channel_id("UC0vBXGSyV14uvJ4hECDOl0") && !valid_channel_id("XX0vBXGSyV14uvJ4hECDOl0Q"));
    }
}
