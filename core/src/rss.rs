//! The subscriptions feed's source: a channel's RSS (Atom) feed, the way NewPipe's "fast feed" reads it. One small request per
//! channel gives its latest 15 uploads with each one's exact publish time, title, picture and view count (no length).
//!
//! The feed asked for is the channel's long-form uploads playlist (`UULF` and the channel id without its `UC`): the same videos as
//! its Videos tab, so Shorts (`UUSH`) and live streams (`UULV`) stay out, as with yt-dlp's listing of that tab. Only
//! https://www.youtube.com/feeds/ is asked, with a checked channel id; nothing else goes anywhere.

use std::time::Duration;

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

use crate::model::{valid_channel_id, valid_video_id, Channel, Video};
use crate::{Error, Uploads};

/// A feed is about 50 KB; anything far larger is not one.
const MAX_FEED: u64 = 2_000_000;

pub struct Rss {
    agent: ureq::Agent,
}

impl Rss {
    /// Each request may take at most `timeout`; a channel whose feed does not answer in time falls back to its listing.
    pub fn new(timeout: Duration) -> Rss {
        Rss { agent: ureq::Agent::config_builder().timeout_global(Some(timeout)).https_only(true).build().into() }
    }
}

impl Default for Rss {
    fn default() -> Self {
        Rss::new(Duration::from_secs(8))
    }
}

/// The address of a channel's long-form uploads feed, or None for anything that is not a channel id.
pub fn feed_url(channel_id: &str) -> Option<String> {
    valid_channel_id(channel_id).then(|| format!("https://www.youtube.com/feeds/videos.xml?playlist_id=UULF{}", &channel_id[2..]))
}

impl Uploads for Rss {
    fn uploads(&self, channel_id: &str, limit: usize) -> Result<(Channel, Vec<Video>), Error> {
        let url = feed_url(channel_id).ok_or_else(|| Error::Failed(format!("not a channel id: {channel_id}")))?;
        let xml = self
            .agent
            .get(&url)
            .call()
            .and_then(|mut r| r.body_mut().with_config().limit(MAX_FEED).read_to_string())
            .map_err(|e| Error::Failed(format!("the channel's feed: {e}")))?;
        let (c, mut videos) = parse(&xml, channel_id)?;
        videos.truncate(limit);
        Ok((c, videos))
    }
}

