//! The circle in the middle of the window. It opens files on the start screen,
//! turns while something is going on, and fills while an update is built.

use std::f32::consts::{FRAC_PI_2, TAU};

use egui::epaint::{PathShape, PathStroke};
use egui::{Align2, Color32, FontId, Pos2, Rect, Shape, Stroke, Ui, Vec2, pos2, vec2};

use super::controls::{PLAYED, PLAYED_END, WARNING, layout_line, rounded_triangle, word_button};

pub(super) const RADIUS: f32 = 60.0;
const WIDTH: f32 = 7.0;
/// From the center to the first line of words.
const WORDS: f32 = RADIUS + 30.0;
pub(super) const GREY: Color32 = Color32::from_gray(0xb3);

/// What is inside of the circle.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Sign {
    Play,
    /// Something can be dropped.
    Drop,
    Done,
    Trouble,
    /// How much is done, from 0 to 1.
    Part(f32),
}

/// From red to pink, across a circle around `center`.
fn color_at(place: Pos2, center: Pos2, radius: f32) -> Color32 {
    // From the top right to the bottom left.
    let way = vec2(-0.8, 0.6);
    let part = ((place - center).dot(way) / radius + 1.0) / 2.0;
    let part = ((part - 0.4) / 0.6).clamp(0.0, 1.0);
    PLAYED.lerp_to_gamma(PLAYED_END, part)
}

/// Draws a part of a circle that starts at the top.
pub(super) fn arc(ui: &Ui, center: Pos2, radius: f32, width: f32, part: f32) {
    let part = part.clamp(0.0, 1.0);
    if part <= 0.0 {
        return;
    }
    let steps = (96.0 * part).ceil().max(2.0) as usize;
    let point = |step: usize| {
        let angle = TAU * part * step as f32 / steps as f32 - FRAC_PI_2;
        center + radius * Vec2::angled(angle)
    };
    let is_whole = part >= 1.0;
    let points: Vec<Pos2> = (0..steps + usize::from(!is_whole)).map(point).collect();
    if !is_whole {
        for end in [points[0], points[points.len() - 1]] {
            let color = color_at(end, center, radius);
            ui.painter().circle_filled(end, width / 2.0, color);
        }
    }
    ui.painter().add(PathShape {
        points,
        closed: is_whole,
        fill: Color32::TRANSPARENT,
        stroke: PathStroke::new_uv(width, move |_, place| color_at(place, center, radius)),
    });
}

/// Draws a whole circle in one color, exactly where [`arc`] draws.
pub(super) fn track(ui: &Ui, center: Pos2, radius: f32, width: f32, color: Color32) {
    let steps = 96;
    let point = |step: usize| {
        let angle = TAU * step as f32 / steps as f32;
        center + radius * Vec2::angled(angle)
    };
    let points = (0..steps).map(point).collect();
    ui.painter()
        .add(Shape::closed_line(points, Stroke::new(width, color)));
}

/// Turns until it is no longer drawn.
pub(super) fn draw_turning(ui: &Ui, center: Pos2) {
    let start = ui.input(|input| input.time) as f32 * 5.0 % TAU;
    let steps = 72;
    let point = |step: usize| {
        let angle = start + TAU * 0.7 * step as f32 / steps as f32;
        center + RADIUS * Vec2::angled(angle)
    };
    let points: Vec<Pos2> = (0..=steps).map(point).collect();
    for end in [points[0], points[steps]] {
        ui.painter().circle_filled(end, WIDTH / 2.0, Color32::WHITE);
    }
    let stroke = Stroke::new(WIDTH, Color32::WHITE);
    ui.painter().add(Shape::line(points, stroke));
    ui.ctx().request_repaint();
}

