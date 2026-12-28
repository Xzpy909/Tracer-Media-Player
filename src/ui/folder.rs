//! The screen that checks a whole folder.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use egui::{Color32, Id, Rect, RichText, Sense, Ui, vec2};

use super::controls::{
    Action, CREAM, DARK, EDGE, FAINT, HOVER, VIDEO, WARNING, clock, word_button,
};
use super::frame;
use crate::check::check_while;
use crate::folder::{FolderReport, find_videos};

/// How much of each file is checked, unless everything is.
const START: i64 = 20_000_000_000;

/// A folder that is being checked, or was.
pub struct FolderCheck {
    pub folder: PathBuf,
    /// Whether files are checked to their end.
    pub is_whole: bool,
    shared: Arc<Shared>,
    /// The rows that show their files.
    opened: BTreeSet<usize>,
}

struct Shared {
    is_closing: AtomicBool,
    next: AtomicUsize,
    progress: Mutex<Progress>,
    wake: Box<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct Progress {
    report: FolderReport,
    /// How many files there are, once that is known.
    total: Option<usize>,
    /// Why the folder cannot be read.
    error: Option<String>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_closing(&self) -> bool {
        self.is_closing.load(Ordering::Relaxed)
    }
}

impl FolderCheck {
    /// Starts to check. `wake` is called when there is news.
    pub fn start(
        folder: &Path,
        is_whole: bool,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> FolderCheck {
        let shared = Arc::new(Shared {
            is_closing: AtomicBool::new(false),
            next: AtomicUsize::new(0),
            progress: Mutex::default(),
            wake: Box::new(wake),
        });
        let (worker, path) = (shared.clone(), folder.to_owned());
        thread::spawn(move || check_all(&worker, &path, (!is_whole).then_some(START)));
        FolderCheck {
            folder: folder.to_owned(),
            is_whole,
            shared,
            opened: BTreeSet::new(),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, window: Rect, actions: &mut Vec<Action>) {
        ui.painter().rect_filled(window, 0.0, DARK);
        let inside = window.shrink2(vec2(EDGE + 16.0, EDGE + 8.0));
        let mut content = ui.new_child(egui::UiBuilder::new().max_rect(inside));
        let ui = &mut content;
        let progress = self.shared.lock();
        let report = &progress.report;
        let words = |ui: &mut Ui, words: String, size: f32, color: Color32| {
            ui.label(RichText::new(words).size(size).color(color));
        };
        let name = self.folder.file_name().unwrap_or(self.folder.as_os_str());
        let title = RichText::new(format!("Gaps in {}", name.to_string_lossy()));
        ui.scope(|ui| {
            // The buttons of the window are next to it.
            ui.set_max_width(inside.width() - frame::BUTTONS);
            ui.add(egui::Label::new(title.size(22.0).color(CREAM)).truncate());
        });
        let done = match (&progress.error, progress.total) {
            (Some(error), _) => format!("The folder cannot be opened: {error}"),
            (None, None) => "Looking for videos".into(),
            (None, Some(0)) => "There are no videos in this folder".into(),
            (None, Some(total)) => {
                let part = if self.is_whole {
                    ""
                } else {
                    ", the first 20 seconds of each"
                };
                let clean = report.clean;
                format!(
                    "{} of {total} files checked{part}. Without a gap: {clean}",
                    report.checked
                )
            }
        };
        words(ui, done, 14.0, FAINT);
        if let Some(total) = progress.total.filter(|&total| total > 0) {
            let (line, _) = ui.allocate_exact_size(vec2(inside.width(), 4.0), Sense::hover());
            let part = report.checked as f32 / total as f32;
            ui.painter()
                .rect_filled(line, 2.0, Color32::from_white_alpha(30));
            let end = line.left() + line.width() * part;
            ui.painter().rect_filled(line.with_max_x(end), 2.0, VIDEO);
        }
        ui.add_space(8.0);
        let mut place = ui.cursor().min;
        let mut button = |label: &str, is_main: bool, action: Action| {
            let (area, is_clicked) = word_button(ui, place, label, is_main);
            place.x = area.right() + 8.0;
            if is_clicked {
                actions.push(action);
            }
        };
        button("Save report", true, Action::Save(report.text()));
        button("Copy report", false, Action::Copy(report.text()));
        let label = if self.is_whole {
            "Check only the start"
        } else {
            "Check whole files"
        };
        button(
            label,
            false,
            Action::CheckFolder(self.folder.clone(), !self.is_whole),
        );
        button("Close", false, Action::CloseFolder);
        ui.add_space(52.0);

        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for (index, shared) in report.gaps.iter().enumerate() {
                    let gap = &shared.gap;
                    let count = shared.files.len();
                    let tracer = gap
                        .tracer
                        .map_or(String::new(), |tracer| format!("{tracer}: "));
                    let title = format!("{tracer}{}, {}", gap.codec, gap.kind.label());
                    let mut detail = gap.what.clone();
                    if !shared.variants.is_empty() {
                        detail += &format!("\n{}", shared.variants.join("; "));
                    }
                    let row = ui.horizontal(|ui| {
                        let label = if count == 1 {
                            "1 file".into()
                        } else {
                            format!("{count} files")
                        };
                        let label = RichText::new(label).size(16.0).color(WARNING);
                        ui.add_sized(vec2(84.0, 48.0), egui::Label::new(label));
                        ui.vertical(|ui| {
                            words(ui, title, 15.0, CREAM);
                            words(ui, detail, 13.0, FAINT);
                        });
                    });
                    let area = row.response.rect.with_max_x(ui.max_rect().right());
                    let response = ui.interact(area, Id::unique(("gap", index)), Sense::click());
                    if response.hovered() {
                        ui.painter().rect_filled(area, 8.0, HOVER);
                    }
                    if response.clicked() && !self.opened.remove(&index) {
                        self.opened.insert(index);
                    }
                    if self.opened.contains(&index) {
                        for (path, first) in &shared.files {
                            let time =
                                first.map_or(String::new(), |time| format!(", at {}", clock(time)));
                            if file_row(ui, &self.folder, path, &time) {
                                actions.push(Action::Open(path.clone(), first.unwrap_or(0)));
                            }
                        }
                    }
                    ui.add_space(8.0);
                }
                if !report.unreadable.is_empty() {
                    words(ui, "These files cannot be opened".into(), 15.0, CREAM);
                    for (path, why) in &report.unreadable {
                        if file_row(ui, &self.folder, path, &format!(": {why}")) {
                            actions.push(Action::Open(path.clone(), 0));
                        }
                    }
                }
            });
    }
}

/// The name of a file. Returns whether it was clicked.
fn file_row(ui: &mut Ui, folder: &Path, path: &Path, detail: &str) -> bool {
    let name = path.strip_prefix(folder).unwrap_or(path).display();
    let label = RichText::new(format!("{name}{detail}"))
        .size(13.0)
        .color(Color32::WHITE);
    ui.horizontal(|ui| {
        ui.add_space(92.0);
        ui.add(egui::Label::new(label).truncate().sense(Sense::click()))
            .clicked()
    })
    .inner
}

impl Drop for FolderCheck {
    fn drop(&mut self) {
        self.shared.is_closing.store(true, Ordering::Relaxed);
    }
}

fn check_all(shared: &Shared, folder: &Path, limit: Option<i64>) {
    let files = match find_videos(folder) {
        Ok(files) => files,
        Err(error) => {
            shared.lock().error = Some(error.to_string());
            return (shared.wake)();
        }
    };
    shared.lock().total = Some(files.len());
    (shared.wake)();
    // Most tracers use several threads each.
    let threads = thread::available_parallelism().map_or(1, |count| count.get() / 4);
    thread::scope(|scope| {
        for _ in 0..threads.clamp(1, 6) {
            scope.spawn(|| {
                while let Some(file) = files.get(shared.next.fetch_add(1, Ordering::Relaxed))
                    && !shared.is_closing()
                {
                    let result = check_while(file, limit, || !shared.is_closing());
                    if shared.is_closing() {
                        return;
                    }
                    let mut progress = shared.lock();
                    match result {
                        Ok(report) => progress.report.add_report(file, &report),
                        Err(error) => progress.report.add_unreadable(file, &error),
                    }
                    drop(progress);
                    (shared.wake)();
                }
            });
        }
    });
}
