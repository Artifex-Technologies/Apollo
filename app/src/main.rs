//! Apollo: videos without an account, in Yggdrasil's look (laid out like Agora). Home is the newest from your subscriptions; search,
//! channels, saved videos, history and downloads; videos play in yggdrasil-player. Everything you keep (subscriptions, history,
//! saved videos) stays on this computer (~/.local/share/yggdrasil/apollo); the videos come through yt-dlp (apollo-core).
//!
//! Named Apollo on 2026-11-25: short, easy to remember and near the top of the app list. `migrate` moves the files of its earlier
//! names to this one.

mod jobs;
mod migrate;
mod notices;
mod watch;
mod widgets;

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use apollo_core::library::{self, Library};
use apollo_core::model::{count_text, picture_for, Channel, Details, Video};
use apollo_core::rss::Rss;
use apollo_core::ytdlp::YtDlp;
use apollo_core::{import, Extractor};
use eframe::egui::{self, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText, Sense, Stroke};
use jobs::{DlState, Download, Joined, Msg, Pictures, Saver};
use notices::Notices;
use theme::Palette;
use widgets::{columns, texture, video_card, CardClick, Tex};
use yggdrasil_ui::{chrome, theme};

#[derive(Clone, PartialEq, Debug)]
enum Page {
    Home,
    Subscriptions,
    Saved,
    History,
    Downloads,
    Search,
    Video(String),
    Channel(String),
    Settings,
}

/// Videos per channel in the feed: a channel's RSS feed lists its latest 15.
const PER_CHANNEL: std::ops::RangeInclusive<usize> = 5..=15;
/// How many of the feed's videos Home shows: the big card and those under it.
const HOME_CARDS: usize = 61;

/// ~/.config/yggdrasil/apollo.conf: `quality = 1080`, `per_channel = 15`, `folder = ~/Videos/Apollo`.
#[derive(Clone, Debug, PartialEq)]
struct Conf {
    quality: u32,
    per_channel: usize,
    folder: PathBuf,
}

impl Default for Conf {
    fn default() -> Self {
        let videos = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Videos");
        Conf { quality: 1080, per_channel: 15, folder: videos.join("Apollo") }
    }
}

impl Conf {
    fn path() -> PathBuf {
        yggdrasil_conf::dirs::config().join("apollo.conf")
    }

    /// What a line sets, and to what.
    fn entry(line: &str) -> Option<(&str, &str)> {
        line.split('#').next().unwrap_or("").split_once('=').map(|(k, v)| (k.trim(), v.trim()))
    }

    fn parse(t: &str) -> Conf {
        let mut c = Conf::default();
        for line in t.lines() {
            match Self::entry(line) {
                Some(("quality", v)) => {
                    c.quality = v.parse().ok().filter(|q| [360, 480, 720, 1080, 1440, 2160].contains(q)).unwrap_or(c.quality)
                }
                Some(("per_channel", v)) => c.per_channel = v.parse().ok().filter(|n| PER_CHANNEL.contains(n)).unwrap_or(c.per_channel),
                Some(("folder", v)) if !v.is_empty() => {
                    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
                    c.folder = v.strip_prefix("~/").map(|r| home.join(r)).unwrap_or_else(|| PathBuf::from(v));
                }
                _ => {}
            }
        }
        c
    }

    fn load() -> Conf {
        std::fs::read_to_string(Self::path()).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    /// Writes what was changed here since `was` (what the file said last) into the file as it is now: another Apollo or you may have
    /// changed the rest of it. What the file says then. A full disk or a power cut leaves the old file or the new one.
    fn save(&self, was: &Conf, path: &Path) -> std::io::Result<Conf> {
        // where the file is a link, what it leads to is written and the link stays
        let path = path.canonicalize().unwrap_or(path.into());
        let mut lines: Vec<String> = match std::fs::read_to_string(&path) {
            Ok(t) => t.lines().map(str::to_string).collect(),
            // not there, or no text: written anew
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => vec![],
            Err(e) => return Err(e),
        };
        let new = lines.is_empty();
        if new {
            lines.push("# Apollo (its Settings page)".into());
        }
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let folder =
            self.folder.strip_prefix(&home).map(|r| format!("~/{}", r.display())).unwrap_or_else(|_| self.folder.display().to_string());
        for (key, value, changed) in [
            ("quality", self.quality.to_string(), self.quality != was.quality),
            ("per_channel", self.per_channel.to_string(), self.per_channel != was.per_channel),
            ("folder", folder, self.folder != was.folder),
        ] {
            if !changed && !new {
                continue;
            }
            // the last line counts, and what you wrote behind the value stays
            match lines.iter_mut().rfind(|l| Self::entry(l).is_some_and(|(k, _)| k == key)) {
                Some(l) => *l = format!("{key} = {value}{}", l.split_once('#').map(|(_, note)| format!(" #{note}")).unwrap_or_default()),
                None => lines.push(format!("{key} = {value}")),
            }
        }
        let text = lines.join("\n") + "\n";
        library::write_file(&path, text.as_bytes())?;
        Ok(Conf::parse(&text))
    }
}

/// Something asked for and not here yet.
enum Loading<T> {
    Waiting,
    Ready(T),
    Failed(String),
}

struct App {
    pal: Palette,
    page: Page,
    back: Vec<Page>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    x: Arc<YtDlp>,
    /// the subscriptions feed's first source (yt-dlp's listing behind it)
    rss: Arc<Rss>,
    lib: Library,
    saver: Saver,
    /// what saves found that another Apollo had changed, not taken over yet
    joined: Vec<Arc<Joined>>,
    notices: Notices,
    conf: Conf,
    /// what the settings file said when it was read or written last
    conf_file: Conf,
    pictures: Pictures,
    images: HashMap<String, Option<PathBuf>>,
    search: String,
    searched: String,
    results: Option<Result<Vec<Video>, String>>,
    /// the channels the search found, closest name first (None while it runs)
    found_channels: Option<Vec<Channel>>,
    details: HashMap<String, Loading<Details>>,
    channels: HashMap<String, Loading<(Channel, Vec<Video>)>>,
    /// a refresh of the feed: (done, total) while it runs
    refreshing: Option<(usize, usize)>,
    /// The lengths missing in the feed are being asked for (`fill_lengths`).
    filling: bool,
    feed_errors: Vec<String>,
    downloads: Vec<Arc<Mutex<Download>>>,
    note: String,
    import_path: String,
    /// a video asked to play before its streams arrived: (id, sound only, start)
    pending_play: Option<(String, bool, Option<f64>)>,
    ytdlp_ok: bool,
    /// what plays inside the window (on the video's page, or small in the corner while browsing)
    now: Option<watch::Now>,
    /// the playing video fills the screen
    full: bool,
    volume: i32,
    muted: bool,
    /// `--mini`: once it plays, go back to Home with the small player
    start_mini: bool,
}

/// The video id in a YouTube link (`watch?v=`, `youtu.be/`, `/shorts/`, `/live/`), or None.
fn video_id_in(link: &str) -> Option<String> {
    let l = link.trim();
    let rest = l
        .split_once("watch?v=")
        .map(|(_, r)| r)
        .or_else(|| l.split_once("youtu.be/").map(|(_, r)| r))
        .or_else(|| l.split_once("/shorts/").map(|(_, r)| r))
        .or_else(|| l.split_once("/live/").map(|(_, r)| r))?;
    let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    apollo_core::model::valid_video_id(&id).then_some(id)
}

/// "1 channel", "3 channels".
fn channels_text(n: usize) -> String {
    format!("{n} channel{}", if n == 1 { "" } else { "s" })
}

fn library_dir() -> PathBuf {
    yggdrasil_conf::dirs::data().join("apollo")
}

impl App {
    fn new(ctx: &egui::Context) -> App {
        App::open(ctx, &library_dir(), Conf::load())
    }

