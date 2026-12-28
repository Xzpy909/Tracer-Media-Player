//! The screens of an update: a circle while there is something to wait for, and
//! the list of what it would change.

use std::time::{Duration, Instant};

use egui::{Color32, FontId, Id, Pos2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};

use super::controls::{Action, EDGE, HOVER, WARNING, hint, layout_line, word_button};
use super::ring::{self, GREY, Sign};
use crate::update::{Row, Stage, Trouble, Updater};

const SHADE: Color32 = Color32::from_black_alpha(199);
const BACK: Color32 = Color32::from_rgba_premultiplied(14, 14, 14, 245);
const FAINT: Color32 = Color32::from_gray(0xa8);
const ROW: f32 = 30.0;
/// How long it says that the update is done.
const DONE_SHOWN: Duration = Duration::from_millis(1700);
/// How far right each column starts, as a part of the whole.
const COLUMNS: [f32; 5] = [0.0, 0.28, 0.5, 0.75, 1.0];

#[derive(Clone, Copy, PartialEq)]
enum Size {
    Closed,
    Large,
    /// A small circle at the top, and the video plays.
    Small,
}

/// What an update looks like in the window.
pub(super) struct UpdateScreen {
    updater: Updater,
    size: Size,
    /// The sources as they are typed.
    typed: Vec<String>,
    /// When this version showed that it is new, once it has.
    done: Option<Option<Instant>>,
}

impl UpdateScreen {
    pub fn new(updater: Updater, is_updated: bool) -> UpdateScreen {
        UpdateScreen {
            updater,
            size: Size::Closed,
            typed: Vec::new(),
            done: is_updated.then_some(None),
        }
    }

    pub fn updater(&self) -> &Updater {
        &self.updater
    }

    /// Whether it covers the window.
    pub fn is_large(&self) -> bool {
        self.size == Size::Large || self.done.is_some()
    }

    /// Whether there is a small circle.
    pub fn is_small(&self) -> bool {
        self.size == Size::Small
    }

    /// Whether the keys may be for a text.
    pub fn is_list(&self) -> bool {
        self.size == Size::Large && self.updater.state().stage == Stage::Checked
    }

    /// Looks for updates, or shows the one that is being made.
    pub fn open(&mut self) {
        self.done = None;
        let is_busy = matches!(
            self.updater.state().stage,
            Stage::Preparing | Stage::Building(..) | Stage::Built
        );
        if !is_busy {
            self.updater.check();
        }
        self.size = Size::Large;
    }

    /// Tells why the last step did not work.
    pub fn fail(&mut self, message: String) {
        let title = "The update is ready, but does not start";
        self.updater.state().stage = Stage::Failed(Trouble { title, message });
    }

    pub fn make_small(&mut self) {
        self.size = Size::Small;
    }

    /// Goes back to the player. An update that is being made goes on.
    pub fn close(&mut self) {
        let stage = self.updater.state().stage.clone();
        match stage {
            Stage::Preparing | Stage::Building(..) | Stage::Built => self.size = Size::Small,
            Stage::Checking | Stage::Checked | Stage::Failed(_) => {
                self.updater.cancel();
                self.size = Size::Closed;
            }
        }
    }

    /// Draws what covers the window. The buttons of the window come on top.
    pub fn show(&mut self, ui: &mut Ui, window: Rect, has_video: bool, actions: &mut Vec<Action>) {
        // Nothing below it gets the mouse, but the window can be moved.
        let shade = ui.interact(window, Id::unique("update shade"), Sense::click_and_drag());
        if shade.drag_started_by(egui::PointerButton::Primary) {
            actions.push(Action::MoveWindow);
        }
        ui.painter().rect_filled(window, 0.0, SHADE);
        if let Some(start) = &mut self.done {
            let age = start.get_or_insert_with(Instant::now).elapsed();
            let center = ring::center(window, 52.0);
            ring::draw(ui, center, Sign::Done, 1.0);
            ring::words(ui, center, "Updated", &[]);
            match DONE_SHOWN.checked_sub(age) {
                Some(left) => ui.ctx().request_repaint_after(left),
                None => {
                    self.done = None;
                    actions.push(Action::CloseUpdate);
                }
            }
            return;
        }
        let stage = self.updater.state().stage.clone();
        match stage {
            Stage::Checked => self.show_list(ui, window, actions),
            Stage::Checking => {
                let center = ring::center(window, 108.0);
                ring::draw_turning(ui, center);
                let below = ring::words(ui, center, "Looking for new versions", &[]);
                if ring::buttons(ui, pos2(center.x, below + 14.0), &["Cancel"]) == Some(0) {
                    actions.push(Action::CloseUpdate);
                }
            }
            Stage::Preparing | Stage::Building(..) => {
                self.show_building(ui, window, &stage, has_video, actions);
            }
            Stage::Built => {
                let center = ring::center(window, 52.0);
                ring::draw_turning(ui, center);
                ring::words(ui, center, "Starting the new version", &[]);
                actions.push(Action::Restart);
            }
            Stage::Failed(trouble) => self.show_trouble(ui, window, &trouble, actions),
        }
    }

