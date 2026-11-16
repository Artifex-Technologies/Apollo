//! The app was called Huginn until 2026-11-15 (Huginn is also the name of a large open-source project, and this one is to be public
//! one day). Its files moved with the new name: the library (`~/.local/share/yggdrasil/huginn`), the settings
//! (`~/.config/yggdrasil/huginn.conf`), the picture cache, the downloads folder (`~/Videos/Huginn`, when it is the one the settings
//! use) and a pinned entry in the dock.
//!
//! Every start checks (a few lookups) and moves what is still in the old place. A move is a rename, never a copy, and nothing already
//! in the new place is overwritten: a folder in both places is merged file by file, and a file that is in both places stays in the
//! old one (so nothing is ever lost; the report says what was kept). `ratatoskr --migrate` does only this and prints what it did.
//!
//! This module goes away with the `huginn` command (a link the package keeps through release 1.0.0 only) in a later release, once the
//! machines that had Huginn have started Ratatoskr once.

use std::path::{Path, PathBuf};

const OLD: &str = "huginn";
const NEW: &str = "ratatoskr";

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

/// Moves what is still under the old name; one line per thing moved or kept back (empty when there was nothing to do).
pub fn run(p: &Places) -> Vec<String> {
    let mut said = vec![];
    move_path(&p.data.join(OLD), &p.data.join(NEW), &mut said);
    let conf = p.config.join(format!("{NEW}.conf"));
    move_path(&p.config.join(format!("{OLD}.conf")), &conf, &mut said);
    move_path(&p.cache.join(OLD), &p.cache.join(NEW), &mut said);
    downloads(p, &conf, &mut said);
    dock(&p.config.join("dock"), &mut said);
    said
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
                Err(e) => said.push(format!("could not move {} to {}: {e} (left where it is)", from.display(), to.display())),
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

/// The downloads folder: `~/Videos/Huginn` moves to `~/Videos/Ratatoskr` when the settings use it (named there, or by default), and
/// the settings are changed to name the new one.
fn downloads(p: &Places, conf: &Path, said: &mut Vec<String>) {
    let videos = p.home.join("Videos");
    let (old, new) = (videos.join("Huginn"), videos.join("Ratatoskr"));
    let text = std::fs::read_to_string(conf).unwrap_or_default();
    let named = text.lines().find_map(|l| {
        let (k, v) = l.split('#').next().unwrap_or("").split_once('=')?;
        (k.trim() == "folder" && !v.trim().is_empty()).then(|| v.trim().to_string())
    });
    let uses_old = match &named {
        None => true,
        Some(v) => v.strip_prefix("~/").map(|r| p.home.join(r)).unwrap_or_else(|| PathBuf::from(v)) == old,
    };
    if uses_old {
        move_path(&old, &new, said);
    }
    // the settings: the old header, and the folder line once the old folder is gone (all of it moved)
    let rename_folder = uses_old && named.is_some() && !old.exists();
    let mut out: Vec<String> = text
        .lines()
        .map(|l| {
            if l.trim_start().starts_with("# Huginn") {
                l.replacen("# Huginn", "# Ratatoskr", 1)
            } else if rename_folder && l.split('#').next().unwrap_or("").split_once('=').is_some_and(|(k, _)| k.trim() == "folder") {
                "folder = ~/Videos/Ratatoskr".to_string()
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
            Ok(()) => said.push(format!("settings ({}) now name the new folders", conf.display())),
            Err(e) => said.push(format!("could not update {}: {e}", conf.display())),
        }
    }
}

/// The dock's pinned apps (one desktop id per line): `huginn` becomes `ratatoskr`.
fn dock(list: &Path, said: &mut Vec<String>) {
    let Ok(text) = std::fs::read_to_string(list) else { return };
    let mut changed = false;
    let lines: Vec<String> = text
        .lines()
        .map(|l| match l.trim() {
            "huginn" => {
                changed = true;
                NEW.to_string()
            }
            "huginn.desktop" => {
                changed = true;
                format!("{NEW}.desktop")
            }
            _ => l.to_string(),
        })
        .collect();
    if !changed {
        return;
    }
    let out = lines.join("\n") + if text.ends_with('\n') { "\n" } else { "" };
    match std::fs::write(list, out) {
        Ok(()) => said.push(format!("the dock's pin ({}) now opens Ratatoskr", list.display())),
        Err(e) => said.push(format!("could not update {}: {e}", list.display())),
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
        let r = std::env::temp_dir().join(format!("ratatoskr-migrate-{name}-{}", std::process::id()));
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

    #[test]
    fn library_settings_cache_and_downloads_move_once() {
        let (_r, p) = root("all");
        let lib = ["subscriptions.json", "history.json", "saved.json", "feed.json"];
        for f in lib {
            put(&p.data.join("huginn").join(f), &format!("{{\"{f}\": 1}}"));
        }
        put(&p.config.join("huginn.conf"), "# Huginn (its Settings page)\nquality = 720\nper_channel = 15\nfolder = ~/Videos/Huginn\n");
        put(&p.cache.join("huginn/img/abc.jpg"), "picture");
        put(&p.home.join("Videos/Huginn/a video.mp4"), "video");
        put(&p.config.join("dock"), "minos\nhuginn\nagora\n");

        let said = run(&p);
        assert!(!said.is_empty());
        for f in lib {
            assert_eq!(read(&p.data.join("ratatoskr").join(f)), format!("{{\"{f}\": 1}}"));
        }
        assert!(!p.data.join("huginn").exists());
        assert_eq!(
            read(&p.config.join("ratatoskr.conf")),
            "# Ratatoskr (its Settings page)\nquality = 720\nper_channel = 15\nfolder = ~/Videos/Ratatoskr\n"
        );
        assert!(!p.config.join("huginn.conf").exists());
        assert_eq!(read(&p.cache.join("ratatoskr/img/abc.jpg")), "picture");
        assert!(!p.cache.join("huginn").exists());
        assert_eq!(read(&p.home.join("Videos/Ratatoskr/a video.mp4")), "video");
        assert!(!p.home.join("Videos/Huginn").exists());
        assert_eq!(read(&p.config.join("dock")), "minos\nratatoskr\nagora\n");

        // a second start finds nothing to do and changes nothing
        assert!(run(&p).is_empty(), "{:?}", run(&p));
        assert_eq!(read(&p.data.join("ratatoskr/subscriptions.json")), "{\"subscriptions.json\": 1}");
    }

    #[test]
    fn nothing_in_the_new_place_is_replaced() {
        let (_r, p) = root("merge");
        put(&p.data.join("huginn/subscriptions.json"), "old subscriptions");
        put(&p.data.join("huginn/history.json"), "old history");
        put(&p.data.join("ratatoskr/history.json"), "new history");
        let said = run(&p);
        assert_eq!(read(&p.data.join("ratatoskr/subscriptions.json")), "old subscriptions");
        assert_eq!(read(&p.data.join("ratatoskr/history.json")), "new history");
        // the one in both places stays in the old folder, which stays
        assert_eq!(read(&p.data.join("huginn/history.json")), "old history");
        assert!(!p.data.join("huginn/subscriptions.json").exists());
        assert!(said.iter().any(|s| s.starts_with("kept")), "{said:?}");
    }

    #[test]
    fn a_downloads_folder_chosen_elsewhere_stays() {
        let (_r, p) = root("folder");
        put(&p.config.join("huginn.conf"), "# Huginn (its Settings page)\nquality = 1080\nper_channel = 15\nfolder = /media/videos\n");
        put(&p.home.join("Videos/Huginn/x.mp4"), "video");
        run(&p);
        assert_eq!(
            read(&p.config.join("ratatoskr.conf")),
            "# Ratatoskr (its Settings page)\nquality = 1080\nper_channel = 15\nfolder = /media/videos\n"
        );
        assert!(p.home.join("Videos/Huginn/x.mp4").exists());
        assert!(!p.home.join("Videos/Ratatoskr").exists());
    }

    #[test]
    fn without_settings_the_default_downloads_folder_moves() {
        let (_r, p) = root("default");
        put(&p.home.join("Videos/Huginn/x.mp4"), "video");
        run(&p);
        assert_eq!(read(&p.home.join("Videos/Ratatoskr/x.mp4")), "video");
        assert!(!p.config.join("ratatoskr.conf").exists());
    }

    #[test]
    fn nothing_old_nothing_done() {
        let (_r, p) = root("none");
        put(&p.config.join("dock"), "minos\nhuginn-helper\n");
        assert!(run(&p).is_empty());
        assert_eq!(read(&p.config.join("dock")), "minos\nhuginn-helper\n");
    }
}
