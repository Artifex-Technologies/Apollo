//! The app was called Huginn until 2026-11-15 (Huginn is also the name of a large open-source project, and this one is to be public
//! one day) and Ratatoskr until 2026-11-25 (Apollo is short, easy to remember and near the top of the app list). Its files move with
//! the name: the library (`~/.local/share/yggdrasil/<name>`), the settings (`~/.config/yggdrasil/<name>.conf`), the picture cache,
//! the downloads folder (`~/Videos/Huginn` or `~/Videos/Ratatoskr`, when it is the one the settings use) and a pinned entry in the
//! dock.
//!
//! Every start checks (a few lookups) and moves what is still in an old place. A move is a rename, never a copy, and nothing already
//! in the new place is overwritten: a folder in both places is merged file by file, and a file that is in both places stays in the
//! old one (so nothing is ever lost; the report says what was kept back where). When both old names have files, both are merged in,
//! Ratatoskr's first: what Huginn still has is what the move to Ratatoskr kept back because Ratatoskr had it already, so Ratatoskr's
//! copy is the one the app went on using, and Huginn's files fill in only what is still missing. `apollo --migrate` does only this
//! and prints what it did.
//!
//! A damaged file of the library gets another name when the library is opened (apollo-core), which frees its place: at the next start
//! the copy an old name still has moves in there, unless a new list was begun meanwhile. An Apollo that is open then joins it with the
//! list it has.
//!
//! This module goes away with the `ratatoskr` and `huginn` commands (links the package keeps through the first release after 1.0.0)
//! in the release after that, once the machines that had either name have started Apollo once.

use std::path::{Path, PathBuf};

/// One of the app's names: as its files have it (`ratatoskr.conf`) and as its downloads folder does (`~/Videos/Ratatoskr`).
struct Name {
    id: &'static str,
    title: &'static str,
}

const NEW: Name = Name { id: "apollo", title: "Apollo" };
/// The old names, the newest first: in a merge, the first one's file is the one that moves.
const OLD: [Name; 2] = [Name { id: "ratatoskr", title: "Ratatoskr" }, Name { id: "huginn", title: "Huginn" }];

/// What `apollo --migrate` says when nothing was left under an old name.
pub const NOTHING: &str = "There's nothing to move from Ratatoskr or Huginn.";

/// The folders the move works in (the real ones, or a test's).
pub struct Places {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
    pub home: PathBuf,
}

impl Places {
    pub fn here() -> Places {
        Places {
            config: yggdrasil_conf::dirs::config(),
            data: yggdrasil_conf::dirs::data(),
            cache: yggdrasil_conf::dirs::cache(),
            home: std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default(),
        }
    }
}

/// Moves what is still under an old name; one line per thing moved or kept back (empty when there was nothing to do).
pub fn run(p: &Places) -> Vec<String> {
    let mut said = vec![];
    let conf = p.config.join(format!("{}.conf", NEW.id));
    for old in OLD {
        library(&p.data.join(old.id), &p.data.join(NEW.id), &mut said);
        move_path(&p.config.join(format!("{}.conf", old.id)), &conf, &mut said);
        move_path(&p.cache.join(old.id), &p.cache.join(NEW.id), &mut said);
    }
    downloads(p, &conf, &mut said);
    dock(&p.config.join("dock"), &mut said);
    said
}

/// The library's folder: merged under its lock. An Apollo that is open already and saves just then would write a list that had no
/// file so far (or a damaged one, which has another name by now) over the copy that moves in there.
fn library(from: &Path, to: &Path, said: &mut Vec<String>) {
    let lock = if from.is_dir() && to.is_dir() { apollo_core::library::lock(to) } else { Ok(None) };
    match lock {
        Ok(_held) => move_path(from, to, said),
        Err(busy) => said.push(format!("couldn't move {} to {}: {busy} (it stays where it is)", from.display(), to.display())),
    }
}