    fn show_building(
        &mut self,
        ui: &Ui,
        window: Rect,
        stage: &Stage,
        has_video: bool,
        actions: &mut Vec<Action>,
    ) {
        let center = ring::center(window, 108.0);
        let below = match stage {
            Stage::Building(done, total) => {
                ring::draw(ui, center, Sign::Part(part(*done, *total)), 1.0);
                let note = if done + 1 == *total {
                    "The last part takes the longest".into()
                } else {
                    format!("Part {} of {total}", (done + 1).min(*total))
                };
                ring::words(ui, center, "Building the new version", &[(&note, GREY)])
            }
            _ => {
                ring::draw_turning(ui, center);
                ring::words(ui, center, "Getting the new version", &[])
            }
        };
        let hide = if has_video { "Keep watching" } else { "Hide" };
        match ring::buttons(ui, pos2(center.x, below + 14.0), &[hide, "Cancel"]) {
            Some(0) => actions.push(Action::KeepWatching),
            Some(_) => self.updater.cancel(),
            None => {}
        }
    }

    fn show_trouble(
        &mut self,
        ui: &mut Ui,
        window: Rect,
        trouble: &Trouble,
        actions: &mut Vec<Action>,
    ) {
        let width = 600f32.min(window.width() - 32.0);
        let message = ui.painter().layout(
            trouble.message.clone(),
            FontId::monospace(13.0),
            WARNING,
            width - 32.0,
        );
        // Long messages scroll.
        let most = (window.height() - 330.0).clamp(40.0, 180.0);
        let height = message.size().y.min(most) + 24.0;
        let center = ring::trouble(ui, window, 52.0 + 10.0 + height + 14.0 + 40.0 + EDGE);
        let note = "Nothing was replaced. The player works as before.";
        let below = ring::words(ui, center, trouble.title, &[(note, GREY)]) + 10.0;
        let place = pos2(center.x - width / 2.0, below);
        let place = Rect::from_min_size(place, vec2(width, height));
        ui.painter().rect_filled(place, 10.0, BACK);
        let inside = place.shrink2(vec2(16.0, 12.0));
        let mut content = ui.new_child(egui::UiBuilder::new().max_rect(inside));
        egui::ScrollArea::vertical()
            .id_salt("update message")
            .auto_shrink(false)
            .min_scrolled_height(0.0)
            .show(&mut content, |ui| {
                let (place, _) = ui.allocate_exact_size(message.size(), Sense::hover());
                ui.painter().galley(place.min, message, WARNING);
            });
        let rows = self.updater.state().rows.clone();
        let is_lost = rows.iter().any(|row| matches!(row.latest, Some(Err(_))));
        let again = if is_lost {
            "Try again"
        } else {
            "Back to the list"
        };
        let labels = [again, "Copy message"];
        match ring::buttons(ui, pos2(center.x, place.bottom() + 14.0), &labels) {
            Some(0) => self.updater.check(),
            Some(_) => actions.push(Action::Copy(trouble.message.clone())),
            None => {}
        }
    }

