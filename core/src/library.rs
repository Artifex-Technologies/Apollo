//! The user's library, kept on this device only: subscriptions (no account), the feed made from them, watch history and saved
//! videos. Plain JSON files in one folder the app names (on the desktop ~/.local/share/yggdrasil/apollo).
//!
//! No account keeps a copy, so nothing here writes over what it could not read. A file that is not there is an empty list. A
//! damaged one (cut off, empty, not what Apollo writes) is renamed to say so, and the list begins empty beside it; one that cannot
//! be read at all (no permission, a disk error) stays as it is, and that list is not saved before the next start. The feed is the
//! exception: it can be fetched again, so a damaged one is simply replaced. `Files::save` writes the lists that changed, each so
//! that a power cut leaves the old file or the new one, whole.
//!
//! Two Apollos can be open on one folder (a YouTube link clicked elsewhere starts another one), each with the whole library in
//! memory. So a save first reads the files again, under a lock, and joins what another Apollo changed in them with what changed here
//! (`Library::join`). A file that is damaged by then is kept in the same way and the list written again from memory; one that cannot
//! be read is not written over. An Apollo from before this knows neither the lock nor the join: while one of those is still open, its
//! saves go over the others'.
//!
//! The feed: each channel's RSS feed gives its videos' upload times, and the feed is newest-first by them across all channels, so a
//! channel subscribed today places its older videos below newer ones from the others. yt-dlp's listing, used when a channel's RSS
//! feed fails, gives approximate times ("3 days ago"). A video without an upload time (one the listing does not date, or from a
//! feed saved before Apollo read RSS feeds or before the listing gave times) stands in with when Apollo first saw it. Once its channel's feed answers, such a video gets its time when the feed lists it, and otherwise is
//! placed just below the channel's oldest dated video: it has left the channel's latest uploads, so it is older than all of them.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs::{File, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::model::{Channel, Video};
use crate::ytdlp::ymd;
use crate::{Extractor, Uploads};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Watched {
    pub video: Video,
    /// Unix seconds.
    pub at: u64,
    /// Where playback stopped, in seconds, when known.
    #[serde(default)]
    pub position: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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

/// The oldest go first when the feed is full.
fn cut(feed: &mut Vec<FeedItem>) {
    if feed.len() > FEED_MAX {
        feed.sort_by(newest_first);
        feed.truncate(FEED_MAX);
    }
}

/// A video in the feed with newer facts (title, view count, upload time): what they lack stays as it was (an RSS feed gives no
/// length), and so does the picture already fetched.
fn newer(v: Video, was: &Video) -> Video {
    let thumbnail = was.thumbnail.clone().or(v.thumbnail.clone());
    Video { thumbnail, ..v.or(was) }
}

fn by_name(a: &Channel, b: &Channel) -> Ordering {
    a.name.to_lowercase().cmp(&b.name.to_lowercase())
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

#[derive(Clone, Debug, Default, PartialEq)]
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
    /// It is damaged: it was kept under this name, in the same folder. At a start the list begins empty; when a save finds it, the
    /// list is written again as this Apollo has it.
    Kept(List, String),
    /// It cannot be read, for this reason: it stays as it is, and the list is not saved before the next start.
    Unreadable(List, String),
    /// It could not be written, for this reason: the next save tries again.
    Unsaved(List, String),
}

/// The library's files.
pub struct Files {
    dir: PathBuf,
    /// The lists whose files could be read at the start; another is never written.
    held: Vec<Held>,
    joined: Option<Library>,
    /// How long a save waits for another Apollo's.
    wait: Duration,
}

/// A list's file as this Apollo knows it.
struct Held {
    list: List,
    path: PathBuf,
    /// What it held when it was read or written last, as Apollo writes it.
    json: Vec<u8>,
    stamp: Stamp,
    /// How many damaged ones were kept beside it then
    kept: usize,
    /// The last save could not write it, so the next one does, whatever it holds: a rename can be done and its flush fail.
    unsaved: bool,
}

/// What a list's file turns out to hold.
enum There {
    /// What it held before, if in other words (a newer Apollo's).
    Same,
    /// Another list, as Apollo writes it.
    News(Vec<u8>),
    /// There is none (any more), or none worth keeping (a damaged feed).
    Gone,
    /// It can be read, and is not what Apollo writes.
    Damaged,
    /// It cannot be read, for this reason.
    Unreadable(String),
}

/// Which file it is, without reading it: its length, when it was changed, and its number, which is another after each save. None:
/// there is no file.
type Stamp = Option<(u64, SystemTime, u64)>;

fn stamp(p: &Path) -> Stamp {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?, m.ino()))
}

/// How many damaged files of this list are kept beside its own (`keep`).
fn kept(p: &Path) -> usize {
    let name = p.with_extension("damaged-");
    let names = p.parent().and_then(|dir| std::fs::read_dir(dir).ok()).into_iter().flatten().flatten().map(|e| e.file_name());
    names.filter(|n| name.file_name().is_some_and(|name| n.as_encoded_bytes().starts_with(name.as_encoded_bytes()))).count()
}

impl Held {
    /// The file as it is now; a list that is not the one it held before goes `into` this library.
    fn read(&mut self, into: &mut Library) -> There {
        // looked at first: when another file takes its place meanwhile, that shows as outdated
        let (stamp, kept) = (stamp(&self.path), kept(&self.path));
        let there = match std::fs::read(&self.path) {
            Ok(b) if b == self.json => There::Same,
            Ok(b) if into.put(self.list, &b) => match into.json(self.list) {
                Ok(json) if json != self.json => There::News(json),
                _ => There::Same,
            },
            Ok(_) if self.list == List::Feed => There::Gone, // it can be fetched again
            Ok(_) => There::Damaged,
            Err(e) if e.kind() == ErrorKind::NotFound => There::Gone,
            // not noted as seen, so each look finds another file until this one can be read
            Err(e) => return There::Unreadable(why(&e)),
        };
        // another Apollo found the file damaged and began the list anew: nobody took away what that lacks
        if kept > self.kept && matches!(there, There::News(_)) {
            self.json = Library::default().json(self.list).unwrap_or_default();
        }
        (self.stamp, self.kept) = (stamp, kept);
        there
    }

    /// Gives a damaged file another name, which `said` tells, to make room for the list.
    fn set_aside(&mut self, at: u64, said: &mut Vec<Trouble>) -> There {
        match keep(&self.path, at) {
            Ok(name) => {
                self.kept += 1;
                said.push(Trouble::Kept(self.list, name));
            }
            // an Apollo that knows no lock has done it just now, and says so
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return There::Unreadable(format!("the file is damaged and can't be renamed ({})", why(&e))),
        }
        self.stamp = None;
        There::Gone
    }

    /// Writes the list unless the file holds it; an empty one needs no file.
    fn write(&mut self, lib: &Library, there: There) -> Result<(), String> {
        let json = lib.json(self.list).map_err(|e| why(&e))?;
        let missing = matches!(there, There::Gone) && Library::default().json(self.list).is_ok_and(|empty| json != empty);
        if json == self.json && !missing && !self.unsaved {
            return Ok(());
        }
        self.unsaved = true;
        if let There::Unreadable(why) = there {
            return Err(why);
        }
        let done = write_file(&self.path, &json);
        if done.is_ok() || std::fs::read(&self.path).is_ok_and(|b| b == json) {
            self.json = json;
        }
        done.map_err(|e| why(&e))?;
        self.unsaved = false;
        self.stamp = stamp(&self.path);
        Ok(())
    }
}