    fn open(ctx: &egui::Context, dir: &Path, conf: Conf) -> App {
        let (tx, rx) = channel();
        let dark = theme::system_dark();
        let accent = theme::system_accent();
        theme::apply(ctx, dark, accent);
        let x = Arc::new(YtDlp::default());
        let ytdlp_ok = x.available();
        let (lib, mut files, found) = Library::open(dir);
        let mut app = App {
            pal: theme::palette_for(dark, accent),
            page: Page::Home,
            back: vec![],
            pictures: Pictures::start(tx.clone(), ctx.clone(), 6),
            joined: vec![],
            saver: Saver::start(move |lib| (files.save(lib), files.joined()), tx.clone(), ctx.clone()),
            tx,
            rx,
            x,
            rss: Arc::new(Rss::default()),
            lib,
            notices: Notices::new(dir, found),
            conf_file: conf.clone(),
            conf,
            images: HashMap::new(),
            search: String::new(),
            searched: String::new(),
            results: None,
            found_channels: None,
            details: HashMap::new(),
            channels: HashMap::new(),
            refreshing: None,
            filling: false,
            feed_errors: vec![],
            downloads: vec![],
            note: String::new(),
            import_path: String::new(),
            pending_play: None,
            ytdlp_ok,
            now: None,
            full: false,
            volume: 100,
            muted: false,
            start_mini: false,
        };
        // `apollo --search WORDS` or `apollo LINK` (a YouTube video or channel link) opens on it
        let mut args: Vec<String> = std::env::args().skip(1).collect();
        // `--mute`: start with the sound off
        if args.iter().any(|a| a == "--mute") {
            app.muted = true;
            args.retain(|a| a != "--mute");
        }
        // the link may come before or after --play / --mini
        let link = args.iter().find(|a| !a.starts_with("--")).cloned();
        let first = if args.first().is_some_and(|a| a == "--search") { Some("--search") } else { link.as_deref() };
        match first {
            Some("--search") if args.len() > 1 => {
                app.search = args[1..].join(" ");
                app.do_search(ctx);
                app.back.clear();
            }
            Some(link) => {
                if let Some(id) = video_id_in(link) {
                    let v = Video { id, ..Default::default() };
                    app.open_video(&v, ctx);
                    app.back = vec![Page::Home];
                    // `--play`: start it at once (a browser's "open in Apollo"); `--mini`: in the small player, on Home
                    if args.iter().any(|a| a == "--play" || a == "--mini") {
                        app.play(&v, false, None, ctx);
                    }
                    app.start_mini = args.iter().any(|a| a == "--mini");
                } else if let Some(id) = import::channel_id_in(link).filter(|_| link.contains("/channel/")) {
                    app.open_channel(&id, ctx);
                    app.back = vec![Page::Home];
                }
            }
            None => {}
        }
        // a feed older than half an hour is refreshed when the window opens
        if ytdlp_ok && !app.lib.subscriptions.is_empty() && library::now().saturating_sub(app.lib.refreshed) > 1800 {
            app.refresh(ctx);
        }
        app
    }

    fn go(&mut self, p: Page) {
        if self.page != p {
            let old = std::mem::replace(&mut self.page, p);
            self.back.push(old);
            self.back.truncate(50);
        }
    }

    /// A video's picture for a place `width` wide.
    fn video_tex(&mut self, ui: &egui::Ui, v: &Video, width: f32) -> Option<Tex> {
        let url = picture_for(v.thumbnail.as_deref()?, width * ui.ctx().pixels_per_point());
        self.tex(ui, Some(&url))
    }

    fn tex(&mut self, ui: &egui::Ui, url: Option<&str>) -> Option<Tex> {
        let url = url?;
        match self.images.get(url) {
            Some(Some(p)) => texture(ui, Some(p)),
            Some(None) => None,
            None => {
                self.images.insert(url.to_string(), None);
                self.pictures.want(url);
                None
            }
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Image(url, p) => {
                    self.images.insert(url, p);
                }
                Msg::Search(q, r) => {
                    if q == self.searched {
                        self.results = Some(r);
                    }
                }
                Msg::SearchChannels(q, c) => {
                    if q == self.searched {
                        self.found_channels = Some(c);
                    }
                }
                Msg::Details(id, r) => {
                    if let Some((pid, audio, start)) = self.pending_play.clone().filter(|(p, _, _)| *p == id) {
                        self.pending_play = None;
                        match &r {
                            Ok(d) => self.started(d, audio, start, ctx),
                            Err(e) => self.note = format!("Couldn't play the video: {e}"),
                        }
                        // a sound-only answer is not the video page's
                        if audio {
                            continue;
                        }
                        let _ = pid;
                    }
                    if r.as_ref().is_ok_and(|d| self.lib.take_lengths(std::slice::from_ref(&d.video))) {
                        self.save_library();
                    }
                    self.details.insert(
                        id,
                        match r {
                            Ok(d) => Loading::Ready(*d),
                            Err(e) => Loading::Failed(e),
                        },
                    );
                }
                Msg::Channel(id, r) => {
                    if let Ok((c, _)) = &r {
                        if self.lib.subscribed(&c.id) {
                            self.lib.subscribe(c.clone());
                        }
                    }
                    self.channels.insert(
                        id,
                        match r {
                            Ok(x) => Loading::Ready(x),
                            Err(e) => Loading::Failed(e),
                        },
                    );
                }
                Msg::FeedProgress(done, total) => {
                    if self.refreshing.is_some() {
                        self.refreshing = Some((done, total));
                    }
                }
                Msg::FeedDone(got, whole) => {
                    let (_, errors) = self.lib.merge_all(got, library::now());
                    self.feed_errors.extend(errors);
                    if whole {
                        self.refreshing = None;
                        self.lib.refreshed = library::now();
                    }
                    self.save_library();
                    self.fill_lengths(ctx);
                }
                Msg::Lengths(Some(videos)) => _ = self.lib.take_lengths(&videos),
                Msg::Lengths(None) => {
                    self.filling = false;
                    self.save_library();
                }
                Msg::Played(r) => {
                    self.note = match r {
                        Ok(t) => format!("Playing \u{201c}{t}\u{201d} in Video Player"),
                        Err(e) => format!("Couldn't play the video: {e}"),
                    }
                }
                Msg::Saved(said, joined) => {
                    self.joined.extend(joined);
                    self.notices.saved(said);
                }
            }
        }
        // never during a click, which is often what brings one back to this window: it is for what was under the pointer when it
        // began, and that would be another channel's row, or Save would take a video off
        if !ctx.input(|i| i.pointer.could_any_button_be_click()) {
            for joined in std::mem::take(&mut self.joined) {
                self.saver.take_over(&mut self.lib, &joined);
            }
        } else if !self.joined.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        // another Apollo may have changed the lists while this window was not in use: a save takes that in, and writes nothing when
        // there is nothing. Its thread looks at the files, not this one: a folder on the network can take its time to answer
        if ctx.input(|i| i.events.contains(&egui::Event::WindowFocused(true))) {
            self.save_library();
        }
        if self.refreshing.is_some() || self.downloads.iter().any(|d| d.lock().map(|d| d.state == DlState::Running).unwrap_or(false)) {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    // ------------------------------------------------------------ actions

    /// The library to its files, off this thread; what cannot be written comes back as `Msg::Saved`.
    fn save_library(&self) {
        self.saver.save(&self.lib);
    }

    /// The settings changed here to their file; the others are from now on as they are there.
    fn save_conf(&mut self, path: &Path) {
        self.note = match self.conf.save(&self.conf_file, path) {
            Ok(file) => {
                (self.conf, self.conf_file) = (file.clone(), file);
                String::new()
            }
            Err(e) => format!("Couldn't save the settings: {}", library::why(&e)),
        };
    }

    /// Every subscription's latest videos, eight channels at a time (one small request each); the home page keeps the saved feed
    /// until they are all in, then takes them at once.
    fn refresh(&mut self, ctx: &egui::Context) {
        if self.refreshing.is_some() || self.lib.subscriptions.is_empty() {
            return;
        }
        let subs = self.lib.subscriptions.clone();
        self.refreshing = Some((0, subs.len()));
        self.feed_errors.clear();
        let (rss, x, tx, ctx, per) = (self.rss.clone(), self.x.clone(), self.tx.clone(), ctx.clone(), self.conf.per_channel);
        std::thread::spawn(move || {
            let progress = |done, total| {
                let _ = tx.send(Msg::FeedProgress(done, total));
                ctx.request_repaint();
            };
            let got = library::fetch_latest(&subs, &*rss, &*x, per, 8, &progress);
            let _ = tx.send(Msg::FeedDone(got, true));
            ctx.request_repaint();
        });
    }

    /// The lengths that the RSS feeds do not give, for the newest cards on Home, in the background after the feed is shown.
    fn fill_lengths(&mut self, ctx: &egui::Context) {
        let channels = self.lib.lacking_lengths(HOME_CARDS);
        if self.filling || channels.is_empty() {
            return;
        }
        self.filling = true;
        let (x, tx, ctx, per) = (self.x.clone(), self.tx.clone(), ctx.clone(), self.conf.per_channel);
        std::thread::spawn(move || {
            jobs::fill_lengths(channels, x, per, std::time::Duration::from_secs(2), |videos| {
                let _ = tx.send(Msg::Lengths(videos));
                ctx.request_repaint();
            });
        });
    }

    fn open_video(&mut self, v: &Video, ctx: &egui::Context) {
        if !self.details.contains_key(&v.id) {
            self.details.insert(v.id.clone(), Loading::Waiting);
            let (x, id, q) = (self.x.clone(), v.id.clone(), self.conf.quality);
            jobs::spawn(&self.tx, ctx, move || Msg::Details(id.clone(), x.details(&id, q, false).map(Box::new).map_err(|e| e.to_string())));
        }
        self.go(Page::Video(v.id.clone()));
    }

    fn open_channel(&mut self, id: &str, ctx: &egui::Context) {
        if !matches!(self.channels.get(id), Some(Loading::Ready(_)) | Some(Loading::Waiting)) {
            self.channels.insert(id.to_string(), Loading::Waiting);
            let (x, cid, per) = (self.x.clone(), id.to_string(), 30);
            jobs::spawn(&self.tx, ctx, move || Msg::Channel(cid.clone(), x.channel(&cid, per).map_err(|e| e.to_string())));
        }
        self.go(Page::Channel(id.to_string()));
    }

    fn do_search(&mut self, ctx: &egui::Context) {
        let q = self.search.trim().to_string();
        if q.is_empty() || q == self.searched && self.results.is_some() {
            self.go(Page::Search);
            return;
        }
        self.searched = q.clone();
        self.results = None;
        self.found_channels = None;
        let x = self.x.clone();
        let q2 = q.clone();
        jobs::spawn(&self.tx, ctx, move || Msg::Search(q.clone(), x.search(&q, 40).map_err(|e| e.to_string())));
        // the channels at the same time, so a channel's name searched for comes up first, ready to subscribe to
        let x = self.x.clone();
        jobs::spawn(&self.tx, ctx, move || Msg::SearchChannels(q2.clone(), x.search_channels(&q2, 6).unwrap_or_default()));
        self.go(Page::Search);
    }

    /// Plays a video (or its sound) inside the window: at once when its streams are here, else as soon as they arrive.
    fn play(&mut self, v: &Video, audio: bool, start: Option<f64>, ctx: &egui::Context) {
        if let Some(Loading::Ready(d)) = self.details.get(&v.id) {
            // the page's answer has the sound stream too when YouTube sends it apart, which is all Listen needs
            if !audio || d.streams.audio.is_some() {
                let d = d.clone();
                self.started(&d, audio, start, ctx);
                return;
            }
        }
        self.note = if audio { "Loading the sound…".into() } else { "Loading the video…".into() };
        self.pending_play = Some((v.id.clone(), audio, start));
        if audio || !matches!(self.details.get(&v.id), Some(Loading::Waiting)) {
            let (x, id, q) = (self.x.clone(), v.id.clone(), self.conf.quality);
            if !audio {
                self.details.insert(v.id.clone(), Loading::Waiting);
            }
            jobs::spawn(&self.tx, ctx, move || Msg::Details(id.clone(), x.details(&id, q, audio).map(Box::new).map_err(|e| e.to_string())));
        }
    }

    /// Starts playing inside the window (and goes to the video's page for a picture); a video watched before goes on where it stopped.
    fn started(&mut self, d: &Details, audio: bool, start: Option<f64>, ctx: &egui::Context) {
        self.stop_now();
        let (start, note) = self.beginning(&d.video, start);
        match watch::Now::start(d.clone(), audio, start, self.volume, self.muted, ctx) {
            Ok(n) => {
                self.lib.watched(d.video.clone(), start.map(|s| s as u64));
                self.save_library();
                self.now = Some(n);
                self.note = note.into();
                if !audio {
                    self.details.insert(d.video.id.clone(), Loading::Ready(d.clone()));
                    self.go(Page::Video(d.video.id.clone()));
                }
                if std::mem::take(&mut self.start_mini) {
                    self.page = Page::Home;
                }
            }
            Err(e) => self.note = format!("Couldn't play the video: {e}"),
        }
    }

    /// Where a video starts, and what is said about it: at the chapter asked for, or else where it stopped the last time.
    fn beginning(&self, v: &Video, asked: Option<f64>) -> (Option<f64>, &'static str) {
        match asked.or_else(|| self.resume_point(v)) {
            at @ Some(_) if asked.is_none() => (at, "Continuing where you left off"),
            at => (at, ""),
        }
    }

    /// Where to go on from: a video stopped part-way (more than ten seconds in, more than half a minute from the end).
    fn resume_point(&self, v: &Video) -> Option<f64> {
        let w = self.lib.history.iter().find(|w| w.video.id == v.id)?;
        let p = w.position? as f64;
        let len = v.duration.or(w.video.duration).map(|d| d as f64).unwrap_or(f64::MAX);
        (p > 10.0 && p < len - 30.0).then_some(p)
    }

    /// Stops what plays inside the window and remembers where (nothing to remember when it ended).
    fn stop_now(&mut self) {
        if let Some(n) = self.now.take() {
            let pos = if n.ended() { None } else { Some(n.position() as u64) };
            self.volume = n.volume;
            self.muted = n.muted;
            self.lib.watched(n.details.video.clone(), pos);
            self.save_library();
        }
        if self.full {
            self.full = false;
        }
    }

    /// What the player's controls asked for.
    fn handle(&mut self, ask: watch::Ask, ctx: &egui::Context) {
        match ask {
            watch::Ask::Nothing => {}
            watch::Ask::Minimize => {
                // back to where you were, with the small player in the corner
                let back = self.back.pop().filter(|p| !matches!(p, Page::Video(_))).unwrap_or(Page::Home);
                self.page = back;
            }
            watch::Ask::PopOut => {
                if let Some(n) = &self.now {
                    let (d, pos) = (n.details.clone(), n.position());
                    self.stop_now();
                    let r = jobs::play(&d, Some(pos));
                    let _ = self.tx.send(Msg::Played(r));
                }
            }
            watch::Ask::FullScreen => {
                self.full = !self.full;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.full));
            }
            watch::Ask::Close => self.stop_now(),
            watch::Ask::Expand => {
                if let Some(n) = &self.now {
                    let d = n.details.clone();
                    self.details.insert(d.video.id.clone(), Loading::Ready(d.clone()));
                    self.go(Page::Video(d.video.id.clone()));
                }
            }
        }
    }

