//! The desktop extractor: yt-dlp (https://github.com/yt-dlp/yt-dlp, public domain), run as a program with its JSON output. It is
//! the part that has to keep up with YouTube, and yt-dlp's people do that; Apollo only reads its answers. Ids are checked before they
//! go on a command line, and every URL Apollo builds starts with https://www.youtube.com, so nothing a page says becomes an option.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::model::{valid_channel_id, valid_video_id, Channel, Chapter, Details, Streams, Video};
use crate::{Error, Extractor};

pub struct YtDlp {
    pub program: String,
    pub timeout: Duration,
}

impl Default for YtDlp {
    fn default() -> Self {
        YtDlp { program: "yt-dlp".into(), timeout: Duration::from_secs(60) }
    }
}

impl YtDlp {
    pub fn available(&self) -> bool {
        Command::new(&self.program)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn json(&self, args: &[&str]) -> Result<Value, Error> {
        let mut child = Command::new(&self.program)
            .args(["--no-warnings", "--ignore-config", "-J"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| Error::Missing("yt-dlp isn't installed".into()))?;
        let start = Instant::now();
        // read the output while waiting, so a big answer does not fill the pipe and stall the program
        let mut out = child.stdout.take().ok_or_else(|| Error::Failed("yt-dlp didn't respond".into()))?;
        let mut err = child.stderr.take().ok_or_else(|| Error::Failed("yt-dlp didn't respond".into()))?;
        let reader = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = std::io::Read::read_to_end(&mut out, &mut s);
            s
        });
        let err_reader = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = std::io::Read::read_to_end(&mut err, &mut s);
            s
        });
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if start.elapsed() > self.timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Failed("yt-dlp took too long to respond".into()));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(Error::Failed(e.to_string())),
            }
        }
        let status = child.wait().map_err(|e| Error::Failed(e.to_string()))?;
        let stdout = reader.join().unwrap_or_default();
        let stderr = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).to_string();
        if !status.success() {
            let line = stderr.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("yt-dlp stopped with an error").trim();
            return Err(Error::Failed(line.trim_start_matches("ERROR:").trim().chars().take(300).collect()));
        }
        serde_json::from_slice(&stdout).map_err(|e| Error::Failed(format!("yt-dlp sent a response that can't be read ({e})")))
    }
}

/// The yt-dlp format choice for a picture of at most `height` lines: H.264 with AAC first (the 2080 Ti and most cards decode it
/// in hardware), then any codec, then a single file with both.
pub fn format_for(height: u32) -> String {
    format!("bv*[height<={height}][vcodec^=avc1]+ba[ext=m4a]/bv*[height<={height}]+ba/b[height<={height}]/b")
}