impl Files {
    /// Writes the lists that changed since they were read or written last, and one whose file is gone; what was wrong with the files
    /// and which lists could not be written. What another Apollo wrote since comes in first (`joined`). Each is flushed to the disk,
    /// which can take a slow one a second or more, and another Apollo's save is waited for: not for a window's own thread.
    pub fn save(&mut self, lib: &Library) -> Vec<Trouble> {
        self.joined = None;
        let changed = |h: &Held| h.unsaved || !lib.json(h.list).is_ok_and(|json| json == h.json);
        let changed: Vec<List> = self.held.iter().filter(|h| changed(h)).map(|h| h.list).collect();
        if changed.is_empty() && !self.outdated() {
            return vec![];
        }
        // the lock's file is in the folder; when that cannot be made, each list below says why
        let _ = std::fs::create_dir_all(&self.dir);
        let _lock = match lock_within(&self.dir, self.wait) {
            Ok(lock) => lock,
            Err(busy) => return changed.into_iter().map(|list| Trouble::Unsaved(list, busy.into())).collect(),
        };
        let (mut said, at) = (vec![], now());
        let mut theirs = Library::default();
        let mut there = vec![];
        for h in &mut self.held {
            there.push(match h.read(&mut theirs) {
                There::Damaged => h.set_aside(at, &mut said),
                as_it_is => as_it_is,
            });
        }
        if there.iter().any(|t| matches!(t, There::News(_))) {
            let mut base = Library::default();
            for (h, there) in self.held.iter_mut().zip(&mut there) {
                base.put(h.list, &h.json);
                if let There::News(json) = there {
                    h.json = std::mem::take(json);
                } else {
                    theirs.put(h.list, &h.json);
                }
            }
            self.joined = Some(Library::join(&base, lib, &theirs)).filter(|joined| joined != lib);
        }
        let lib = self.joined.as_ref().unwrap_or(lib);
        for (h, there) in self.held.iter_mut().zip(there) {
            if let Err(why) = h.write(lib, there) {
                said.push(Trouble::Unsaved(h.list, why));
            }
        }
        said
    }

    /// What the last save made of the library it was given, when another Apollo had changed the files: that has to go on from this.
    pub fn joined(&mut self) -> Option<Library> {
        self.joined.take()
    }

    /// Whether one of the files is another by now: somebody else has written. A look that reads nothing.
    fn outdated(&self) -> bool {
        self.held.iter().any(|h| stamp(&h.path) != h.stamp)
    }
}

/// The library's folder for one Apollo alone, as long as the file is held (when Apollo dies, the system lets go of it); why not, when
/// another one still has it after ten seconds. None: there is no lock to be had there, and it goes on without.
pub fn lock(dir: &Path) -> Result<Option<File>, &'static str> {
    lock_within(dir, WAIT)
}

const WAIT: Duration = Duration::from_secs(10);
/// A file of its own, which stays: a list's file is another one after each save.
const LOCK: &str = "library.lock";

fn lock_within(dir: &Path, wait: Duration) -> Result<Option<File>, &'static str> {
    let p = dir.join(LOCK);
    match File::options().append(true).create(true).open(&p).or_else(|_| File::open(&p)) {
        Ok(file) => locked(file, wait),
        // where not even this can be written, the lists cannot be either, and they say why
        Err(_) => Ok(None),
    }
}

fn locked(file: File, wait: Duration) -> Result<Option<File>, &'static str> {
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            // a file system that knows no locks
            Err(TryLockError::Error(e)) if e.kind() != ErrorKind::Interrupted => return Ok(None),
            Err(_) if started.elapsed() >= wait => return Err("another Apollo window is saving"),
            // often: one that saves again and again leaves only short gaps
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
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

fn by_id<T>(list: &[T], id: impl Fn(&T) -> &str) -> HashMap<&str, &T> {
    list.iter().map(|x| (id(x), x)).collect()
}

/// One list of `Library::join`, whose entries `id` tells apart; `both` makes one entry of two that changed on both sides. A list that
/// only one side changed stays as that side has it; otherwise what is new in mine comes first, then the others as they are in theirs,
/// and `order` sorts all of it. `max`: how many entries such a list keeps at most (what is too much, the caller cuts off).
fn join_list<T: Clone + PartialEq>(
    [base, mine, theirs]: [&[T]; 3],
    id: impl Fn(&T) -> &str,
    order: impl Fn(&T, &T) -> Ordering,
    max: usize,
    both: impl Fn(&T, &T) -> T,
) -> Vec<T> {
    if mine == base {
        return theirs.to_vec();
    }
    if theirs == base {
        return mine.to_vec();
    }
    let (was, my, their) = (by_id(base, &id), by_id(mine, &id), by_id(theirs, &id));
    // one that the other list lacks: added or changed since, or that list is full and has only later ones, so it was not taken away
    // there but fell out
    let stays = |x: &T, other: &[T]| was.get(id(x)) != Some(&x) || other.len() >= max && other.iter().all(|o| order(o, x).is_le());
    let mut out = vec![];
    for x in mine {
        match their.get(id(x)) {
            None if stays(x, theirs) => out.push(x.clone()),
            Some(y) if !was.contains_key(id(x)) => out.push(both(x, y)),
            _ => {}
        }
    }
    for y in theirs {
        match (was.get(id(y)), my.get(id(y))) {
            (_, None) if stays(y, mine) => out.push(y.clone()),
            (Some(w), Some(x)) if x == w => out.push(y.clone()),
            (Some(w), Some(&x)) if y == *w => out.push(x.clone()),
            (Some(_), Some(x)) => out.push(both(x, y)),
            _ => {}
        }
    }
    out.sort_by(order);
    out
}

impl Library {
    /// The library in `dir` with its files, and what was wrong with those (a damaged one is renamed here).
    pub fn open(dir: &Path) -> (Library, Files, Vec<Trouble>) {
        Library::open_at(dir, now())
    }

