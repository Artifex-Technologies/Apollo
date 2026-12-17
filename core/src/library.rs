//! The user's library, kept on this device only: subscriptions (no account), the feed made from them, watch history and saved
//! videos. Plain JSON files in one folder the app names (on the desktop ~/.local/share/yggdrasil/apollo).
//!
//! The feed: each channel's RSS feed gives its videos' upload times, and the feed is newest-first by them across all channels, so a
//! channel subscribed today places its older videos below newer ones from the others. yt-dlp's listing, used when a channel's RSS
//! feed fails, gives approximate times ("3 days ago"). A video without an upload time (one the listing does not date, or from a
//! feed saved before Apollo read RSS feeds or before the listing gave times) stands in with when Apollo first saw it. Once its channel's feed answers, such a video gets its time when the feed lists it, and otherwise is
//! placed just below the channel's oldest dated video: it has left the channel's latest uploads, so it is older than all of them.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::model::{Channel, Video};
use crate::{Error, Extractor, Uploads};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Watched {
    pub video: Video,
    /// Unix seconds.
    pub at: u64,
    /// Where playback stopped, in seconds, when known.
    #[serde(default)]
    pub position: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct FeedItem {
    video: Video,
    /// When Apollo first saw it (lowered for an undated video that has left its channel's latest uploads; see the module's note),
    /// and its place in its channel's listing
    seen: u64,
    place: u32,
}

impl FeedItem {
    /// Where it goes in the feed: its upload time, or when first seen for a video without one.
    fn when(&self) -> u64 {
        self.video.published_at.unwrap_or(self.seen)
    }
}

fn newest_first(a: &FeedItem, b: &FeedItem) -> Ordering {
    b.when().cmp(&a.when()).then(a.place.cmp(&b.place))
}

/// One channel's answer in a refresh: its latest videos, or why not ("name: what went wrong").
pub type Fetched = Result<(Channel, Vec<Video>), String>;

/// One channel's latest videos: from `first` (its RSS feed), or from the extractor's listing of the channel when that fails.
pub fn latest(first: &dyn Uploads, fallback: &dyn Extractor, c: &Channel, limit: usize) -> Fetched {
    first.uploads(&c.id, limit).or_else(|_| fallback.channel(&c.id, limit)).map_err(|e| format!("{}: {e}", c.name))
}

/// Every channel's latest videos, `threads` channels at a time; `progress` is told (done, total) after each. The answers come in
/// the channels' order; a channel that fails does not stop the rest.
pub fn fetch_latest(
    channels: &[Channel],
    first: &dyn Uploads,
    fallback: &dyn Extractor,
    limit: usize,
    threads: usize,
    progress: &(dyn Fn(usize, usize) + Sync),
) -> Vec<Fetched> {
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let answers: Mutex<Vec<Option<Fetched>>> = Mutex::new(channels.iter().map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, channels.len().max(1)) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Relaxed);
                let Some(c) = channels.get(i) else { break };
                let r = latest(first, fallback, c, limit);
                answers.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(r);
                progress(done.fetch_add(1, Relaxed) + 1, channels.len());
            });
        }
    });
    answers.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().flatten().collect()
}

#[derive(Debug, Default)]
pub struct Library {
    dir: PathBuf,
    pub subscriptions: Vec<Channel>,
    pub history: Vec<Watched>,
    pub saved: Vec<Video>,
    feed: Vec<FeedItem>,
    /// When the feed was last refreshed (unix seconds).
    pub refreshed: u64,
}

#[derive(Serialize, Deserialize, Default)]
struct FeedFile {
    refreshed: u64,
    items: Vec<FeedItem>,
}

fn load<T: for<'de> Deserialize<'de> + Default>(p: &Path) -> T {
    std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save<T: Serialize>(p: &Path, v: &T) -> Result<(), Error> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| Error::Failed(e.to_string()))?;
    }
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(v).map_err(|e| Error::Failed(e.to_string()))?)
        .map_err(|e| Error::Failed(e.to_string()))?;
    std::fs::rename(&tmp, p).map_err(|e| Error::Failed(e.to_string()))
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// How many entries the history keeps.
pub const HISTORY_MAX: usize = 2000;
/// How many videos the feed keeps.
pub const FEED_MAX: usize = 600;