impl Extractor for YtDlp {
    fn search(&self, query: &str, limit: usize) -> Result<Vec<Video>, Error> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(vec![]);
        }
        // the search prefix means the argument never starts with '-'
        let arg = format!("ytsearch{}:{q}", limit.clamp(1, 60));
        let v = self.json(&["--flat-playlist", "--", &arg])?;
        Ok(parse_list(&v))
    }

    fn channel(&self, id: &str, limit: usize) -> Result<(Channel, Vec<Video>), Error> {
        if !valid_channel_id(id) {
            return Err(Error::Failed(format!("{id} isn't a YouTube channel ID")));
        }
        let url = format!("https://www.youtube.com/channel/{id}/videos");
        let end = limit.clamp(1, 100).to_string();
        // the listing says when each video came as "3 days ago": yt-dlp turns that into a time only when asked (APO-3), to the
        // unit the page gives, which is enough to place it in the feed (an undated video would go on top)
        let v = self.json(&["--flat-playlist", "--extractor-args", "youtubetab:approximate_date", "--playlist-end", &end, "--", &url])?;
        Ok(parse_channel(&v, id))
    }

    fn search_channels(&self, query: &str, limit: usize) -> Result<Vec<Channel>, Error> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(vec![]);
        }
        // YouTube's results page with its "Channels" filter; the query is percent-encoded, so it stays one argument of a URL
        let url = format!("https://www.youtube.com/results?search_query={}&sp=EgIQAg%253D%253D", encode(q));
        let end = limit.clamp(1, 20).to_string();
        let v = self.json(&["--flat-playlist", "--playlist-end", &end, "--", &url])?;
        Ok(crate::channels_first(q, parse_channel_results(&v)))
    }

    fn details(&self, id: &str, max_height: u32, audio_only: bool) -> Result<Details, Error> {
        if !valid_video_id(id) {
            return Err(Error::Failed(format!("{id} isn't a YouTube video ID")));
        }
        let url = format!("https://www.youtube.com/watch?v={id}");
        let fmt = if audio_only { "ba[ext=m4a]/ba".to_string() } else { format_for(max_height) };
        let v = self.json(&["--no-playlist", "-f", &fmt, "--", &url])?;
        Ok(parse_details(&v))
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn u(v: &Value, k: &str) -> Option<u64> {
    v.get(k).and_then(|x| x.as_u64().or_else(|| x.as_f64().map(|f| f as u64)))
}

/// The best thumbnail of an entry (the widest), or the standard one for its id.
fn thumbnail(v: &Value, id: &str) -> Option<String> {
    let best = v.get("thumbnails").and_then(Value::as_array).and_then(|t| {
        t.iter()
            .filter(|x| x.get("url").and_then(Value::as_str).is_some_and(|u| u.starts_with("https://")))
            .max_by_key(|x| u(x, "width").unwrap_or(0))
            .and_then(|x| x.get("url").and_then(Value::as_str).map(str::to_string))
    });
    best.or_else(|| valid_video_id(id).then(|| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")))
}

pub fn parse_video(e: &Value) -> Option<Video> {
    let id = s(e, "id");
    if !valid_video_id(&id) {
        return None; // a playlist or a channel among the results
    }
    Some(Video {
        title: s(e, "title"),
        channel: {
            let c = s(e, "channel");
            if c.is_empty() {
                s(e, "uploader")
            } else {
                c
            }
        },
        channel_id: s(e, "channel_id"),
        duration: u(e, "duration"),
        views: u(e, "view_count"),
        // a listing gives only the time (`timestamp`), a video's own page the day as well
        published: e.get("upload_date").and_then(Value::as_str).map(str::to_string).or_else(|| u(e, "timestamp").map(ymd)),
        published_at: u(e, "timestamp"),
        thumbnail: thumbnail(e, &id),
        live: matches!(e.get("live_status").and_then(Value::as_str), Some("is_live")),
        id,
    })
}

/// "20261205": the day (UTC) of a Unix time, as yt-dlp writes `upload_date` (H. Hinnant's civil_from_days).
pub(crate) fn ymd(t: u64) -> String {
    let z = (t / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}")
}

pub fn parse_list(v: &Value) -> Vec<Video> {
    v.get("entries").and_then(Value::as_array).map(|a| a.iter().filter_map(parse_video).collect()).unwrap_or_default()
}

/// A query as part of a URL: letters, digits and -._~ as they are, everything else as %XX (UTF-8).
pub fn encode(q: &str) -> String {
    q.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// A channel search's entries: each channel's id, name, picture (the largest square one, made https) and subscriber count.
pub fn parse_channel_results(v: &Value) -> Vec<Channel> {
    let Some(entries) = v.get("entries").and_then(Value::as_array) else { return vec![] };
    entries
        .iter()
        .filter_map(|e| {
            let id = s(e, "channel_id");
            let id = if id.is_empty() { s(e, "id") } else { id };
            if !valid_channel_id(&id) {
                return None;
            }
            let name = [s(e, "channel"), s(e, "title"), s(e, "uploader")].into_iter().find(|n| !n.is_empty())?;
            let avatar = e
                .get("thumbnails")
                .and_then(Value::as_array)
                .and_then(|t| t.iter().filter(|x| u(x, "width").is_some() && u(x, "width") == u(x, "height")).max_by_key(|x| u(x, "width")))
                .and_then(|x| x.get("url").and_then(Value::as_str))
                .map(|url| if let Some(rest) = url.strip_prefix("//") { format!("https://{rest}") } else { url.to_string() })
                .filter(|url| url.starts_with("https://"));
            Some(Channel { id, name, avatar, followers: u(e, "channel_follower_count") })
        })
        .collect()
}

pub fn parse_channel(v: &Value, id: &str) -> (Channel, Vec<Video>) {
    // the avatar is the square picture among the channel's thumbnails
    let avatar = v.get("thumbnails").and_then(Value::as_array).and_then(|t| {
        t.iter()
            .filter(|x| u(x, "width").is_some() && u(x, "width") == u(x, "height"))
            .max_by_key(|x| u(x, "width").unwrap_or(0))
            .and_then(|x| x.get("url").and_then(Value::as_str).map(str::to_string))
    });
    let name = {
        let c = s(v, "channel");
        if c.is_empty() {
            s(v, "uploader")
        } else {
            c
        }
    };
    let mut videos = parse_list(v);
    for vid in &mut videos {
        if vid.channel.is_empty() {
            vid.channel = name.clone();
        }
        if vid.channel_id.is_empty() {
            vid.channel_id = id.to_string();
        }
    }
    (Channel { id: id.to_string(), name, avatar, followers: u(v, "channel_follower_count") }, videos)
}

pub fn parse_details(v: &Value) -> Details {
    let video = parse_video(v).unwrap_or_default();
    let mut streams = Streams::default();
    // the headers the streams were issued with (the same for the picture and the sound)
    let header = |f: &Value, k: &str| {
        f.get("http_headers")
            .and_then(|h| h.get(k))
            .and_then(Value::as_str)
            .filter(|x| !x.is_empty() && !x.contains(['\n', '\r']))
            .map(str::to_string)
    };
    let first = v.get("requested_formats").and_then(Value::as_array).and_then(|a| a.first()).unwrap_or(v);
    streams.user_agent = header(first, "User-Agent");
    streams.referer = header(first, "Referer");
    streams.page = Some(s(v, "webpage_url")).filter(|p| p.starts_with("https://"));
    let id = |f: &Value| Some(s(f, "format_id")).filter(|x| !x.is_empty());
    let size = |f: &Value| u(f, "filesize").filter(|n| *n > 0);
    if let Some(parts) = v.get("requested_formats").and_then(Value::as_array) {
        for f in parts {
            let url = s(f, "url");
            if s(f, "vcodec") != "none" && !s(f, "vcodec").is_empty() {
                streams.video = Some(url);
                streams.height = u(f, "height").map(|h| h as u32);
                (streams.video_format, streams.video_size) = (id(f), size(f));
            } else {
                streams.audio = Some(url);
                (streams.audio_format, streams.audio_size) = (id(f), size(f));
            }
        }
    } else if !s(v, "url").is_empty() {
        // one file with both, or sound only
        if s(v, "vcodec") == "none" {
            streams.audio = Some(s(v, "url"));
            (streams.audio_format, streams.audio_size) = (id(v), size(v));
        } else {
            streams.video = Some(s(v, "url"));
            streams.height = u(v, "height").map(|h| h as u32);
            (streams.video_format, streams.video_size) = (id(v), size(v));
        }
    }
    let chapters = v
        .get("chapters")
        .and_then(Value::as_array)
        .map(|c| {
            c.iter().map(|x| Chapter { start: x.get("start_time").and_then(Value::as_f64).unwrap_or(0.0), title: s(x, "title") }).collect()
        })
        .unwrap_or_default();
    Details {
        video,
        description: s(v, "description"),
        likes: u(v, "like_count"),
        followers: u(v, "channel_follower_count"),
        chapters,
        streams,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_search_results_and_the_exact_name_first() {
        let v: Value = serde_json::from_str(r#"{"entries":[
            {"id":"UCeeFfhMcJa1kjtfZAGskOCA","title":"TechLinked","channel":"TechLinked","channel_id":"UCeeFfhMcJa1kjtfZAGskOCA",
             "channel_follower_count":1980000,"thumbnails":[{"url":"//yt3.ggpht.com/a=s88","width":88,"height":88},{"url":"//yt3.ggpht.com/a=s176","width":176,"height":176}]},
            {"id":"UC0vBXGSyV14uvJ4hECDOl0Q","title":"Techquickie","channel":"Techquickie","channel_id":"UC0vBXGSyV14uvJ4hECDOl0Q"},
            {"id":"--exec=boom","title":"hostile"},
            {"id":"3lJ5oT_JviI","title":"a video, not a channel"}]}"#).unwrap();
        let c = parse_channel_results(&v);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].avatar.as_deref(), Some("https://yt3.ggpht.com/a=s176"), "the largest square picture, over https");
        assert_eq!(c[0].followers, Some(1980000));
        let first = crate::channels_first("tech quickie", c);
        assert_eq!(first[0].name, "Techquickie");
        assert_eq!(encode("Linus Tech Tips & co/é"), "Linus%20Tech%20Tips%20%26%20co%2F%C3%A9");
    }

    #[test]
    fn search_results_keep_videos_only() {
        let v: Value = serde_json::from_str(r#"{"entries":[
            {"id":"3lJ5oT_JviI","title":"Why Gaming on Linux Suddenly Matters","channel":"Techquickie","channel_id":"UC0vBXGSyV14uvJ4hECDOl0Q",
             "duration":474,"view_count":756582,"thumbnails":[{"url":"https://i.ytimg.com/a.jpg","width":360},{"url":"https://i.ytimg.com/b.jpg","width":720}]},
            {"id":"PLxxxxxxxxxxxxxxxxxx","title":"a playlist"},
            {"id":"--exec=boom","title":"hostile"}]}"#).unwrap();
        let l = parse_list(&v);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].thumbnail.as_deref(), Some("https://i.ytimg.com/b.jpg"), "the widest picture");
        assert_eq!(l[0].views, Some(756582));
    }

    #[test]
    fn details_with_separate_picture_and_sound() {
        let v: Value = serde_json::from_str(r#"{"id":"3lJ5oT_JviI","title":"T","channel":"C","channel_id":"UC0vBXGSyV14uvJ4hECDOl0Q",
            "description":"About","like_count":25193,"upload_date":"20260514",
            "chapters":[{"start_time":0.0,"title":"Intro"},{"start_time":61.5,"title":"Part two"}],
            "requested_formats":[{"format_id":"137","vcodec":"avc1.640028","acodec":"none","height":1080,"url":"https://v","http_headers":{"User-Agent":"Mozilla/5.0 (TV)","Accept":"*/*"}},
                                 {"format_id":"140","vcodec":"none","acodec":"mp4a.40.2","url":"https://a"}]}"#).unwrap();
        let d = parse_details(&v);
        assert_eq!(
            (d.streams.video.as_deref(), d.streams.audio.as_deref(), d.streams.height),
            (Some("https://v"), Some("https://a"), Some(1080))
        );
        assert_eq!((d.streams.user_agent.as_deref(), d.streams.referer.as_deref()), (Some("Mozilla/5.0 (TV)"), None));
        assert_eq!((d.streams.video_format.as_deref(), d.streams.audio_format.as_deref()), (Some("137"), Some("140")));
        assert_eq!(d.chapters[1].title, "Part two");
        assert_eq!(d.video.published.as_deref(), Some("20260514"));
    }

    #[test]
    fn a_single_file_and_sound_only() {
        let v: Value = serde_json::from_str(r#"{"id":"3lJ5oT_JviI","vcodec":"none","url":"https://a"}"#).unwrap();
        assert_eq!(parse_details(&v).streams.audio.as_deref(), Some("https://a"));
        let v: Value = serde_json::from_str(r#"{"id":"3lJ5oT_JviI","vcodec":"avc1","height":360,"url":"https://b"}"#).unwrap();
        assert_eq!(parse_details(&v).streams.video.as_deref(), Some("https://b"));
    }

    #[test]
    fn channel_listing_fills_the_channel_in() {
        let v: Value = serde_json::from_str(
            r#"{"channel":"Techquickie","channel_follower_count":4300000,
            "thumbnails":[{"url":"https://banner","width":1060,"height":175},{"url":"https://avatar","width":900,"height":900}],
            "entries":[{"id":"Nm8iwVQ9O-A","title":"Why Is Your Monitor Set to 59.94 Hz?","duration":483}]}"#,
        )
        .unwrap();
        let (c, vids) = parse_channel(&v, "UC0vBXGSyV14uvJ4hECDOl0Q");
        assert_eq!((c.name.as_str(), c.avatar.as_deref(), c.followers), ("Techquickie", Some("https://avatar"), Some(4300000)));
        assert_eq!((vids[0].channel.as_str(), vids[0].channel_id.as_str()), ("Techquickie", "UC0vBXGSyV14uvJ4hECDOl0Q"));
    }

    /// APO-3: the channel listing (the fallback when a channel's RSS feed fails) asks yt-dlp for the approximate dates, so each
    /// video carries a time and a day and is placed in the feed by it. The stand-in yt-dlp gives a time only when asked, as
    /// yt-dlp does.
    #[cfg(unix)]
    #[test]
    fn the_channel_listing_carries_each_videos_time() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("apollo-apo3-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("yt-dlp");
        std::fs::write(
            &program,
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = youtubetab:approximate_date ] && t=',\"timestamp\":1796490020'; done\n\
             printf '{\"channel\":\"Techquickie\",\"entries\":[{\"id\":\"Nm8iwVQ9O-A\",\"title\":\"A\",\"duration\":483%s}]}\\n' \"$t\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let y = YtDlp { program: program.to_string_lossy().into_owned(), ..Default::default() };
        let got = y.channel("UC0vBXGSyV14uvJ4hECDOl0Q", 15);
        let _ = std::fs::remove_dir_all(&dir);
        let (_, vids) = got.unwrap();
        assert_eq!((vids[0].published_at, vids[0].published.as_deref()), (Some(1_796_490_020), Some("20261205")));
    }

    /// A Unix time's day, as yt-dlp writes `upload_date`: the inverse of the RSS feed's time for a day's first second, across
    /// leap years and the turn of a century.
    #[test]
    fn a_time_gives_its_day() {
        assert_eq!(ymd(0), "19700101");
        assert_eq!(ymd(1_796_490_020), "20261205");
        for (day, at) in [("2000-02-29", "20000229"), ("2024-12-31", "20241231"), ("2100-03-01", "21000301")] {
            let t = crate::rss::unix_time(&format!("{day}T00:00:00Z")).unwrap();
            assert_eq!((ymd(t), ymd(t + 86_399)), (at.to_string(), at.to_string()));
        }
    }

    #[test]
    fn bad_ids_never_reach_the_program() {
        let y = YtDlp { program: "/nonexistent/yt-dlp".into(), ..Default::default() };
        assert!(matches!(y.details("-o/etc/x", 1080, false), Err(Error::Failed(_))));
        assert!(matches!(y.channel("--exec", 10), Err(Error::Failed(_))));
    }
}