/// `from` to `to` by a rename; a folder that is in both places is merged, entry by entry. Nothing in `to` is replaced.
fn move_path(from: &Path, to: &Path, said: &mut Vec<String>) {
    let Ok(meta) = from.symlink_metadata() else { return };
    match to.symlink_metadata() {
        Err(_) => {
            if let Some(parent) = to.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match std::fs::rename(from, to) {
                Ok(()) => said.push(format!("moved {} to {}", from.display(), to.display())),
                Err(e) => said.push(format!("couldn't move {} to {}: {e} (it stays where it is)", from.display(), to.display())),
            }
        }
        Ok(there) if meta.is_dir() && there.is_dir() => {
            let Ok(entries) = std::fs::read_dir(from) else { return };
            for e in entries.flatten() {
                move_path(&e.path(), &to.join(e.file_name()), said);
            }
            // only once it is empty: anything kept back keeps the old folder
            let _ = std::fs::remove_dir(from);
        }
        Ok(_) => said.push(format!("kept {} ({} already exists)", from.display(), to.display())),
    }
}

/// The downloads folder: `~/Videos/Ratatoskr` and `~/Videos/Huginn` move to `~/Videos/Apollo` when the settings use them (the one
/// named there, or both when none is: each was its own name's default), and the settings are changed to name the new one.
fn downloads(p: &Places, conf: &Path, said: &mut Vec<String>) {
    let videos = p.home.join("Videos");
    let text = std::fs::read_to_string(conf).unwrap_or_default();
    let named: Option<PathBuf> = text.lines().find_map(|l| {
        let (k, v) = l.split('#').next().unwrap_or("").split_once('=')?;
        let v = v.trim();
        (k.trim() == "folder" && !v.is_empty()).then(|| v.strip_prefix("~/").map(|r| p.home.join(r)).unwrap_or_else(|| PathBuf::from(v)))
    });
    let used: Vec<PathBuf> = OLD.iter().map(|o| videos.join(o.title)).filter(|old| named.as_ref().is_none_or(|n| n == old)).collect();
    for old in &used {
        move_path(old, &videos.join(NEW.title), said);
    }
    // the settings: an old header, and the folder line once the folder it names is gone (all of it moved)
    let rename_folder = named.is_some() && !used.is_empty() && !used.iter().any(|old| old.exists());
    let mut out: Vec<String> = text
        .lines()
        .map(|l| {
            let header = OLD.iter().map(|o| format!("# {}", o.title)).find(|h| l.trim_start().starts_with(h.as_str()));
            if let Some(h) = header {
                l.replacen(&h, &format!("# {}", NEW.title), 1)
            } else if rename_folder && l.split('#').next().unwrap_or("").split_once('=').is_some_and(|(k, _)| k.trim() == "folder") {
                format!("folder = ~/Videos/{}", NEW.title)
            } else {
                l.to_string()
            }
        })
        .collect();
    if text.ends_with('\n') {
        out.push(String::new());
    }
    let out = out.join("\n");
    if !text.is_empty() && out != text {
        match std::fs::write(conf, &out) {
            Ok(()) => said.push(format!("updated the settings ({}) to the new name", conf.display())),
            Err(e) => said.push(format!("couldn't update {}: {e}", conf.display())),
        }
    }
}