    fn show_list(&mut self, ui: &mut Ui, window: Rect, actions: &mut Vec<Action>) {
        let mut rows: Vec<(usize, Row)> = self
            .updater
            .state()
            .rows
            .iter()
            .cloned()
            .enumerate()
            .collect();
        if self.typed.len() != rows.len() {
            self.typed = rows.iter().map(|(_, row)| row.source.clone()).collect();
        }
        let count = rows.iter().filter(|(_, row)| row.is_fresh()).count();
        let is_known = rows
            .iter()
            .all(|(_, row)| matches!(row.latest, Some(Ok(_))));
        // What would change comes first. A row that is being changed stays.
        let is_typing = ui.memory(|memory| memory.focused().is_some());
        let order = Id::unique("update order");
        let kept = ui.data(|data| data.get_temp::<Vec<usize>>(order));
        match kept.filter(|kept| is_typing && kept.len() == rows.len()) {
            Some(kept) => rows.sort_by_key(|(index, _)| kept.iter().position(|it| it == index)),
            None => {
                rows.sort_by_key(|(_, row)| !row.is_fresh() && matches!(row.latest, Some(Ok(_))));
                let now: Vec<usize> = rows.iter().map(|(index, _)| *index).collect();
                ui.data_mut(|data| data.insert_temp(order, now));
            }
        }

        const TOP: f32 = 48.0 + 24.0;
        const BOTTOM: f32 = 68.0;
        // In a small window it fills all below the window buttons.
        const ABOVE: f32 = 48.0;
        let most = (window.height() - 112.0)
            .max(240.0)
            .min(window.height() - ABOVE - EDGE);
        let size = vec2(
            720f32.min(window.width() - 2.0 * EDGE),
            (TOP + ROW * rows.len() as f32 + 8.0 + BOTTOM).min(most),
        );
        let place = Rect::from_center_size(window.center(), size);
        let down = (window.top() + ABOVE - place.top()).max(0.0);
        let place = place.translate(vec2(0.0, down));
        ui.interact(place, Id::unique("update list"), Sense::click());
        ui.painter().rect_filled(place, 16.0, BACK);
        let headline = match count {
            0 if is_known => "Everything is up to date".into(),
            0 => "Updates".into(),
            1 => "1 update".into(),
            count => format!("{count} updates"),
        };
        let title = ring::strong(ui, &headline, 20.0);
        let start = place.min + vec2(24.0, 27.0 - title.size().y / 2.0);
        ui.painter().galley(start, title, Color32::WHITE);
        if cross_button(ui, place.right_top() + vec2(-30.0, 27.0)) {
            actions.push(Action::CloseUpdate);
        }

        let inside = place.shrink2(vec2(24.0, 0.0));
        let field = |line: Rect, column: usize| {
            let x = |part: f32| line.left() + part * line.width();
            let range = x(COLUMNS[column])..=x(COLUMNS[column + 1]) - 16.0;
            Rect::from_x_y_ranges(range, line.y_range())
        };
        let head = Rect::from_min_size(inside.min + vec2(0.0, 48.0), vec2(inside.width(), 20.0));
        for (column, name) in ["Tracer", "Source", "In use", "Update gets"]
            .into_iter()
            .enumerate()
        {
            write(
                ui,
                field(head, column),
                name,
                FontId::proportional(13.0),
                GREY,
            );
        }
        let list = Rect::from_min_max(
            pos2(inside.left(), place.top() + TOP),
            pos2(inside.right() + 14.0, place.bottom() - BOTTOM),
        );
        let mut content = ui.new_child(egui::UiBuilder::new().max_rect(list));
        content.spacing_mut().item_spacing = Vec2::ZERO;
        content.spacing_mut().scroll.dormant_handle_opacity = 0.4;
        let mut changed = None;
        egui::ScrollArea::vertical()
            .id_salt("update rows")
            .auto_shrink(false)
            .min_scrolled_height(0.0)
            .show(&mut content, |ui| {
                for (index, row) in &rows {
                    let size = vec2(inside.width(), ROW);
                    let (line, _) = ui.allocate_exact_size(size, Sense::hover());
                    let color = if row.is_fresh() {
                        Color32::WHITE
                    } else {
                        FAINT
                    };
                    let mono = FontId::monospace(13.0);
                    let name = FontId::proportional(14.0);
                    write(ui, field(line, 0), &row.name, name, color);
                    let typed = &mut self.typed[*index];
                    if source_field(ui, field(line, 1), &row.name, typed, color) {
                        changed = Some(*index);
                    }
                    let used = row.used.to_string();
                    write(ui, field(line, 2), &used, mono.clone(), color);
                    let (gets, color) = match &row.latest {
                        None => ("…".into(), color),
                        Some(Err(_)) => ("not found".into(), WARNING),
                        Some(Ok(latest)) if row.is_fresh() => (latest.version.to_string(), color),
                        Some(Ok(_)) => ("same".into(), color),
                    };
                    let place = field(line, 3);
                    write(ui, place, &gets, mono, color);
                    if let Some(Err(why)) = &row.latest
                        && ui.rect_contains_pointer(place)
                    {
                        let why = why.lines().next().unwrap_or_default();
                        hint(ui, place.center() - vec2(0.0, 26.0), why, None);
                    }
                }
            });
        if let Some(index) = changed {
            self.updater.set_source(index, &self.typed[index]);
            self.typed[index] = self.updater.state().rows[index].source.clone();
        }

        let bottom = place.bottom() - BOTTOM / 2.0 - 2.0;
        let can_update = count > 0 && is_known;
        let mut end = inside.right();
        if can_update {
            // As wide as the button turns out to be.
            let start = pos2(end - 82.0, bottom - 20.0);
            let (button, is_clicked) = word_button(ui, start, "Update", true);
            end = button.left() - 12.0;
            if is_clicked {
                self.updater.build();
            }
        }
        let is_wrong = |(_, row): &(usize, Row)| matches!(row.latest, Some(Err(_)));
        let note = if rows.iter().any(is_wrong) {
            "Something was not found. Change its source to update."
        } else {
            "A source can be a branch, a commit or a folder on this computer."
        };
        let line = pos2(inside.left(), bottom - 12.0);
        let line = Rect::from_min_max(line, pos2(end, bottom + 12.0));
        write(ui, line, note, FontId::proportional(13.0), GREY);
    }