/// Draws the circle with something in it. `scale` is 1 unless it swells.
pub(super) fn draw(ui: &Ui, center: Pos2, sign: Sign, scale: f32) {
    let radius = RADIUS * scale;
    let width = WIDTH * scale;
    match sign {
        Sign::Trouble => {
            track(ui, center, radius, width, WARNING);
        }
        Sign::Part(part) => {
            track(ui, center, radius, width, Color32::from_white_alpha(51));
            arc(ui, center, radius, width, part);
        }
        _ => arc(ui, center, radius, width, 1.0),
    }
    let at = |x: f32, y: f32| center + vec2(x, y) * scale;
    let line = |points: Vec<Pos2>, width: f32| {
        for end in [points[0], points[points.len() - 1]] {
            ui.painter().circle_filled(end, width / 2.0, Color32::WHITE);
        }
        let stroke = Stroke::new(width, Color32::WHITE);
        ui.painter().add(Shape::line(points, stroke));
    };
    match sign {
        Sign::Play => {
            let points = rounded_triangle(center, 0.82 * radius);
            let shape = Shape::convex_polygon(points, Color32::WHITE, Stroke::NONE);
            ui.painter().add(shape);
        }
        Sign::Drop => {
            line(vec![at(0.0, -26.0), at(0.0, 24.0)], width);
            let head = vec![at(-20.0, 4.0), at(0.0, 24.0), at(20.0, 4.0)];
            line(head, width);
            ui.painter()
                .circle_filled(at(0.0, 24.0), width / 2.0, Color32::WHITE);
        }
        Sign::Done => {
            let points = vec![at(-23.0, 2.0), at(-7.0, 18.0), at(24.0, -16.0)];
            ui.painter()
                .circle_filled(points[1], width / 2.0, Color32::WHITE);
            line(points, width);
        }
        Sign::Trouble => {
            line(vec![at(0.0, -26.0), at(0.0, 6.0)], width);
            ui.painter()
                .circle_filled(at(0.0, 24.0), width * 0.6, Color32::WHITE);
        }
        Sign::Part(part) => {
            let label = format!("{}%", (part * 100.0).floor());
            let label = strong(ui, &label, 32.0);
            let start = center - label.mesh_bounds.center().to_vec2();
            ui.painter().galley(start, label, Color32::WHITE);
        }
    }
}

/// Words in medium weight.
pub(super) fn strong(ui: &Ui, words: &str, size: f32) -> std::sync::Arc<egui::Galley> {
    let format = egui::TextFormat {
        font_id: FontId::proportional(size),
        color: Color32::WHITE,
        coords: egui::epaint::text::VariationCoords::new([(b"wght", 500.0)]),
        ..Default::default()
    };
    let mut job = egui::text::LayoutJob::default();
    job.append(words, 0.0, format);
    ui.fonts_mut(|fonts| fonts.layout_job(job))
}

/// Writes what the circle is about below it, with a line for each note. Returns
/// where more can follow.
pub(super) fn words(ui: &Ui, center: Pos2, title: &str, notes: &[(&str, Color32)]) -> f32 {
    let window = ui.max_rect();
    let title = strong(ui, title, 20.0);
    let top = center.y + WORDS;
    let place = pos2(center.x - title.size().x / 2.0, top);
    let mut bottom = top + title.size().y + 6.0;
    ui.painter().galley(place, title, Color32::WHITE);
    for (note, color) in notes {
        let line = layout_line(ui, note, 14.0, *color, window.width() - 32.0);
        let place = Align2::CENTER_TOP.anchor_size(pos2(center.x, bottom), line.size());
        bottom = place.bottom() + 6.0;
        ui.painter().galley(place.min, line, *color);
    }
    bottom.max(top + 52.0)
}

/// Buttons side by side, below `top`. Returns which one was clicked.
pub(super) fn buttons(ui: &Ui, top: Pos2, labels: &[&str]) -> Option<usize> {
    let width = |label: &&str| {
        let label = layout_line(ui, label, 15.0, Color32::WHITE, f32::INFINITY);
        label.size().x + 36.0
    };
    let whole = labels.iter().map(width).sum::<f32>() + 10.0 * (labels.len() - 1) as f32;
    let mut start = top - vec2(whole / 2.0, 0.0);
    let mut clicked = None;
    for (index, label) in labels.iter().enumerate() {
        let (place, is_clicked) = word_button(ui, start, label, false);
        start.x = place.right() + 10.0;
        if is_clicked {
            clicked = Some(index);
        }
    }
    clicked
}

/// Where the circle is in a window. It moves up if there is little room.
pub(super) fn center(window: Rect, below: f32) -> Pos2 {
    let lowest = window.bottom() - WORDS - below;
    let center = window.center();
    pos2(
        center.x,
        center.y.min(lowest).max(window.top() + RADIUS + 12.0),
    )
}

/// Draws the circle of something that went wrong, and returns its center. In a
/// window too small for it only the words stay, in the middle of what is left.
pub(super) fn trouble(ui: &Ui, window: Rect, below: f32) -> Pos2 {
    let center = center(window, below);
    let lowest = window.bottom() - WORDS - below;
    if center.y <= lowest {
        draw(ui, center, Sign::Trouble, 1.0);
        return center;
    }
    let free = (window.height() - below).max(0.0);
    pos2(center.x, window.top() + (free / 2.0).max(48.0) - WORDS)
}