/// The dock's pinned apps (one desktop id per line, with or without `.desktop`): an old name's pin becomes Apollo's. One pin is
/// enough, so an old pin goes when Apollo is pinned already (by its own line, or by an old pin above it).
fn dock(list: &Path, said: &mut Vec<String>) {
    let Ok(text) = std::fs::read_to_string(list) else { return };
    let id = |l: &str| {
        let l = l.trim();
        l.strip_suffix(".desktop").unwrap_or(l).to_string()
    };
    let mut pinned = text.lines().any(|l| id(l) == NEW.id);
    let mut changed = false;
    let mut lines: Vec<String> = vec![];
    for l in text.lines() {
        if !OLD.iter().any(|o| id(l) == o.id) {
            lines.push(l.to_string());
            continue;
        }
        changed = true;
        if !pinned {
            pinned = true;
            lines.push(if l.trim().ends_with(".desktop") { format!("{}.desktop", NEW.id) } else { NEW.id.to_string() });
        }
    }
    if !changed {
        return;
    }
    let out = lines.join("\n") + if text.ends_with('\n') { "\n" } else { "" };
    match std::fs::write(list, out) {
        Ok(()) => said.push(format!("updated the pinned app in the dock ({}) to {}", list.display(), NEW.title)),
        Err(e) => said.push(format!("couldn't update {}: {e}", list.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Root(PathBuf);
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn root(name: &str) -> (Root, Places) {
        let r = std::env::temp_dir().join(format!("apollo-migrate-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&r);
        let p = Places { config: r.join("config"), data: r.join("data"), cache: r.join("cache"), home: r.join("home") };
        (Root(r), p)
    }

    fn put(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    fn kept(said: &[String], from: &Path, to: &Path) -> bool {
        said.contains(&format!("kept {} ({} already exists)", from.display(), to.display()))
    }

    const LIB: [&str; 4] = ["subscriptions.json", "history.json", "saved.json", "feed.json"];

    /// Everything one old name had (`id` as in its files, `title` as in its downloads folder), and its dock pin.
    fn everything_under(p: &Places, id: &str, title: &str) {
        for f in LIB {
            put(&p.data.join(id).join(f), &format!("{{\"{f}\": 1}}"));
        }
        put(
            &p.config.join(format!("{id}.conf")),
            &format!("# {title} (its Settings page)\nquality = 720\nper_channel = 15\nfolder = ~/Videos/{title}\n"),
        );
        put(&p.cache.join(id).join("img/abc.jpg"), "picture");
        put(&p.home.join("Videos").join(title).join("a video.mp4"), "video");
        put(&p.config.join("dock"), &format!("minos\n{id}\nagora\n"));
    }

    /// All of it is under Apollo now, and nothing is left under the old name.
    fn all_moved_from(p: &Places, id: &str, title: &str) {
        for f in LIB {
            assert_eq!(read(&p.data.join("apollo").join(f)), format!("{{\"{f}\": 1}}"));
        }
        assert!(!p.data.join(id).exists());
        assert_eq!(
            read(&p.config.join("apollo.conf")),
            "# Apollo (its Settings page)\nquality = 720\nper_channel = 15\nfolder = ~/Videos/Apollo\n"
        );
        assert!(!p.config.join(format!("{id}.conf")).exists());
        assert_eq!(read(&p.cache.join("apollo/img/abc.jpg")), "picture");
        assert!(!p.cache.join(id).exists());
        assert_eq!(read(&p.home.join("Videos/Apollo/a video.mp4")), "video");
        assert!(!p.home.join("Videos").join(title).exists());
        assert_eq!(read(&p.config.join("dock")), "minos\napollo\nagora\n");
    }

    #[test]
    fn only_ratatoskr_moves_once() {
        let (_r, p) = root("ratatoskr");
        everything_under(&p, "ratatoskr", "Ratatoskr");
        let said = run(&p);
        assert!(!said.is_empty());
        all_moved_from(&p, "ratatoskr", "Ratatoskr");

        // a second start finds nothing to do and changes nothing
        assert!(run(&p).is_empty(), "{:?}", run(&p));
        all_moved_from(&p, "ratatoskr", "Ratatoskr");
    }

    #[test]
    fn only_huginn_moves_once() {
        let (_r, p) = root("huginn");
        everything_under(&p, "huginn", "Huginn");
        let said = run(&p);
        assert!(!said.is_empty());
        all_moved_from(&p, "huginn", "Huginn");

        assert!(run(&p).is_empty(), "{:?}", run(&p));
        all_moved_from(&p, "huginn", "Huginn");
    }

    #[test]
    fn both_old_names_merge_in_with_ratatoskrs_files_first() {
        let (_r, p) = root("both");
        // what the move to Ratatoskr kept back: Huginn's subscriptions, settings and a picture Ratatoskr had already
        put(&p.data.join("ratatoskr/subscriptions.json"), "ratatoskr's subscriptions");
        put(&p.data.join("ratatoskr/history.json"), "ratatoskr's history");
        put(&p.data.join("huginn/subscriptions.json"), "huginn's subscriptions");
        put(&p.data.join("huginn/saved.json"), "huginn's saved videos");
        put(
            &p.config.join("ratatoskr.conf"),
            "# Ratatoskr (its Settings page)\nquality = 1080\nper_channel = 20\nfolder = ~/Videos/Ratatoskr\n",
        );
        put(&p.config.join("huginn.conf"), "# Huginn (its Settings page)\nquality = 480\nper_channel = 15\nfolder = ~/Videos/Huginn\n");
        put(&p.cache.join("ratatoskr/img/a.jpg"), "ratatoskr's a");
        put(&p.cache.join("huginn/img/a.jpg"), "huginn's a");
        put(&p.cache.join("huginn/img/b.jpg"), "huginn's b");
        put(&p.home.join("Videos/Ratatoskr/new.mp4"), "video");
        put(&p.home.join("Videos/Huginn/old.mp4"), "old video");
        put(&p.config.join("dock"), "minos\nhuginn.desktop\nratatoskr\nagora\n");

        let said = run(&p);
        let (data, cache) = (&p.data, &p.cache);
        assert_eq!(read(&data.join("apollo/subscriptions.json")), "ratatoskr's subscriptions");
        assert_eq!(read(&data.join("apollo/history.json")), "ratatoskr's history");
        assert_eq!(read(&data.join("apollo/saved.json")), "huginn's saved videos");
        assert!(!data.join("ratatoskr").exists());
        // Huginn's copy of what Ratatoskr had stays where it was, and the report says so
        assert_eq!(read(&data.join("huginn/subscriptions.json")), "huginn's subscriptions");
        assert!(!data.join("huginn/saved.json").exists());
        assert!(kept(&said, &data.join("huginn/subscriptions.json"), &data.join("apollo/subscriptions.json")), "{said:?}");

        // Ratatoskr's settings, the ones in use, with the new header and folder; Huginn's stay back
        assert_eq!(
            read(&p.config.join("apollo.conf")),
            "# Apollo (its Settings page)\nquality = 1080\nper_channel = 20\nfolder = ~/Videos/Apollo\n"
        );
        assert!(!p.config.join("ratatoskr.conf").exists());
        assert_eq!(
            read(&p.config.join("huginn.conf")),
            "# Huginn (its Settings page)\nquality = 480\nper_channel = 15\nfolder = ~/Videos/Huginn\n"
        );
        assert!(kept(&said, &p.config.join("huginn.conf"), &p.config.join("apollo.conf")), "{said:?}");

        assert_eq!(read(&cache.join("apollo/img/a.jpg")), "ratatoskr's a");
        assert_eq!(read(&cache.join("apollo/img/b.jpg")), "huginn's b");
        assert_eq!(read(&cache.join("huginn/img/a.jpg")), "huginn's a");
        assert!(kept(&said, &cache.join("huginn/img/a.jpg"), &cache.join("apollo/img/a.jpg")), "{said:?}");

        // the settings used Ratatoskr's downloads folder, so only that one moves
        assert_eq!(read(&p.home.join("Videos/Apollo/new.mp4")), "video");
        assert!(!p.home.join("Videos/Ratatoskr").exists());
        assert_eq!(read(&p.home.join("Videos/Huginn/old.mp4")), "old video");

        // one pin for Apollo, where the first old one was
        assert_eq!(read(&p.config.join("dock")), "minos\napollo.desktop\nagora\n");

        // later starts only say again what is still kept back
        let again = run(&p);
        assert!(again.iter().all(|s| s.starts_with("kept ")), "{again:?}");
        assert_eq!(again.len(), 3, "{again:?}");
        assert_eq!(read(&data.join("apollo/subscriptions.json")), "ratatoskr's subscriptions");
    }

    #[test]
    fn both_old_names_and_some_already_in_apollo() {
        let (_r, p) = root("both-and-apollo");
        put(&p.data.join("apollo/history.json"), "apollo's history");
        put(&p.data.join("ratatoskr/history.json"), "ratatoskr's history");
        put(&p.data.join("ratatoskr/subscriptions.json"), "ratatoskr's subscriptions");
        put(&p.data.join("huginn/subscriptions.json"), "huginn's subscriptions");
        put(&p.data.join("huginn/saved.json"), "huginn's saved videos");
        put(&p.config.join("apollo.conf"), "# Apollo (its Settings page)\nquality = 720\nper_channel = 15\nfolder = ~/Videos/Apollo\n");
        put(
            &p.config.join("ratatoskr.conf"),
            "# Ratatoskr (its Settings page)\nquality = 1080\nper_channel = 15\nfolder = ~/Videos/Ratatoskr\n",
        );
        put(&p.home.join("Videos/Ratatoskr/x.mp4"), "video");
        put(&p.config.join("dock"), "apollo\nminos\nratatoskr\n");

        let said = run(&p);
        let data = &p.data;
        assert_eq!(read(&data.join("apollo/history.json")), "apollo's history");
        assert_eq!(read(&data.join("apollo/subscriptions.json")), "ratatoskr's subscriptions");
        assert_eq!(read(&data.join("apollo/saved.json")), "huginn's saved videos");
        assert_eq!(read(&data.join("ratatoskr/history.json")), "ratatoskr's history");
        assert_eq!(read(&data.join("huginn/subscriptions.json")), "huginn's subscriptions");
        assert!(!data.join("ratatoskr/subscriptions.json").exists());
        assert!(!data.join("huginn/saved.json").exists());
        assert!(kept(&said, &data.join("ratatoskr/history.json"), &data.join("apollo/history.json")), "{said:?}");
        assert!(kept(&said, &data.join("huginn/subscriptions.json"), &data.join("apollo/subscriptions.json")), "{said:?}");

        // Apollo's own settings stay as they are, and they do not use the old downloads folder
        assert_eq!(
            read(&p.config.join("apollo.conf")),
            "# Apollo (its Settings page)\nquality = 720\nper_channel = 15\nfolder = ~/Videos/Apollo\n"
        );
        assert!(kept(&said, &p.config.join("ratatoskr.conf"), &p.config.join("apollo.conf")), "{said:?}");
        assert_eq!(read(&p.home.join("Videos/Ratatoskr/x.mp4")), "video");
        assert!(!p.home.join("Videos/Apollo").exists());

        // Apollo was pinned already: the old pin goes
        assert_eq!(read(&p.config.join("dock")), "apollo\nminos\n");
    }

    #[test]
    fn a_file_in_all_three_places_stays_in_each() {
        let (_r, p) = root("three");
        for (id, title) in [("apollo", "Apollo"), ("ratatoskr", "Ratatoskr"), ("huginn", "Huginn")] {
            put(&p.data.join(id).join("subscriptions.json"), id);
            put(&p.config.join(format!("{id}.conf")), &format!("# {title} (its Settings page)\nquality = 720\n"));
            put(&p.cache.join(id).join("img/a.jpg"), id);
            put(&p.home.join("Videos").join(title).join("a.mp4"), id);
        }
        let said = run(&p);
        for (id, title) in [("apollo", "Apollo"), ("ratatoskr", "Ratatoskr"), ("huginn", "Huginn")] {
            assert_eq!(read(&p.data.join(id).join("subscriptions.json")), id);
            assert_eq!(read(&p.cache.join(id).join("img/a.jpg")), id);
            assert_eq!(read(&p.home.join("Videos").join(title).join("a.mp4")), id);
            assert_eq!(read(&p.config.join(format!("{id}.conf"))), format!("# {title} (its Settings page)\nquality = 720\n"));
        }
        for old in ["ratatoskr", "huginn"] {
            let (from, to) = (p.data.join(old).join("subscriptions.json"), p.data.join("apollo/subscriptions.json"));
            assert!(kept(&said, &from, &to), "{said:?}");
            assert!(kept(&said, &p.config.join(format!("{old}.conf")), &p.config.join("apollo.conf")), "{said:?}");
            assert!(kept(&said, &p.cache.join(old).join("img/a.jpg"), &p.cache.join("apollo/img/a.jpg")), "{said:?}");
        }
        // Apollo's settings name no folder, so both old defaults are used: each video stays back too
        for (from, to) in [("Videos/Ratatoskr/a.mp4", "Videos/Apollo/a.mp4"), ("Videos/Huginn/a.mp4", "Videos/Apollo/a.mp4")] {
            assert!(kept(&said, &p.home.join(from), &p.home.join(to)), "{said:?}");
        }
        assert_eq!(said.len(), 8, "{said:?}");
    }

    #[test]
    fn nothing_in_the_new_place_is_replaced() {
        let (_r, p) = root("merge");
        put(&p.data.join("ratatoskr/subscriptions.json"), "old subscriptions");
        put(&p.data.join("ratatoskr/history.json"), "old history");
        put(&p.data.join("apollo/history.json"), "new history");
        let said = run(&p);
        assert_eq!(read(&p.data.join("apollo/subscriptions.json")), "old subscriptions");
        assert_eq!(read(&p.data.join("apollo/history.json")), "new history");
        // the one in both places stays in the old folder, which stays
        assert_eq!(read(&p.data.join("ratatoskr/history.json")), "old history");
        assert!(!p.data.join("ratatoskr/subscriptions.json").exists());
        assert!(said.iter().any(|s| s.starts_with("kept")), "{said:?}");
    }

    #[test]
    fn a_downloads_folder_chosen_elsewhere_stays() {
        let (_r, p) = root("folder");
        put(
            &p.config.join("ratatoskr.conf"),
            "# Ratatoskr (its Settings page)\nquality = 1080\nper_channel = 15\nfolder = /media/videos\n",
        );
        put(&p.home.join("Videos/Ratatoskr/x.mp4"), "video");
        put(&p.home.join("Videos/Huginn/y.mp4"), "video");
        run(&p);
        assert_eq!(
            read(&p.config.join("apollo.conf")),
            "# Apollo (its Settings page)\nquality = 1080\nper_channel = 15\nfolder = /media/videos\n"
        );
        assert!(p.home.join("Videos/Ratatoskr/x.mp4").exists());
        assert!(p.home.join("Videos/Huginn/y.mp4").exists());
        assert!(!p.home.join("Videos/Apollo").exists());
    }

    #[test]
    fn without_settings_both_default_downloads_folders_move() {
        let (_r, p) = root("default");
        put(&p.home.join("Videos/Ratatoskr/x.mp4"), "ratatoskr's x");
        put(&p.home.join("Videos/Ratatoskr/both.mp4"), "ratatoskr's both");
        put(&p.home.join("Videos/Huginn/y.mp4"), "huginn's y");
        put(&p.home.join("Videos/Huginn/both.mp4"), "huginn's both");
        let said = run(&p);
        assert_eq!(read(&p.home.join("Videos/Apollo/x.mp4")), "ratatoskr's x");
        assert_eq!(read(&p.home.join("Videos/Apollo/y.mp4")), "huginn's y");
        assert_eq!(read(&p.home.join("Videos/Apollo/both.mp4")), "ratatoskr's both");
        assert!(!p.home.join("Videos/Ratatoskr").exists());
        assert_eq!(read(&p.home.join("Videos/Huginn/both.mp4")), "huginn's both");
        assert!(kept(&said, &p.home.join("Videos/Huginn/both.mp4"), &p.home.join("Videos/Apollo/both.mp4")), "{said:?}");
        assert!(!p.config.join("apollo.conf").exists());
    }

    /// Whether the older copy moves in or a new list was begun, nothing is lost.
    #[test]
    fn a_damaged_library_file_makes_way_for_an_older_copy() {
        use apollo_core::library::{Library, List, Trouble};
        use apollo_core::model::Channel;
        let list = |id: &str| format!(r#"[{{"id":"{id}","name":"{id}","avatar":null,"followers":null}}]"#);
        let cut = &list("ratatoskr")[..20];
        for begun in [false, true] {
            let (_r, p) = root("damaged");
            let (dir, older) = (p.data.join("apollo"), p.data.join("huginn/subscriptions.json"));
            put(&p.data.join("ratatoskr/subscriptions.json"), cut);
            put(&older, &list("huginn"));
            // Ratatoskr's file moves first, and it is the damaged one
            run(&p);
            let (mut lib, mut files, found) = Library::open(&dir);
            if begun {
                lib.subscribe(Channel { id: "begun".into(), ..Default::default() });
            }
            assert!(files.save(&lib).is_empty());
            let said = run(&p);
            let kept = match &found[..] {
                [Trouble::Kept(List::Subscriptions, name)] => dir.join(name),
                _ => panic!("{found:?}"),
            };
            assert_eq!(read(&kept), cut);
            let (lib, _, found) = Library::open(&dir);
            assert_eq!((lib.subscriptions[0].id.as_str(), found), (if begun { "begun" } else { "huginn" }, vec![]), "{said:?}");
            assert_eq!(older.exists(), begun);
        }
    }

    /// An Apollo is open and saves a list that had no file, when another one starts and finds an older copy for that place: whichever
    /// comes first, neither is lost.
    #[test]
    fn an_older_copy_moves_in_beside_an_open_apollo() {
        use apollo_core::library::{lock, Library};
        use apollo_core::model::Channel;
        let (_r, p) = root("open");
        let (dir, older) = (p.data.join("apollo"), p.data.join("ratatoskr/subscriptions.json"));
        let new = dir.join("subscriptions.json");
        fs::create_dir_all(&dir).unwrap();
        put(&older, "older");
        let saves = lock(&dir).unwrap();
        std::thread::scope(|s| {
            let start = s.spawn(|| run(&p));
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(older.exists(), "it moved in during a save");
            put(&new, "new");
            drop(saves);
            let said = start.join().unwrap();
            assert!(kept(&said, &older, &new), "{said:?}");
        });
        assert_eq!((read(&older), read(&new)), ("older".into(), "new".into()));

        fs::remove_file(&new).unwrap();
        let (mut lib, mut files, _) = Library::open(&dir);
        put(&older, r#"[{"id":"older","name":"older","avatar":null,"followers":null}]"#);
        run(&p);
        assert!(!older.exists() && new.exists());
        lib.subscribe(Channel { id: "new".into(), name: "new".into(), ..Default::default() });
        assert!(files.save(&lib).is_empty());
        let ids: Vec<String> = Library::open(&dir).0.subscriptions.into_iter().map(|c| c.id).collect();
        assert_eq!(ids, ["new", "older"]);
    }

    #[test]
    fn nothing_old_nothing_done() {
        let (_r, p) = root("none");
        put(&p.config.join("dock"), "minos\nhuginn-helper\nratatoskr-old.desktop\napollo\n");
        put(&p.data.join("apollo/history.json"), "history");
        put(&p.config.join("apollo.conf"), "# Apollo (its Settings page)\nfolder = ~/Videos/Apollo\n");
        assert!(run(&p).is_empty());
        assert_eq!(read(&p.config.join("dock")), "minos\nhuginn-helper\nratatoskr-old.desktop\napollo\n");
        assert_eq!(read(&p.data.join("apollo/history.json")), "history");
        assert_eq!(read(&p.config.join("apollo.conf")), "# Apollo (its Settings page)\nfolder = ~/Videos/Apollo\n");
    }
}