    /// Draws the small circle. `right` is the middle of its right end.
    pub fn show_small(&mut self, ui: &Ui, right: Pos2, actions: &mut Vec<Action>) {
        let center = right - vec2(20.0, 0.0);
        let place = Rect::from_center_size(center, Vec2::splat(36.0));
        let response = ui.interact(place, Id::unique("small update"), Sense::click());
        if response.hovered() {
            ui.painter().circle_filled(center, 17.0, HOVER);
        }
        // So that it can be seen on a bright picture.
        ring::track(ui, center, 10.0, 5.0, Color32::from_black_alpha(110));
        let stage = self.updater.state().stage.clone();
        let line = |points: &[Vec2]| {
            let points = points.iter().map(|&by| center + by).collect();
            let stroke = Stroke::new(2.0, Color32::WHITE);
            ui.painter().add(egui::Shape::line(points, stroke));
        };
        let label = match &stage {
            Stage::Failed(trouble) => {
                ring::track(ui, center, 10.0, 3.0, WARNING);
                line(&[vec2(0.0, -5.0), vec2(0.0, 1.0)]);
                line(&[vec2(0.0, 3.0), vec2(0.0, 5.0)]);
                trouble.title.to_owned()
            }
            Stage::Built => {
                ring::arc(ui, center, 10.0, 3.0, 1.0);
                line(&[vec2(-4.5, 0.5), vec2(-1.5, 3.5), vec2(4.5, -3.0)]);
                "Restart to use the new version".into()
            }
            stage => {
                let part = match stage {
                    Stage::Building(done, total) => part(*done, *total),
                    _ => 0.0,
                };
                ring::track(ui, center, 10.0, 3.0, Color32::from_white_alpha(71));
                ring::arc(ui, center, 10.0, 3.0, part);
                format!("Building the new version, {}%", (part * 100.0).floor())
            }
        };
        if response.hovered() {
            // It may not leave the window on the right.
            let width = layout_line(ui, &label, 13.0, Color32::WHITE, f32::INFINITY);
            let half = width.size().x / 2.0 + 10.0;
            let x = center.x.min(ui.max_rect().right() - EDGE - half);
            hint(ui, pos2(x, center.y + 34.0), &label, None);
        }
        if response.clicked() {
            actions.push(Action::ShowUpdate);
        }
    }
}

fn part(done: usize, total: usize) -> f32 {
    done as f32 / total.max(1) as f32
}

fn cross_button(ui: &Ui, center: Pos2) -> bool {
    let place = Rect::from_center_size(center, Vec2::splat(36.0));
    let response = ui.interact(place, Id::unique("close update"), Sense::click());
    if response.hovered() {
        ui.painter().circle_filled(center, 18.0, HOVER);
    }
    let stroke = Stroke::new(2.0, Color32::WHITE);
    for by in [vec2(5.5, 5.5), vec2(5.5, -5.5)] {
        ui.painter()
            .line_segment([center - by, center + by], stroke);
    }
    response.clicked()
}

/// Words in the middle of a line, which are cut if they are too long.
fn write(ui: &Ui, place: Rect, words: &str, font: FontId, color: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(words.into(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(place.width());
    let words = ui.fonts_mut(|fonts| fonts.layout_job(job));
    let start = place.left_center() - vec2(0.0, words.size().y / 2.0);
    ui.painter().galley(start, words, color);
}

/// Returns whether the text was changed, and is complete.
fn source_field(ui: &mut Ui, place: Rect, name: &str, text: &mut String, color: Color32) -> bool {
    let id = Id::unique(("source", name));
    let back = place.shrink2(vec2(0.0, 2.0)).expand2(vec2(8.0, 0.0));
    let is_active = ui.memory(|memory| memory.has_focus(id));
    if is_active || ui.rect_contains_pointer(back) {
        ui.painter().rect_filled(back, 6.0, HOVER);
    }
    let edit = egui::TextEdit::singleline(text)
        .id(id)
        .font(FontId::monospace(13.0))
        .text_color(if is_active { Color32::WHITE } else { color })
        .frame(egui::Frame::NONE)
        .margin(egui::Margin::ZERO)
        .align(egui::Align2::LEFT_CENTER);
    let response = ui.put(place, edit);
    response.lost_focus()
}
