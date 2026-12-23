//! The user's library, kept on this device only: subscriptions (no account), the feed made from them, watch history and saved
//! videos. Plain JSON files in one folder the app names (on the desktop ~/.local/share/yggdrasil/apollo).
//!
//! No account keeps a copy, so nothing here writes over what it could not read. A file that is not there is an empty list. A
//! damaged one (cut off, empty, not what Apollo writes) is renamed to say so, and the list begins empty beside it; one that cannot
//! be read at all (no permission, a disk error) stays as it is, and that list is not saved before the next start. The feed is the
//! exception: it can be fetched again, so a damaged one is simply replaced. `Files::save` writes the lists that changed, each so
//! that a power cut leaves the old file or the new one, whole.
//!
//! The feed: each channel's RSS feed gives its videos' upload times, and the feed is newest-first by them across all channels, so a
//! channel subscribed today places its older videos below newer ones from the others. yt-dlp's listing, used when a channel's RSS
//! feed fails, gives approximate times ("3 days ago"). A video without an upload time (one the listing does not date, or from a
//! feed saved before Apollo read RSS feeds or before the listing gave times) stands in with when Apollo first saw it. Once its channel's feed answers, such a video gets its time when the feed lists it, and otherwise is
//! placed just below the channel's oldest dated video: it has left the channel's latest uploads, so it is older than all of them.

use std::cmp::Ordering;
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::model::{Channel, Video};
use crate::ytdlp::ymd;
use crate::{Extractor, Uploads};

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

#[derive(Clone, Debug, Default)]
pub struct Library {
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

/// The library's lists, each in a file of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    Subscriptions,
    History,
    /// The saved videos
    Saved,
    Feed,
}

impl List {
    const ALL: [List; 4] = [List::Subscriptions, List::History, List::Saved, List::Feed];

    pub fn file(self) -> &'static str {
        match self {
            List::Subscriptions => "subscriptions.json",
            List::History => "history.json",
            List::Saved => "saved.json",
            List::Feed => "feed.json",
        }
    }
}

/// What was wrong with a list's file, for the window to say.
#[derive(Clone, Debug, PartialEq)]
pub enum Trouble {
    /// It is damaged: it was kept under this name, in the same folder, and the list begins empty.
    Kept(List, String),
    /// It cannot be read, for this reason: it stays as it is, and the list is not saved before the next start.
    Unreadable(List, String),
    /// It could not be written, for this reason: the next save tries again.
    Unsaved(List, String),
}

/// The library's files. A second Apollo on the same folder has its own of these and does not see what this one writes: when both
/// change a list, the later save wins.
pub struct Files {
    dir: PathBuf,
    /// What each file holds, as it was read or written last; None for one that could not be read, which is never written.
    held: [Option<Vec<u8>>; 4],
}

impl Files {
    /// Writes the lists that changed since they were read or written last, and one whose file is gone; which of them could not be.
    /// Each is flushed to the disk, which can take a slow one a second or more: not for a window's own thread.
    pub fn save(&mut self, lib: &Library) -> Vec<Trouble> {
        let mut unsaved = vec![];
        for (list, held) in List::ALL.into_iter().zip(&mut self.held) {
            let Some(held) = held else { continue };
            let done = lib.json(list).and_then(|json| {
                let gone = json != Library::default().json(list)? && !self.dir.join(list.file()).try_exists().unwrap_or(true);
                if json != *held || gone {
                    // until this is done it is not known what the file holds: a rename can be done, and its flush fail
                    held.clear();
                    write_file(&self.dir.join(list.file()), &json)?;
                    *held = json;
                }
                Ok(())
            });
            if let Err(e) = done {
                unsaved.push(Trouble::Unsaved(list, why(&e)));
            }
        }
        unsaved
    }
}

