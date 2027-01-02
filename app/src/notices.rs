//! What the window says about the library's files, on a bar below every page until it is dismissed: a file that was damaged or could
//! not be read when Apollo started, one that a save found damaged, and a list that cannot be saved. Each is said once: a save that
//! goes on failing in the same way says nothing more.

use std::io::Write;
use std::path::{Path, PathBuf};

use apollo_core::library::{List, Trouble};
use eframe::egui::{self, CornerRadius, Margin, Stroke};
use yggdrasil_ui::theme::Palette;

pub struct Notices {
    /// The library's folder
    dir: PathBuf,
    /// What the start found wrong with the files, until it is dismissed
    found: Vec<Trouble>,
    /// The damaged files that saves have found since, until it is dismissed: the next save knows nothing of them
    kept: Vec<Trouble>,
    /// What the last save could not write, and whether that is still to be read
    unsaved: Vec<Trouble>,
    show: bool,
}

impl Notices {
    pub fn new(dir: &Path, found: Vec<Trouble>) -> Notices {
        let n = Notices { dir: dir.to_path_buf(), found, kept: vec![], unsaved: vec![], show: false };
        n.log(&n.found);
        n
    }

    /// What was wrong with the files in a save (nothing, when all of the library is on the disk).
    pub fn saved(&mut self, said: Vec<Trouble>) {
        let (kept, unsaved): (Vec<_>, Vec<_>) = said.into_iter().partition(|t| matches!(t, Trouble::Kept(..)));
        let news: Vec<Trouble> = unsaved.iter().filter(|t| !self.unsaved.contains(t)).cloned().collect();
        self.kept.extend_from_slice(&kept);
        self.log(&kept);
        self.log(&news);
        self.show = !unsaved.is_empty() && (self.show || !news.is_empty());
        self.unsaved = unsaved;
    }

    /// For later, when the bar is gone or there is no window any more.
    fn log(&self, news: &[Trouble]) {
        for t in news {
            // not eprintln, which ends the program when the log is on the full disk this is about
            let _ = writeln!(std::io::stderr(), "apollo: {}", self.text(t));
        }
    }

    fn text(&self, t: &Trouble) -> String {
        let name = |list: &List| match list {
            List::Subscriptions => "your subscriptions",
            List::History => "your watch history",
            List::Saved => "your list of saved videos",
            List::Feed => "the list of new videos",
        };
        let dir = self.dir.display();
        match t {
            Trouble::Kept(list, file) => {
                let now = if self.kept.contains(t) { "the list in this window stays as it is" } else { "the list starts empty" };
                format!("Couldn't read {} because the file is damaged. It was kept as {file} in {dir}, and {now}.", name(list))
            }
            Trouble::Unreadable(list, why) => format!(
                "Couldn't read {}: {why}. The file {dir}/{} stays as it is, and changes to this list aren't saved until you reopen Apollo \
                 and the file can be read.",
                name(list),
                list.file()
            ),
            Trouble::Unsaved(list, why) => format!("Couldn't save {}: {why}. It'll try again with your next change.", name(list)),
        }
    }

    /// What is still to be read.
    fn lines(&self) -> Vec<String> {
        self.found.iter().chain(&self.kept).chain(self.unsaved.iter().filter(|_| self.show)).map(|t| self.text(t)).collect()
    }

    fn dismiss(&mut self) {
        self.found.clear();
        self.kept.clear();
        self.show = false;
    }

    /// The bar, `width` wide, while there is something to read; its OK takes it away. At the bottom, so that the page stays where it
    /// is under the pointer when the bar comes, and at most two fifths of the height: what is longer scrolls. How high it is.
    pub fn bar(&mut self, ui: &mut egui::Ui, pal: &Palette, width: f32) -> f32 {
        let lines = self.lines();
        if lines.is_empty() {
            return 0.0;
        }
        let frame = egui::Frame::new()
            .stroke(Stroke::new(1.0, pal.amber))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(14, 10));
        let most = ui.available_height() * 0.4;
        let panel = egui::Panel::bottom("notices").frame(egui::Frame::NONE).show_separator_line(false).resizable(false);
        let shown = panel.show(ui, |ui| {
            frame.show(ui, |ui| {
                ui.set_width(width - frame.total_margin().sum().x);
                egui::ScrollArea::vertical().max_height(most).auto_shrink([false, true]).show(ui, |ui| {
                    for line in lines {
                        ui.label(line);
                    }
                });
                if ui.button("OK").clicked() {
                    self.dismiss();
                }
            });
        });
        shown.response.rect.height()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{accesskit, pos2, vec2, Event, PointerButton, Rect};

    const DIR: &str = "/home/example/.local/share/yggdrasil/apollo";

    fn unsaved(list: List, why: &str) -> Trouble {
        Trouble::Unsaved(list, why.into())
    }

    #[test]
    fn a_start_says_which_list_and_what_became_of_its_file() {
        let n = Notices::new(
            Path::new(DIR),
            vec![
                Trouble::Kept(List::Subscriptions, "subscriptions.damaged-2026-12-05-170020Z.json".into()),
                Trouble::Unreadable(List::History, "Permission denied".into()),
            ],
        );
        assert_eq!(
            n.lines(),
            [
                "Couldn't read your subscriptions because the file is damaged. It was kept as \
                 subscriptions.damaged-2026-12-05-170020Z.json in /home/example/.local/share/yggdrasil/apollo, and the list starts empty.",
                "Couldn't read your watch history: Permission denied. The file /home/example/.local/share/yggdrasil/apollo/history.json \
                 stays as it is, and changes to this list aren't saved until you reopen Apollo and the file can be read.",
            ]
        );
        assert!(Notices::new(Path::new(DIR), vec![]).lines().is_empty());
    }