    /// YouTube's keys while something plays: Space, Left/Right (ten seconds), M, F, Esc.
    fn keys(&mut self, ctx: &egui::Context) {
        if self.now.is_none() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let on_page = self.full || matches!(&self.page, Page::Video(id) if self.now.as_ref().is_some_and(|n| n.id() == id));
        let (space, left, right, m, f, esc) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Space),
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::M),
                i.key_pressed(egui::Key::F),
                i.key_pressed(egui::Key::Escape),
            )
        });
        let Some(n) = self.now.as_mut() else { return };
        if space {
            n.toggle();
        }
        if on_page && left {
            n.seek_by(-10);
        }
        if on_page && right {
            n.seek_by(10);
        }
        if m {
            let muted = !n.muted;
            n.set_muted(muted);
        }
        if on_page && f || esc && self.full {
            self.handle(watch::Ask::FullScreen, ctx);
        }
    }

    fn subscribe(&mut self, c: Channel, ctx: &egui::Context) {
        if self.lib.subscribed(&c.id) {
            self.lib.unsubscribe(&c.id);
            self.note = format!("Unsubscribed from {}", c.name);
        } else {
            let name = c.name.clone();
            self.lib.subscribe(c.clone());
            self.note = format!("Subscribed to {name}");
            // its latest videos join the feed, placed by when they came out
            let (rss, x, per) = (self.rss.clone(), self.x.clone(), self.conf.per_channel);
            jobs::spawn(&self.tx, ctx, move || Msg::FeedDone(vec![library::latest(&*rss, &*x, &c, per)], false));
        }
        self.save_library();
    }

    fn import_file(&mut self, path: &std::path::Path, ctx: &egui::Context) {
        match std::fs::read_to_string(path) {
            Ok(t) => {
                let subs = import::subscriptions(&t);
                let new = subs.into_iter().filter(|c| self.lib.subscribe(c.clone())).count();
                self.save_library();
                self.note =
                    if new == 0 { format!("No new channels in {}", path.display()) } else { format!("Added {}", channels_text(new)) };
                if new > 0 {
                    self.refresh(ctx);
                }
            }
            Err(e) => self.note = format!("Couldn't open {}: {}", path.display(), library::why(&e)),
        }
    }

    // ------------------------------------------------------------ page parts

    /// The page's name for the title strip; None where the page has a head of its own (a video, a channel).
    fn title(&self) -> Option<String> {
        Some(match &self.page {
            Page::Home => "Home".into(),
            Page::Subscriptions => "Subscriptions".into(),
            Page::Saved => "Saved".into(),
            Page::History => "History".into(),
            Page::Downloads => "Downloads".into(),
            Page::Search => format!("Results for \u{201c}{}\u{201d}", self.searched),
            Page::Settings => "Settings".into(),
            Page::Video(_) | Page::Channel(_) => return None,
        })
    }

    fn section(&self, ui: &mut egui::Ui, text: &str) {
        ui.add_space(14.0);
        ui.label(RichText::new(text).size(19.0).strong());
        let r = ui.available_rect_before_wrap();
        ui.painter().hline(r.left()..=r.right(), r.top() + 2.0, Stroke::new(1.0, self.pal.border));
        ui.add_space(10.0);
    }

    /// Cards in a grid; a click opens the video.
    fn grid(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, videos: &[Video], with_channel: bool) {
        let (n, w) = columns(ui.available_width(), 250.0);
        let mut open: Option<Video> = None;
        let mut channel: Option<String> = None;
        for row in videos.chunks(n) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 18.0;
                for v in row {
                    let tex = self.video_tex(ui, v, w);
                    match video_card(ui, &self.pal, v, tex.as_ref(), w, with_channel) {
                        CardClick::Video => open = Some(v.clone()),
                        CardClick::Channel => channel = Some(v.channel_id.clone()),
                        CardClick::None => {}
                    }
                }
            });
            ui.add_space(10.0);
        }
        if let Some(v) = open {
            self.open_video(&v, ctx);
        }
        if let Some(id) = channel {
            self.open_channel(&id, ctx);
        }
    }

    /// Agora's big card: the newest video's picture, darker from the left where its title is.
    fn hero(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, v: &Video, kicker: &str) {
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 300.0), Sense::click());
        let tex = self.video_tex(ui, v, w);
        widgets::picture(ui, rect, 16, tex.as_ref(), &self.pal);
        let (l, rw) = (rect.left(), rect.width());
        widgets::gradient_rounded(ui.painter(), rect, 16.0, |p| {
            let f = ((p.x - l) / rw).clamp(0.0, 1.0);
            Color32::from_rgba_unmultiplied(8, 8, 16, ((0.92 - 0.70 * f) * 255.0) as u8)
        });
        let p = ui.painter();
        p.text(rect.left_top() + vec2(28.0, 34.0), Align2::LEFT_CENTER, kicker, FontId::proportional(12.5), Color32::from_white_alpha(210));
        let title = widgets::wrapped(ui, &v.title, 30.0, (w * 0.55).max(320.0), 3, Color32::WHITE, true);
        let th = title.size().y;
        ui.painter().galley(rect.left_top() + vec2(28.0, 56.0), title, Color32::WHITE);
        ui.painter().text(
            rect.left_top() + vec2(28.0, 70.0 + th),
            Align2::LEFT_CENTER,
            widgets::byline(v, true),
            FontId::proportional(14.0),
            Color32::from_white_alpha(220),
        );
        // the play button on the card
        let play = Rect::from_min_size(rect.left_bottom() + vec2(28.0, -64.0), vec2(120.0, 40.0));
        let hov = ui.rect_contains_pointer(play);
        ui.painter().rect_filled(play, CornerRadius::same(20), if hov { self.pal.accent } else { Color32::from_white_alpha(235) });
        ui.painter().text(
            play.center(),
            Align2::CENTER_CENTER,
            "\u{25B6}  Play",
            FontId::proportional(15.0),
            if hov { self.pal.on_accent() } else { Color32::from_rgb(20, 20, 28) },
        );
        if resp.clicked() {
            if hov {
                self.play(v, false, None, ctx);
            } else {
                self.open_video(v, ctx);
            }
        }
    }

    fn status_line(&self, ui: &mut egui::Ui) {
        if !self.note.is_empty() {
            ui.label(RichText::new(&self.note).color(self.pal.dim));
        }
    }

    // ------------------------------------------------------------ pages

    fn page_home(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if !self.ytdlp_ok {
            ui.label(
                RichText::new(
                    "Videos can't be loaded because yt-dlp isn't installed. Install it with sudo pacman -S yt-dlp, then reopen Apollo.",
                )
                .color(self.pal.red),
            );
            return;
        }
        let feed: Vec<Video> = self.lib.feed().into_iter().cloned().collect();
        if self.lib.subscriptions.is_empty() {
            let w = ui.available_width();
            let (rect, _) = ui.allocate_exact_size(vec2(w, 220.0), Sense::hover());
            ui.painter().rect_filled(rect, CornerRadius::same(16), self.pal.accent.gamma_multiply(0.55));
            widgets::gradient_rounded(ui.painter(), rect, 16.0, |p| {
                let f = ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
                Color32::from_rgba_unmultiplied(8, 8, 16, ((0.55 - 0.45 * f) * 255.0) as u8)
            });
            let p = ui.painter();
            p.text(
                rect.left_top() + vec2(28.0, 40.0),
                Align2::LEFT_CENTER,
                "No account needed. Your subscriptions stay on your computer.",
                FontId::proportional(12.5),
                Color32::from_white_alpha(210),
            );
            p.text(
                rect.left_top() + vec2(28.0, 82.0),
                Align2::LEFT_CENTER,
                "Subscribe to channels you like",
                FontId::proportional(28.0),
                Color32::WHITE,
            );
            p.text(
                rect.left_top() + vec2(28.0, 122.0),
                Align2::LEFT_CENTER,
                "Search for a channel, or import your subscriptions from another app.",
                FontId::proportional(15.0),
                Color32::from_white_alpha(225),
            );
            let b = Rect::from_min_size(rect.left_bottom() + vec2(28.0, -62.0), vec2(220.0, 38.0));
            let hov = ui.rect_contains_pointer(b);
            ui.painter().rect_filled(b, CornerRadius::same(19), if hov { Color32::WHITE } else { Color32::from_white_alpha(230) });
            ui.painter().text(
                b.center(),
                Align2::CENTER_CENTER,
                "Import subscriptions\u{2026}",
                FontId::proportional(14.5),
                Color32::from_rgb(20, 20, 28),
            );
            if hov && ui.input(|i| i.pointer.primary_clicked()) {
                self.go(Page::Subscriptions);
            }
            return;
        }
        if let Some((d, t)) = self.refreshing {
            ui.label(RichText::new(format!("Looking for new videos: {d} of {t} channels")).color(self.pal.dim));
            ui.add_space(6.0);
        }
        if let Some(first) = feed.first().cloned() {
            self.hero(ui, ctx, &first, &format!("New from {}", first.channel));
        } else if self.refreshing.is_none() {
            ui.label(RichText::new("No videos yet. To check for new ones, choose Refresh on the Subscriptions page.").color(self.pal.dim));
        }
        self.status_line(ui);
        let unfinished: Vec<Video> =
            self.lib.history.iter().filter(|w| w.position.unwrap_or(0) > 0).take(4).map(|w| w.video.clone()).collect();
        if !unfinished.is_empty() {
            self.section(ui, "Continue watching");
            self.grid(ui, ctx, &unfinished, true);
        }
        if feed.len() > 1 {
            self.section(ui, "Latest from your subscriptions");
            let rest: Vec<Video> = feed.into_iter().take(HOME_CARDS).skip(1).collect();
            self.grid(ui, ctx, &rest, true);
        }
    }

    fn page_subscriptions(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            let busy = self.refreshing.is_some();
            if ui.add_enabled(!busy && !self.lib.subscriptions.is_empty(), egui::Button::new("Refresh")).clicked() {
                self.refresh(ctx);
            }
            if let Some((d, t)) = self.refreshing {
                ui.spinner();
                ui.label(RichText::new(format!("{d} of {t} channels")).color(self.pal.dim));
            } else if self.lib.refreshed > 0 {
                let mins = library::now().saturating_sub(self.lib.refreshed) / 60;
                ui.label(
                    RichText::new(if mins < 1 { "Refreshed just now".to_string() } else { format!("Refreshed {mins} min ago") })
                        .color(self.pal.dim),
                );
            }
        });
        if !self.feed_errors.is_empty() {
            ui.label(
                RichText::new(format!("Couldn't refresh {}. {}", channels_text(self.feed_errors.len()), self.feed_errors.join("; ")))
                    .color(self.pal.amber),
            );
        }
        self.status_line(ui);

        self.section(ui, "Import subscriptions");
        ui.label(RichText::new("Choose the file with your subscriptions: NewPipe's export (Settings > Content > Export subscriptions), profiles.db from FreeTube or OpenTubeX, or subscriptions.csv from Google Takeout.").color(self.pal.dim));
        // export files that are already in Downloads, offered by name
        let downloads = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Downloads");
        let mut found: Vec<PathBuf> = std::fs::read_dir(&downloads)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
                        p.is_file()
                            && (n.contains("newpipe") && n.ends_with(".json")
                                || n == "profiles.db"
                                || n == "subscriptions.csv"
                                || n.contains("subscriptions") && n.ends_with(".json"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        found.sort();
        let mut import: Option<PathBuf> = None;
        for p in &found {
            ui.horizontal(|ui| {
                ui.label(p.file_name().unwrap_or_default().to_string_lossy());
                if ui.button("Import").clicked() {
                    import = Some(p.clone());
                }
            });
        }
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.import_path).hint_text("Path to the file").desired_width(360.0));
            if ui.add_enabled(!self.import_path.trim().is_empty(), egui::Button::new("Import")).clicked() {
                let t = self.import_path.trim();
                let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
                import = Some(t.strip_prefix("~/").map(|r| home.join(r)).unwrap_or_else(|| PathBuf::from(t)));
            }
        });
        if let Some(p) = import {
            self.import_file(&p, ctx);
        }

        self.section(ui, &format!("Your channels ({})", self.lib.subscriptions.len()));
        let subs = self.lib.subscriptions.clone();
        let mut open: Option<String> = None;
        let mut drop: Option<String> = None;
        for c in &subs {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                let tex = self.tex(ui, c.avatar.as_deref());
                match tex {
                    Some(t) => {
                        ui.painter().add(
                            egui::epaint::RectShape::filled(r, CornerRadius::same(18), Color32::WHITE)
                                .with_texture(t.id, widgets::cover_uv(t.size, r)),
                        );
                    }
                    None => {
                        ui.painter().circle_filled(r.center(), 18.0, self.pal.field);
                        ui.painter().text(
                            r.center(),
                            Align2::CENTER_CENTER,
                            c.name.chars().next().unwrap_or('?').to_string(),
                            FontId::proportional(16.0),
                            self.pal.text,
                        );
                    }
                }
                if ui.add(egui::Label::new(RichText::new(&c.name).size(15.0)).sense(Sense::click())).clicked() {
                    open = Some(c.id.clone());
                }
                if let Some(f) = c.followers {
                    ui.label(RichText::new(format!("{} subscribers", count_text(f))).color(self.pal.dim));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Unsubscribe").clicked() {
                        drop = Some(c.id.clone());
                    }
                });
            });
        }
        if let Some(id) = open {
            self.open_channel(&id, ctx);
        }
        if let Some(id) = drop {
            self.lib.unsubscribe(&id);
            self.save_library();
        }
    }

    fn page_search(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.found_channels_ui(ui, ctx);
        match self.results.clone() {
            None => {
                ui.spinner();
            }
            Some(Err(e)) => {
                ui.label(RichText::new(format!("Couldn't search: {e}")).color(self.pal.red));
            }
            Some(Ok(list)) if list.is_empty() => {
                ui.label(RichText::new("No videos found").color(self.pal.dim));
            }
            Some(Ok(list)) => {
                // channels in the results lead to their page
                let mut seen: Vec<(String, String)> = vec![];
                for v in &list {
                    if !v.channel_id.is_empty() && !seen.iter().any(|(id, _)| *id == v.channel_id) {
                        seen.push((v.channel_id.clone(), v.channel.clone()));
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    for (id, name) in seen.iter().take(8) {
                        if ui.button(name).on_hover_text("Go to the channel").clicked() {
                            self.open_channel(id, ctx);
                        }
                    }
                });
                ui.add_space(8.0);
                self.grid(ui, ctx, &list, true);
            }
        }
    }

    /// The channels a search found: the closest name as a card (picture, name, subscribers, Subscribe), then a few more as rows.
    fn found_channels_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let Some(list) = self.found_channels.clone().filter(|l| !l.is_empty()) else { return };
        for (i, c) in list.iter().take(4).enumerate() {
            let big = i == 0;
            let size = if big { 64.0 } else { 36.0 };
            let frame = egui::Frame::new()
                .fill(if big { self.pal.field } else { Color32::TRANSPARENT })
                .corner_radius(CornerRadius::same(12))
                .inner_margin(if big { 12 } else { 4 });
            frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (r, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
                    match self.tex(ui, c.avatar.as_deref()) {
                        Some(t) => {
                            ui.painter().add(
                                egui::epaint::RectShape::filled(r, CornerRadius::same((size / 2.0) as u8), Color32::WHITE)
                                    .with_texture(t.id, widgets::cover_uv(t.size, r)),
                            );
                        }
                        None => {
                            ui.painter().circle_filled(r.center(), size / 2.0, self.pal.field);
                        }
                    }
                    let mut open = resp.on_hover_text("Go to the channel").clicked();
                    ui.vertical(|ui| {
                        let name = RichText::new(&c.name).size(if big { 20.0 } else { 15.0 }).strong();
                        open |= ui.add(egui::Label::new(name).sense(Sense::click())).on_hover_text("Go to the channel").clicked();
                        if let Some(f) = c.followers {
                            ui.label(RichText::new(format!("{} subscribers", count_text(f))).color(self.pal.dim));
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let subscribed = self.lib.subscribed(&c.id);
                        if widgets::pill(ui, &self.pal, if subscribed { "Subscribed" } else { "Subscribe" }, !subscribed)
                            .on_hover_text(if subscribed { "Click to unsubscribe" } else { "Show its videos on Home" })
                            .clicked()
                        {
                            self.subscribe(c.clone(), ctx);
                        }
                    });
                    if open {
                        self.open_channel(&c.id, ctx);
                    }
                });
            });
            if big {
                ui.add_space(6.0);
            }
        }
        ui.add_space(10.0);
    }

    fn page_video(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, id: &str) {
        let d = match self.details.get(id) {
            Some(Loading::Ready(d)) => d.clone(),
            Some(Loading::Failed(e)) => {
                ui.label(RichText::new(format!("Couldn't open this video: {e}")).color(self.pal.red));
                return;
            }
            _ => {
                ui.add_space(40.0);
                ui.spinner();
                return;
            }
        };
        let v = d.video.clone();
        // the player when this video plays; otherwise its picture with the play button on it
        let w = ui.available_width().min(960.0);
        let tex = self.tex(ui, v.thumbnail.as_deref());
        if self.now.as_ref().is_some_and(|n| n.id() == v.id) {
            let (rect, _) = ui.allocate_exact_size(vec2(w, w * 9.0 / 16.0), Sense::hover());
            let pal = self.pal;
            let ask = self.now.as_mut().map(|n| n.big(ui, rect, tex.as_ref(), &pal, false)).unwrap_or(watch::Ask::Nothing);
            self.handle(ask, ctx);
            if self.now.as_ref().is_some_and(|n| n.id() == v.id) {
                self.video_info(ui, ctx, &d);
                return;
            }
        }
        let (rect, resp) = ui.allocate_exact_size(vec2(w, w * 9.0 / 16.0), Sense::click());
        widgets::picture(ui, rect, 16, tex.as_ref(), &self.pal);
        ui.painter().rect_filled(rect, CornerRadius::same(16), Color32::from_black_alpha(if resp.hovered() { 40 } else { 70 }));
        ui.painter().circle_filled(rect.center(), 38.0, Color32::from_white_alpha(if resp.hovered() { 250 } else { 225 }));
        ui.painter().text(
            rect.center() + vec2(3.0, 0.0),
            Align2::CENTER_CENTER,
            "\u{25B6}",
            FontId::proportional(30.0),
            Color32::from_rgb(20, 20, 28),
        );
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            self.play(&v, false, None, ctx);
        }
        self.video_info(ui, ctx, &d);
    }

    /// Under the picture: the title, the channel, the numbers, the actions, chapters and the description.
    fn video_info(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, d: &Details) {
        let v = d.video.clone();
        ui.add_space(12.0);
        ui.label(RichText::new(&v.title).size(22.0).strong());
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.add(egui::Label::new(RichText::new(&v.channel).size(15.0).color(self.pal.accent)).sense(Sense::click())).clicked()
                && !v.channel_id.is_empty()
            {
                self.open_channel(&v.channel_id.clone(), ctx);
            }
            if let Some(f) = d.followers {
                ui.label(RichText::new(format!("{} subscribers", count_text(f))).color(self.pal.dim));
            }
            let subscribed = self.lib.subscribed(&v.channel_id);
            if !v.channel_id.is_empty()
                && widgets::pill(ui, &self.pal, if subscribed { "Subscribed" } else { "Subscribe" }, !subscribed)
                    .on_hover_text(if subscribed { "Click to unsubscribe" } else { "Show its videos on Home" })
                    .clicked()
            {
                self.subscribe(Channel { id: v.channel_id.clone(), name: v.channel.clone(), avatar: None, followers: d.followers }, ctx);
            }
        });
        let mut stats = widgets::byline(&v, false);
        if let Some(l) = d.likes {
            stats = format!("{stats} · {} likes", count_text(l));
        }
        if let Some(h) = d.streams.height {
            stats = format!("{stats} · {h}p");
        }
        ui.label(RichText::new(stats).color(self.pal.dim));
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            if widgets::pill(ui, &self.pal, "\u{25B6}  Play", true).clicked() {
                self.play(&v, false, None, ctx);
            }
            if widgets::pill(ui, &self.pal, "Listen", false).on_hover_text("Play only the sound").clicked() {
                self.play(&v, true, None, ctx);
            }
            if widgets::pill(ui, &self.pal, "Download", false).on_hover_text(format!("Save to {}", self.conf.folder.display())).clicked() {
                self.downloads.insert(0, jobs::download(&v, false, self.conf.quality, &self.conf.folder, ctx));
                self.note = "Downloading. You can see the progress in Downloads.".into();
            }
            if widgets::pill(ui, &self.pal, "Download sound", false).clicked() {
                self.downloads.insert(0, jobs::download(&v, true, self.conf.quality, &self.conf.folder, ctx));
                self.note = "Downloading. You can see the progress in Downloads.".into();
            }
            let saved = self.lib.is_saved(&v.id);
            if widgets::pill(ui, &self.pal, if saved { "Saved" } else { "Save" }, false).clicked() {
                self.lib.toggle_saved(&v);
                self.save_library();
            }
        });
        self.status_line(ui);
        // yt-dlp names chapters it made up "<Untitled Chapter N>": only real ones are shown
        let real: Vec<_> = d.chapters.iter().filter(|c| !c.title.starts_with("<Untitled")).cloned().collect();
        if real.len() > 1 {
            self.section(ui, "Chapters");
            let mut jump: Option<f64> = None;
            for c in &real {
                let t = c.start as u64;
                let stamp =
                    if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) } else { format!("{}:{:02}", t / 60, t % 60) };
                if ui
                    .add(egui::Label::new(RichText::new(format!("{stamp}   {}", c.title))).sense(Sense::click()))
                    .on_hover_text("Play from here")
                    .clicked()
                {
                    jump = Some(c.start);
                }
            }
            if let Some(s) = jump {
                match self.now.as_ref().filter(|n| n.id() == v.id) {
                    Some(n) => n.seek_to(s),
                    None => self.play(&v, false, Some(s), ctx),
                }
            }
        }
        if !d.description.trim().is_empty() {
            self.section(ui, "About this video");
            ui.add(egui::Label::new(RichText::new(d.description.trim()).size(13.5)).wrap());
        }
    }

    fn page_channel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, id: &str) {
        let (c, vids) = match self.channels.get(id) {
            Some(Loading::Ready(x)) => x.clone(),
            Some(Loading::Failed(e)) => {
                ui.label(RichText::new(format!("Couldn't open this channel: {e}")).color(self.pal.red));
                return;
            }
            _ => {
                ui.add_space(40.0);
                ui.spinner();
                return;
            }
        };
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
            match self.tex(ui, c.avatar.as_deref()) {
                Some(t) => {
                    ui.painter().add(
                        egui::epaint::RectShape::filled(r, CornerRadius::same(32), Color32::WHITE)
                            .with_texture(t.id, widgets::cover_uv(t.size, r)),
                    );
                }
                None => {
                    ui.painter().circle_filled(r.center(), 32.0, self.pal.field);
                }
            }
            ui.vertical(|ui| {
                ui.label(RichText::new(&c.name).size(26.0).strong());
                if let Some(f) = c.followers {
                    ui.label(RichText::new(format!("{} subscribers", count_text(f))).color(self.pal.dim));
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let subscribed = self.lib.subscribed(&c.id);
                if widgets::pill(ui, &self.pal, if subscribed { "Subscribed" } else { "Subscribe" }, !subscribed).clicked() {
                    self.subscribe(c.clone(), ctx);
                }
            });
        });
        self.status_line(ui);
        self.section(ui, "Latest videos");
        self.grid(ui, ctx, &vids, false);
    }

    fn page_list(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, list: Vec<Video>, empty: &str) {
        if list.is_empty() {
            ui.label(RichText::new(empty).color(self.pal.dim));
            return;
        }
        self.grid(ui, ctx, &list, true);
    }

    fn page_downloads(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Downloads are saved in {}", self.conf.folder.display())).color(self.pal.dim));
            if ui.button("Open folder").clicked() {
                let _ = std::fs::create_dir_all(&self.conf.folder);
                let _ = std::process::Command::new("xdg-open").arg(&self.conf.folder).stdin(std::process::Stdio::null()).spawn();
            }
        });
        if self.downloads.is_empty() {
            ui.label(
                RichText::new("No downloads since you opened Apollo. To download a video, open it and choose Download or Download sound.")
                    .color(self.pal.dim),
            );
        }
        for d in self.downloads.clone() {
            let d = d.lock().map(|d| d.clone()).ok();
            let Some(d) = d else { continue };
            ui.add_space(6.0);
            ui.label(RichText::new(format!("{}{}", d.video.title, if d.audio_only { " (sound only)" } else { "" })).strong());
            match &d.state {
                DlState::Running => {
                    ui.add(egui::ProgressBar::new(d.progress).show_percentage());
                }
                DlState::Done => {
                    ui.label(RichText::new("Finished").color(self.pal.green));
                }
                DlState::Failed(e) => {
                    ui.label(RichText::new(format!("Couldn't download it: {e}")).color(self.pal.red));
                }
            }
        }
    }

    fn page_settings(&mut self, ui: &mut egui::Ui) {
        let mut c = self.conf.clone();
        ui.horizontal(|ui| {
            ui.label("Highest video quality");
            egui::ComboBox::from_id_salt("quality").selected_text(format!("{}p", c.quality)).show_ui(ui, |ui| {
                for q in [360, 480, 720, 1080, 1440, 2160] {
                    ui.selectable_value(&mut c.quality, q, format!("{q}p"));
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label("Videos to load from each channel");
            ui.add(egui::Slider::new(&mut c.per_channel, PER_CHANNEL));
        });
        if c != self.conf {
            self.conf = c;
            self.save_conf(&Conf::path());
        }
        self.section(ui, "Export subscriptions");
        if ui
            .button("Export for NewPipe")
            .on_hover_text("Saves the file apollo-subscriptions.json in Downloads. You can import it in NewPipe.")
            .clicked()
        {
            let p = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Downloads").join("apollo-subscriptions.json");
            self.note = match std::fs::write(&p, import::to_newpipe(&self.lib.subscriptions)) {
                Ok(()) => format!("Exported your subscriptions to {}", p.display()),
                Err(e) => format!("Couldn't export your subscriptions to {}: {}", p.display(), library::why(&e)),
            };
        }
        self.section(ui, "History");
        if ui.button("Clear watch history").clicked() {
            self.lib.clear_history();
            self.save_library();
            self.note = "Watch history cleared".into();
        }
        self.status_line(ui);
        self.section(ui, "About");
        ui.label(RichText::new("Videos come from YouTube through yt-dlp, without an account. As with any viewer, YouTube sees your IP address, your searches, and the videos and channels you load. Nothing else about you leaves your computer. Your subscriptions, history, and saved videos are kept in ~/.local/share/yggdrasil/apollo.").color(self.pal.dim));
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        theme::apply_accessibility(&ctx);
        self.receive(&ctx);
        chrome::resize_edges(&ctx);
        let dark = theme::system_dark();
        let accent = theme::system_accent();
        theme::apply(&ctx, dark, accent);
        self.pal = theme::palette_for(dark, accent);
        let pal = self.pal;
        if self.now.as_ref().is_some_and(|n| n.ended()) {
            self.stop_now();
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        self.keys(&ctx);

        // full screen: only the picture and its controls
        if self.full && self.now.is_some() {
            let thumb = self.now.as_ref().and_then(|n| n.details.video.thumbnail.clone());
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::BLACK)).show(ui, |ui| {
                let tex = self.tex(ui, thumb.as_deref());
                let rect = ui.max_rect();
                let ask = self.now.as_mut().map(|n| n.big(ui, rect, tex.as_ref(), &pal, true)).unwrap_or(watch::Ask::Nothing);
                self.handle(ask, &ctx);
            });
            return;
        }

        egui::Panel::left("sections")
            .default_size(220.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(pal.sidebar).inner_margin(Margin::symmetric(10, 10)))
            .show(ui, |ui| {
                chrome::sidebar_start(ui, &pal);
                ui.add_space(2.0);
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Search videos")
                        .desired_width(f32::INFINITY)
                        .margin(vec2(8.0, 6.0)),
                );
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.do_search(&ctx);
                }
                ui.add_space(10.0);
                let running = self.downloads.iter().filter(|d| d.lock().map(|d| d.state == DlState::Running).unwrap_or(false)).count();
                let items: Vec<(&str, Page, Option<usize>)> = vec![
                    ("Home", Page::Home, None),
                    ("Subscriptions", Page::Subscriptions, None),
                    ("Saved", Page::Saved, None),
                    ("History", Page::History, None),
                    ("Downloads", Page::Downloads, if running > 0 { Some(running) } else { None }),
                ];
                for (label, page, badge) in items {
                    let sel = self.page == page;
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                    if sel {
                        ui.painter().rect_filled(rect, CornerRadius::same(8), pal.select);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(rect, CornerRadius::same(8), pal.hover);
                    }
                    ui.painter().text(
                        rect.left_center() + vec2(14.0, 0.0),
                        Align2::LEFT_CENTER,
                        label,
                        FontId::proportional(14.0),
                        if sel { pal.accent } else { pal.text },
                    );
                    if let Some(n) = badge {
                        let c = rect.right_center() - vec2(20.0, 0.0);
                        ui.painter().circle_filled(c, 10.0, pal.accent.gamma_multiply(0.9));
                        ui.painter().text(c, Align2::CENTER_CENTER, n.to_string(), FontId::proportional(10.5), pal.on_accent());
                    }
                    if resp.clicked() {
                        self.go(page);
                    }
                }
                // the subscriptions, under the sections (a click opens the channel)
                if !self.lib.subscriptions.is_empty() {
                    ui.add_space(12.0);
                    ui.label(RichText::new("Channels").size(12.0).color(pal.dim));
                    let subs = self.lib.subscriptions.clone();
                    egui::ScrollArea::vertical().id_salt("channels").max_height(ui.available_height() - 50.0).show(ui, |ui| {
                        for c in subs {
                            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
                            if resp.hovered() {
                                ui.painter().rect_filled(rect, CornerRadius::same(6), pal.hover);
                            }
                            let t = widgets::wrapped(ui, &c.name, 13.0, rect.width() - 20.0, 1, pal.text, false);
                            ui.painter().galley(rect.left_center() + vec2(12.0, -t.size().y / 2.0), t, pal.text);
                            if resp.clicked() {
                                self.open_channel(&c.id, &ctx);
                            }
                        }
                    });
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.add_space(4.0);
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                    if self.page == Page::Settings {
                        ui.painter().rect_filled(rect, CornerRadius::same(8), pal.select);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(rect, CornerRadius::same(8), pal.hover);
                    }
                    ui.painter().text(
                        rect.left_center() + vec2(14.0, 0.0),
                        Align2::LEFT_CENTER,
                        "Settings",
                        FontId::proportional(14.0),
                        pal.dim,
                    );
                    if resp.clicked() {
                        self.go(Page::Settings);
                    }
                });
            });

        let mut notices = 0.0;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(pal.bg).inner_margin(Margin { left: 28, right: 12, top: 6, bottom: 18 }))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_min_height(30.0);
                    let back = ui.add_enabled(!self.back.is_empty(), egui::Button::new("\u{2039}").min_size(vec2(30.0, 24.0)));
                    if back.accessible_name("Back").clicked() {
                        if let Some(p) = self.back.pop() {
                            self.page = p;
                        }
                    }
                    if let Some(title) = self.title() {
                        ui.add_space(4.0);
                        // (a long search is cut off, with room left to move the window by)
                        let room = ui.available_width() - chrome::end_width(ui) - 60.0;
                        let name = ui.scope(|ui| {
                            ui.set_max_width(room);
                            ui.add(egui::Label::new(RichText::new(title).size(20.0).strong()).selectable(false).truncate())
                        });
                        chrome::drag_by(ui, name.inner.rect, "title");
                    }
                    chrome::strip_end(ui, &pal);
                });
                if self.title().is_some() {
                    ui.add_space(8.0);
                }
                let width = (ui.available_width() - 20.0).min(1400.0);
                notices = self.notices.bar(ui, &pal, width);
                egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt(format!("{:?}", self.page)).show(ui, |ui| {
                    ui.set_max_width(width);
                    match self.page.clone() {
                        Page::Home => self.page_home(ui, &ctx),
                        Page::Subscriptions => self.page_subscriptions(ui, &ctx),
                        Page::Search => self.page_search(ui, &ctx),
                        Page::Video(id) => self.page_video(ui, &ctx, &id),
                        Page::Channel(id) => self.page_channel(ui, &ctx, &id),
                        Page::Saved => {
                            let l = self.lib.saved.clone();
                            self.page_list(ui, &ctx, l, "Videos you save show up here. To save one, open it and choose Save.");
                        }
                        Page::History => {
                            let l: Vec<Video> = self.lib.history.iter().map(|w| w.video.clone()).take(120).collect();
                            self.page_list(ui, &ctx, l, "Videos you play show up here.");
                        }
                        Page::Downloads => self.page_downloads(ui),
                        Page::Settings => self.page_settings(ui),
                    }
                });
            });
        // the small player in the corner while browsing elsewhere
        if let Some(id) = self.now.as_ref().map(|n| n.id().to_string()) {
            if self.page != Page::Video(id) {
                let thumb_url = self.now.as_ref().and_then(|n| n.details.video.thumbnail.clone());
                let tex = self.tex(ui, thumb_url.as_deref());
                let ask = self.now.as_mut().map(|n| n.mini(&ctx, &pal, tex.as_ref(), notices)).unwrap_or(watch::Ask::Nothing);
                self.handle(ask, &ctx);
            }
        }
        chrome::outline(&ctx, &pal);
    }

    fn on_exit(&mut self) {
        // remember where it stopped; the program ends once that, and whatever else is not in the files yet, is on the disk
        self.stop_now();
        self.save_library();
        self.saver.finish();
        // no window is left to say what still could not be saved: `saved` writes it to the log
        for m in self.rx.try_iter() {
            if let Msg::Saved(said, _) = m {
                self.notices.saved(said);
            }
        }
    }
}