/// A list from its file; one that is not there is empty. `InvalidData`: the file can be read, and is not what Apollo writes.
fn load<T: for<'de> Deserialize<'de> + Default>(p: &Path) -> io::Result<T> {
    match std::fs::read(p) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| io::Error::new(ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}

/// As `load`, and an empty list when that fails: a damaged file gets another name first, and `said` tells what became of it.
fn load_or_say<T: for<'de> Deserialize<'de> + Default>(dir: &Path, list: List, at: u64, said: &mut Vec<Trouble>) -> T {
    let p = dir.join(list.file());
    load(&p).unwrap_or_else(|e| {
        match e.kind() {
            ErrorKind::InvalidData if list == List::Feed => {} // it is fetched again, and written over
            ErrorKind::InvalidData => said.push(match keep(&p, at) {
                Ok(name) => Trouble::Kept(list, name),
                // a second Apollo that starts just now has kept it, and says so
                Err(e) if e.kind() == ErrorKind::NotFound => return T::default(),
                Err(e) => Trouble::Unreadable(list, format!("the file is damaged, and cannot be renamed ({})", why(&e))),
            }),
            _ => said.push(Trouble::Unreadable(list, why(&e))),
        }
        T::default()
    })
}

/// Renames a damaged file to say what it is and when that was found (UTC): `history.damaged-2026-12-05-170020Z.json`, with a
/// number after it when there is such a file already. The new name.
fn keep(p: &Path, at: u64) -> io::Result<String> {
    let day = ymd(at);
    let when = format!("{}-{}-{}-{:02}{:02}{:02}Z", &day[..4], &day[4..6], &day[6..], at / 3600 % 24, at / 60 % 60, at % 60);
    let mut to = p.with_extension(format!("damaged-{when}.json"));
    let mut n = 1;
    // an empty file takes the name first: a rename alone would replace one that has it
    while let Err(e) = File::create_new(&to) {
        if e.kind() != ErrorKind::AlreadyExists {
            return Err(e);
        }
        n += 1;
        to = p.with_extension(format!("damaged-{when}-{n}.json"));
    }
    if let Err(e) = std::fs::rename(p, &to) {
        let _ = std::fs::remove_file(&to);
        return Err(e);
    }
    // on the disk before anything takes its place; a folder that cannot be flushed fails the next save too, which says so
    let _ = to.parent().map(flush_folder);
    Ok(to.file_name().unwrap_or_default().to_string_lossy().into_owned())
}

/// Writes a file whole or not at all: beside the old one and flushed, then renamed over it, then the folder flushed, as a rename is
/// on the disk only then.
pub fn write_file(p: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = p.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    let new = File::create(&tmp).and_then(|mut f| f.write_all(bytes).and_then(|_| f.sync_all()));
    if let Err(e) = new.and_then(|_| std::fs::rename(&tmp, p)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    flush_folder(dir)
}

/// `InvalidInput`: a file system that does not flush folders; nothing failed.
fn flush_folder(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all().or_else(|e| if e.kind() == ErrorKind::InvalidInput { Ok(()) } else { Err(e) })
}

/// An error in the system's words, without its number.
pub fn why(e: &io::Error) -> String {
    let e = e.to_string();
    e.split(" (os error").next().unwrap_or(&e).to_string()
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// How many entries the history keeps.
pub const HISTORY_MAX: usize = 2000;
/// How many videos the feed keeps.
pub const FEED_MAX: usize = 600;

impl Library {
    /// The library in `dir` with its files, and what was wrong with those (a damaged one is renamed here).
    pub fn open(dir: &Path) -> (Library, Files, Vec<Trouble>) {
        Library::open_at(dir, now())
    }

    fn open_at(dir: &Path, at: u64) -> (Library, Files, Vec<Trouble>) {
        let mut said = vec![];
        let subscriptions = load_or_say(dir, List::Subscriptions, at, &mut said);
        let history = load_or_say(dir, List::History, at, &mut said);
        let saved = load_or_say(dir, List::Saved, at, &mut said);
        let FeedFile { refreshed, items: feed } = load_or_say(dir, List::Feed, at, &mut said);
        let lib = Library { subscriptions, history, saved, feed, refreshed };
        let unreadable = |list| said.iter().any(|t| matches!(t, Trouble::Unreadable(x, _) if *x == list));
        let held = List::ALL.map(|list| lib.json(list).ok().filter(|_| !unreadable(list)));
        (lib, Files { dir: dir.to_path_buf(), held }, said)
    }

    /// A list as its file holds it.
    fn json(&self, list: List) -> io::Result<Vec<u8>> {
        Ok(match list {
            List::Subscriptions => serde_json::to_vec_pretty(&self.subscriptions)?,
            List::History => serde_json::to_vec_pretty(&self.history)?,
            List::Saved => serde_json::to_vec_pretty(&self.saved)?,
            List::Feed => serde_json::to_vec_pretty(&FeedFile { refreshed: self.refreshed, items: self.feed.clone() })?,
        })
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
    use crate::Error;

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
        let (mut l, mut files, _) = Library::open(&d);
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
        assert_eq!(files.save(&l), []);
        let (again, ..) = Library::open(&d);
        assert_eq!((again.subscriptions.len(), again.feed().len(), again.history[0].position, again.saved.len()), (2, 5, Some(50), 1));
        l.unsubscribe(&ch.id);
        assert!(l.feed().iter().all(|v| v.channel_id != ch.id));
        assert_eq!(l.merge_channel(&ch, vec![vid("late0000001", &ch.id)], 400), 0, "unsubscribed while its videos were on the way");
        assert!(!l.subscribed(&ch.id) && l.feed().iter().all(|v| v.channel_id != ch.id));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn two_channels_by_upload_time() {
        let (mut l, ..) = Library::open(&temp("two"));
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
        let (mut l, ..) = Library::open(&temp("new"));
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
        let (mut l, ..) = Library::open(&temp("cut"));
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
        let (mut l, ..) = Library::open(&d);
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
        let (mut l, ..) = Library::open(&temp("fallback"));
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

    /// When the tests below start Apollo: 2026-12-05, 17:00:20 UTC.
    const AT: u64 = 1_796_490_020;

    /// A library folder as Apollo leaves it, with something in each list.
    fn used(name: &str) -> PathBuf {
        let d = temp(name);
        let (mut l, mut files, _) = Library::open(&d);
        l.subscribe(channel(TQ));
        l.merge_channel(&channel(TQ), vec![vid("fee00000001", TQ)], 100);
        l.watched(vid("his00000001", TQ), Some(42));
        l.toggle_saved(&vid("sav00000001", TQ));
        assert_eq!(files.save(&l), []);
        d
    }

    /// One more in each list.
    fn add(l: &mut Library, n: u32) {
        let c = channel(&format!("UCadded{n:017}"));
        l.subscribe(c.clone());
        l.watched(vid(&format!("his1000{n:04}"), TQ), None);
        l.toggle_saved(&vid(&format!("sav1000{n:04}"), TQ));
        l.merge_channel(&c, vec![vid(&format!("fee1000{n:04}"), &c.id)], 200);
    }

    /// How many each list holds, in the order of `List`.
    fn counts(l: &Library) -> [usize; 4] {
        [l.subscriptions.len(), l.history.len(), l.saved.len(), l.feed.len()]
    }

    fn in_folder(d: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    fn some_file_holds(d: &Path, bytes: &[u8]) -> bool {
        in_folder(d).iter().any(|n| std::fs::read(d.join(n)).is_ok_and(|b| b == bytes))
    }

    /// APO-9: a damaged file was read as an empty list, and the next save wrote that over it.
    #[test]
    fn a_damaged_file_is_kept_and_said_once() {
        for list in [List::Subscriptions, List::History, List::Saved] {
            let whole = std::fs::read(used("damaged").join(list.file())).unwrap();
            let damaged: [(&str, &[u8]); 5] = [
                ("cut off", &whole[..whole.len() / 2]),
                ("empty", b""),
                ("zeros, as a power cut can leave", &[0; 64]),
                ("not JSON", b"subscriptions = none"),
                ("JSON of another shape", br#"{"subscriptions":[]}"#),
            ];
            for (what, bytes) in damaged {
                let d = used("damaged");
                std::fs::write(d.join(list.file()), bytes).unwrap();
                let (mut l, mut files, said) = Library::open_at(&d, AT);
                add(&mut l, 1);
                assert_eq!(files.save(&l), []);
                assert!(some_file_holds(&d, bytes), "{} ({what}) was written over", list.file());
                let kept = list.file().replace(".json", ".damaged-2026-12-05-170020Z.json");
                assert_eq!(said, [Trouble::Kept(list, kept.clone())], "{what}");
                assert_eq!(std::fs::read(d.join(kept)).unwrap(), bytes, "{what}");
                // the list went on from empty, the others from what they held, and the next start has nothing to say
                let (again, _, said) = Library::open_at(&d, AT + 1);
                let mut want = [2; 4];
                want[list as usize] = 1;
                assert_eq!((counts(&again), said), (want, vec![]), "{what}");
            }
        }
        let _ = std::fs::remove_dir_all(temp("damaged"));
    }

    #[test]
    fn a_kept_file_never_takes_a_name_in_use() {
        let d = used("names");
        let kept = |list, name: &str| Trouble::Kept(list, name.to_string());
        let damage = |list: List, text: &str| std::fs::write(d.join(list.file()), text).unwrap();
        let save_after = |l: &mut Library, files: &mut Files, n| {
            add(l, n);
            assert_eq!(files.save(l), []);
        };
        // two lists at one start
        damage(List::Subscriptions, "first");
        damage(List::History, "second");
        let (mut l, mut files, said) = Library::open_at(&d, AT);
        save_after(&mut l, &mut files, 1);
        let two = [
            kept(List::Subscriptions, "subscriptions.damaged-2026-12-05-170020Z.json"),
            kept(List::History, "history.damaged-2026-12-05-170020Z.json"),
        ];
        assert_eq!(said, two);
        // one of them again, within the same second
        damage(List::Subscriptions, "third");
        let (mut l, mut files, said) = Library::open_at(&d, AT);
        save_after(&mut l, &mut files, 2);
        assert_eq!(said, [kept(List::Subscriptions, "subscriptions.damaged-2026-12-05-170020Z-2.json")]);
        // and a file that has the next name already, whoever made it
        std::fs::write(d.join("subscriptions.damaged-2026-12-05-170020Z-3.json"), "not Apollo's").unwrap();
        damage(List::Subscriptions, "fourth");
        let (mut l, mut files, said) = Library::open_at(&d, AT);
        save_after(&mut l, &mut files, 3);
        assert_eq!(said, [kept(List::Subscriptions, "subscriptions.damaged-2026-12-05-170020Z-4.json")]);
        for text in ["first", "second", "third", "not Apollo's", "fourth"] {
            assert!(some_file_holds(&d, text.as_bytes()), "{text:?} is gone: {:?}", in_folder(&d));
        }
        // a file that is gone when it comes to that (another Apollo has just renamed it) leaves nothing under the new name
        let before = in_folder(&d);
        assert!(keep(&d.join("gone.json"), AT).is_err());
        assert_eq!(in_folder(&d), before);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A start that cannot read `list`'s file: two saves later that file is as `untouched` says, the other lists are saved, and
    /// the start has said so.
    #[cfg(unix)]
    fn left_alone(d: &Path, list: List, untouched: impl Fn() -> bool) {
        let (mut l, mut files, said) = Library::open(d);
        for n in 1..=2 {
            add(&mut l, n);
            assert_eq!(files.save(&l), []);
            assert!(untouched(), "{} was written over by save {n}", list.file());
        }
        let (again, ..) = Library::open(d);
        for (x, n) in List::ALL.into_iter().zip(counts(&again)) {
            assert_eq!(n, if x == list { 0 } else { 3 }, "{}", x.file());
        }
        assert!(matches!(&said[..], [Trouble::Unreadable(x, why)] if *x == list && !why.contains("os error")), "{said:?}");
        assert_eq!(in_folder(d), ["feed.json", "history.json", "saved.json", "subscriptions.json"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_apollo_may_not_read_is_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        for list in List::ALL {
            let d = used("locked");
            let p = d.join(list.file());
            let old = std::fs::read(&p).unwrap();
            let allow = |mode| std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            allow(0o000);
            if std::fs::read(&p).is_ok() {
                let _ = std::fs::remove_dir_all(&d);
                return; // root may read everything
            }
            left_alone(&d, list, || {
                allow(0o600);
                let same = std::fs::read(&p).unwrap() == old;
                allow(0o000);
                same
            });
            // readable again: the next start has the list as it was
            allow(0o600);
            let (again, _, said) = Library::open(&d);
            assert_eq!((counts(&again)[list as usize], said), (1, vec![]));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_in_a_files_place_is_left_alone() {
        for list in List::ALL {
            let d = used("folder");
            let p = d.join(list.file());
            std::fs::remove_file(&p).unwrap();
            std::fs::create_dir(&p).unwrap();
            std::fs::write(p.join("inside"), "something").unwrap();
            left_alone(&d, list, || std::fs::read(p.join("inside")).is_ok_and(|b| b == b"something"));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// A disk error: the first bytes of a process's memory cannot be read (EIO), by root neither.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_the_disk_does_not_give_is_left_alone() {
        let d = used("eio");
        let (p, mem) = (d.join(List::History.file()), Path::new("/proc/self/mem"));
        std::fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink(mem, &p).unwrap();
        left_alone(&d, List::History, || std::fs::read_link(&p).is_ok_and(|to| to == mem));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A damaged file that cannot get another name either: writing the list would replace it, so it is not written.
    #[cfg(unix)]
    #[test]
    fn a_damaged_file_that_cannot_be_renamed_is_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let d = used("fixed");
        let p = d.join(List::Saved.file());
        std::fs::write(&p, "[{").unwrap();
        let allow = |mode| std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode)).unwrap();
        allow(0o500);
        let root = File::create_new(d.join("root")).is_ok();
        let (mut l, mut files, said) = Library::open(&d);
        allow(0o700);
        if !root {
            add(&mut l, 1);
            assert_eq!(files.save(&l), []);
            assert_eq!(std::fs::read(&p).unwrap(), b"[{");
            let why = "the file is damaged, and cannot be renamed (Permission denied)";
            assert_eq!(said, [Trouble::Unreadable(List::Saved, why.into())]);
            assert_eq!(in_folder(&d), ["feed.json", "history.json", "saved.json", "subscriptions.json"]);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The feed can be fetched again (`refreshed` 0: the window does it at once), so a damaged one needs no word and no copy.
    #[test]
    fn a_damaged_feed_is_made_anew() {
        let d = used("feed");
        for bytes in ["", "{\"refreshed\":1800000000,\"items\":[{\"vid", "[]"] {
            std::fs::write(d.join(List::Feed.file()), bytes).unwrap();
            let (mut l, mut files, said) = Library::open(&d);
            let old = counts(&l)[0];
            assert_eq!((said, l.refreshed, counts(&l)), (vec![], 0, [old, old, old, 0]));
            add(&mut l, old as u32);
            l.refreshed = 200;
            assert_eq!(files.save(&l), []);
            let (again, ..) = Library::open(&d);
            assert_eq!((again.refreshed, counts(&again)), (200, [old + 1, old + 1, old + 1, 1]));
            assert_eq!(in_folder(&d), ["feed.json", "history.json", "saved.json", "subscriptions.json"]);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Files with fields this Apollo does not know (a newer one's) load as ever; a save writes the lists that changed and leaves
    /// the other files byte for byte as they are.
    #[test]
    fn unknown_fields_load_and_only_what_changed_is_written() {
        let d = temp("newer");
        std::fs::create_dir_all(&d).unwrap();
        let video = |id: &str| {
            format!(
                r#"{{"id":"{id}","title":"t","channel":"c","channel_id":"{TQ}","duration":483,"views":10,"published":null,
                "thumbnail":null,"live":false,"chapters":[1,2]}}"#
            )
        };
        let old = [
            (List::Subscriptions, format!(r#"[{{"id":"{TQ}","name":"Techquickie","avatar":null,"followers":7,"bell":true}}]"#)),
            (List::History, format!(r#"[{{"video":{},"at":5,"position":42,"device":"phone"}}]"#, video("his00000001"))),
            (List::Saved, format!("[{}]", video("sav00000001"))),
            (List::Feed, format!(r#"{{"refreshed":9,"items":[{{"video":{},"seen":5,"place":0}}],"cursor":7}}"#, video("fee00000001"))),
        ];
        for (list, text) in &old {
            std::fs::write(d.join(list.file()), text).unwrap();
        }
        let same = |list: List| old.iter().any(|(x, text)| *x == list && std::fs::read(d.join(list.file())).unwrap() == text.as_bytes());
        let (mut l, mut files, said) = Library::open(&d);
        assert_eq!((said, counts(&l), l.refreshed), (vec![], [1; 4], 9));
        assert_eq!((l.subscriptions[0].followers, l.history[0].position, l.saved[0].duration), (Some(7), Some(42), Some(483)));
        assert_eq!(files.save(&l), []);
        for (list, _) in &old {
            assert!(same(*list), "{} was written though nothing changed", list.file());
        }
        l.watched(vid("his00000002", TQ), Some(3));
        assert_eq!(files.save(&l), []);
        assert!(!same(List::History));
        for list in [List::Subscriptions, List::Saved, List::Feed] {
            assert!(same(list), "{} was written though only the history changed", list.file());
        }
        // all of it changed: a normal round trip
        add(&mut l, 1);
        l.refreshed = 10;
        assert_eq!(files.save(&l), []);
        let (again, _, said) = Library::open(&d);
        assert_eq!((said, format!("{again:?}")), (vec![], format!("{l:?}")));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The new file replaces the old one only once it is on the disk, whole. `/dev/full` takes no byte, and `/dev/null` takes them
    /// all and cannot be flushed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_file_that_is_not_on_the_disk_replaces_nothing() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let d = used("flush");
        let p = d.join(List::History.file());
        let old = std::fs::read(&p).unwrap();
        let (mut l, mut files, _) = Library::open(&d);
        l.watched(vid("his00000002", TQ), None);
        for (disk, why) in [("/dev/full", "No space left on device"), ("/dev/null", "Invalid argument")] {
            symlink(disk, p.with_extension(format!("tmp{}", std::process::id()))).unwrap();
            assert_eq!(files.save(&l), [Trouble::Unsaved(List::History, why.into())], "{disk}");
            assert_eq!(std::fs::read(&p).unwrap(), old, "{disk}");
        }
        // the rename is on the disk once the folder is: one that cannot be opened for that (root opens any) fails the save too
        let allow = |mode| std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode)).unwrap();
        allow(0o300);
        if File::open(&d).is_err() {
            assert_eq!(files.save(&l), [Trouble::Unsaved(List::History, "Permission denied".into())]);
            // the new file is there all the same: the change taken back is written too, and does not pass for nothing changed
            let (after, before) = (l.clone(), Library::open(&used("flush-before")).0);
            l.history = before.history;
            assert_eq!(files.save(&l), [Trouble::Unsaved(List::History, "Permission denied".into())]);
            assert_eq!(std::fs::read(&p).unwrap(), l.json(List::History).unwrap());
            l = after;
        }
        allow(0o700);
        assert_eq!(files.save(&l), []);
        assert_eq!(counts(&Library::open(&d).0), [1, 2, 1, 1]);
        // a file system that does not flush folders (nor does /proc) has not failed
        assert!(flush_folder(Path::new("/proc/self")).is_ok());
        assert_eq!(in_folder(&d), ["feed.json", "history.json", "saved.json", "subscriptions.json"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The whole list is still in memory when its file goes while Apollo is open. An empty list needs no file.
    #[test]
    fn a_file_that_is_gone_is_written_again() {
        let d = used("gone");
        let (mut l, mut files, _) = Library::open(&d);
        l.clear_history();
        assert_eq!(files.save(&l), []);
        for list in List::ALL {
            std::fs::remove_file(d.join(list.file())).unwrap();
        }
        assert_eq!(files.save(&l), []);
        assert_eq!(in_folder(&d), ["feed.json", "saved.json", "subscriptions.json"]);
        assert_eq!(counts(&Library::open(&d).0), [1, 0, 1, 1]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A list that cannot be written: that is said, the others are saved all the same, nothing is left lying about, and the next
    /// save tries again.
    #[test]
    fn a_failed_save_is_said_and_tried_again() {
        let d = used("failed");
        let (mut l, mut files, _) = Library::open(&d);
        // nothing can be renamed over a folder that has something in it
        let p = d.join(List::History.file());
        std::fs::remove_file(&p).unwrap();
        std::fs::create_dir_all(p.join("inside")).unwrap();
        for n in 1..=2 {
            add(&mut l, n);
            let said = files.save(&l);
            assert!(matches!(&said[..], [Trouble::Unsaved(List::History, why)] if !why.contains("os error")), "{said:?}");
            let others = 1 + n as usize;
            assert_eq!(counts(&Library::open(&d).0), [others, 0, others, others]);
            assert_eq!(in_folder(&d), ["feed.json", "history.json", "saved.json", "subscriptions.json"]);
        }
        std::fs::remove_dir_all(&p).unwrap();
        assert_eq!(files.save(&l), [], "nothing changed since, and yet it is written");
        assert_eq!(counts(&Library::open(&d).0), [3; 4]);
        // nor can anything be written into a folder that is a file
        std::fs::remove_dir_all(&d).unwrap();
        std::fs::write(&d, "").unwrap();
        add(&mut l, 3);
        assert_eq!(files.save(&l).len(), 4, "each list that changed");
        std::fs::remove_file(&d).unwrap();
        assert_eq!(files.save(&l), [], "the folder is made again");
        assert_eq!(counts(&Library::open(&d).0), [4; 4]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