    fn open_at(dir: &Path, at: u64) -> (Library, Files, Vec<Trouble>) {
        let (mut lib, mut said) = (Library::default(), vec![]);
        let (mut held, mut lock) = (vec![], None);
        for list in List::ALL {
            let json = lib.json(list).unwrap_or_default();
            let mut h = Held { list, path: dir.join(list.file()), json, stamp: None, kept: 0, unsaved: false };
            let mut there = h.read(&mut lib);
            if matches!(there, There::Damaged) {
                // another Apollo may be giving it another name just now, and writing the list again: nobody is, under the lock
                lock.get_or_insert_with(|| self::lock(dir));
                there = h.read(&mut lib);
            }
            if matches!(there, There::Damaged) {
                there = h.set_aside(at, &mut said);
            }
            match there {
                There::Unreadable(why) => {
                    said.push(Trouble::Unreadable(list, why));
                    continue;
                }
                There::News(json) => h.json = json,
                _ => {}
            }
            held.push(h);
        }
        (lib, Files { dir: dir.to_path_buf(), held, joined: None, wait: WAIT }, said)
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

    /// Takes a list as its file holds it; false for anything else, and nothing is taken.
    fn put(&mut self, list: List, json: &[u8]) -> bool {
        match list {
            List::Subscriptions => serde_json::from_slice(json).map(|l| self.subscriptions = l),
            List::History => serde_json::from_slice(json).map(|l| self.history = l),
            List::Saved => serde_json::from_slice(json).map(|l| self.saved = l),
            List::Feed => serde_json::from_slice(json).map(|f: FeedFile| (self.refreshed, self.feed) = (f.refreshed, f.items)),
        }
        .is_ok()
    }

    /// Two libraries that both went on from `base`, as one. What only one of them added, changed or took away is so in the join
    /// too, and what one of them changed stays when the other took it away, but for a channel: whoever takes one off means it, and
    /// its facts change by themselves. Changed in both: the history has it as it was watched last, subscriptions and saved videos
    /// have my facts and what those lack from the other's, and the feed has the facts of the later refresh.
    pub fn join(base: &Library, mine: &Library, theirs: &Library) -> Library {
        let mut subscriptions = join_list(
            [&base.subscriptions, &mine.subscriptions, &theirs.subscriptions],
            |c| &c.id,
            by_name,
            usize::MAX,
            |x, y| x.clone().or(y),
        );
        let mut history = join_list(
            [&base.history, &mine.history, &theirs.history],
            |w| &w.video.id,
            |a, b| b.at.cmp(&a.at),
            HISTORY_MAX,
            |x, y| if y.at > x.at { y } else { x }.clone(),
        );
        history.truncate(HISTORY_MAX);
        // in no order of its own: what I added first, then the others' as they are
        let saved =
            join_list([&base.saved, &mine.saved, &theirs.saved], |v| &v.id, |_, _| Ordering::Equal, usize::MAX, |x, y| x.clone().or(y));

        // a channel's picture, followers and name are new without a click on it (its page was opened, the feed refreshed): that does
        // not bring back one that the other took off
        let [was, my, their] = [&base.subscriptions, &mine.subscriptions, &theirs.subscriptions].map(|l| by_id(l, |c| &c.id));
        subscriptions.retain(|c| !was.contains_key(&*c.id) || my.contains_key(&*c.id) && their.contains_key(&*c.id));
        let now = by_id(&subscriptions, |c| &c.id);
        let mut feed = join_list(
            [&base.feed, &mine.feed, &theirs.feed],
            |f| &f.video.id,
            newest_first,
            FEED_MAX,
            |x, y| {
                let (new, old) = if theirs.refreshed > mine.refreshed { (y, x) } else { (x, y) };
                let first = if y.seen < x.seen { y } else { x };
                FeedItem { video: newer(new.video.clone(), &old.video), seen: first.seen, place: first.place }
            },
        );
        // a channel that is gone takes its videos along, also those the other side has new facts for
        feed.retain(|f| now.contains_key(&*f.video.channel_id) || !was.contains_key(&*f.video.channel_id));
        cut(&mut feed);
        // the one that has refreshed since, also when its time is the earlier one: the clock was wrong at the time before
        let refreshed = match [mine, theirs].map(|l| l.refreshed != base.refreshed) {
            [true, true] => mine.refreshed.max(theirs.refreshed),
            [true, false] => mine.refreshed,
            _ => theirs.refreshed,
        };
        Library { subscriptions, history, saved, feed, refreshed }
    }

    pub fn subscribed(&self, channel_id: &str) -> bool {
        self.subscriptions.iter().any(|c| c.id == channel_id)
    }

    /// Adds a subscription (or refreshes its name and picture); returns whether it is new.
    pub fn subscribe(&mut self, c: Channel) -> bool {
        if let Some(old) = self.subscriptions.iter_mut().find(|x| x.id == c.id) {
            *old = c.or(old);
            return false;
        }
        self.subscriptions.push(c);
        self.subscriptions.sort_by(by_name);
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

    /// The channels of the feed's newest `among` videos whose length is not known, the newest video's first: an RSS feed gives none.
    pub fn lacking_lengths(&self, among: usize) -> Vec<String> {
        let mut channels = vec![];
        for v in self.feed().into_iter().take(among).filter(|v| v.duration.is_none() && !v.live) {
            if !channels.contains(&v.channel_id) {
                channels.push(v.channel_id.clone());
            }
        }
        channels
    }

    /// Takes the lengths of these videos over into the lists, where one is lacking and nothing else; true when one was.
    pub fn take_lengths(&mut self, videos: &[Video]) -> bool {
        let lengths: HashMap<&str, u64> = videos.iter().filter_map(|v| Some((v.id.as_str(), v.duration?))).collect();
        let lists = self.feed.iter_mut().map(|f| &mut f.video).chain(self.history.iter_mut().map(|w| &mut w.video)).chain(&mut self.saved);
        let mut any = false;
        for v in lists.filter(|v| v.duration.is_none()) {
            v.duration = lengths.get(v.id.as_str()).copied();
            any |= v.duration.is_some();
        }
        any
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
                old.video = newer(v, &old.video);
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
        cut(&mut self.feed);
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
    fn lengths_come_into_the_lists_where_they_are_lacking() {
        let vid =
            |id: &str, ch: &str, at: u64| Video { id: id.into(), channel_id: ch.into(), published_at: Some(at), ..Default::default() };
        let mut l = Library::default();
        for ch in ["one", "two", "three"] {
            l.subscribe(Channel { id: ch.into(), name: ch.into(), ..Default::default() });
        }
        let answer = |ch: &str, v: Vec<Video>| Ok((Channel { id: ch.into(), name: ch.into(), ..Default::default() }, v));
        let live = Video { live: true, ..vid("live", "three", 90) };
        let known = Video { duration: Some(5), ..vid("known", "three", 80) };
        l.merge_all(
            vec![
                answer("one", vec![vid("a", "one", 50), vid("b", "one", 10)]),
                answer("two", vec![vid("c", "two", 70)]),
                answer("three", vec![live, known]),
            ],
            100,
        );
        l.watched(vid("a", "one", 50), Some(3));
        l.toggle_saved(&vid("c", "two", 70));
        assert_eq!(l.lacking_lengths(61), ["two", "one"], "the newest video's channel first, once, and none for a live one");
        assert_eq!(l.lacking_lengths(3), ["two"], "only for what is shown");
        let with = |id: &str, d: Option<u64>| Video { duration: d, title: "another".into(), ..vid(id, "x", 1) };
        assert!(l.take_lengths(&[with("a", Some(60)), with("b", None), with("known", Some(9)), with("elsewhere", Some(9))]));
        assert!(!l.take_lengths(&[with("a", Some(61))]), "one that is known stays");
        let found: Vec<_> = l.feed().iter().map(|v| (v.id.clone(), v.duration, v.title.clone())).collect();
        let is = |id: &str, d| (id.to_string(), d, String::new());
        assert_eq!(
            found,
            [is("live", None), is("known", Some(5)), is("c", None), is("a", Some(60)), is("b", None)],
            "and nothing else changes"
        );
        assert_eq!((l.history[0].video.duration, l.saved[0].duration), (Some(60), None));
        assert_eq!(l.lacking_lengths(61), ["two", "one"]);
        // an RSS answer, which has no lengths, leaves them
        l.merge_all(vec![answer("one", vec![vid("a", "one", 50)])], 200);
        assert_eq!(l.feed()[3].duration, Some(60));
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

    /// What is in the folder besides the lock's file, which stays there after the first save.
    fn in_folder(d: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.retain(|n| n != LOCK);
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
            let why = "the file is damaged and can't be renamed (Permission denied)";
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

    /// The save after a failed one writes again, also when nothing differs by then: a file that was gone still is, or the new one
    /// has its place, and that is not on the disk.
    #[test]
    fn a_failed_save_is_done_again() {
        use std::os::unix::fs::PermissionsExt;
        let d = used("again");
        let mut a = Open::at(&d);
        let p = d.join(List::Saved.file());
        let new = p.with_extension(format!("tmp{}", std::process::id()));
        std::fs::remove_file(&p).unwrap();
        std::fs::create_dir(&new).unwrap();
        for _ in 0..2 {
            assert_eq!(a.save(), [Trouble::Unsaved(List::Saved, "Is a directory".into())]);
        }
        std::fs::remove_dir(&new).unwrap();
        assert_eq!((a.save(), &Library::open(&d).0), (vec![], &a.lib));
        // a folder that cannot be opened to flush it; root opens any
        let allow = |mode| std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode)).unwrap();
        allow(0o300);
        if File::open(&d).is_err() {
            add(&mut a.lib, 1);
            for _ in 0..2 {
                assert_eq!(a.save(), List::ALL.map(|list| Trouble::Unsaved(list, "Permission denied".into())));
            }
        }
        allow(0o700);
        assert_eq!((a.save(), &Library::open(&d).0), (vec![], &a.lib));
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

    /// Takes off what `add` added.
    fn take_off(l: &mut Library, n: u32) {
        l.unsubscribe(&format!("UCadded{n:017}"));
        l.history.retain(|w| w.video.id != format!("his1000{n:04}"));
        l.saved.retain(|v| v.id != format!("sav1000{n:04}"));
    }

    /// Watched at that time, and that many seconds of it.
    fn watch(l: &mut Library, id: &str, at: u64) {
        l.watched(vid(id, TQ), Some(at));
        l.history[0].at = at;
    }

    /// One Apollo that is open: what its window has, and the files.
    struct Open {
        lib: Library,
        files: Files,
    }

    impl Open {
        fn at(d: &Path) -> Open {
            let (lib, files, said) = Library::open(d);
            assert_eq!(said, []);
            Open { lib, files }
        }

        /// A save, which with nothing changed here is a look; the window goes on with what came in.
        fn save(&mut self) -> Vec<Trouble> {
            let said = self.files.save(&self.lib);
            if let Some(joined) = self.files.joined() {
                self.lib = joined;
            }
            said
        }
    }

    /// The same numbers at every run (xorshift).
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// APO-10: each of two Apollos wrote the lists as it had them, and the later save took back what the other had done.
    #[test]
    fn two_apollos_keep_each_others_changes() {
        let d = used("two-open");
        let (mut a, mut b) = (Open::at(&d), Open::at(&d));
        add(&mut a.lib, 1);
        add(&mut b.lib, 2);
        assert_eq!((a.save(), b.save()), (vec![], vec![]));
        assert_eq!(counts(&b.lib), [3; 4], "what both had, and what each added");
        assert_eq!((a.save(), &a.lib), (vec![], &b.lib), "a look brings it");
        // each takes off what the other one added, and one adds something more
        take_off(&mut a.lib, 2);
        take_off(&mut b.lib, 1);
        add(&mut b.lib, 3);
        assert_eq!((a.save(), b.save(), a.save()), (vec![], vec![], vec![]));
        let (mut want, ..) = Library::open(&used("two-open-alone"));
        add(&mut want, 3);
        assert_eq!(counts(&a.lib), [2; 4]);
        assert_eq!((&a.lib, ids(&a.lib), &a.lib.saved), (&b.lib, ids(&want), &want.saved));
        assert_eq!(Library::open(&d).0, a.lib);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(temp("two-open-alone"));
    }

    /// Three windows on one folder, a click here and a click there, each saved at once, and a look only now and then: the files are
    /// at any time what a single Apollo would have made of the same clicks.
    #[test]
    fn many_windows_do_what_one_would() {
        let d = temp("walk");
        for seed in 1..=3 {
            let _ = std::fs::remove_dir_all(&d);
            let mut dice = Dice(seed ^ 0x9E37_79B9_7F4A_7C15);
            let mut windows = [Open::at(&d), Open::at(&d), Open::at(&d)];
            let mut alone = Library::default();
            for step in 1..=150 {
                let w = &mut windows[dice.below(3) as usize];
                let n = dice.below(6);
                let (ch, v) = (channel(&format!("UC{n}")), vid(&format!("v{n}"), TQ));
                // what the window does goes by what it shows
                let (kind, subscribed, saved) = (dice.below(5), w.lib.subscribed(&ch.id), w.lib.is_saved(&v.id));
                for l in [&mut w.lib, &mut alone] {
                    match kind {
                        0 if subscribed => l.unsubscribe(&ch.id),
                        0 => _ = l.subscribe(ch.clone()),
                        1 => watch(l, &v.id, step),
                        2 => {
                            // one that another window has saved already comes to the top
                            l.saved.retain(|x| x.id != v.id);
                            if !saved {
                                l.toggle_saved(&v);
                            }
                        }
                        3 if subscribed => {
                            let videos = (0..3).map(|i| Video { views: Some(step), ..dated(&format!("f{n}{i}"), &ch.id, n * 10 + i) });
                            l.merge_channel(&ch, videos.collect(), step);
                            l.refreshed = step;
                        }
                        _ => {}
                    }
                }
                assert_eq!(w.save(), []);
                let (there, ..) = Library::open(&d);
                assert_eq!(there.subscriptions, alone.subscriptions, "step {step} of {seed}");
                assert_eq!(there.history, alone.history, "step {step} of {seed}");
                assert_eq!(there.saved, alone.saved, "step {step} of {seed}");
                assert_eq!((there.feed(), there.refreshed), (alone.feed(), alone.refreshed), "step {step} of {seed}");
            }
            for w in &mut windows {
                assert_eq!((w.save(), &w.lib), (vec![], &Library::open(&d).0));
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Gives an entry of a list these facts, adds it with them or takes it away.
    fn set(l: &mut Library, list: List, id: &str, facts: Option<u64>) {
        fn put<T>(l: &mut Vec<T>, is: impl Fn(&T) -> bool, new: Option<T>) {
            match (l.iter().position(is), new) {
                (Some(i), Some(new)) => l[i] = new,
                (Some(i), None) => _ = l.remove(i),
                (None, Some(new)) => l.insert(0, new),
                (None, None) => {}
            }
        }
        let video = |views| Video { views: Some(views), ..vid(id, TQ) };
        match list {
            List::Subscriptions => put(&mut l.subscriptions, |c| c.id == id, facts.map(|n| Channel { followers: Some(n), ..channel(id) })),
            List::History => {
                put(&mut l.history, |w| w.video.id == id, facts.map(|at| Watched { video: vid(id, TQ), at, position: Some(at) }))
            }
            List::Saved => put(&mut l.saved, |v| v.id == id, facts.map(video)),
            List::Feed => put(&mut l.feed, |f| f.video.id == id, facts.map(|n| FeedItem { video: video(n), seen: 1, place: 0 })),
        }
    }

    fn get(l: &Library, list: List, id: &str) -> Option<u64> {
        match list {
            List::Subscriptions => l.subscriptions.iter().find(|c| c.id == id)?.followers,
            List::History => l.history.iter().find(|w| w.video.id == id).map(|w| w.at),
            List::Saved => l.saved.iter().find(|v| v.id == id)?.views,
            List::Feed => l.feed.iter().find(|f| f.video.id == id)?.video.views,
        }
    }

    /// Everything that can have become of an entry in two Apollos since both read it, in each list and with either one's save first.
    #[test]
    fn what_becomes_of_an_entry() {
        const BOTH: u64 = 9;
        // its facts before, in the one Apollo and in the other, then in the join; 0: it is not there
        let table = [
            (1, 1, 1, 1),
            (1, 0, 0, 0),
            // taken off in one and as it was in the other
            (1, 0, 1, 0),
            (1, 1, 0, 0),
            // changed in one
            (1, 2, 1, 2),
            (1, 1, 2, 2),
            (1, 2, 0, 2),
            (1, 0, 2, 2),
            // added in one
            (0, 2, 0, 2),
            (0, 0, 2, 2),
            // changed or added in both
            (1, 2, 2, 2),
            (0, 2, 2, 2),
            (1, 2, 3, BOTH),
            (1, 3, 2, BOTH),
            (0, 2, 3, BOTH),
            (0, 3, 2, BOTH),
        ];
        let id = |(base, one, other, _): (u64, u64, u64, u64)| format!("e{base}{one}{other}");
        let there = |facts: u64| (facts > 0).then_some(facts);
        let d = temp("table");
        for list in List::ALL {
            for one_first in [true, false] {
                let _ = std::fs::remove_dir_all(&d);
                let mut start = Open::at(&d);
                start.lib.subscribe(channel(TQ));
                start.lib.refreshed = 1;
                for row in table {
                    set(&mut start.lib, list, &id(row), there(row.0));
                }
                assert_eq!(start.save(), []);
                let (mut one, mut other) = (Open::at(&d), Open::at(&d));
                (one.lib.refreshed, other.lib.refreshed) = (20, 10);
                for row in table {
                    set(&mut one.lib, list, &id(row), there(row.1));
                    set(&mut other.lib, list, &id(row), there(row.2));
                }
                let (first, second) = if one_first { (&mut one, &mut other) } else { (&mut other, &mut one) };
                assert_eq!((first.save(), second.save(), first.save()), (vec![], vec![], vec![]));
                assert_eq!(one.lib, other.lib);
                for row in table {
                    let want = match (row.3, list) {
                        // taken off in one: gone, whatever the other knows of the channel since
                        (_, List::Subscriptions) if row.0 > 0 && row.1.min(row.2) == 0 => 0,
                        (BOTH, List::History) => 3,      // watched last
                        (BOTH, List::Feed) => row.1,     // refreshed last
                        (BOTH, _) if one_first => row.2, // who joins them
                        (BOTH, _) => row.1,
                        (facts, _) => facts,
                    };
                    assert_eq!(get(&one.lib, list, &id(row)), there(want), "{list:?}, {row:?}, one first: {one_first}");
                }
                assert_eq!(Library::open(&d).0, one.lib);
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Changed in both, an entry loses no fact that one of them has; and each list comes out in its own order.
    #[test]
    fn a_join_loses_no_fact_and_keeps_each_order() {
        let mut base = Library::default();
        for (id, name) in [("b", "beta"), ("d", "Delta")] {
            base.subscribe(Channel { id: id.into(), name: name.into(), ..Default::default() });
        }
        for (id, at) in [("again", 10), ("older", 11), ("old", 12)] {
            watch(&mut base, id, at);
            base.toggle_saved(&vid(id, TQ));
        }
        let (mut mine, mut theirs) = (base.clone(), base.clone());
        let known = |name: &str, avatar: Option<&str>, followers| Channel {
            id: "d".into(),
            name: name.into(),
            avatar: avatar.map(str::to_string),
            followers,
        };
        mine.subscribe(known("", None, Some(7)));
        theirs.subscribe(known("Delta (new)", Some("picture"), Some(6)));
        for (l, new) in [(&mut mine, "Alpha"), (&mut theirs, "charlie")] {
            l.subscribe(Channel { id: new.into(), name: new.into(), ..Default::default() });
        }
        // one saves two videos and takes one off, the other saves one of them too, and one more
        for id in ["m1", "both"] {
            mine.toggle_saved(&Video { views: Some(3), ..vid(id, "") });
        }
        for id in ["both", "t1"] {
            theirs.toggle_saved(&Video { duration: Some(60), views: Some(2), ..vid(id, TQ) });
        }
        theirs.toggle_saved(&vid("older", TQ));
        for (id, at) in [("mine", 30), ("again", 50)] {
            watch(&mut mine, id, at);
        }
        for (id, at) in [("again", 35), ("theirs", 40)] {
            watch(&mut theirs, id, at);
        }

        let j = Library::join(&base, &mine, &theirs);
        let names: Vec<&str> = j.subscriptions.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta", "charlie", "Delta"], "by name, however it is written");
        assert_eq!(j.subscriptions[3], known("Delta", Some("picture"), Some(7)), "my facts, and what I did not know");
        let saved: Vec<&str> = j.saved.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(saved, ["both", "m1", "t1", "old", "again"], "mine first, then as the file has them");
        assert_eq!(j.saved[0], Video { duration: Some(60), views: Some(3), ..vid("both", TQ) });
        let history: Vec<_> = j.history.iter().map(|w| (w.video.id.as_str(), w.at, w.position.unwrap())).collect();
        assert_eq!(history, [("again", 50, 50), ("theirs", 40, 40), ("mine", 30, 30), ("old", 12, 12), ("older", 11, 11)]);
    }

    /// The feed after two refreshes: the later one's facts, the picture that is in the cache already, and when a video was seen
    /// first. A channel's videos go when it goes, also when the other one has a new name for it.
    #[test]
    fn a_join_of_two_refreshes() {
        let all = ["both", "gone", "renamed"].map(|id| Channel { id: id.into(), name: id.into(), ..Default::default() });
        let video = |c: &Channel, id: &str, views: u64, picture: &str| Video {
            views: Some(views),
            thumbnail: Some(picture.into()),
            ..dated(&format!("{}-{id}", c.id), &c.id, 500)
        };
        let mut base = Library { refreshed: 100, ..Default::default() };
        for c in &all {
            base.subscribe(c.clone());
            base.merge_channel(c, vec![video(c, "listed", 1, "first"), video(c, "past", 1, "first")], 100);
        }
        for (mine_at, theirs_at) in [(300, 200), (200, 300)] {
            let [mut mine, mut theirs] = [mine_at, theirs_at].map(|at| {
                let mut l = base.clone();
                l.refreshed = at;
                for c in &all {
                    l.merge_channel(c, vec![video(c, "new", at, &format!("at {at}")), video(c, "listed", at, "later")], at);
                }
                l
            });
            // taken off here; the other one has a new name for the second
            mine.unsubscribe("gone");
            mine.unsubscribe("renamed");
            theirs.subscribe(Channel { name: "Renamed".into(), ..all[2].clone() });

            for (x, y) in [(&mine, &theirs), (&theirs, &mine)] {
                assert_eq!(Library::join(&base, x, y).subscriptions, all[..1]);
            }
            let j = Library::join(&base, &mine, &theirs);
            assert_eq!(j.refreshed, 300);
            let facts = |f: &FeedItem| (f.video.id.clone(), f.video.views.unwrap(), f.video.thumbnail.clone().unwrap(), f.seen);
            let mut feed: Vec<_> = j.feed.iter().map(facts).collect();
            feed.sort();
            let want = [("both-listed", 300, "first", 100), ("both-new", 300, "at 200", 200), ("both-past", 1, "first", 100)];
            assert_eq!(feed, want.map(|(id, views, picture, seen)| (id.to_string(), views, picture.to_string(), seen)));
        }
    }

    /// The history and the feed hold no more than they may, and what the limit pushed out in one Apollo is not taken off in the
    /// other: it stays while there is room.
    #[test]
    fn a_join_keeps_to_the_limits() {
        let (a, b) = (channel("UCa"), channel("UCb"));
        let mut base = Library::default();
        for i in 0..HISTORY_MAX as u64 {
            watch(&mut base, &format!("w{i:04}"), 1000 + i);
        }
        base.subscribe(a.clone());
        base.subscribe(b.clone());
        base.merge_channel(&a, (0..FEED_MAX as u64 - 50).map(|i| dated(&format!("a{i:03}"), &a.id, 1000 + i)).collect(), 1);
        base.merge_channel(&b, (0..50).map(|i| dated(&format!("b{i:03}"), &b.id, 1500 + i)).collect(), 1);
        let (mut mine, mut theirs) = (base.clone(), base.clone());
        for i in 0..3 {
            watch(&mut mine, &format!("mine{i}"), 5000 + i);
            watch(&mut theirs, &format!("theirs{i}"), 6000 + i);
        }
        // the oldest of all, watched again
        watch(&mut theirs, "w0000", 7000);
        mine.merge_channel(&a, (0..3).map(|i| dated(&format!("mine{i}"), &a.id, 5000 + i)).collect(), 2);
        theirs.merge_channel(&a, (0..3).map(|i| dated(&format!("theirs{i}"), &a.id, 6000 + i)).collect(), 2);
        assert_eq!([&mine, &theirs].map(|l| (l.history.len(), l.feed.len())), [(HISTORY_MAX, FEED_MAX); 2]);

        for (x, y) in [(&mine, &theirs), (&theirs, &mine)] {
            let j = Library::join(&base, x, y);
            assert_eq!((j.history.len(), j.feed.len()), (HISTORY_MAX, FEED_MAX));
            let history: Vec<&str> = j.history.iter().map(|w| w.video.id.as_str()).collect();
            assert_eq!(history[..7], ["w0000", "theirs2", "theirs1", "theirs0", "mine2", "mine1", "mine0"]);
            assert_eq!((history[7], *history.last().unwrap()), ("w1999", "w0007"), "the oldest went");
            let feed = ids(&j);
            assert_eq!(feed[..6], ["theirs2", "theirs1", "theirs0", "mine2", "mine1", "mine0"]);
            assert_eq!(feed.last().unwrap(), "a006", "the oldest went");
        }
        // where the other one took something off there is room
        theirs = base.clone();
        theirs.history.drain(100..150);
        theirs.unsubscribe(&b.id);
        for (x, y) in [(&mine, &theirs), (&theirs, &mine)] {
            let j = Library::join(&base, x, y);
            assert_eq!((j.history.len(), j.history.last().unwrap().video.id.as_str()), (HISTORY_MAX - 50 + 3, "w0000"));
            assert_eq!((j.feed.len(), ids(&j).last().unwrap().as_str()), (FEED_MAX - 50 + 3, "a000"));
        }
        // and a history that was cleared stays so
        theirs.clear_history();
        for (x, y) in [(&mine, &theirs), (&theirs, &mine)] {
            assert_eq!(Library::join(&base, x, y).history, mine.history[..3], "only what was watched since");
        }
    }

    /// The join's rule for one entry, as plainly as it can be said.
    fn rule<T: Clone + PartialEq>(base: Option<&T>, mine: Option<&T>, theirs: Option<&T>, both: impl Fn(&T, &T) -> T) -> Option<T> {
        if mine == base {
            return theirs.cloned();
        }
        if theirs == base {
            return mine.cloned();
        }
        match (mine, theirs) {
            (Some(x), Some(y)) => Some(both(x, y)),
            (x, y) => x.or(y).cloned(),
        }
    }

    /// Every entry of a joined list is what the rule makes of it, and nothing else is in the list.
    fn by_the_rule<T: Clone + PartialEq + std::fmt::Debug>(
        [base, mine, theirs, joined]: [&[T]; 4],
        id: impl Fn(&T) -> &str,
        both: impl Fn(&T, &T) -> T,
    ) {
        let mut all: Vec<&str> = [base, mine, theirs].into_iter().flatten().map(&id).collect();
        all.sort();
        all.dedup();
        let mut left = joined.len();
        for i in all {
            let [b, m, t, j] = [base, mine, theirs, joined].map(|l| l.iter().find(|x| id(x) == i));
            assert_eq!(j, rule(b, m, t, &both).as_ref(), "before {b:?}, mine {m:?}, theirs {t:?}");
            left -= j.iter().len();
        }
        assert_eq!(left, 0, "twice, or from nowhere: {joined:?}");
    }

    /// Entries added, changed and taken away at random, few enough that both sides often do something to the same one.
    fn at_random(l: &mut Library, dice: &mut Dice) {
        for _ in 0..dice.below(12) {
            let list = List::ALL[dice.below(4) as usize];
            let (n, facts) = (dice.below(7), dice.below(4).checked_sub(1));
            // each video of the feed has its channel, and is in the feed only with that
            let ch = format!("c{}", n % 3);
            match list {
                List::Subscriptions if facts.is_none() => l.unsubscribe(&ch),
                List::Subscriptions => set(l, list, &ch, facts),
                List::Feed if !l.subscribed(&ch) => {}
                _ => set(l, list, &format!("{}{n}", list.file()), facts.map(|f| 100 * f + n)),
            }
            l.feed.iter_mut().filter(|f| f.video.channel_id == TQ).for_each(|f| f.video.channel_id = ch.clone());
        }
        l.subscriptions.sort_by(by_name);
        l.history.sort_by_key(|w| std::cmp::Reverse(w.at));
        // (earlier than before: the clock was put right)
        l.refreshed = (l.refreshed + dice.below(5)).saturating_sub(dice.below(3));
    }

    /// Random libraries, joined both ways round, against the rule.
    #[test]
    fn joins_at_random_go_by_the_rule() {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        for _ in 0..1000 {
            let mut base = Library::default();
            for _ in 0..3 {
                at_random(&mut base, &mut dice);
            }
            let mut sides = [base.clone(), base.clone()];
            sides.iter_mut().for_each(|l| at_random(l, &mut dice));
            let entries = [[0, 1], [1, 0]].map(|[i, k]| {
                let (mine, theirs) = (&sides[i], &sides[k]);
                let j = Library::join(&base, mine, theirs);
                let all = [&base, mine, theirs, &j];
                // (a channel that the other one took off counts as taken off here as well)
                let kept = |l: &Library, other: &Library| -> Vec<Channel> {
                    l.subscriptions.iter().filter(|c| !base.subscribed(&c.id) || other.subscribed(&c.id)).cloned().collect()
                };
                let (x, y) = (kept(mine, theirs), kept(theirs, mine));
                by_the_rule([&base.subscriptions, &x, &y, &j.subscriptions], |c| &c.id, |x, _| x.clone());
                by_the_rule(all.map(|l| &l.history[..]), |w| &w.video.id, |x, y| if y.at > x.at { y } else { x }.clone());
                by_the_rule(all.map(|l| &l.saved[..]), |v| &v.id, |x, _| x.clone());
                // a video goes with its channel; the rule is for those whose channel nobody took off
                let of = |l: &Library, with: [&Library; 2]| -> Vec<FeedItem> {
                    l.feed.iter().filter(|f| with.iter().all(|l| l.subscribed(&f.video.channel_id))).cloned().collect()
                };
                let feeds = [of(&base, [mine, theirs]), of(mine, [&j; 2]), of(theirs, [&j; 2]), j.feed.clone()];
                let later = |x: &FeedItem, y: &FeedItem| if theirs.refreshed > mine.refreshed { y } else { x }.clone();
                by_the_rule([0, 1, 2, 3].map(|n| &feeds[n][..]), |f| &f.video.id, later);
                let [was, my, their] = [&base, mine, theirs].map(|l| Some(&l.refreshed));
                assert_eq!(Some(j.refreshed), rule(was, my, their, |x, y| *x.max(y)));

                assert!(j.subscriptions.is_sorted_by(|a, b| by_name(a, b).is_le()), "{:?}", j.subscriptions);
                assert!(j.history.is_sorted_by(|a, b| a.at >= b.at), "{:?}", j.history);
                if theirs.saved == base.saved {
                    assert_eq!(j.saved, mine.saved);
                } else if mine.saved != base.saved {
                    // what only I have, or have added too, then the file's
                    let has = |l: &Library, v: &&Video| l.is_saved(&v.id);
                    let first = mine.saved.iter().filter(|v| !has(&base, v) || !has(theirs, v));
                    let then = theirs.saved.iter().filter(|v| has(&base, v) || !has(mine, v));
                    let order: Vec<&str> = first.chain(then).filter(|v| has(&j, v)).map(|v| &*v.id).collect();
                    assert_eq!(j.saved.iter().map(|v| &*v.id).collect::<Vec<_>>(), order);
                }

                let videos = j.history.iter().map(|w| &w.video).chain(&j.saved).chain(j.feed.iter().map(|f| &f.video));
                let mut ids: Vec<String> = videos.map(|v| &v.id).chain(j.subscriptions.iter().map(|c| &c.id)).cloned().collect();
                ids.sort();
                ids
            });
            assert_eq!(entries[0], entries[1], "the same ones, whoever joins them");
        }
    }

    /// Another Apollo has the lock: a save waits for it, says so when that takes too long, and writes nothing.
    #[test]
    fn a_save_waits_for_another_apollos() {
        let d = used("busy");
        let (mut a, mut b) = (Open::at(&d), Open::at(&d));
        b.lib.watched(vid("his00000003", TQ), None);
        assert_eq!(b.save(), []);
        assert_eq!(a.files.wait, Duration::from_secs(10));
        a.files.wait = Duration::from_millis(50);
        let other = lock(&d).unwrap();
        assert!(other.is_some());
        // it wanted to see what is new and has nothing to write: nothing to say
        assert_eq!((a.save(), a.lib.history.len(), a.files.outdated()), (vec![], 1, true));
        a.lib.watched(vid("his00000002", TQ), None);
        a.lib.toggle_saved(&vid("sav00000002", TQ));
        for _ in 0..2 {
            let busy = |list| Trouble::Unsaved(list, "another Apollo window is saving".into());
            assert_eq!(a.save(), [busy(List::History), busy(List::Saved)]);
            assert_eq!(Library::open(&d).0, b.lib);
        }
        let started = Instant::now();
        assert_eq!(b.save(), [], "nothing new, nothing to write: no waiting");
        assert!(started.elapsed() < Duration::from_secs(5));
        // it goes on as soon as the other one is done
        a.files.wait = Duration::from_secs(10);
        std::thread::scope(|s| {
            s.spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                drop(other);
            });
            assert_eq!(a.save(), []);
        });
        assert!((100..5000).contains(&started.elapsed().as_millis()));
        assert_eq!((counts(&a.lib), &Library::open(&d).0), ([1, 3, 2, 1], &a.lib));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Where no lock is to be had, a save goes on without. A lock's file that may only be read does.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_save_without_a_lock() {
        use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
        const O_PATH: i32 = 0o10000000;
        let d = used("lockless");
        let p = d.join(LOCK);
        // opened as a name only, a file refuses the lock, as one on a file system without locks does
        let name = File::options().read(true).custom_flags(O_PATH).open(&p).unwrap();
        assert!(matches!(name.try_lock(), Err(TryLockError::Error(_))));
        assert!(matches!(locked(name, WAIT), Ok(None)));
        std::fs::remove_file(&p).unwrap();
        symlink("nowhere/lock", &p).unwrap();
        assert!(matches!(lock(&d), Ok(None)));
        let mut a = Open::at(&d);
        add(&mut a.lib, 1);
        assert_eq!((a.save(), &Library::open(&d).0), (vec![], &a.lib));
        std::fs::remove_file(&p).unwrap();
        std::fs::write(&p, "").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o444)).unwrap();
        let held = lock(&d);
        assert!(matches!(held, Ok(Some(_))) && lock_within(&d, Duration::ZERO).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The look before a save, which reads nothing: a file that another Apollo has written is another one, and what this one has read
    /// or written last is not.
    #[test]
    fn a_look_tells_who_has_written() {
        let d = temp("look");
        let (mut a, mut b) = (Open::at(&d), Open::at(&d));
        assert_eq!((a.save(), d.exists()), (vec![], false), "nothing to save, no folder");
        for n in 1..=3 {
            add(&mut a.lib, n);
            assert_eq!(a.save(), []);
            assert_eq!((a.files.outdated(), b.files.outdated()), (false, true));
            assert_eq!((b.save(), &b.lib), (vec![], &a.lib));
            assert_eq!((a.files.outdated(), b.files.outdated()), (false, false), "looking writes nothing");
        }
        std::fs::remove_file(d.join(List::Saved.file())).unwrap();
        assert!(a.files.outdated());
        assert_eq!((a.save(), a.files.outdated()), (vec![], false));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A file that is damaged while Apollo is open: kept and said as at a start, and the list, which is still in memory, is written
    /// again. The other lists are joined as ever.
    #[test]
    fn a_file_damaged_since_the_start_is_kept() {
        for list in List::ALL {
            for damage in ["", "[{\"id\":", "7"] {
                let d = used("damaged-since");
                let (mut a, mut b) = (Open::at(&d), Open::at(&d));
                add(&mut b.lib, 2);
                assert_eq!(b.save(), []);
                std::fs::write(d.join(list.file()), damage).unwrap();
                add(&mut a.lib, 1);
                let said = a.save();
                let mut want = [3; 4];
                want[list as usize] = 2;
                assert_eq!(counts(&a.lib), want, "{list:?} is what this Apollo had");
                match &said[..] {
                    [] => assert_eq!((list, in_folder(&d).len()), (List::Feed, 4)),
                    [Trouble::Kept(x, name)] => {
                        assert!(*x == list && name.starts_with(&list.file().replace(".json", ".damaged-2")), "{said:?}");
                        assert_eq!(std::fs::read(d.join(name)).unwrap(), damage.as_bytes());
                    }
                    _ => panic!("{said:?}"),
                }
                assert_eq!((Library::open(&d).0, a.save()), (a.lib.clone(), vec![]));
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }

    /// A file is damaged while Apollo is open, and one that starts then, or saves next, keeps it and begins the list anew. That takes
    /// nothing off the list of the one that was open: it may be the only whole copy.
    #[test]
    fn a_list_begun_anew_takes_nothing_away() {
        for (list, starts) in [List::Subscriptions, List::History, List::Saved].into_iter().flat_map(|l| [(l, true), (l, false)]) {
            let d = used("anew");
            let (mut a, mut b) = (Open::at(&d), Open::at(&d));
            add(&mut a.lib, 1);
            assert_eq!(a.save(), []);
            std::fs::write(d.join(list.file()), "[{").unwrap();
            if starts {
                let (lib, files, said) = Library::open(&d);
                assert!(matches!(said[..], [Trouble::Kept(..)]), "{said:?}");
                b = Open { lib, files };
            }
            add(&mut b.lib, 2);
            b.save();
            assert_eq!((a.save(), counts(&a.lib)), (vec![], [3; 4]), "{list:?}, found by a start: {starts}");
            assert_eq!((b.save(), &b.lib, &Library::open(&d).0), (vec![], &a.lib, &a.lib));
            // from here on it is a list like any other
            b.lib.unsubscribe(TQ);
            b.lib.clear_history();
            b.lib.saved.clear();
            assert_eq!((b.save(), a.save(), counts(&a.lib)), (vec![], vec![], [2, 0, 0, 2]));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// A damaged file that is mended by hand and put back while Apollo is open: the list goes on from it, also when another one was
    /// begun and saved there meanwhile.
    #[test]
    fn a_mended_file_is_taken_over() {
        let d = used("mended");
        let p = d.join(List::Saved.file());
        let whole = std::fs::read(&p).unwrap();
        std::fs::write(&p, &whole[1..]).unwrap();
        let (lib, files, said) = Library::open(&d);
        assert!(matches!(&said[..], [Trouble::Kept(List::Saved, _)]) && lib.saved.is_empty(), "{said:?}");
        let mut a = Open { lib, files };
        std::fs::write(&p, &whole).unwrap();
        add(&mut a.lib, 1);
        assert_eq!((a.save(), counts(&a.lib), &Library::open(&d).0), (vec![], [2; 4], &a.lib));
        std::fs::write(&p, &whole).unwrap();
        add(&mut a.lib, 2);
        assert_eq!((a.save(), counts(&a.lib)), (vec![], [3, 3, 2, 3]));
        assert!(a.lib.is_saved("sav00000001") && a.lib.is_saved("sav10000002"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two Apollos find the same damaged file, one at its start: what the other one puts in its place is not taken for it.
    #[test]
    fn a_start_waits_while_another_apollo_mends_a_file() {
        let d = used("mending");
        let p = d.join(List::History.file());
        let whole = std::fs::read(&p).unwrap();
        std::fs::write(&p, "[{").unwrap();
        let other = lock(&d).unwrap();
        std::thread::scope(|s| {
            let start = s.spawn(|| Library::open(&d));
            std::thread::sleep(Duration::from_millis(200));
            write_file(&p, &whole).unwrap();
            drop(other);
            let (l, _, said) = start.join().unwrap();
            assert_eq!((counts(&l), said), ([1; 4], vec![]));
        });
        assert_eq!(in_folder(&d), ["feed.json", "history.json", "saved.json", "subscriptions.json"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A file that cannot be read since the start (the disk gives an error) is not written over. Readable again, it is joined.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_unreadable_since_the_start_is_left_alone() {
        for list in List::ALL {
            let d = used("unreadable-since");
            let (mut a, mut b) = (Open::at(&d), Open::at(&d));
            add(&mut b.lib, 2);
            assert_eq!(b.save(), []);
            let (p, aside, mem) = (d.join(list.file()), d.join("aside"), Path::new("/proc/self/mem"));
            std::fs::rename(&p, &aside).unwrap();
            std::os::unix::fs::symlink(mem, &p).unwrap();
            let mut want = [2; 4];
            want[list as usize] = 1;
            assert_eq!((a.save(), counts(&a.lib)), (vec![], want), "a look, and nothing to write");
            add(&mut a.lib, 1);
            for _ in 0..2 {
                assert_eq!(a.save(), [Trouble::Unsaved(list, "Input/output error".into())]);
                assert_eq!(std::fs::read_link(&p).unwrap(), mem);
            }
            std::fs::rename(&aside, &p).unwrap();
            assert_eq!((a.save(), counts(&a.lib), &Library::open(&d).0), (vec![], [3; 4], &a.lib));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// Another Apollo's changes came in, and the disk is full: the window has them all the same, and goes on from what the files hold.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_join_that_cannot_be_written() {
        let d = used("full");
        let (mut a, mut b) = (Open::at(&d), Open::at(&d));
        add(&mut b.lib, 2);
        assert_eq!(b.save(), []);
        add(&mut a.lib, 1);
        for list in List::ALL {
            let new = d.join(list.file()).with_extension(format!("tmp{}", std::process::id()));
            std::os::unix::fs::symlink("/dev/full", new).unwrap();
        }
        assert_eq!(a.save(), List::ALL.map(|list| Trouble::Unsaved(list, "No space left on device".into())));
        assert_eq!((counts(&a.lib), Library::open(&d).0), ([3; 4], b.lib.clone()));
        // what came in is taken off again there, and is not something that was added here
        take_off(&mut b.lib, 2);
        assert_eq!((b.save(), a.save()), (vec![], vec![]));
        assert_eq!((counts(&a.lib), a.lib.subscribed("UCadded00000000000000001")), ([2; 4], true));
        assert_eq!(Library::open(&d).0, a.lib);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Whether what `add` added is in each list.
    fn has(l: &Library, n: u32) -> [bool; 4] {
        let (history, feed) = (format!("his1000{n:04}"), format!("fee1000{n:04}"));
        [
            l.subscribed(&format!("UCadded{n:017}")),
            l.history.iter().any(|w| w.video.id == history),
            l.is_saved(&format!("sav1000{n:04}")),
            l.feed.iter().any(|f| f.video.id == feed),
        ]
    }

    /// One of several Apollos on a folder. Again and again it adds something to each list, takes off what it added two rounds before,
    /// and saves; after each save it has of its own what it should have, whatever the others did meanwhile.
    fn busy(d: &Path, who: u32, rounds: u32) {
        let mut me = Open::at(d);
        me.files.wait = Duration::from_secs(60); // a crowd on a slow disk
        for n in 0..rounds {
            add(&mut me.lib, who * 1000 + n);
            if n > 1 {
                take_off(&mut me.lib, who * 1000 + n - 2);
            }
            assert_eq!(me.save(), []);
            println!("saved {n}");
            for k in 0..=n {
                assert_eq!(has(&me.lib, who * 1000 + k), [k + 2 > n; 4], "what {who} added in round {k}, after round {n}");
            }
        }
    }

    /// Runs `crowd`, and all the while every file is there and whole. Then each of the 1..=`last` Apollos has left what its last two
    /// rounds added, and what was there before still is.
    fn nothing_lost(d: &Path, last: u32, rounds: u32, crowd: impl FnOnce()) {
        let done = std::sync::atomic::AtomicBool::new(false);
        let run = std::thread::scope(|s| {
            s.spawn(|| {
                while !done.load(Relaxed) {
                    for list in List::ALL {
                        let there = std::fs::read(d.join(list.file())).unwrap();
                        assert!(Library::default().put(list, &there), "{list:?}: {:?}", String::from_utf8_lossy(&there));
                    }
                    std::thread::sleep(Duration::from_micros(100));
                }
            });
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(crowd));
            done.store(true, Relaxed);
            run
        });
        run.unwrap();
        let (l, _, said) = Library::open(d);
        assert_eq!((said, counts(&l)), (vec![], [1 + 2 * last as usize; 4]));
        for who in 1..=last {
            assert_eq!([rounds - 2, rounds - 1].map(|n| has(&l, who * 1000 + n)), [[true; 4]; 2], "{who}'s");
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_crowd_of_apollos_loses_nothing() {
        let d = used("crowd");
        nothing_lost(&d, 6, 40, || {
            std::thread::scope(|s| {
                for who in 1..=6 {
                    let d = &d;
                    s.spawn(move || busy(d, who, 40));
                }
            })
        });
    }

    /// Another process of this program, which runs only the test below.
    fn process(d: &Path, who: u32, rounds: u32) -> std::process::Child {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "library::tests::one_process_of_several", "--nocapture"])
            .env("APOLLO_TEST_PROCESS", format!("{who} {rounds} {}", d.display()))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// What `process` starts; nothing otherwise. Without rounds it gets stuck in a save, between the lock and the rename.
    #[test]
    fn one_process_of_several() {
        let Ok(told) = std::env::var("APOLLO_TEST_PROCESS") else { return };
        let told: Vec<&str> = told.splitn(3, ' ').collect();
        let (who, rounds, d) = (told[0].parse().unwrap(), told[1].parse().unwrap(), Path::new(told[2]));
        if rounds > 0 {
            return busy(d, who, rounds);
        }
        // the history's new file is a pipe that nobody empties, and there is more to write than goes into one
        let new = d.join(List::History.file()).with_extension(format!("tmp{}", std::process::id()));
        std::os::unix::fs::symlink("/proc/self/fd/2", new).unwrap();
        let mut me = Open::at(d);
        add(&mut me.lib, who * 1000);
        (0..1000).for_each(|n| watch(&mut me.lib, &format!("long{n:07}"), n));
        me.save();
    }

    #[test]
    fn two_processes_lose_nothing() {
        let d = used("processes");
        nothing_lost(&d, 2, 100, || {
            for p in [1, 2].map(|who| process(&d, who, 100)) {
                let out = p.wait_with_output().unwrap();
                assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            }
        });
    }

    /// An Apollo that is killed in the middle of a save holds nobody up and leaves whole files.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_killed_apollo_leaves_whole_files_and_no_lock() {
        use std::io::{BufRead, BufReader, Read};
        let d = used("killed");
        let mut a = Open::at(&d);
        let mut stuck = process(&d, 9, 0);
        let mut pipe = stuck.stderr.take().unwrap();
        pipe.read_exact(&mut [0; 2]).unwrap();
        add(&mut a.lib, 1);
        a.files.wait = Duration::from_millis(50);
        assert_eq!(a.save().len(), 4, "it has the lock");
        stuck.kill().unwrap();
        stuck.wait().unwrap();
        a.files.wait = Duration::from_secs(5);
        assert_eq!(a.save(), []);
        // its subscriptions were written already, the lists after them not
        assert_eq!((has(&a.lib, 9000), counts(&a.lib)), ([true, false, false, false], [3, 2, 2, 2]));
        assert_eq!(Library::open(&d).0, a.lib);

        // and at any moment: what it had saved is there
        let mut dice = Dice(1);
        for who in 1..=8 {
            let mut child = process(&d, who, 999);
            let lines = BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok);
            let mut saved = lines.filter_map(|l| l.strip_prefix("saved ")?.parse::<u32>().ok());
            let first = saved.nth(2 + dice.below(5) as usize).unwrap();
            std::thread::sleep(Duration::from_micros(dice.below(3000)));
            child.kill().unwrap();
            child.wait().unwrap();
            let last = who * 1000 + saved.last().unwrap_or(first);
            assert_eq!(a.save(), []);
            assert_eq!((has(&a.lib, last), has(&a.lib, last - 2), has(&a.lib, 1)), ([true; 4], [false; 4], [true; 4]));
        }
        assert_eq!(Library::open(&d).0, a.lib);
        let _ = std::fs::remove_dir_all(&d);
    }
}