impl Library {
    pub fn open(dir: &Path) -> Library {
        let feed: FeedFile = load(&dir.join("feed.json"));
        Library {
            dir: dir.to_path_buf(),
            subscriptions: load(&dir.join("subscriptions.json")),
            history: load(&dir.join("history.json")),
            saved: load(&dir.join("saved.json")),
            feed: feed.items,
            refreshed: feed.refreshed,
        }
    }

    pub fn save(&self) -> Result<(), Error> {
        save(&self.dir.join("subscriptions.json"), &self.subscriptions)?;
        save(&self.dir.join("history.json"), &self.history)?;
        save(&self.dir.join("saved.json"), &self.saved)?;
        save(&self.dir.join("feed.json"), &FeedFile { refreshed: self.refreshed, items: self.feed.clone() })
    }

    pub fn subscribed(&self, channel_id: &str) -> bool {
        self.subscriptions.iter().any(|c| c.id == channel_id)
    }

    /// Adds a subscription (or refreshes its name and picture); returns whether it is new.
    pub fn subscribe(&mut self, c: Channel) -> bool {
        if let Some(old) = self.subscriptions.iter_mut().find(|x| x.id == c.id) {
            if !c.name.is_empty() {
                old.name = c.name;
            }
            if c.avatar.is_some() {
                old.avatar = c.avatar;
            }
            if c.followers.is_some() {
                old.followers = c.followers;
            }
            return false;
        }
        self.subscriptions.push(c);
        self.subscriptions.sort_by_key(|c| c.name.to_lowercase());
        true
    }

    pub fn unsubscribe(&mut self, channel_id: &str) {
        self.subscriptions.retain(|c| c.id != channel_id);
        self.feed.retain(|f| f.video.channel_id != channel_id);
    }

    /// The feed, newest first.
    pub fn feed(&self) -> Vec<&Video> {
        let mut f: Vec<&FeedItem> = self.feed.iter().collect();
        f.sort_by(|a, b| newest_first(a, b));
        f.into_iter().map(|x| &x.video).collect()
    }

    /// Merges one channel's latest videos (newest first) into the feed; returns how many were new. A channel unsubscribed while
    /// its videos were on the way stays out.
    pub fn merge_channel(&mut self, channel: &Channel, videos: Vec<Video>, at: u64) -> usize {
        if !self.subscribed(&channel.id) {
            return 0;
        }
        let listed: Vec<String> = videos.iter().map(|v| v.id.clone()).collect();
        let oldest = videos.iter().filter_map(|v| v.published_at).min();
        let mut new = 0;
        for (place, v) in videos.into_iter().enumerate() {
            if let Some(old) = self.feed.iter_mut().find(|f| f.video.id == v.id) {
                // take the newer facts (title, view count, upload time); keep what this answer lacks (an RSS feed gives no
                // length) and the picture already fetched
                let was = std::mem::take(&mut old.video);
                old.video = Video {
                    duration: v.duration.or(was.duration),
                    published: v.published.or(was.published),
                    published_at: v.published_at.or(was.published_at),
                    thumbnail: was.thumbnail.or(v.thumbnail),
                    ..v
                };
            } else {
                self.feed.push(FeedItem { video: v, seen: at, place: place as u32 });
                new += 1;
            }
        }
        // an undated video the channel no longer lists is older than every video it does
        if let Some(oldest) = oldest {
            for f in self.feed.iter_mut().filter(|f| f.video.channel_id == channel.id && f.video.published_at.is_none()) {
                if !listed.contains(&f.video.id) {
                    f.seen = f.seen.min(oldest.saturating_sub(1));
                }
            }
        }
        self.subscribe(channel.clone());
        // the oldest go first when the feed is full
        if self.feed.len() > FEED_MAX {
            self.feed.sort_by(newest_first);
            self.feed.truncate(FEED_MAX);
        }
        new
    }

    /// Merges a refresh's answers at once; returns how many videos were new and the channels that did not answer.
    pub fn merge_all(&mut self, answers: Vec<Fetched>, at: u64) -> (usize, Vec<String>) {
        let (mut new, mut errors) = (0, vec![]);
        for a in answers {
            match a {
                Ok((c, videos)) => new += self.merge_channel(&c, videos, at),
                Err(e) => errors.push(e),
            }
        }
        (new, errors)
    }

