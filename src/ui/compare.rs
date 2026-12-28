//! Comparing with FFmpeg while the file is open: the pictures side by side, and
//! where in the file they differ.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use egui::{Align2, Color32, FontId, Rect, Ui, pos2, vec2};

use super::controls::{Action, CREAM, EDGE, FAINT, WARNING, layout_line, text, word_button};
use super::frame;
use crate::compare::{
    Difference, Outcome, Settings, Summary, Verdict, compare, difference, difference_picture,
    find_ffmpeg, reference,
};
use crate::media::Picture;
use crate::player::Shown;

/// Times of the same picture differ by less than this.
const NEAR: i64 = 1_000_000;

/// How to show the two pictures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Look {
    /// The tracer on the left, FFmpeg on the right.
    Split,
    /// Bright where they differ.
    Difference,
}

/// A comparison of the open file.
pub struct Comparison {
    path: PathBuf,
    ffmpeg: Option<PathBuf>,
    shared: Arc<Shared>,
    /// Smaller differences do not count.
    pub tolerance: u32,
    pub look: Look,
    /// Where the split is, from 0 to 1.
    pub split: f32,
    /// The picture that the last answer or question is about.
    asked: Option<i64>,
    answer: Option<Answer>,
}

struct Shared {
    is_closing: AtomicBool,
    progress: Mutex<Progress>,
    /// What came from FFmpeg for a single picture.
    answer: Mutex<Option<Answer>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct Progress {
    summary: Summary,
    /// The time of the last picture that was compared.
    reached: i64,
    /// Whether it is over, or why it could not go on.
    end: Option<Result<(), String>>,
}

/// FFmpeg's version of a picture.
pub struct Answer {
    time: i64,
    pub result: Result<Versions, String>,
}

/// What there is to show next to the picture of the tracer.
pub struct Versions {
    pub reference: Picture,
    pub difference: Option<Picture>,
    measured: Option<Difference>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Comparison {
    /// Starts to compare the whole file. `wake` is called when there is news.
    pub fn start(path: &Path, wake: impl Fn() + Send + Sync + 'static) -> Comparison {
        let shared = Arc::new(Shared {
            is_closing: AtomicBool::new(false),
            progress: Mutex::default(),
            answer: Mutex::default(),
            wake: Box::new(wake),
        });
        let ffmpeg = find_ffmpeg();
        if let Some(ffmpeg) = ffmpeg.clone() {
            let (path, shared) = (path.to_owned(), shared.clone());
            thread::spawn(move || compare_all(&path, ffmpeg, &shared));
        } else {
            let why = "FFmpeg was not found. Put ffmpeg.exe next to the player, or install it.";
            lock(&shared.progress).end = Some(Err(why.into()));
        }
        Comparison {
            path: path.to_owned(),
            ffmpeg,
            shared,
            tolerance: 0,
            look: Look::Split,
            split: 0.5,
            asked: None,
            answer: None,
        }
    }

    /// Asks FFmpeg for its version of a picture, unless that was done already.
    /// Returns whether an answer has come in.
    pub fn update(&mut self, shown: &Arc<Shown>) -> bool {
        let answer = lock(&self.shared.answer).take();
        let is_new = answer.is_some();
        if let Some(answer) = answer {
            self.asked = Some(answer.time);
            self.answer = Some(answer);
        }
        // Only one question at a time.
        let is_busy = self.asked.is_some() && self.answer.is_none();
        if let Some(ffmpeg) = &self.ffmpeg
            && !is_busy
            && self.asked != Some(shown.time)
        {
            self.asked = Some(shown.time);
            self.answer = None;
            let (ffmpeg, path) = (ffmpeg.clone(), self.path.clone());
            let (shown, shared) = (shown.clone(), self.shared.clone());
            thread::spawn(move || {
                let result = versions(&ffmpeg, &path, &shown);
                *lock(&shared.answer) = Some(Answer {
                    time: shown.time,
                    result,
                });
                (shared.wake)();
            });
        }
        is_new
    }

    /// FFmpeg's version of the picture at this time, if it is there.
    pub fn answer(&self, time: i64) -> Option<&Answer> {
        self.answer.as_ref().filter(|answer| answer.time == time)
    }

    /// Where the pictures differ by more than the tolerance.
    pub fn differences(&self) -> Vec<i64> {
        let progress = lock(&self.shared.progress);
        let others = progress.summary.others.iter();
        others
            .filter(|verdict| self.counts(verdict))
            .map(|verdict| verdict.time)
            .collect()
    }

    fn counts(&self, verdict: &Verdict) -> bool {
        match verdict.result {
            Outcome::Different(by) => by.largest > self.tolerance,
            Outcome::Same => false,
            Outcome::Missing | Outcome::Extra => true,
        }
    }

    /// The next difference after a time, or the last one before it.
    pub fn neighbor(&self, time: i64, is_forward: bool) -> Option<i64> {
        let differences = self.differences();
        let mut times = differences.iter().copied();
        if is_forward {
            times.find(|&other| other > time + NEAR)
        } else {
            times.rfind(|&other| other < time - NEAR)
        }
    }

    /// How far the file was compared.
    pub fn reached(&self) -> i64 {
        lock(&self.shared.progress).reached
    }

    fn status(&self) -> (String, bool) {
        let progress = lock(&self.shared.progress);
        let count = progress.summary.count();
        let different = progress
            .summary
            .others
            .iter()
            .filter(|verdict| self.counts(verdict))
            .count();
        match &progress.end {
            Some(Err(why)) => (why.clone(), true),
            None => (
                format!("{count} pictures so far, {different} different"),
                different > 0,
            ),
            Some(Ok(())) if different == 0 => (format!("All {count} pictures are the same"), false),
            Some(Ok(())) => (
                format!("{different} of {count} pictures are different"),
                true,
            ),
        }
    }

    /// About the picture that is shown.
    fn detail(&self, shown: Option<&Shown>, is_playing: bool) -> (String, bool) {
        if is_playing {
            return ("Pause to see both pictures".into(), false);
        }
        let Some(shown) = shown else {
            return (String::new(), false);
        };
        match self.answer(shown.time).map(|answer| &answer.result) {
            None if self.ffmpeg.is_none() => (String::new(), false),
            None => ("Waiting for FFmpeg".into(), false),
            Some(Err(why)) => (why.clone(), true),
            Some(Ok(Versions { measured: None, .. })) => ("This picture is the same".into(), false),
            Some(Ok(Versions {
                measured: Some(by), ..
            })) => {
                let text = format!(
                    "This picture: {:.3} % of the samples differ, by up to {}, PSNR {:.1} dB",
                    by.share * 100.0,
                    by.largest,
                    by.psnr
                );
                (text, by.largest > self.tolerance)
            }
        }
    }

    /// Draws the bar at the top, and the names of both sides.
    pub fn show(
        &self,
        ui: &Ui,
        window: Rect,
        shown: Option<&Shown>,
        is_playing: bool,
        actions: &mut Vec<Action>,
    ) {
        let time = shown.map_or(0, |shown| shown.time);
        let has_answer = self
            .answer(time)
            .is_some_and(|answer| answer.result.is_ok());
        if self.look == Look::Split && has_answer && !is_playing {
            let x = window.left() + window.width() * self.split;
            let line =
                Rect::from_center_size(pos2(x, window.center().y), vec2(2.0, window.height()));
            ui.painter().rect_filled(line, 0.0, Color32::WHITE);
            ui.painter()
                .circle_filled(pos2(x, window.center().y), 10.0, Color32::WHITE);
            for (align, side, label) in [
                (Align2::RIGHT_CENTER, -1.0, "tracer"),
                (Align2::LEFT_CENTER, 1.0, "FFmpeg"),
            ] {
                let place = pos2(x + side * 26.0, window.center().y);
                let galley = layout_line(ui, label, 14.0, CREAM, f32::INFINITY);
                let area = align
                    .anchor_size(place, galley.size())
                    .expand2(vec2(10.0, 5.0));
                ui.painter()
                    .rect_filled(area, 14.0, Color32::from_black_alpha(150));
                text(ui, place, align, label, 14.0, CREAM);
            }
        }

        let bar = Rect::from_min_size(
            window.min + vec2(EDGE, frame::BELOW),
            vec2(window.width() - 2.0 * EDGE, 112.0),
        );
        ui.interact(bar, egui::Id::unique("compare bar"), egui::Sense::click());
        ui.painter()
            .rect_filled(bar, 16.0, Color32::from_black_alpha(185));
        let width = bar.width() - 32.0;
        for (y, (line, is_warning)) in [
            (20.0, self.status()),
            (42.0, self.detail(shown, is_playing)),
        ] {
            let color = match (is_warning, y < 30.0) {
                (true, _) => WARNING,
                (false, true) => CREAM,
                (false, false) => FAINT,
            };
            let galley = layout_line(ui, &line, 14.0, color, width);
            let place = bar.min + vec2(16.0, y - galley.size().y / 2.0);
            ui.painter().galley(place, galley, color);
        }
        let mut place = bar.min + vec2(12.0, 62.0);
        let mut button = |label: &str, action: Action| {
            let (area, is_clicked) = word_button(ui, place, label, false);
            place.x = area.right() + 8.0;
            if is_clicked {
                actions.push(action);
            }
        };
        button("Previous, P", Action::Difference(false));
        button("Next, N", Action::Difference(true));
        button(
            match self.look {
                Look::Split => "Show differences, D",
                Look::Difference => "Show both, D",
            },
            Action::ToggleLook,
        );
        button("−", Action::Tolerance(self.tolerance.saturating_sub(1)));
        button("+", Action::Tolerance(self.tolerance + 1));
        let label = format!("tolerance {}", self.tolerance);
        let font = FontId::proportional(14.0);
        let middle = place + vec2(4.0, 20.0);
        ui.painter()
            .text(middle, Align2::LEFT_CENTER, label, font, FAINT);
    }
}

impl Drop for Comparison {
    fn drop(&mut self) {
        self.shared.is_closing.store(true, Ordering::Relaxed);
    }
}

fn compare_all(path: &Path, ffmpeg: PathBuf, shared: &Shared) {
    let settings = Settings {
        ffmpeg,
        start: 0,
        until: None,
        tolerance: 0,
    };
    let result = compare(path, &settings, |verdict| {
        let mut progress = lock(&shared.progress);
        progress.reached = progress.reached.max(verdict.time);
        progress.summary.add(verdict);
        let is_news = progress.summary.count().is_multiple_of(16);
        drop(progress);
        if is_news {
            (shared.wake)();
        }
        !shared.is_closing.load(Ordering::Relaxed)
    });
    lock(&shared.progress).end = Some(result.map(|_| ()));
    (shared.wake)();
}

fn versions(ffmpeg: &Path, path: &Path, shown: &Shown) -> Result<Versions, String> {
    let (time, mut reference) = reference(ffmpeg, path, shown.time, Some(&shown.picture))?;
    if time > shown.time + (shown.end - shown.time) / 2 {
        return Err("FFmpeg has no picture here".into());
    }
    // Both have to look the same if their samples are.
    reference.color = shown.picture.color;
    reference.is_chroma_at_edge = shown.picture.is_chroma_at_edge;
    let measured = difference(&shown.picture, &reference, 0)?;
    let difference = difference_picture(&shown.picture, &reference);
    Ok(Versions {
        reference,
        difference,
        measured,
    })
}