fn main() -> eframe::Result {
    // the files of the app's earlier names move to the new one before anything reads them
    let said = migrate::run(&migrate::Places::here());
    for line in &said {
        eprintln!("apollo: {line}");
    }
    // `--migrate`: only that, then say where the library is
    if std::env::args().skip(1).any(|a| a == "--migrate") {
        if said.is_empty() {
            println!("{}", migrate::NOTHING);
        }
        println!("library: {}", library_dir().display());
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1240.0, 800.0])
            .with_min_inner_size([760.0, 480.0])
            .with_title("Apollo")
            .with_app_id("apollo")
            .with_decorations(false),
        ..Default::default()
    };
    yggdrasil_ui::drawing::run(
        "Apollo",
        options,
        Box::new(|cc| {
            egui_extras::install_image_loaders(&cc.egui_ctx);
            Ok(Box::new(App::new(&cc.egui_ctx)))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id_in("https://www.youtube.com/watch?v=3lJ5oT_JviI&t=42s").as_deref(), Some("3lJ5oT_JviI"));
        assert_eq!(video_id_in("https://youtu.be/3lJ5oT_JviI?si=x").as_deref(), Some("3lJ5oT_JviI"));
        assert_eq!(video_id_in("https://www.youtube.com/shorts/3lJ5oT_JviI").as_deref(), Some("3lJ5oT_JviI"));
        assert_eq!(video_id_in("https://www.youtube.com/watch?v=short"), None);
        assert_eq!(video_id_in("--exec=x"), None);
        assert_eq!([1, 2].map(channels_text), ["1 channel", "2 channels"]);
    }

    #[test]
    fn conf_reads_and_refuses_odd_values() {
        let c = Conf::parse("quality = 720\nper_channel = 10\nfolder = /data/v\n");
        assert_eq!((c.quality, c.per_channel, c.folder.as_path()), (720, 10, std::path::Path::new("/data/v")));
        let d = Conf::parse("quality = 999\nper_channel = 20\n");
        assert_eq!((d.quality, d.per_channel), (Conf::default().quality, Conf::default().per_channel));
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("apollo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The settings are never written over in place: the old file is whole for whoever has it open, and a save that fails leaves it.
    #[test]
    fn settings_that_cannot_be_saved_are_not_lost() {
        use std::io::Read;
        let dir = folder("conf");
        let p = dir.join("new/apollo.conf");
        let conf = |quality| Conf { quality, per_channel: 7, folder: "/data/v".into() };
        let read = || Conf::parse(&std::fs::read_to_string(&p).unwrap());
        conf(720).save(&Conf::default(), &p).unwrap();
        assert_eq!(read(), conf(720));
        let mut old = std::fs::File::open(&p).unwrap();
        conf(1440).save(&conf(720), &p).unwrap();
        let mut text = String::new();
        old.read_to_string(&mut text).unwrap();
        assert_eq!((Conf::parse(&text), read()), (conf(720), conf(1440)));
        // the new file cannot be made: a folder has its name
        let tmp = p.with_extension(format!("tmp{}", std::process::id()));
        std::fs::create_dir(&tmp).unwrap();
        conf(360).save(&conf(1440), &p).unwrap_err();
        assert_eq!(read(), conf(1440));
        std::fs::remove_dir(&tmp).unwrap();
        // a link stays one
        let link = dir.join("link.conf");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        conf(480).save(&conf(1440), &link).unwrap();
        assert!(link.symlink_metadata().unwrap().is_symlink());
        assert_eq!(read(), conf(480));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What the library's start found wrong and what a save could not write are on the window, whatever page it shows.
    #[test]
    fn the_window_says_what_the_librarys_files_report() {
        let dir = folder("window");
        std::fs::write(dir.join("history.json"), "[{").unwrap();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::open(&ctx, &dir, Conf::default());
        app.page = Page::Settings;
        let texts = |app: &mut App| {
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1240.0, 800.0)));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |ui| {
                eframe::App::ui(app, ui, &mut eframe::Frame::_new_kittest());
            });
            out.textures_delta.clear();
            let nodes = out.platform_output.accesskit_update.expect("AccessKit is on").nodes;
            nodes.into_iter().filter_map(|(_, n)| n.value().map(str::to_string)).collect::<Vec<_>>().join("\n")
        };
        texts(&mut app);
        let said = texts(&mut app);
        assert!(said.contains("Couldn't read your watch history because the file is damaged."), "{said}");
        assert!(!said.contains("Couldn't save"), "{said}");
        // a folder has the name of the list's file, so the save fails
        std::fs::create_dir(dir.join("subscriptions.json")).unwrap();
        app.lib.subscribe(Channel { id: "UC1".into(), name: "Made up".into(), ..Default::default() });
        app.save_library();
        let started = std::time::Instant::now();
        while !texts(&mut app).contains("Couldn't save your subscriptions: ") {
            assert!(started.elapsed().as_secs() < 20, "{}", texts(&mut app));
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        app.saver.finish();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A window and one frame of it; the texts that are in it then.
    struct Window(App, egui::Context);

    impl Window {
        fn open(dir: &Path, conf: Conf) -> Window {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut app = App::open(&ctx, dir, conf);
            app.page = Page::Subscriptions;
            Window(app, ctx)
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> String {
            self.nodes(events).iter().filter_map(|n| n.value()).collect::<Vec<_>>().join("\n")
        }

        fn nodes(&mut self, events: Vec<egui::Event>) -> Vec<egui::accesskit::Node> {
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1240.0, 800.0)));
            let mut out = self.1.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
                eframe::App::ui(&mut self.0, ui, &mut eframe::Frame::_new_kittest());
            });
            out.textures_delta.clear();
            out.platform_output.accesskit_update.expect("AccessKit is on").nodes.into_iter().map(|(_, n)| n).collect()
        }

        /// Frame after frame until its texts are as asked.
        fn until(&mut self, what: impl Fn(&str) -> bool) {
            let started = std::time::Instant::now();
            while !what(&self.frame(vec![])) {
                assert!(started.elapsed().as_secs() < 20, "{}", self.frame(vec![]));
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }

    /// APO-10: what is done in one window shows in the other once that has the keyboard, and is not taken back by its next save.
    #[test]
    fn a_window_shows_what_was_done_in_another() {
        let dir = folder("two-windows");
        let (mut a, mut b) = (Window::open(&dir, Conf::default()), Window::open(&dir, Conf::default()));
        let made_up = |id: &str| Channel { id: id.into(), name: format!("Made up {id}"), ..Default::default() };
        let on_the_disk = || Library::open(&dir).0.subscriptions;
        let focus = |on| vec![egui::Event::WindowFocused(on)];
        a.frame(focus(true));
        a.frame(focus(false));
        b.0.lib.subscribe(made_up("B"));
        b.0.save_library();
        b.until(|_| on_the_disk().len() == 1);
        // nothing looks at the files until one goes back to the window
        for _ in 0..20 {
            assert!(!a.frame(vec![]).contains("Made up B"));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        a.frame(focus(true));
        a.until(|texts| texts.contains("Made up B"));
        a.0.lib.unsubscribe("B");
        a.0.lib.subscribe(made_up("A"));
        a.0.save_library();
        b.until(|_| on_the_disk() == [made_up("A")]);
        // a save here before the window is looked at again
        b.0.lib.subscribe(made_up("C"));
        b.0.save_library();
        b.until(|texts| texts.contains("Made up A") && !texts.contains("Made up B"));
        assert_eq!(on_the_disk(), [made_up("A"), made_up("C")]);
        for w in [&mut a, &mut b] {
            eframe::App::on_exit(&mut w.0);
        }
        assert_eq!(on_the_disk(), [made_up("A"), made_up("C")], "a, which has not seen C, does not take it off");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Back to a window by a click on a channel's Unsubscribe: that channel goes, though the look at the files, which the same click
    /// starts, finds one more above it before the button is up again.
    #[test]
    fn a_click_is_for_what_the_window_showed() {
        let dir = folder("click");
        let made_up = |id: &str| Channel { id: id.into(), name: format!("Made up {id}"), ..Default::default() };
        let (mut other, mut files, _) = Library::open(&dir);
        other.refreshed = library::now(); // so that nothing is fetched
        for id in ["B", "C", "D"] {
            other.subscribe(made_up(id));
        }
        assert_eq!(files.save(&other), []);
        let mut w = Window::open(&dir, Conf::default());
        w.frame(vec![]);
        let nodes = w.nodes(vec![]);
        let mut buttons: Vec<_> = nodes.iter().filter(|n| n.label() == Some("Unsubscribe")).filter_map(|n| n.bounds()).collect();
        buttons.sort_by(|a, b| a.y0.total_cmp(&b.y0));
        let pos = egui::pos2(buttons[1].x0 as f32 + 5.0, buttons[1].y0 as f32 + 5.0);
        other.subscribe(made_up("A"));
        assert_eq!(files.save(&other), []);
        let button =
            |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        w.frame(vec![egui::Event::PointerMoved(pos)]);
        w.frame(vec![egui::Event::WindowFocused(true), button(true)]);
        for _ in 0..20 {
            w.frame(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        w.frame(vec![button(false)]);
        w.until(|texts| texts.contains("Made up A"));
        // moved by its title bar, the window never hears that the button is up again: that holds nothing back
        w.frame(vec![egui::Event::PointerMoved(egui::pos2(600.0, 15.0)), button(true)]);
        w.frame(vec![egui::Event::PointerMoved(egui::pos2(600.0, 90.0)), egui::Event::PointerGone]);
        other.subscribe(made_up("E"));
        assert_eq!(files.save(&other), []);
        w.frame(vec![egui::Event::WindowFocused(true)]);
        w.until(|texts| texts.contains("Made up E"));
        eframe::App::on_exit(&mut w.0);
        assert_eq!(Library::open(&dir).0.subscriptions, ["A", "B", "D", "E"].map(made_up));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A chapter that was chosen is not where the video stopped the last time, and the note does not say so.
    #[test]
    fn only_a_video_that_goes_on_says_so() {
        let dir = folder("beginning");
        let mut w = Window::open(&dir, Conf::default());
        let v = Video { id: "example0001".into(), duration: Some(600), ..Default::default() };
        assert_eq!(w.0.beginning(&v, None), (None, ""));
        w.0.lib.watched(v.clone(), Some(90));
        assert_eq!(w.0.beginning(&v, None), (Some(90.0), "Continuing where you left off"));
        assert_eq!(w.0.beginning(&v, Some(300.0)), (Some(300.0), ""));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// In the smallest window, with nothing in the library yet, every text on every page ends where it can still be seen.
    #[test]
    fn the_texts_fit_the_smallest_window() {
        fn walk(s: &egui::Shape, clip: Rect, out: &mut Vec<String>) {
            match s {
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, clip, out)),
                egui::Shape::Text(t) if t.pos.x + t.galley.size().x > clip.right() + 1.0 => out.push(t.galley.text().into()),
                _ => {}
            }
        }
        let dir = folder("fits");
        let Window(mut app, ctx) = Window::open(&dir, Conf::default());
        for installed in [true, false] {
            app.ytdlp_ok = installed;
            for page in [Page::Home, Page::Subscriptions, Page::Saved, Page::History, Page::Downloads, Page::Settings] {
                app.page = page.clone();
                let mut cut = vec![];
                for _ in 0..3 {
                    let screen_rect = Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(760.0, 480.0)));
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |ui| {
                        eframe::App::ui(&mut app, ui, &mut eframe::Frame::_new_kittest());
                    });
                    out.textures_delta.clear();
                    cut.clear();
                    out.shapes.iter().for_each(|s| walk(&s.shape, s.clip_rect, &mut cut));
                }
                assert_eq!(cut, [""; 0], "{page:?}");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Closing the window writes what no click has saved (new facts from a channel's page), joined with what another Apollo saved.
    #[test]
    fn closing_saves_the_rest() {
        let dir = folder("closing");
        let channel = |followers| Channel { id: "A".into(), name: "Made up".into(), followers, ..Default::default() };
        let (mut other, mut files, _) = Library::open(&dir);
        other.subscribe(channel(None));
        other.refreshed = library::now(); // so that nothing is fetched
        assert_eq!(files.save(&other), []);
        let mut w = Window::open(&dir, Conf::default());
        other.toggle_saved(&Video { id: "other".into(), ..Default::default() });
        assert_eq!(files.save(&other), []);
        w.0.tx.send(Msg::Channel("A".into(), Ok((channel(Some(7)), vec![])))).unwrap();
        w.frame(vec![]);
        eframe::App::on_exit(&mut w.0);
        let (lib, ..) = Library::open(&dir);
        assert_eq!((&lib.subscriptions[..], lib.saved.len()), (&[channel(Some(7))][..], 1));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Two windows and you, each with another setting to change: all of it stays, and so does what else is in the file.
    #[test]
    fn settings_changed_elsewhere_stay() {
        let dir = folder("conf-two");
        let p = dir.join("apollo.conf");
        let text = |quality, per_channel, folder: &str| {
            format!("# mine\nquality = {quality} # the screen has no more\n\nper_channel = {per_channel}\nspeed = 2\nfolder = {folder}\n")
        };
        let read = || std::fs::read_to_string(&p).unwrap();
        std::fs::write(&p, text(720, 10, "/data/v")).unwrap();
        let [mut a, mut b] = [(); 2].map(|_| Window::open(&dir, Conf::parse(&read())).0);
        a.conf.quality = 1440;
        a.save_conf(&p);
        assert_eq!((read(), a.note.as_str()), (text(1440, 10, "/data/v"), ""));
        b.conf.per_channel = 5;
        b.save_conf(&p);
        assert_eq!((read(), b.conf.quality), (text(1440, 5, "/data/v"), 1440));
        std::fs::write(&p, text(1440, 5, "/data/w")).unwrap();
        // a save that fails is made up for by the next one
        let tmp = p.with_extension(format!("tmp{}", std::process::id()));
        std::fs::create_dir(&tmp).unwrap();
        a.conf.quality = 360;
        a.save_conf(&p);
        assert_eq!((read(), a.conf.quality), (text(1440, 5, "/data/w"), 360));
        assert!(a.note.starts_with("Couldn't save the settings: "), "{}", a.note);
        std::fs::remove_dir(&tmp).unwrap();
        a.conf.per_channel = 12;
        a.save_conf(&p);
        assert_eq!((read(), &a.conf, a.note.as_str()), (text(360, 12, "/data/w"), &Conf::parse(&read()), ""));
        // a file that cannot be read is left alone; root can read any
        let allow = |mode| std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
        allow(0o000);
        a.conf.quality = 480;
        if std::fs::read(&p).is_err() {
            a.save_conf(&p);
            assert_eq!(a.note, "Couldn't save the settings: Permission denied");
        }
        allow(0o600);
        assert_eq!(read(), text(360, 12, "/data/w"));
        // one that is no text says nothing to keep
        std::fs::write(&p, b"quality = 720 \xff").unwrap();
        a.save_conf(&p);
        assert_eq!(read(), "# Apollo (its Settings page)\nquality = 480\nper_channel = 12\nfolder = /data/w\n");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