/// A channel's feed: the channel (its name) and its videos, newest first. The feed must be the asked channel's.
pub fn parse(xml: &str, channel_id: &str) -> Result<(Channel, Vec<Video>), Error> {
    let bad = |e: &dyn std::fmt::Display| Error::Failed(format!("the channel's feed could not be read: {e}"));
    let mut r = Reader::from_str(xml);
    // where the reader is, by local names ("feed/entry/title"), and the text of the element it is in
    let mut path: Vec<String> = vec![];
    let mut text = String::new();
    let (mut name, mut feed_channel) = (String::new(), String::new());
    let mut videos = vec![];
    let mut v = Video::default();
    loop {
        match r.read_event().map_err(|e| bad(&e))? {
            Event::Start(e) => {
                path.push(local(&e));
                text.clear();
                if path == ["feed", "entry"] {
                    v = Video::default();
                }
                attributes(&e, &path, &mut v).map_err(|e| bad(&e))?;
            }
            Event::Empty(e) => {
                path.push(local(&e));
                attributes(&e, &path, &mut v).map_err(|e| bad(&e))?;
                path.pop();
            }
            Event::Text(t) => text.push_str(&t.decode().map_err(|e| bad(&e))?),
            Event::CData(t) => text.push_str(&t.decode().map_err(|e| bad(&e))?),
            // &quot; and the like come apart from the text around them
            Event::GeneralRef(e) => match e.resolve_char_ref().map_err(|e| bad(&e))? {
                Some(c) => text.push(c),
                None => text.push_str(quick_xml::escape::resolve_predefined_entity(&e.decode().map_err(|e| bad(&e))?).unwrap_or("")),
            },
            Event::End(_) => {
                let t = text.trim().to_string();
                match path.join("/").as_str() {
                    "feed/channelId" => feed_channel = t,
                    "feed/author/name" => name = t,
                    "feed/entry/videoId" => v.id = t,
                    "feed/entry/title" => v.title = t,
                    "feed/entry/published" => {
                        v.published_at = unix_time(&t);
                        v.published = v.published_at.and_then(|_| t.get(..10)).map(|d| d.replace('-', ""));
                    }
                    "feed/entry" if valid_video_id(&v.id) => videos.push(std::mem::take(&mut v)),
                    _ => {}
                }
                path.pop();
                text.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if feed_channel != channel_id {
        return Err(Error::Failed("the feed is not this channel's".into()));
    }
    for x in &mut videos {
        x.channel = name.clone();
        x.channel_id = channel_id.to_string();
        if x.thumbnail.is_none() {
            x.thumbnail = Some(format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", x.id));
        }
    }
    Ok((Channel { id: channel_id.to_string(), name, ..Default::default() }, videos))
}

fn local(e: &BytesStart) -> String {
    String::from_utf8_lossy(e.local_name().as_ref()).into_owned()
}

/// The picture (https only) and the view count, which the feed gives as attributes.
fn attributes(e: &BytesStart, path: &[String], v: &mut Video) -> Result<(), quick_xml::Error> {
    let value = |key: &str| -> Result<Option<String>, quick_xml::Error> {
        Ok(match e.try_get_attribute(key)? {
            Some(a) => Some(a.normalized_value(quick_xml::XmlVersion::Implicit1_0)?.into_owned()),
            None => None,
        })
    };
    if path == ["feed", "entry", "group", "thumbnail"] {
        v.thumbnail = value("url")?.filter(|u| u.starts_with("https://"));
    } else if path == ["feed", "entry", "group", "community", "statistics"] {
        v.views = value("views")?.and_then(|n| n.parse().ok());
    }
    Ok(())
}

/// An RFC 3339 time ("2026-12-05T17:00:20+00:00", "…Z", with or without a fraction) as unix seconds.
pub fn unix_time(t: &str) -> Option<u64> {
    let num = |from: usize, len: usize| -> Option<i64> {
        let s = t.get(from..from + len)?;
        s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse().ok())?
    };
    let b = t.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d, h, mi, s) = (num(0, 4)?, num(5, 2)?, num(8, 2)?, num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    // a fraction of a second, then the offset
    let rest = t[19..].strip_prefix('.').map(|f| f.trim_start_matches(|c: char| c.is_ascii_digit())).unwrap_or(&t[19..]);
    let offset = match rest.as_bytes() {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let o = num(t.len() - 5, 2)? * 3600 + num(t.len() - 2, 2)? * 60;
            if *sign == b'-' {
                -o
            } else {
                o
            }
        }
        _ => return None,
    };
    // days since 1970-01-01 in the proleptic Gregorian calendar (H. Hinnant's days_from_civil)
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + s - offset).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TECHQUICKIE: &str = "UC0vBXGSyV14uvJ4hECDOl0Q";

    #[test]
    fn a_real_feed() {
        let (c, v) = parse(include_str!("../testdata/rss-linustechtips.xml"), "UCXuqSBlHAE6Xw-yeJA0Tunw").unwrap();
        assert_eq!((c.id.as_str(), c.name.as_str(), v.len()), ("UCXuqSBlHAE6Xw-yeJA0Tunw", "Linus Tech Tips", 15));
        let first = &v[0];
        assert_eq!(first.id, "Pm09l-_p1eM");
        assert_eq!(first.title, "We Tested the 115\" TV Built for Millionaires", "&quot; inside the text, spaces around it kept");
        assert_eq!((first.published_at, first.published.as_deref()), (Some(1_796_490_020), Some("20261205")));
        assert_eq!(first.thumbnail.as_deref(), Some("https://i1.ytimg.com/vi/Pm09l-_p1eM/hqdefault.jpg"));
        assert!(first.views.is_some() && first.duration.is_none(), "views yes, length no");
        assert!(v.iter().all(|x| x.channel == "Linus Tech Tips" && x.channel_id == c.id && x.published_at.is_some()));
        assert!(v.windows(2).all(|w| w[0].published_at >= w[1].published_at), "newest first");
        let (_, t) = parse(include_str!("../testdata/rss-techquickie.xml"), TECHQUICKIE).unwrap();
        assert_eq!((t.len(), t[0].published_at), (15, Some(1_796_495_303)));
    }

    #[test]
    fn another_channels_feed_or_hostile_entries() {
        assert!(parse(include_str!("../testdata/rss-techquickie.xml"), "UCXuqSBlHAE6Xw-yeJA0Tunw").is_err());
        assert!(parse("<html>not a feed", TECHQUICKIE).is_err());
        let xml = format!(
            r#"<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015" xmlns:media="http://search.yahoo.com/mrss/" xmlns="http://www.w3.org/2005/Atom">
            <yt:channelId>{TECHQUICKIE}</yt:channelId><author><name>T &amp; Q</name></author>
            <entry><yt:videoId>--exec=boom</yt:videoId><title>hostile</title></entry>
            <entry><yt:videoId>3lJ5oT_JviI</yt:videoId><title>It&#39;s fine</title><published>yesterday</published>
              <media:group><media:thumbnail url="http://i.ytimg.com/x.jpg"/></media:group></entry></feed>"#
        );
        let (c, v) = parse(&xml, TECHQUICKIE).unwrap();
        assert_eq!((c.name.as_str(), v.len(), v[0].title.as_str()), ("T & Q", 1, "It's fine"));
        assert_eq!((v[0].published_at, v[0].published.as_deref()), (None, None), "a date that cannot be read is no date");
        assert_eq!(v[0].thumbnail.as_deref(), Some("https://i.ytimg.com/vi/3lJ5oT_JviI/hqdefault.jpg"), "https pictures only");
    }

    #[test]
    fn the_long_form_uploads_feed_only() {
        assert_eq!(
            feed_url(TECHQUICKIE).as_deref(),
            Some("https://www.youtube.com/feeds/videos.xml?playlist_id=UULF0vBXGSyV14uvJ4hECDOl0Q")
        );
        assert_eq!(feed_url("UC0vBXGSyV14uvJ4hECDOl0Q&x=1"), None);
        assert!(Rss::default().uploads("--exec", 15).is_err(), "a bad id never becomes a request");
    }

    #[test]
    fn times() {
        assert_eq!(unix_time("2026-12-05T17:00:20+00:00"), Some(1_796_490_020));
        assert_eq!(unix_time("2026-12-05T17:00:20Z"), Some(1_796_490_020));
        assert_eq!(unix_time("2026-12-05T17:00:20.123456Z"), Some(1_796_490_020));
        assert_eq!(unix_time("2000-02-29T12:00:00+02:30"), Some(951_816_600));
        assert_eq!(unix_time("1970-01-01T00:00:00-01:00"), Some(3600));
        assert_eq!(unix_time("2026-13-05T17:00:20+00:00"), None);
        assert_eq!(unix_time("2026-12-05T17:00:20"), None);
        assert_eq!(unix_time("2026-12-05T17:00:20+0000"), None);
        assert_eq!(unix_time("+026-12-05T17:00:20+00:00"), None);
    }
}
