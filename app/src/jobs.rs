//! Work off the window's thread: pictures (a few at a time, from YouTube's picture hosts only, into the cache), the extractor's
//! answers, the library's files, playback in yggdrasil-player and downloads through yt-dlp. Each sends a `Msg` back and wakes the
//! window.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use apollo_core::library::{Fetched, Library, Trouble};
use apollo_core::model::{plain_picture, valid_video_id, Channel, Details, Video};
use apollo_core::Extractor;
use eframe::egui;

pub enum Msg {
    Image(String, Option<PathBuf>),
    Search(String, Result<Vec<Video>, String>),
    /// The channels a search found (the closest name first)
    SearchChannels(String, Vec<Channel>),
    /// Boxed: a video's details are far larger than the other messages.
    Details(String, Result<Box<Details>, String>),
    Channel(String, Result<(Channel, Vec<Video>), String>),
    /// How far a refresh of the feed is: (done, total) channels
    FeedProgress(usize, usize),
    /// The latest videos of the channels asked for, merged into the feed at once: every subscription's at the end of a refresh
    /// (true), or a new subscription's (false)
    FeedDone(Vec<Fetched>, bool),
    /// Videos whose lengths are known now (`fill_lengths`); None: that was the last
    Lengths(Option<Vec<Video>>),
    /// Playback started, or why not
    Played(Result<String, String>),
    /// The library was saved: what was wrong with its files, and what another Apollo had changed in them, for `Saver::take_over`
    Saved(Vec<Trouble>, Option<Arc<Joined>>),
}

/// A save that found another Apollo's changes in the files: the library it was given, and what the two became. Numbered from 1.
pub struct Joined {
    number: usize,
    given: Library,
    now: Library,
}

/// Where pictures may come from: YouTube's own picture hosts (thumbnails and channel pictures), over https.
pub fn picture_host_ok(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split('/').next().unwrap_or("");
    matches!(
        host,
        "i.ytimg.com"
            | "i1.ytimg.com"
            | "i2.ytimg.com"
            | "i3.ytimg.com"
            | "i4.ytimg.com"
            | "i9.ytimg.com"
            | "yt3.ggpht.com"
            | "yt3.googleusercontent.com"
    )
}

pub fn cache_dir() -> PathBuf {
    yggdrasil_conf::dirs::cache().join("apollo")
}

/// Downloads a picture into the cache (size-limited); its path. The same picture is fetched once. For a sharp one that the video
/// does not have, the plain one.
pub fn fetch_picture(url: &str) -> Option<PathBuf> {
    first_there(url, &cache_dir().join("img"), &by_curl)
}

fn first_there(url: &str, dir: &Path, get: &dyn Fn(&str, &Path) -> bool) -> Option<PathBuf> {
    cached(url, dir, get).or_else(|| cached(&plain_picture(url)?, dir, get))
}

/// The picture in the cache folder, put there by `get` if it is not there yet.
fn cached(url: &str, dir: &Path, get: &dyn Fn(&str, &Path) -> bool) -> Option<PathBuf> {
    if !picture_host_ok(url) {
        return None;
    }
    let mut h: u64 = 1469598103934665603;
    for b in url.bytes() {
        h = (h ^ b as u64).wrapping_mul(1099511628211);
    }
    let _ = std::fs::create_dir_all(dir);
    let ext = if url.contains(".webp") {
        "webp"
    } else if url.contains(".png") {
        "png"
    } else {
        "jpg"
    };
    let path = dir.join(format!("{h:016x}.{ext}"));
    if path.is_file() {
        return Some(path);
    }
    let tmp = dir.join(format!("{h:016x}.part{}", std::process::id()));
    if get(url, &tmp) && std::fs::rename(&tmp, &path).is_ok() {
        Some(path)
    } else {
        let _ = std::fs::remove_file(&tmp);
        None
    }
}