    #[test]
    fn a_save_that_fails_is_said_once() {
        let mut n = Notices::new(Path::new(DIR), vec![]);
        n.saved(vec![]);
        assert!(n.lines().is_empty());
        let full = || vec![unsaved(List::Saved, "No space left on device")];
        let said = ["Couldn't save your list of saved videos: No space left on device. It'll try again with your next change."];
        for _click in 0..3 {
            n.saved(full());
            assert_eq!(n.lines(), said);
        }
        n.dismiss();
        for _click in 0..3 {
            n.saved(full());
            assert!(n.lines().is_empty(), "read already: {:?}", n.lines());
        }
        // a list that could be saved until now is news, and so is the same one after it worked in between
        n.saved(vec![unsaved(List::Subscriptions, "No space left on device"), unsaved(List::Saved, "No space left on device")]);
        assert_eq!(n.lines().len(), 2, "{:?}", n.lines());
        n.saved(full());
        assert_eq!(n.lines(), said, "what is still not saved");
        n.saved(vec![]);
        assert!(n.lines().is_empty(), "saved after all: nothing left to say");
        n.saved(full());
        assert_eq!(n.lines(), said);
    }

    /// A damaged file that a save found has its other name for good: that is to be read however the next saves go.
    #[test]
    fn a_file_damaged_since_the_start_is_said_until_ok() {
        let mut n = Notices::new(Path::new(DIR), vec![]);
        n.saved(vec![
            Trouble::Kept(List::Saved, "saved.damaged-2026-12-05-170020Z.json".into()),
            unsaved(List::Saved, "No space left on device"),
        ]);
        let kept = "Couldn't read your list of saved videos because the file is damaged. It was kept as \
                    saved.damaged-2026-12-05-170020Z.json in /home/example/.local/share/yggdrasil/apollo, and the list in this window \
                    stays as it is.";
        let full = "Couldn't save your list of saved videos: No space left on device. It'll try again with your next change.";
        assert_eq!(n.lines(), [kept, full]);
        for _click in 0..2 {
            n.saved(vec![]);
            assert_eq!(n.lines(), [kept]);
        }
        n.dismiss();
        n.saved(vec![]);
        assert!(n.lines().is_empty());
    }

    /// The bar below a page 700 wide: what it says, and a click on its OK.
    #[test]
    fn the_bar_stays_until_ok() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let pal = yggdrasil_ui::theme::palette(true);
        let mut n = Notices::new(Path::new(DIR), vec![Trouble::Kept(List::History, "history.damaged-2026-12-05-170020Z.json".into())]);
        n.saved(vec![unsaved(List::Feed, "Is a directory")]);
        // one frame: the texts drawn, from the top down, and where OK is
        let frame = |n: &mut Notices, events: Vec<Event>| {
            let screen_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 500.0)));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
                n.bar(ui, &pal, 700.0);
            });
            out.textures_delta.clear();
            let mut nodes: Vec<accesskit::Node> =
                out.platform_output.accesskit_update.expect("AccessKit is on").nodes.into_iter().map(|(_, n)| n).collect();
            nodes.sort_by_key(|n| n.bounds().map_or(0, |b| b.y0 as i32));
            let texts: Vec<String> =
                nodes.iter().filter(|n| n.role() == accesskit::Role::Label).filter_map(|n| n.value().map(str::to_string)).collect();
            let ok = nodes.iter().find(|n| n.role() == accesskit::Role::Button && n.label() == Some("OK")).and_then(|n| n.bounds());
            (texts, ok.map(|b| pos2((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0)))
        };
        frame(&mut n, vec![]);
        let (texts, ok) = frame(&mut n, vec![]);
        assert_eq!(texts, n.lines());
        assert_eq!(texts.len(), 2);
        let at = ok.expect("an OK button");
        let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        for events in [vec![Event::PointerMoved(at)], vec![button(true)], vec![button(false)]] {
            frame(&mut n, events);
        }
        assert_eq!(frame(&mut n, vec![]), (vec![], None), "read: the bar is gone");
        n.saved(vec![unsaved(List::Feed, "Is a directory")]);
        assert_eq!(frame(&mut n, vec![]), (vec![], None), "and the same again does not bring it back");
    }

    /// The page stays where it was when the bar comes, and however much there is to say, OK can be reached.
    #[test]
    fn the_bar_moves_no_page_and_never_fills_the_window() {
        let pal = yggdrasil_ui::theme::palette(true);
        let many = |n: usize| vec![Trouble::Unreadable(List::History, "Permission denied".into()); n];
        for (found, high) in [(vec![], 0.0..1.0), (many(1), 40.0..120.0), (many(60), 150.0..260.0)] {
            let ctx = egui::Context::default();
            let mut n = Notices::new(Path::new(DIR), vec![]);
            n.found = found;
            let (mut page, mut bar) = (0.0, 0.0);
            // it grows for some frames
            for _ in 0..12 {
                let screen_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 500.0)));
                let mut out = ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |ui| {
                    bar = n.bar(ui, &pal, 700.0);
                    page = ui.next_widget_position().y;
                });
                out.textures_delta.clear();
            }
            assert!(page < 20.0 && high.contains(&bar), "the page begins at {page}, the bar is {bar} high, wanted {high:?}");
        }
    }
}