    pub fn watched(&mut self, video: Video, position: Option<u64>) {
        self.history.retain(|w| w.video.id != video.id);
        self.history.insert(0, Watched { video, at: now(), position });
        self.history.truncate(HISTORY_MAX);
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    pub fn toggle_saved(&mut self, v: &Video) -> bool {
        if let Some(i) = self.saved.iter().position(|x| x.id == v.id) {
            self.saved.remove(i);
            false
        } else {
            self.saved.insert(0, v.clone());
            true
        }
    }

    pub fn is_saved(&self, id: &str) -> bool {
        self.saved.iter().any(|v| v.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Details;

    const TQ: &str = "UC0vBXGSyV14uvJ4hECDOl0Q";
    const LTT: &str = "UCXuqSBlHAE6Xw-yeJA0Tunw";

    fn vid(id: &str, ch: &str) -> Video {
        Video { id: id.into(), title: format!("t-{id}"), channel_id: ch.into(), ..Default::default() }
    }

    fn dated(id: &str, ch: &str, at: u64) -> Video {
        Video { published_at: Some(at), ..vid(id, ch) }
    }

    fn channel(id: &str) -> Channel {
        Channel { id: id.into(), name: format!("n-{id}"), ..Default::default() }
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("apollo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// The extractor's listing: two undated videos; one channel is gone.
    struct Fake;
    impl Extractor for Fake {
        fn search(&self, _: &str, _: usize) -> Result<Vec<Video>, Error> {
            Ok(vec![])
        }
        fn channel(&self, id: &str, _: usize) -> Result<(Channel, Vec<Video>), Error> {
            if id == "UCgonegonegonegonegone00" {
                return Err(Error::Failed("gone".into()));
            }
            Ok((
                Channel { id: id.into(), name: "Fresh name".into(), ..Default::default() },
                vec![vid("aaaaaaaaaa1", id), vid("aaaaaaaaaa2", id)],
            ))
        }
        fn details(&self, _: &str, _: u32, _: bool) -> Result<Details, Error> {
            Err(Error::Failed("no".into()))
        }
    }

    /// RSS feeds from the saved samples (two real channels' feeds); every other channel's feed fails.
    struct Samples;
    impl Uploads for Samples {
        fn uploads(&self, id: &str, limit: usize) -> Result<(Channel, Vec<Video>), Error> {
            let xml = match id {
                TQ => include_str!("../testdata/rss-techquickie.xml"),
                LTT => include_str!("../testdata/rss-linustechtips.xml"),
                _ => return Err(Error::Failed("the channel's feed: status code 404".into())),
            };
            let (c, mut v) = crate::rss::parse(xml, id)?;
            v.truncate(limit);
            Ok((c, v))
        }
    }

    fn ids(l: &Library) -> Vec<String> {
        l.feed().iter().map(|v| v.id.clone()).collect()
    }

    fn newest_first_by_upload(l: &Library) -> bool {
        l.feed().windows(2).all(|w| w[0].published_at >= w[1].published_at)
    }

    #[test]
    fn feed_order_refresh_and_files() {
        let d = temp("lib");
        let mut l = Library::open(&d);
        let ch = Channel { id: TQ.into(), name: "Old".into(), ..Default::default() };
        assert!(l.subscribe(ch.clone()) && !l.subscribe(ch.clone()));
        l.merge_channel(&ch, vec![vid("old00000001", &ch.id), vid("old00000002", &ch.id)], 100);
        assert_eq!(l.merge_channel(&ch, vec![vid("new00000001", &ch.id), vid("old00000001", &ch.id)], 200), 1);
        assert_eq!(ids(&l), ["new00000001", "old00000001", "old00000002"], "undated: by when first seen");
        l.subscribe(Channel { id: "UCgonegonegonegonegone00".into(), name: "Gone".into(), ..Default::default() });
        // no RSS feed answers: the listing does
        struct NoFeeds;
        impl Uploads for NoFeeds {
            fn uploads(&self, _: &str, _: usize) -> Result<(Channel, Vec<Video>), Error> {
                Err(Error::Failed("offline".into()))
            }
        }
        let got = fetch_latest(&l.subscriptions.clone(), &NoFeeds, &Fake, 15, 8, &|_, _| {});
        let (new, errs) = l.merge_all(got, 300);
        assert_eq!((new, errs), (2, vec!["Gone: gone".to_string()]), "one channel failing does not stop the others");
        assert_eq!(l.subscriptions.iter().find(|c| c.id == ch.id).unwrap().name, "Fresh name");
        l.watched(vid("new00000001", &ch.id), Some(42));
        l.watched(vid("new00000001", &ch.id), Some(50));
        assert_eq!(l.history.len(), 1, "watching again moves it to the top");
        assert!(l.toggle_saved(&vid("sav00000001", &ch.id)) && l.is_saved("sav00000001"));
        l.save().unwrap();
        let again = Library::open(&d);
        assert_eq!((again.subscriptions.len(), again.feed().len(), again.history[0].position, again.saved.len()), (2, 5, Some(50), 1));
        l.unsubscribe(&ch.id);
        assert!(l.feed().iter().all(|v| v.channel_id != ch.id));
        assert_eq!(l.merge_channel(&ch, vec![vid("late0000001", &ch.id)], 400), 0, "unsubscribed while its videos were on the way");
        assert!(!l.subscribed(&ch.id) && l.feed().iter().all(|v| v.channel_id != ch.id));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn two_channels_by_upload_time() {
        let mut l = Library::open(&temp("two"));
        l.subscribe(channel(TQ));
        l.subscribe(channel(LTT));
        let calls = Mutex::new(vec![]);
        let got = fetch_latest(&l.subscriptions.clone(), &Samples, &Fake, 15, 8, &|d, t| calls.lock().unwrap().push((d, t)));
        let mut calls = calls.into_inner().unwrap();
        calls.sort();
        assert_eq!(calls, [(1, 2), (2, 2)], "progress after each channel");
        assert_eq!(l.merge_all(got, 1_900_000_000), (30, vec![]));
        let feed = l.feed();
        assert_eq!(feed.len(), 30);
        assert!(newest_first_by_upload(&l));
        // the newest upload of either channel first, and the two channels mixed, not one after the other
        assert_eq!((feed[0].id.as_str(), feed[0].channel.as_str(), feed[1].channel_id.as_str()), ("tcPHuM2u1iQ", "Techquickie", LTT));
        assert!(feed[..5].iter().any(|v| v.channel_id == TQ) && feed[..5].iter().any(|v| v.channel_id == LTT));
        assert_eq!(l.subscriptions.iter().find(|c| c.id == LTT).unwrap().name, "Linus Tech Tips", "the feed's name for the channel");
    }

    #[test]
    fn a_new_subscription_lands_by_upload_time() {
        let mut l = Library::open(&temp("new"));
        l.subscribe(channel(TQ));
        l.merge_all(fetch_latest(&[channel(TQ)], &Samples, &Fake, 15, 8, &|_, _| {}), 1_796_000_000);
        // subscribed much later: its videos are seen later, but placed by when they came out
        l.subscribe(channel(LTT));
        l.merge_all(fetch_latest(&[channel(LTT)], &Samples, &Fake, 15, 8, &|_, _| {}), 1_900_000_000);
        assert!(newest_first_by_upload(&l));
        let feed = l.feed();
        assert_eq!(feed[0].channel_id, TQ, "an older channel's newest upload stays on top");
        let ltt_oldest = feed.iter().rposition(|v| v.channel_id == LTT).unwrap();
        let tq_newer = feed.iter().filter(|v| v.channel_id == TQ && v.published_at > feed[ltt_oldest].published_at).count();
        assert!(tq_newer >= 3 && ltt_oldest >= 15 + tq_newer - 1, "the new channel's older videos below the newer ones");
    }

    #[test]
    fn the_cut_keeps_the_newest_uploads() {
        let mut l = Library::open(&temp("cut"));
        let (a, b, c) = ("UCaaaaaaaaaaaaaaaaaaaaaa", "UCbbbbbbbbbbbbbbbbbbbbbb", "UCcccccccccccccccccccccc");
        for x in [a, b, c] {
            l.subscribe(channel(x));
        }
        let full: Vec<Video> = (0..FEED_MAX as u64).map(|i| dated(&format!("a{i:010}"), a, 1_000_000 + i)).collect();
        l.merge_channel(&channel(a), full, 100);
        // seen last, uploaded long ago: out first
        let old: Vec<Video> = (0..5).map(|i| dated(&format!("b{i:010}"), b, 500 + i)).collect();
        assert_eq!(l.merge_channel(&channel(b), old, 2_000_000), 5);
        assert_eq!(l.feed().len(), FEED_MAX);
        assert!(l.feed().iter().all(|v| v.channel_id == a));
        let fresh: Vec<Video> = (0..5).map(|i| dated(&format!("c{i:010}"), c, 3_000_000 + i)).collect();
        l.merge_channel(&channel(c), fresh, 2_000_001);
        let feed = l.feed();
        assert_eq!((feed.len(), feed[0].id.as_str()), (FEED_MAX, "c0000000004"));
        assert_eq!(feed.last().unwrap().published_at, Some(1_000_005), "the five oldest uploads went");
    }

    #[test]
    fn an_old_feed_file_without_dates() {
        let d = temp("oldfeed");
        std::fs::create_dir_all(&d).unwrap();
        // as Apollo saved it before it read RSS feeds: no publish times, every video stamped with when it was first seen
        let item = |id: &str, ch: &str, seen: u64, place: u32| {
            format!(
                r#"{{"video":{{"id":"{id}","title":"t","channel":"c","channel_id":"{ch}","duration":483,"views":10,"published":null,
                "thumbnail":"https://i.ytimg.com/vi/{id}/hq720.jpg","live":false}},"seen":{seen},"place":{place}}}"#
            )
        };
        let items = [
            item("TvB6HBcyKU4", TQ, 1_800_000_000, 0),  // listed in the channel's feed (its 3rd newest)
            item("gone0000001", TQ, 1_800_000_000, 1),  // no longer listed: older than everything listed
            item("ltt00000001", LTT, 1_799_999_000, 0), // its channel does not answer this time
        ];
        std::fs::write(d.join("feed.json"), format!(r#"{{"refreshed":1800000000,"items":[{}]}}"#, items.join(","))).unwrap();
        std::fs::write(d.join("subscriptions.json"), format!(r#"[{{"id":"{TQ}","name":"Techquickie","avatar":null,"followers":null}}]"#))
            .unwrap();
        let mut l = Library::open(&d);
        assert_eq!(ids(&l), ["TvB6HBcyKU4", "gone0000001", "ltt00000001"], "loads, by when first seen");
        l.subscribe(channel(LTT));
        let got = vec![Samples.uploads(TQ, 15).map_err(|e| e.to_string()), Err("n-LTT: offline".into())];
        assert_eq!(l.merge_all(got, 1_800_000_100), (14, vec!["n-LTT: offline".to_string()]));
        let feed = l.feed();
        let listed = feed.iter().find(|v| v.id == "TvB6HBcyKU4").unwrap();
        assert_eq!(listed.published_at, Some(1_795_206_300), "the feed's upload time");
        assert_eq!(listed.published.as_deref(), Some("20261120"));
        assert_eq!((listed.duration, listed.thumbnail.as_deref()), (Some(483), Some("https://i.ytimg.com/vi/TvB6HBcyKU4/hq720.jpg")));
        let at = |id: &str| feed.iter().position(|v| v.id == id).unwrap();
        assert_eq!(at("ltt00000001"), 0, "still undated: by when first seen");
        assert_eq!(at("gone0000001"), feed.len() - 1, "below its channel's oldest dated video");
        assert!(feed[1..].windows(2).all(|w| w[0].published_at >= w[1].published_at || w[1].published_at.is_none()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failing_feed_falls_back_to_the_listing() {
        let mut l = Library::open(&temp("fallback"));
        let subs = [channel(TQ), channel("UCfallbackfallbackfallba"), channel("UCgonegonegonegonegone00")];
        for c in &subs {
            l.subscribe(c.clone());
        }
        let got = fetch_latest(&subs, &Samples, &Fake, 15, 8, &|_, _| {});
        assert_eq!(got.len(), 3);
        let (tq, listing) = (got[0].as_ref().unwrap(), got[1].as_ref().unwrap());
        assert!(tq.1.len() == 15 && tq.1.iter().all(|v| v.published_at.is_some()), "from the RSS feed");
        assert_eq!(
            (listing.0.name.as_str(), listing.1.iter().map(|v| v.id.as_str()).collect::<Vec<_>>()),
            ("Fresh name", vec!["aaaaaaaaaa1", "aaaaaaaaaa2"]),
            "its feed failed: from the extractor's listing"
        );
        assert_eq!(got[2], Err("n-UCgonegonegonegonegone00: gone".to_string()), "both failed: the listing's error");
        assert_eq!(l.merge_all(got, 1_900_000_000), (17, vec!["n-UCgonegonegonegonegone00: gone".to_string()]));
    }
}