fn by_curl(url: &str, to: &Path) -> bool {
    std::process::Command::new("curl")
        .args(["-fsSL", "--proto", "=https", "--max-time", "30", "--max-filesize", "4000000", "-o"])
        .arg(to)
        .arg("--")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Asks the listings of these channels for their latest `limit` videos' lengths, slowly: one yt-dlp at a time, with a pause after each,
/// so that it is not noticed beside anything else. What does not answer is left out.
pub fn fill_lengths(
    channels: Vec<String>,
    x: Arc<dyn Extractor>,
    limit: usize,
    pause: std::time::Duration,
    tell: impl Fn(Option<Vec<Video>>),
) {
    for c in channels {
        if let Ok((_, videos)) = x.channel(&c, limit) {
            tell(Some(videos));
        }
        std::thread::sleep(pause);
    }
    tell(None);
}

/// Pictures to fetch, newest wish first (what is on screen now), by a few threads.
#[derive(Clone)]
pub struct Pictures {
    queue: Arc<(Mutex<VecDeque<String>>, Condvar)>,
}

impl Pictures {
    pub fn start(tx: Sender<Msg>, ctx: egui::Context, threads: usize) -> Pictures {
        let p = Pictures { queue: Arc::new((Mutex::new(VecDeque::new()), Condvar::new())) };
        for _ in 0..threads {
            let (q, tx, ctx) = (p.queue.clone(), tx.clone(), ctx.clone());
            std::thread::spawn(move || loop {
                let url = {
                    let (lock, cv) = &*q;
                    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while g.is_empty() {
                        g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                    g.pop_front()
                };
                if let Some(url) = url {
                    let path = fetch_picture(&url);
                    let _ = tx.send(Msg::Image(url, path));
                    ctx.request_repaint();
                }
            });
        }
        p
    }

    pub fn want(&self, url: &str) {
        let (lock, cv) = &*self.queue;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !g.iter().any(|u| u == url) {
            g.push_front(url.to_string());
            // pictures scrolled past long ago are not worth fetching first
            g.truncate(200);
        }
        cv.notify_one();
    }
}

/// A library to write, and the last join that is in it.
type Given = (Library, usize);

/// Writes the library's files on a thread of its own: each is flushed to the disk, and a slow or busy one takes many frames for that.
pub struct Saver {
    thread: Option<(Sender<Given>, JoinHandle<()>)>,
    /// The last join the window has taken over
    taken: usize,
}

impl Saver {
    /// `write` writes the files and says what was wrong with them (`Files::save`), and what the library became when another Apollo
    /// had changed them (`Files::joined`).
    pub fn start(
        mut write: impl FnMut(&Library) -> (Vec<Trouble>, Option<Library>) + Send + 'static,
        tx: Sender<Msg>,
        ctx: egui::Context,
    ) -> Saver {
        let (give, given) = channel::<Given>();
        let thread = std::thread::spawn(move || {
            let mut left = None;
            let (mut joins, mut made): (Vec<Arc<Joined>>, usize) = (vec![], 0);
            let mut save = |(mut lib, taken): Given| {
                // given before the window took a join over, it lacks what the other Apollo added, and the files would lose that again
                joins.retain(|j| j.number > taken);
                for j in &joins {
                    lib = Library::join(&j.given, &lib, &j.now);
                }
                let (said, now) = write(&lib);
                let joined = now.map(|now| {
                    made += 1;
                    Arc::new(Joined { number: made, given: std::mem::take(&mut lib), now })
                });
                left = (!said.is_empty()).then(|| joined.as_ref().map_or(lib, |j| j.now.clone()));
                joins.extend(joined.clone());
                let _ = tx.send(Msg::Saved(said, joined));
                ctx.request_repaint();
            };
            while let Ok(lib) = given.recv() {
                // the newest has all that the ones before it have
                save(given.try_iter().last().unwrap_or(lib));
            }
            // the window is closed: what could not be written is tried once more
            if let Some(lib) = left {
                let _ = tx.send(Msg::Saved(write(&lib).0, None));
            }
        });
        Saver { thread: Some((give, thread)), taken: 0 }
    }

    pub fn save(&self, lib: &Library) {
        if let Some((give, _)) = &self.thread {
            let _ = give.send((lib.clone(), self.taken));
        }
    }

    /// The window's library goes on with what a save found; what has changed in it since the save was given stays.
    pub fn take_over(&mut self, lib: &mut Library, joined: &Joined) {
        *lib = Library::join(&joined.given, lib, &joined.now);
        self.taken = joined.number;
    }

    /// Returns once everything given has been written; nothing can be given after it.
    pub fn finish(&mut self) {
        if let Some((give, thread)) = self.thread.take() {
            drop(give);
            let _ = thread.join();
        }
    }
}

/// Runs `f` on its own thread and sends its message.
pub fn spawn(tx: &Sender<Msg>, ctx: &egui::Context, f: impl FnOnce() -> Msg + Send + 'static) {
    let (tx, ctx) = (tx.clone(), ctx.clone());
    std::thread::spawn(move || {
        let _ = tx.send(f());
        ctx.request_repaint();
    });
}

/// Starts yggdrasil-player on the video's streams (from `start` seconds).
/// What the player is given for the picture and the sound: `ytdlp:` sources (yt-dlp fetches them; see yggdrasil-player's relay),
/// or the addresses themselves when yt-dlp's format names or sizes are missing.
pub fn sources(s: &apollo_core::model::Streams) -> (Option<String>, Option<String>) {
    use yggdrasil_player::relay;
    let one = |url: &Option<String>, format: &Option<String>, size: Option<u64>| {
        let url = url.as_ref()?;
        let length = size.or_else(|| relay::param(url, "clen").and_then(|c| c.parse().ok())).unwrap_or(0);
        let mime = relay::param(url, "mime").unwrap_or("");
        Some(
            format
                .as_deref()
                .zip(s.page.as_deref())
                .and_then(|(f, p)| relay::ytdlp_source(f, length, mime, p))
                .unwrap_or_else(|| url.clone()),
        )
    };
    (one(&s.video, &s.video_format, s.video_size), one(&s.audio, &s.audio_format, s.audio_size))
}

pub fn play(d: &Details, start: Option<f64>) -> Result<String, String> {
    let (v, a) = sources(&d.streams);
    let video = v.clone().or_else(|| a.clone()).ok_or("YouTube sent no video or sound")?;
    let mut cmd = std::process::Command::new("yggdrasil-player");
    cmd.arg("--title").arg(&d.video.title);
    if let (Some(a), true) = (&a, v.is_some()) {
        cmd.arg("--audio").arg(a);
    }
    if let Some(s) = start.filter(|s| *s > 0.0) {
        cmd.arg("--start").arg(format!("{s:.1}"));
    }
    if let Some(ua) = &d.streams.user_agent {
        cmd.arg("--user-agent").arg(ua);
    }
    if let Some(r) = &d.streams.referer {
        cmd.arg("--referrer").arg(r);
    }
    cmd.arg("--").arg(video).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    cmd.spawn().map(|_| d.video.title.clone()).map_err(|_| "Video Player (yggdrasil-player) isn't installed".to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub enum DlState {
    Running,
    Done,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Download {
    pub video: Video,
    pub audio_only: bool,
    pub progress: f32,
    pub state: DlState,
}

/// A download through yt-dlp into `folder` (a picture of at most `height` lines with its sound, or the sound only).
pub fn download(v: &Video, audio_only: bool, height: u32, folder: &Path, ctx: &egui::Context) -> Arc<Mutex<Download>> {
    let d = Arc::new(Mutex::new(Download { video: v.clone(), audio_only, progress: 0.0, state: DlState::Running }));
    if !valid_video_id(&v.id) {
        d.lock().unwrap().state = DlState::Failed("this isn't a YouTube video".into());
        return d;
    }
    let (job, ctx, folder, id) = (d.clone(), ctx.clone(), folder.to_path_buf(), v.id.clone());
    std::thread::spawn(move || {
        let _ = std::fs::create_dir_all(&folder);
        let fmt = if audio_only { "ba[ext=m4a]/ba".to_string() } else { apollo_core::ytdlp::format_for(height) };
        let out = folder.join("%(title).150B [%(id)s].%(ext)s");
        let child = std::process::Command::new("yt-dlp")
            .args(["--no-warnings", "--ignore-config", "--newline", "--no-playlist", "-f", &fmt, "-o"])
            .arg(&out)
            .arg("--")
            .arg(format!("https://www.youtube.com/watch?v={id}"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(_) => {
                job.lock().unwrap().state = DlState::Failed("yt-dlp isn't installed".into());
                ctx.request_repaint();
                return;
            }
        };
        if let Some(out) = child.stdout.take() {
            use std::io::BufRead;
            // "[download]  42.1% of 120.00MiB at ..." per line; a picture and its sound are two downloads, then a merge
            let (mut part, mut last) = (0, 0.0f32);
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(p) =
                    line.strip_prefix("[download]").and_then(|r| r.trim().split('%').next()).and_then(|n| n.trim().parse::<f32>().ok())
                {
                    if p < last - 50.0 {
                        part += 1;
                    }
                    last = p;
                    let parts = if audio_only { 1.0 } else { 2.0 };
                    job.lock().unwrap().progress = ((part as f32 + p / 100.0) / parts).min(0.99);
                    ctx.request_repaint();
                }
            }
        }
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut e, &mut err);
        }
        let ok = child.wait().map(|s| s.success()).unwrap_or(false);
        let mut j = job.lock().unwrap();
        if ok {
            j.progress = 1.0;
            j.state = DlState::Done;
        } else {
            j.state = DlState::Failed(
                err.lines()
                    .rev()
                    .find(|l| l.contains("ERROR"))
                    .unwrap_or("yt-dlp stopped with an error")
                    .trim_start_matches("ERROR:")
                    .trim()
                    .chars()
                    .take(200)
                    .collect(),
            );
        }
        ctx.request_repaint();
    });
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use apollo_core::library::List;
    use std::time::Duration;

    /// A disk that takes its time: saving returns at once all the same, what changed meanwhile is written in one go, and `finish`
    /// waits for it. The window hears what each write came to.
    #[test]
    fn saving_does_not_wait_for_the_disk() {
        let (tx, rx) = channel();
        let (disk, gate) = channel::<()>();
        let written = Arc::new(Mutex::new(vec![]));
        let w = written.clone();
        let write = move |lib: &Library| {
            let _ = gate.recv_timeout(Duration::from_secs(5));
            w.lock().unwrap().push(lib.saved.len());
            (vec![Trouble::Unsaved(List::Saved, format!("{} videos", lib.saved.len()))], None)
        };
        let mut saver = Saver::start(write, tx, egui::Context::default());
        let mut lib = Library::default();
        for n in 1..=4 {
            lib.toggle_saved(&Video { id: format!("sav0000000{n}"), ..Default::default() });
            saver.save(&lib);
        }
        assert_eq!(*written.lock().unwrap(), [0; 0], "the window waited for the disk");
        drop(disk);
        saver.finish();
        let written = written.lock().unwrap().clone();
        assert!(written.last() == Some(&4) && written.len() <= 2, "the newest state, and not every one before it: {written:?}");
        let said: Vec<String> = rx
            .try_iter()
            .map(|m| match m {
                Msg::Saved(t, None) => format!("{t:?}"),
                _ => panic!("another message"),
            })
            .collect();
        let want: Vec<String> = written.iter().map(|n| format!("[Unsaved(Saved, \"{n} videos\")]")).collect();
        assert_eq!(said, want);
    }

    /// Closing the window writes again what could not be written, and nothing when all of it was.
    #[test]
    fn closing_tries_again_only_what_failed() {
        for (fails, want) in [(0, 1), (1, 2), (9, 2)] {
            let (tx, rx) = channel();
            let written = Arc::new(Mutex::new(0));
            let w = written.clone();
            let write = move |_: &Library| {
                let mut n = w.lock().unwrap();
                *n += 1;
                let said = if *n <= fails { vec![Trouble::Unsaved(List::Saved, "full".into())] } else { vec![] };
                (said, None)
            };
            let mut saver = Saver::start(write, tx, egui::Context::default());
            saver.save(&Library::default());
            saver.finish();
            assert_eq!(*written.lock().unwrap(), want, "{fails} writes fail");
            assert_eq!(rx.try_iter().count(), want, "the window hears of each");
        }
    }

    /// A save finds what another Apollo saved, and the window goes on meanwhile: what is changed until it takes that over stays, and
    /// so does what the other one did, also when the window gives its next library, or closes, before it knows of that.
    #[test]
    fn a_window_goes_on_while_a_save_joins() {
        let dir = std::env::temp_dir().join(format!("apollo-joining-{}", std::process::id()));
        for closes in [false, true] {
            let _ = std::fs::remove_dir_all(&dir);
            let video = |id: &str| Video { id: id.into(), ..Default::default() };
            let saved = |lib: &Library| lib.saved.iter().map(|v| v.id.clone()).collect::<Vec<_>>();
            let in_the_file = || saved(&Library::open(&dir).0);
            let (mut lib, mut files, _) = Library::open(&dir);
            let (mut other, mut others_files, _) = Library::open(&dir);
            other.toggle_saved(&video("other"));
            assert_eq!(others_files.save(&other), []);

            let (tx, rx) = channel();
            let (starts, started) = channel::<()>();
            let (go, gate) = channel::<()>();
            let write = move |lib: &Library| {
                let _ = starts.send(());
                let _ = gate.recv_timeout(Duration::from_secs(20));
                (files.save(lib), files.joined())
            };
            let answer = || match rx.recv_timeout(Duration::from_secs(20)) {
                Ok(Msg::Saved(said, joined)) if said.is_empty() => joined,
                _ => panic!("another answer"),
            };
            let mut saver = Saver::start(write, tx, egui::Context::default());
            lib.toggle_saved(&video("one"));
            saver.save(&lib);
            started.recv().unwrap();
            lib.toggle_saved(&video("two"));
            saver.save(&lib);
            go.send(()).unwrap();
            let joined = answer().expect("the other one's video");
            lib.toggle_saved(&video("three"));
            if closes {
                saver.save(&lib);
                drop(go);
                saver.finish();
                assert_eq!(in_the_file(), ["three", "two", "one", "other"]);
                continue;
            }
            saver.take_over(&mut lib, &joined);
            assert_eq!(saved(&lib), ["three", "two", "one", "other"]);
            go.send(()).unwrap();
            assert!(answer().is_none(), "nothing new to take over");
            assert_eq!(in_the_file(), ["two", "one", "other"], "as it was given");
            // taken over once, it can be taken off
            lib.toggle_saved(&video("other"));
            saver.save(&lib);
            drop(go);
            saver.finish();
            assert_eq!(in_the_file(), ["three", "two", "one"]);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_video_without_a_sharp_picture_shows_the_plain_one() {
        let dir = std::env::temp_dir().join(format!("apollo-pictures-{}", std::process::id()));
        let asked = Mutex::new(vec![]);
        let get = |url: &str, to: &Path| {
            asked.lock().unwrap().push(url.rsplit('/').next().unwrap().to_string());
            !url.ends_with("AAAAAAAAAAA/hq720.jpg") && std::fs::write(to, url).is_ok()
        };
        let fetch = |id: &str| {
            let path = first_there(&format!("https://i.ytimg.com/vi/{id}/hq720.jpg"), &dir, &get).unwrap();
            std::fs::read_to_string(path).unwrap().rsplit('/').next().unwrap().to_string()
        };
        assert_eq!((fetch("BBBBBBBBBBB"), fetch("BBBBBBBBBBB")), ("hq720.jpg".into(), "hq720.jpg".into()));
        assert_eq!(std::mem::take(&mut *asked.lock().unwrap()), ["hq720.jpg"], "fetched once");
        // (one that is not there today may be tomorrow, so it is asked for again; the plain one is kept)
        assert_eq!((fetch("AAAAAAAAAAA"), fetch("AAAAAAAAAAA")), ("hqdefault.jpg".into(), "hqdefault.jpg".into()));
        assert_eq!(*asked.lock().unwrap(), ["hq720.jpg", "hqdefault.jpg", "hq720.jpg"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lengths_are_asked_for_one_channel_after_the_other() {
        use apollo_core::Error;
        struct Site(Mutex<usize>);
        impl Extractor for Site {
            fn search(&self, _: &str, _: usize) -> Result<Vec<Video>, Error> {
                unreachable!()
            }
            fn details(&self, _: &str, _: u32, _: bool) -> Result<Details, Error> {
                unreachable!()
            }
            fn channel(&self, id: &str, limit: usize) -> Result<(Channel, Vec<Video>), Error> {
                let running = self.0.try_lock().expect("one at a time");
                assert_eq!(limit, 15);
                std::thread::sleep(std::time::Duration::from_millis(5));
                drop(running);
                if id == "gone" {
                    return Err(Error::Failed("no such channel".into()));
                }
                Ok((Channel::default(), vec![Video { id: id.into(), duration: Some(60), ..Default::default() }]))
            }
        }
        let told = Mutex::new(vec![]);
        let tell = |v: Option<Vec<Video>>| told.lock().unwrap().push(v.map(|v| v[0].id.clone()));
        let channels = ["a", "gone", "b"].map(String::from).to_vec();
        fill_lengths(channels, Arc::new(Site(Mutex::new(0))), 15, std::time::Duration::ZERO, tell);
        assert_eq!(*told.lock().unwrap(), [Some("a".to_string()), Some("b".into()), None]);
    }

    #[test]
    fn pictures_only_from_youtube_hosts() {
        assert!(picture_host_ok("https://i.ytimg.com/vi/3lJ5oT_JviI/hq720.jpg"));
        assert!(picture_host_ok("https://yt3.ggpht.com/abc=s176"));
        assert!(!picture_host_ok("http://i.ytimg.com/vi/x.jpg"), "https only");
        assert!(!picture_host_ok("https://i.ytimg.com.evil.example/x.jpg"));
        assert!(!picture_host_ok("https://evil.example/i.ytimg.com/x.jpg"));
        assert!(fetch_picture("https://evil.example/x.jpg").is_none());
    }
}
