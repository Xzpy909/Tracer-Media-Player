//! The panel that tells what the tracers do, how fast they are and what they
//! cannot do.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::epaint::text::VariationCoords;
use egui::{Color32, FontId, Galley, Id, Pos2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};

use super::controls::{
    Action, DARK, EDGE, HOVER, SOUND, SUBTITLES, VIDEO, View, WARNING, clock, draw_arrows,
    draw_update,
};
use crate::gaps::{Gap, GapKind, commit};
use crate::media::{
    Color, Picture, SampleFormat, Stream, StreamKind, VideoFormat, obstacle, profile, sample_format,
};
use crate::player::{Decoded, Measures, Player, Ready, Step};

const BACK: Color32 = Color32::from_rgba_premultiplied(14, 14, 14, 242);
const WHITE: Color32 = Color32::WHITE;
const GREY: Color32 = Color32::from_gray(0xb3);
/// Behind the graphs.
const AREA: Color32 = Color32::from_rgba_premultiplied(15, 15, 15, 15);
/// Behind the gaps, and the empty part of a gauge.
const RAISED: Color32 = Color32::from_rgba_premultiplied(22, 22, 22, 22);
const BUTTON: Color32 = Color32::from_rgba_premultiplied(34, 34, 34, 34);

const WIDTH: f32 = 440.0;
const SMALL_WIDTH: f32 = 264.0;
/// Room below the panel for the controls.
const BELOW: f32 = 96.0;
const PADDING: f32 = 18.0;
/// Room next to a graph for the limit.
const BESIDE: f32 = 70.0;
/// How many pictures the graphs show.
const SHOWN: usize = 120;
/// Numbers that change more often than this cannot be read.
const REFRESH: Duration = Duration::from_millis(500);

/// What the panel shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Now,
    Timing,
    Tracks,
    Gaps,
}

/// What stays the same between two frames.
#[derive(Default)]
pub struct Inspector {
    tab: Tab,
    is_small: bool,
    facts: Option<Facts>,
}

/// What is known about the player at a moment.
struct Facts {
    taken: Instant,
    measures: Measures,
    ready: Ready,
    dropped: u64,
}

impl Facts {
    fn new(player: &Player) -> Facts {
        Facts {
            taken: Instant::now(),
            measures: player.measures(),
            ready: player.ready(),
            dropped: player.dropped(),
        }
    }

    /// The last pictures, for the graphs.
    fn pictures(&self) -> Vec<Decoded> {
        let pictures = &self.measures.pictures;
        let skipped = pictures.len().saturating_sub(SHOWN);
        pictures.iter().skip(skipped).copied().collect()
    }

    /// The time there is for a picture, in milliseconds.
    fn limit(&self) -> f32 {
        self.measures.limit() as f32 / 1e6
    }
}

/// How decoding goes.
struct Verdict {
    words: &'static str,
    is_good: bool,
    /// How many times as fast as needed.
    speed: Option<f32>,
}

impl Verdict {
    fn new(player: &Player, average: Option<f32>, limit: f32) -> Verdict {
        let mut streams = player.streams().iter();
        let has_video = streams.any(|stream| stream.kind == StreamKind::Video);
        let (words, is_good) = match average {
            _ if !has_video => ("Only sound", true),
            _ if player.missing_video().is_some() => ("The video cannot be decoded", false),
            None => ("Nothing decoded yet", true),
            Some(average) if average <= limit => ("Decoding keeps up", true),
            Some(_) => ("Decoding is too slow", false),
        };
        Verdict {
            words,
            is_good,
            speed: average.map(|average| limit / average.max(1e-3)),
        }
    }

    fn color(&self) -> Color32 {
        if self.is_good { WHITE } else { WARNING }
    }
}

/// The look of some words.
#[derive(Debug, Clone, Copy)]
struct Style {
    size: f32,
    color: Color32,
    is_mono: bool,
    is_strong: bool,
}

const fn words(size: f32, color: Color32) -> Style {
    Style {
        size,
        color,
        is_mono: false,
        is_strong: false,
    }
}

const fn strong(size: f32, color: Color32) -> Style {
    Style {
        is_strong: true,
        ..words(size, color)
    }
}

/// For values, whose digits all have the same width.
const fn value(size: f32, color: Color32) -> Style {
    Style {
        is_mono: true,
        ..words(size, color)
    }
}

const LABEL: Style = words(13.0, GREY);
const PLAIN: Style = words(13.0, WHITE);
const VALUE: Style = value(13.0, WHITE);
const HEAD: Style = words(12.0, GREY);

/// Puts words in several styles on one line, or on more if `wraps`.
fn layout(ui: &Ui, parts: &[(&str, Style)], width: f32, wraps: bool) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::default();
    for (part, style) in parts {
        let font_id = if style.is_mono {
            FontId::monospace(style.size)
        } else {
            FontId::proportional(style.size)
        };
        let weight = if style.is_strong { 500.0 } else { 400.0 };
        let format = egui::TextFormat {
            font_id,
            color: style.color,
            coords: VariationCoords::new([(b"wght", weight)]),
            ..Default::default()
        };
        job.append(part, 0.0, format);
    }
    let width = width.max(0.0);
    job.wrap = if wraps {
        egui::text::TextWrapping::wrap_at_width(width)
    } else {
        egui::text::TextWrapping::truncate_at_width(width)
    };
    ui.fonts_mut(|fonts| fonts.layout_job(job))
}

/// Where a line of words starts, so that letters of all fonts stand on the same
/// height when they are in the middle of `place`.
fn top_of(galley: &Galley, place: Rect, size: f32) -> f32 {
    let row = galley.rows.first();
    let baseline = row.and_then(|row| Some(row.pos.y + row.glyphs.first()?.pos.y));
    let baseline = baseline.unwrap_or(galley.size().y / 2.0);
    place.center().y + size * 0.36 - baseline
}

/// Writes in the middle of the height of `place`, at its left end.
fn left(ui: &Ui, place: Rect, words: &str, style: Style) -> f32 {
    let galley = layout(ui, &[(words, style)], place.width(), false);
    let start = pos2(place.left(), top_of(&galley, place, style.size));
    let width = galley.size().x;
    ui.painter().galley(start, galley, style.color);
    width
}

/// The same at its right end.
fn right(ui: &Ui, place: Rect, words: &str, style: Style) -> f32 {
    let galley = layout(ui, &[(words, style)], place.width(), false);
    let x = place.right() - galley.size().x;
    let start = pos2(x, top_of(&galley, place, style.size));
    let width = galley.size().x;
    ui.painter().galley(start, galley, style.color);
    width
}

/// The next free line.
fn line(ui: &mut Ui, height: f32) -> Rect {
    let size = vec2(ui.available_width(), height);
    ui.allocate_exact_size(size, Sense::hover()).0
}

fn paragraph(ui: &mut Ui, words: &str, style: Style) {
    let galley = layout(ui, &[(words, style)], ui.available_width(), true);
    let place = line(ui, galley.size().y);
    ui.painter().galley(place.min, galley, style.color);
}

fn heading(ui: &mut Ui, words: &str, note: &str) {
    let place = line(ui, 24.0);
    left(ui, place, words, strong(14.0, WHITE));
    right(ui, place, note, HEAD);
}

/// A name at the left end and its value at the right one.
fn pair(ui: &Ui, place: Rect, name: &str, value: &str, color: Color32) {
    let taken = right(ui, place, value, Style { color, ..VALUE });
    let place = place.with_max_x(place.right() - taken - 8.0);
    left(ui, place, name, LABEL);
}

/// A name, and its value where the second column of the tables starts.
fn fact(ui: &mut Ui, name: &str, value: &str) {
    let place = line(ui, 22.0);
    let middle = place.left() + place.width() * 0.24;
    left(ui, place.with_max_x(middle - 4.0), name, LABEL);
    left(ui, place.with_min_x(middle), value, VALUE);
}

/// How much is ready of what should be.
fn gauge(ui: &Ui, place: Rect, name: &str, value: &str, part: f32) {
    pair(ui, place.with_max_y(place.top() + 20.0), name, value, WHITE);
    let bar = Rect::from_min_size(
        pos2(place.left(), place.top() + 22.0),
        vec2(place.width(), 4.0),
    );
    ui.painter().rect_filled(bar, 2.0, BUTTON);
    let part = part.clamp(0.0, 1.0);
    if part > 0.0 {
        let full = bar.with_max_x(bar.left() + (bar.width() * part).max(4.0));
        ui.painter().rect_filled(full, 2.0, WHITE);
    }
}

/// One field of a table.
struct Cell {
    parts: Vec<(String, Style)>,
    is_right: bool,
    /// A sign before the words, or only room for one.
    mark: Option<Color32>,
}

fn cell(words: impl Into<String>, style: Style) -> Cell {
    Cell {
        parts: vec![(words.into(), style)],
        is_right: false,
        mark: None,
    }
}

impl Cell {
    fn right(mut self) -> Cell {
        self.is_right = true;
        self
    }

    fn mark(mut self, color: Color32) -> Cell {
        self.mark = Some(color);
        self
    }
}

/// The name of a tracer with the commit it is from.
fn tracer_cell(tracer: Option<&'static str>) -> Cell {
    let Some(tracer) = tracer else {
        return cell("none needed", words(13.0, GREY));
    };
    let mut cell = cell(tracer, PLAIN);
    let commit = format!(" {}", commit(tracer));
    cell.parts.push((commit, value(12.0, GREY)));
    cell
}

/// Draws rows whose fields are as wide as `widths`, which are parts of the
/// whole.
fn table<const N: usize>(ui: &mut Ui, widths: [f32; N], rows: Vec<[Cell; N]>) {
    for row in rows {
        let place = line(ui, 26.0);
        let mut start = place.left();
        for (cell, width) in row.into_iter().zip(widths) {
            let end = start + width * place.width();
            let mut field = Rect::from_x_y_ranges(start..=end, place.y_range());
            start = end;
            if let Some(color) = cell.mark {
                let sign =
                    Rect::from_center_size(field.left_center() + vec2(4.0, 0.0), Vec2::splat(8.0));
                ui.painter().rect_filled(sign, 2.0, color);
                field.min.x += 16.0;
            }
            if !cell.is_right {
                field.max.x -= 6.0;
            }
            let parts: Vec<(&str, Style)> = cell
                .parts
                .iter()
                .map(|(words, style)| (words.as_str(), *style))
                .collect();
            let galley = layout(ui, &parts, field.width(), false);
            let size = galley.size();
            let x = if cell.is_right {
                field.right() - size.x
            } else {
                field.left()
            };
            let start = pos2(x, top_of(&galley, field, PLAIN.size));
            ui.painter().galley(start, galley, WHITE);
        }
    }
}

fn head<const N: usize>(names: [&str; N], first_right: usize) -> [Cell; N] {
    let mut index = 0;
    names.map(|name| {
        index += 1;
        let cell = cell(name, HEAD);
        if index > first_right {
            cell.right()
        } else {
            cell
        }
    })
}

/// A button with words on it. Returns whether it was clicked.
fn chip(ui: &Ui, min: Pos2, label: &str, id: Id, height: f32, is_on: bool) -> (Rect, bool) {
    let color = if is_on { DARK } else { WHITE };
    let galley = layout(ui, &[(label, strong(14.0, color))], f32::INFINITY, false);
    let place = Rect::from_min_size(min, vec2(galley.size().x + 24.0, height));
    let response = ui.interact(place, id, Sense::click());
    let radius = height / 4.0;
    let fill = if is_on { WHITE } else { BUTTON };
    ui.painter().rect_filled(place, radius, fill);
    if response.hovered() && !is_on {
        ui.painter().rect_filled(place, radius, HOVER);
    }
    ui.painter()
        .galley(place.center() - galley.size() / 2.0, galley, color);
    (place, response.clicked())
}

fn sign_button(ui: &Ui, center: Pos2, name: &str, shapes: Vec<egui::Shape>) -> bool {
    let place = Rect::from_center_size(center, Vec2::splat(36.0));
    let id = Id::unique(("inspector", name));
    let response = ui.interact(place, id, Sense::click());
    if response.hovered() {
        ui.painter().circle_filled(center, 18.0, HOVER);
    }
    ui.painter().extend(shapes);
    response.clicked()
}

fn draw_cross(center: Pos2) -> Vec<egui::Shape> {
    let stroke = Stroke::new(2.0, WHITE);
    let stick = |by: Vec2| egui::Shape::line_segment([center - by, center + by], stroke);
    vec![stick(vec2(5.5, 5.5)), stick(vec2(5.5, -5.5))]
}

impl Inspector {
    /// Forgets the numbers of the last file, but not what was chosen.
    pub(super) fn start_again(&mut self) {
        self.facts = None;
    }

    /// Draws the panel, which starts `top` below the edge of the window.
    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        window: Rect,
        top: f32,
        player: &Player,
        view: &View,
        actions: &mut Vec<Action>,
    ) {
        let is_fresh = |facts: &&Facts| player.is_playing() && facts.taken.elapsed() < REFRESH;
        if self.facts.as_ref().filter(is_fresh).is_none() {
            self.facts = Some(Facts::new(player));
        }
        // The threads go on for a while when playing stops.
        ui.ctx().request_repaint_after(REFRESH);
        let corner = window.min + vec2(EDGE, top);
        if self.is_small {
            self.show_small(ui, corner, player, actions);
        } else {
            let width = WIDTH.min(window.width() - 2.0 * EDGE);
            let bottom = (window.bottom() - BELOW).max(corner.y + 120.0);
            let place = Rect::from_min_max(corner, pos2(corner.x + width, bottom));
            self.show_large(ui, place, player, view, actions);
        }
    }

    /// The buttons at the right end of the panel. `center` is that of the last.
    fn window_buttons(&mut self, ui: &Ui, center: Pos2, actions: &mut Vec<Action>) {
        let resize = center - vec2(36.0, 0.0);
        let arrows = draw_arrows(resize, !self.is_small, 0.75);
        if sign_button(ui, resize, "size", arrows) {
            self.is_small = !self.is_small;
        }
        if !self.is_small {
            let update = resize - vec2(36.0, 0.0);
            if sign_button(ui, update, "update", draw_update(update, 0.9)) {
                actions.push(Action::ShowUpdate);
            }
        }
        if sign_button(ui, center, "close", draw_cross(center)) {
            actions.push(Action::TogglePanel);
        }
    }

    /// Only what matters most, so that the picture can be seen.
    fn show_small(
        &mut self,
        ui: &mut Ui,
        corner: Pos2,
        player: &Player,
        actions: &mut Vec<Action>,
    ) {
        let place = Rect::from_min_size(corner, vec2(SMALL_WIDTH, 162.0));
        ui.interact(place, Id::unique("panel area"), Sense::click());
        ui.painter().rect_filled(place, 16.0, BACK);
        self.window_buttons(ui, place.right_top() + vec2(-26.0, 26.0), actions);
        let Some(facts) = &self.facts else { return };
        let pictures = facts.pictures();
        let average = average(&pictures);
        let verdict = Verdict::new(player, average, facts.limit());
        let inside = place.shrink2(vec2(14.0, 8.0));
        let title = Rect::from_min_size(inside.min, vec2(inside.width() - 72.0, 36.0));
        left(ui, title, verdict.words, strong(15.0, verdict.color()));
        let mut content =
            ui.new_child(egui::UiBuilder::new().max_rect(inside.with_min_y(title.bottom() + 4.0)));
        let ui = &mut content;
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        time_graph(ui, &pictures, facts.limit(), 44.0);
        ui.add_space(4.0);
        let average = average.map_or("none".into(), |average| format!("{average:.1} ms"));
        let place = line(ui, 24.0);
        pair(ui, place, "Decoding", &average, WHITE);
        let color = trouble_if(facts.dropped > 0);
        let place = line(ui, 24.0);
        pair(ui, place, "Dropped", &facts.dropped.to_string(), color);
    }

    fn show_large(
        &mut self,
        ui: &mut Ui,
        place: Rect,
        player: &Player,
        view: &View,
        actions: &mut Vec<Action>,
    ) {
        ui.interact(place, Id::unique("panel area"), Sense::click());
        ui.painter().rect_filled(place, 16.0, BACK);
        let gaps = player.gaps();
        let gaps = gaps.list();
        let mut start = place.min + vec2(PADDING, 12.0);
        for (tab, name) in [
            (Tab::Now, "Now".to_owned()),
            (Tab::Timing, "Timing".into()),
            (Tab::Tracks, "Tracks".into()),
            (
                Tab::Gaps,
                match gaps.len() {
                    0 => "Gaps".into(),
                    count => format!("Gaps {count}"),
                },
            ),
        ] {
            let id = Id::unique(("inspector tab", tab as usize));
            let (chip, is_clicked) = chip(ui, start, &name, id, 32.0, self.tab == tab);
            if is_clicked {
                self.tab = tab;
            }
            start.x = chip.right() + 6.0;
        }
        self.window_buttons(ui, place.right_top() + vec2(-28.0, 28.0), actions);
        let mut inside = Rect::from_min_max(
            place.min + vec2(PADDING, 58.0),
            place.max - vec2(PADDING, 0.0),
        );
        if self.tab == Tab::Gaps && !gaps.is_empty() {
            inside.max.y -= 60.0;
            report_buttons(ui, place, player, actions);
        }
        let Some(facts) = &self.facts else { return };
        // The scroll bar goes into the margin.
        inside.max.x += PADDING - 4.0;
        let tab = self.tab;
        let mut content = ui.new_child(egui::UiBuilder::new().max_rect(inside));
        // Otherwise nothing tells that there is more below.
        content.spacing_mut().scroll.dormant_handle_opacity = 0.4;
        egui::ScrollArea::vertical()
            .id_salt(("inspector", tab as usize))
            .auto_shrink(false)
            .show(&mut content, |ui| {
                ui.set_max_width(inside.width() - PADDING + 4.0);
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                match tab {
                    Tab::Now => show_now(ui, player, facts),
                    Tab::Timing => show_timing(ui, facts, view),
                    Tab::Tracks => show_tracks(ui, player, facts, view),
                    Tab::Gaps => show_gaps(ui, gaps, actions),
                }
                ui.add_space(12.0);
            });
    }
}

fn trouble_if(is_bad: bool) -> Color32 {
    if is_bad { WARNING } else { WHITE }
}

fn average(pictures: &[Decoded]) -> Option<f32> {
    let sum: f32 = pictures.iter().map(|picture| picture.millis).sum();
    (!pictures.is_empty()).then_some(sum / pictures.len() as f32)
}

/// The stream of a kind that is played, or else the first one.
fn stream_of(player: &Player, kind: StreamKind) -> Option<&Stream> {
    let playing = match kind {
        StreamKind::Audio => player.audio(),
        _ => player.video(),
    };
    let streams = player.streams();
    let playing = playing.and_then(|index| streams.get(index));
    playing.or_else(|| streams.iter().find(|stream| stream.kind == kind))
}

fn show_now(ui: &mut Ui, player: &Player, facts: &Facts) {
    let pictures = facts.pictures();
    let limit = facts.limit();
    let average = average(&pictures);
    let verdict = Verdict::new(player, average, limit);
    let mut place = line(ui, 28.0);
    if let Some(speed) = verdict.speed {
        let digits = if speed < 10.0 { 1 } else { 0 };
        let speed = format!("{speed:.digits$}\u{d7} needed speed");
        place.max.x -= right(ui, place, &speed, value(14.0, WHITE)) + 8.0;
    }
    left(ui, place, verdict.words, strong(20.0, verdict.color()));
    let video = stream_of(player, StreamKind::Video);
    if let Some(stream) = video
        && let Some(format) = &stream.video
    {
        let shown = player.current().map(|shown| &shown.picture);
        let place = line(ui, 20.0);
        left(ui, place, &summary(stream, format, shown), VALUE);
        ui.add_space(8.0);
        graphs(ui, &pictures, limit, false);
        ui.add_space(12.0);
    }

    heading(ui, "Tracers at work", "");
    let load = |step: Step| facts.measures.step(step).average().map(|time| time / limit);
    let load_cell = |step: Step, is_used: bool| {
        let load = load(step).filter(|_| is_used);
        let color = trouble_if(load.is_some_and(|load| load > 1.0));
        cell(load.map_or("".into(), percent), Style { color, ..VALUE }).right()
    };
    let mut rows = vec![
        head(["Track", "Format", "Tracer", "Load"], 3),
        [
            cell("File", PLAIN).mark(Color32::from_gray(0x8c)),
            cell(player.format(), PLAIN),
            tracer_cell(Some(player.container())),
            load_cell(Step::Read, true),
        ],
    ];
    for (kind, name, color, step) in [
        (StreamKind::Video, "Video", VIDEO, Step::Video),
        (StreamKind::Audio, "Sound", SOUND, Step::Sound),
    ] {
        let Some(stream) = stream_of(player, kind) else {
            continue;
        };
        let is_blocked = obstacle(stream).is_some();
        rows.push([
            cell(name, PLAIN).mark(color),
            cell(&stream.codec_name, PLAIN),
            if is_blocked {
                cell("gap", words(13.0, WARNING))
            } else {
                tracer_cell(stream.codec.tracer())
            },
            load_cell(step, !is_blocked),
        ]);
    }
    let selected = player.subtitles();
    let tracks = player.subtitle_tracks();
    if let Some(track) = tracks.iter().find(|track| Some(track.id) == selected) {
        rows.push([
            cell("Subtitles", PLAIN).mark(SUBTITLES),
            cell(&track.format, PLAIN),
            tracer_cell(track.tracer),
            load_cell(Step::Subtitles, true),
        ]);
    }
    table(ui, [0.24, 0.17, 0.45, 0.14], rows);
    ui.add_space(12.0);

    let place = line(ui, 122.0);
    let half = (place.width() - 28.0) / 2.0;
    let start = place.left_top();
    let row = |column: f32, y: f32, height: f32| {
        let corner = start + vec2(column * (half + 28.0), y);
        Rect::from_min_size(corner, vec2(half, height))
    };
    let title = strong(14.0, WHITE);
    left(ui, row(0.0, 0.0, 24.0), "Pictures", title);
    let ready = &facts.ready;
    for (index, (name, count, is_bad)) in [
        ("Dropped", facts.dropped, true),
        ("Shown late", facts.measures.late, true),
        ("Pauses to catch up", ready.pauses, true),
    ]
    .into_iter()
    .enumerate()
    {
        let place = row(0.0, 26.0 + 28.0 * index as f32, 24.0);
        let color = trouble_if(is_bad && count > 0);
        pair(ui, place, name, &count.to_string(), color);
    }
    left(ui, row(1.0, 0.0, 24.0), "Ready to play", title);
    let part = |have: f64, want: f64| (have / want.max(1.0)) as f32;
    let packets = format!(
        "{}, {:.1} s",
        ready.packets,
        ready.packets_length as f64 / 1e9
    );
    gauge(
        ui,
        row(1.0, 26.0, 28.0),
        "Packets",
        &packets,
        part(ready.packets as f64, ready.wanted_packets as f64),
    );
    gauge(
        ui,
        row(1.0, 58.0, 28.0),
        "Pictures",
        &format!("{} of {}", ready.pictures, ready.wanted_pictures),
        part(ready.pictures as f64, ready.wanted_pictures as f64),
    );
    gauge(
        ui,
        row(1.0, 90.0, 28.0),
        "Sound",
        &format!("{:.2} s", ready.sound as f64 / 1e9),
        part(ready.sound as f64, ready.wanted_sound as f64),
    );
}

fn show_timing(ui: &mut Ui, facts: &Facts, view: &View) {
    let measures = &facts.measures;
    let limit = facts.limit();
    let pictures = facts.pictures();
    if !pictures.is_empty() {
        heading(ui, "Decoding", "");
        graphs(ui, &pictures, limit, true);
        ui.add_space(14.0);
    }
    heading(ui, "Time per picture", "milliseconds");
    let mut rows = vec![head(["Step", "Last", "Average", "Slowest", "Of limit"], 1)];
    for step in Step::ALL {
        let name = match step {
            Step::Read => "Read the file",
            Step::Video => "Decode video",
            Step::Sound => "Decode sound",
            Step::Subtitles => "Draw subtitles",
            Step::Upload => "Upload picture",
            Step::Window => "Draw window",
        };
        let times = measures.step(step);
        let number = |time: Option<f32>, is_checked: bool| {
            let color = trouble_if(is_checked && time.is_some_and(|time| time > limit));
            let words = time.map_or("\u{2013}".into(), millis);
            cell(words, Style { color, ..VALUE }).right()
        };
        let load = times.average().map(|time| time / limit);
        let color = trouble_if(load.is_some_and(|load| load > 1.0));
        rows.push([
            cell(name, PLAIN),
            number(times.last(), false),
            number(times.average(), true),
            number(times.slowest(), true),
            cell(
                load.map_or("\u{2013}".into(), percent),
                Style { color, ..VALUE },
            )
            .right(),
        ]);
    }
    table(ui, [0.36, 0.15, 0.17, 0.17, 0.15], rows);
    ui.add_space(4.0);
    let note = format!(
        "Reading, decoding and drawing subtitles run side by side, so each has the full {limit:.1} ms."
    );
    paragraph(ui, &note, HEAD);
    ui.add_space(14.0);

    heading(ui, "Screen", "");
    let rate = view.refresh_rate.filter(|&rate| rate > 0.0);
    let shown = rate.map_or("unknown".into(), |rate| format!("{} Hz", decimals(rate, 2)));
    fact(ui, "Refresh rate", &shown);
    if let Some(rate) = rate {
        fact(
            ui,
            "Each picture",
            &refreshes(rate * f64::from(limit) / 1e3),
        );
    }
    ui.add_space(14.0);
    heading(ui, "Jumps", "");
    let jump = measures.jump;
    let jump = jump.map_or("unknown".into(), |time| {
        format!("first picture after {:.0} ms", time.as_secs_f64() * 1e3)
    });
    fact(ui, "Last one", &jump);
    let distance = measures.key_distance.map_or("unknown yet".into(), |time| {
        format!("every {:.1} s", time as f64 / 1e9)
    });
    fact(ui, "Key pictures", &distance);
}

fn show_tracks(ui: &mut Ui, player: &Player, facts: &Facts, view: &View) {
    if let Some(stream) = stream_of(player, StreamKind::Video) {
        heading(ui, "Video", "");
        fact(ui, "Format", &format_name(stream));
        fact(ui, "Tracer", &tracer_name(stream));
        if let Some(rate) = facts.measures.bit_rate() {
            fact(ui, "Data rate", &format!("{:.1} Mb/s", rate / 1e6));
        }
        let rate = 1e9 / facts.measures.limit() as f64;
        fact(ui, "Pictures", &format!("{} per second", decimals(rate, 3)));
        if let Some(format) = &stream.video {
            let (width, height) = (view.area[2], view.area[3]);
            let factor = width / format.shown_size().0.max(1) as f32;
            let shown = format!("{width:.0} \u{d7} {height:.0} ({factor:.2}\u{d7})");
            fact(ui, "In window", &shown);
            let picture = player.current().map(|shown| &shown.picture);
            ui.add_space(4.0);
            table(
                ui,
                [0.24, 0.38, 0.38],
                compare_rows(stream, format, picture),
            );
        }
        ui.add_space(14.0);
    }
    let table_head = || head(["Name", "Format", "Tracer", "State"], 4);
    let widths = [0.36, 0.16, 0.27, 0.21];
    let row = |name: String, format: &str, tracer: Option<&str>, state, mark: Color32| {
        let color = if state == "gap" { WARNING } else { GREY };
        [
            cell(name, PLAIN).mark(mark),
            cell(format, PLAIN),
            cell(tracer.unwrap_or("none"), PLAIN),
            cell(state, words(13.0, color)),
        ]
    };
    let playing = player.audio();
    let sounds = player.streams().iter();
    let sounds = sounds.filter(|stream| stream.kind == StreamKind::Audio);
    let sounds: Vec<&Stream> = sounds.collect();
    if !sounds.is_empty() {
        heading(ui, "Sound", "");
        let rows = sounds.iter().map(|stream| {
            let is_on = playing == Some(stream.index);
            let state = match obstacle(stream) {
                Some(_) => "gap",
                None if is_on => "playing",
                None => "ready",
            };
            let mark = if is_on { SOUND } else { Color32::TRANSPARENT };
            let tracer = stream.codec.tracer();
            row(stream.name(), &stream.codec_name, tracer, state, mark)
        });
        table(ui, widths, [table_head()].into_iter().chain(rows).collect());
        let playing = sounds
            .iter()
            .find(|stream| playing == Some(stream.index))
            .and_then(|stream| Some((stream, stream.audio.as_ref()?)));
        if let Some((stream, audio)) = playing {
            if let Some(profile) = profile(stream) {
                fact(ui, "Profile", &profile);
            }
            let rate = audio.sample_rate as usize;
            fact(ui, "Format", &sound_name(audio.channels as usize, rate));
        }
        let card = player.sound_card();
        let card = card.map_or("none, or it cannot be used".into(), |(channels, rate)| {
            sound_name(channels, rate as usize)
        });
        fact(ui, "Sound card", &card);
        ui.add_space(14.0);
    }
    let tracks = player.subtitle_tracks();
    if !tracks.is_empty() {
        heading(ui, "Subtitles", "");
        let shown = player.subtitles();
        let rows = tracks.into_iter().map(|track| {
            let is_on = shown == Some(track.id);
            let state = match track.obstacle {
                Some(_) => "gap",
                None if is_on => "shown",
                None => "ready",
            };
            let mark = if is_on {
                SUBTITLES
            } else {
                Color32::TRANSPARENT
            };
            row(track.name, &track.format, track.tracer, state, mark)
        });
        table(ui, widths, [table_head()].into_iter().chain(rows).collect());
        ui.add_space(14.0);
    }
    heading(ui, "File", "");
    let tracer = player.container();
    fact(ui, "Read by", &format!("{tracer} {}", commit(tracer)));
    if let Some(size) = view.file_size {
        fact(ui, "Size", &size_name(size));
    }
    fact(ui, "Length", &clock(player.duration()));
}

fn show_gaps(ui: &mut Ui, gaps: &[Gap], actions: &mut Vec<Action>) {
    if gaps.is_empty() {
        let place = line(ui, 30.0);
        left(ui, place, "No gaps so far", strong(20.0, WHITE));
        let note = "The tracers decoded everything that was played. To check the parts that you \
                    have not watched, compare with FFmpeg (Ctrl+D).";
        paragraph(ui, note, words(14.0, GREY));
        return;
    }
    for (index, gap) in gaps.iter().enumerate() {
        show_gap(ui, index, gap, actions);
        ui.add_space(10.0);
    }
}

fn show_gap(ui: &mut Ui, index: usize, gap: &Gap, actions: &mut Vec<Action>) {
    let title = match gap.kind {
        GapKind::NoTracer => "No tracer",
        GapKind::Unsupported => "Not supported",
        GapKind::Damaged => "Error in the data",
        GapKind::Crashed => "Crashed",
        GapKind::Slow => "Too slow",
    };
    let width = ui.available_width() - 28.0;
    let who = tracer_cell(gap.tracer).parts;
    let who: Vec<(&str, Style)> = match gap.tracer {
        Some(_) => who
            .iter()
            .map(|(words, style)| (&words[..], *style))
            .collect(),
        None if gap.kind == GapKind::NoTracer => vec![("no tracer for it", LABEL)],
        None => vec![("no tracer needed", LABEL)],
    };
    let mut codec = gap.codec.clone();
    if !gap.variant.is_empty() {
        codec += &format!(", {}", gap.variant);
    }
    let lines = [
        layout(ui, &[(title, strong(15.0, WARNING))], width - 90.0, false),
        layout(ui, &who, width, false),
        layout(ui, &[(&codec, LABEL)], width, true),
        layout(ui, &[(&gap.what, VALUE)], width, true),
    ];
    let gaps = [4.0, 1.0, 6.0, 0.0];
    let height = |line: &Arc<Galley>| line.size().y;
    let words_height: f32 = lines.iter().map(height).sum::<f32>() + gaps.iter().sum::<f32>();
    let button = if gap.first.is_some() { 42.0 } else { 0.0 };
    let place = line(ui, words_height + button + 24.0);
    ui.painter().rect_filled(place, 12.0, RAISED);
    let mut start = place.min + vec2(14.0, 12.0);
    if gap.count > 1 {
        let place = Rect::from_min_size(start, vec2(width, height(&lines[0])));
        let count = format!("{} times", gap.count);
        right(ui, place, &count, value(12.0, GREY));
    }
    for (line, gap) in lines.into_iter().zip(gaps) {
        let next = start.y + line.size().y + gap;
        ui.painter().galley(start, line, WHITE);
        start.y = next;
    }
    if let Some(first) = gap.first {
        let label = format!("Go to {}.{:03}", clock(first), first / 1_000_000 % 1000);
        let id = Id::unique(("inspector gap", index));
        if chip(ui, start + vec2(0.0, 10.0), &label, id, 32.0, false).1 {
            actions.push(Action::Seek(first));
        }
    }
}

fn report_buttons(ui: &Ui, place: Rect, player: &Player, actions: &mut Vec<Action>) {
    let top = place.bottom() - 60.0;
    let stroke = Stroke::new(1.0, BUTTON);
    ui.painter().hline(place.x_range(), top, stroke);
    let start = pos2(place.left() + PADDING, top + 12.0);
    let (copy, is_copied) = chip(ui, start, "Copy report", Id::unique("copy"), 36.0, true);
    let next = copy.right_top() + vec2(8.0, 0.0);
    let (_, is_saved) = chip(ui, next, "Save report", Id::unique("save"), 36.0, false);
    if is_copied {
        actions.push(Action::Copy(player.gaps().report()));
    }
    if is_saved {
        actions.push(Action::Save(player.gaps().report()));
    }
}

/// Bars for the last pictures, and below them what the mouse is on.
fn graphs(ui: &mut Ui, pictures: &[Decoded], limit: f32, has_data: bool) {
    let height = if has_data { 110.0 } else { 76.0 };
    let mut hovered = time_graph(ui, pictures, limit, height);
    if has_data {
        ui.add_space(8.0);
        hovered = hovered.or(data_graph(ui, pictures));
    }
    ui.add_space(4.0);
    let caption = match hovered.and_then(|index| pictures.get(index)) {
        Some(picture) => describe(picture),
        None => {
            let slowest = pictures.iter().map(|picture| picture.millis);
            let slowest = slowest.fold(0.0, f32::max);
            match average(pictures) {
                Some(average) => format!(
                    "Last {} pictures. Average {average:.1} ms, slowest {slowest:.1} ms",
                    pictures.len()
                ),
                None => "No pictures so far".into(),
            }
        }
    };
    let place = line(ui, 18.0);
    left(ui, place, &caption, HEAD);
}

/// Time, decoding time and data of a picture.
fn describe(picture: &Decoded) -> String {
    let mut words = picture.time.map_or("Not shown".into(), |time| {
        format!("{}.{:03}", clock(time), time.max(0) / 1_000_000 % 1000)
    });
    words += &format!(
        ": {:.1} ms, {:.1} KB",
        picture.millis,
        picture.bytes as f64 / 1e3
    );
    if picture.is_key {
        words += ", key picture";
    }
    words
}

/// The place for a graph, and which of its bars the mouse is on.
fn graph_area(ui: &mut Ui, count: usize, height: f32) -> (Rect, Option<usize>) {
    let size = vec2(ui.available_width(), height);
    let (whole, response) = ui.allocate_exact_size(size, Sense::hover());
    let area = whole.with_max_x(whole.right() - BESIDE);
    ui.painter().rect_filled(area, 4.0, AREA);
    let pointer = response
        .hover_pos()
        .filter(|&pointer| area.contains(pointer));
    let hovered = pointer.and_then(|pointer| {
        let slot = (pointer.x - area.left()) / area.width() * SHOWN as f32;
        // The newest one is always at the right end.
        (slot as usize).checked_sub(SHOWN - count.min(SHOWN))
    });
    if hovered.is_some()
        && let Some(pointer) = pointer
    {
        let stroke = Stroke::new(1.0, GREY);
        ui.painter().vline(pointer.x, area.y_range(), stroke);
    }
    (area, hovered)
}

/// Draws bars whose heights are parts of the area.
fn bars(ui: &Ui, area: Rect, bars: impl ExactSizeIterator<Item = (f32, Color32)>) {
    let step = area.width() / SHOWN as f32;
    let first = SHOWN.saturating_sub(bars.len());
    let mut mesh = egui::Mesh::default();
    for (index, (part, color)) in bars.enumerate() {
        let left = area.left() + step * (first + index) as f32;
        let top = area.bottom() - (part.clamp(0.0, 1.0) * area.height()).max(1.0);
        let bar = Rect::from_min_max(pos2(left, top), pos2(left + step * 0.75, area.bottom()));
        mesh.add_colored_rect(bar, color);
    }
    ui.painter().add(mesh);
}

/// How long each picture took, with a line for the time there is.
fn time_graph(ui: &mut Ui, pictures: &[Decoded], limit: f32, height: f32) -> Option<usize> {
    let (area, hovered) = graph_area(ui, pictures.len(), height);
    let most = graph_top(pictures, limit);
    bars(
        ui,
        area,
        pictures.iter().map(|picture| {
            let color = if picture.millis > limit {
                WARNING
            } else {
                Color32::from_gray(0xd9)
            };
            (picture.millis / most, color)
        }),
    );
    let y = area.bottom() - limit / most * area.height();
    ui.painter()
        .hline(area.x_range(), y, Stroke::new(3.0, BACK));
    ui.painter()
        .hline(area.x_range(), y, Stroke::new(1.0, WHITE));
    let label = Rect::from_min_size(pos2(area.right() + 8.0, y - 8.0), vec2(BESIDE - 8.0, 16.0));
    left(ui, label, &format!("{limit:.1} ms"), value(12.0, WHITE));
    left(ui, label.translate(vec2(0.0, 14.0)), "limit", HEAD);
    hovered
}

/// The time at the top of the graph. One very slow picture must not make all
/// others too small to see.
fn graph_top(pictures: &[Decoded], limit: f32) -> f32 {
    let slowest = pictures.iter().map(|picture| picture.millis);
    let slowest = slowest.fold(0.0, f32::max);
    (slowest * 1.05).clamp(limit * 1.2, limit * 3.0)
}

/// How much data each picture needed.
fn data_graph(ui: &mut Ui, pictures: &[Decoded]) -> Option<usize> {
    let (area, hovered) = graph_area(ui, pictures.len(), 48.0);
    let most = pictures.iter().map(|picture| picture.bytes).max();
    let most = most.unwrap_or(0).max(1) as f32 * 1.05;
    bars(
        ui,
        area,
        pictures.iter().map(|picture| {
            let color = Color32::from_gray(if picture.is_key { 0xff } else { 0x8f });
            (picture.bytes as f32 / most, color)
        }),
    );
    let label = Rect::from_min_size(area.right_top() + vec2(8.0, 0.0), vec2(BESIDE - 8.0, 16.0));
    left(ui, label, "data per", HEAD);
    left(ui, label.translate(vec2(0.0, 14.0)), "picture", HEAD);
    hovered
}

fn millis(time: f32) -> String {
    if time < 0.095 {
        format!("{time:.2}")
    } else {
        format!("{time:.1}")
    }
}

fn percent(part: f32) -> String {
    let part = part * 100.0;
    if part < 9.95 {
        format!("{part:.1}%")
    } else {
        format!("{part:.0}%")
    }
}

/// A number without zeros at its end.
fn decimals(number: f64, most: usize) -> String {
    let words = format!("{number:.most$}");
    if words.contains('.') {
        words.trim_end_matches('0').trim_end_matches('.').into()
    } else {
        words
    }
}

/// For how many refreshes of the screen a picture stays.
fn refreshes(count: f64) -> String {
    let whole = count.round();
    if count < 0.98 {
        return "shorter than a refresh".into();
    }
    if (count - whole).abs() < 0.02 {
        let end = if whole == 1.0 { "" } else { "es" };
        return format!("stays {whole:.0} refresh{end}");
    }
    let least = count.floor();
    format!("stays {least:.0} or {:.0} refreshes", least + 1.0)
}

fn size_name(bytes: u64) -> String {
    let bytes = bytes as f64;
    let gib = f64::from(1 << 30);
    if bytes >= gib {
        format!("{:.2} GiB", bytes / gib)
    } else {
        format!("{:.1} MiB", bytes / f64::from(1 << 20))
    }
}

fn sound_name(channels: usize, rate: usize) -> String {
    let channels = match channels {
        1 => "mono".into(),
        2 => "stereo".into(),
        channels => format!("{channels} channels"),
    };
    format!("{rate} Hz, {channels}")
}

fn format_name(stream: &Stream) -> String {
    let codec = &stream.codec_name;
    profile(stream).map_or(codec.clone(), |profile| format!("{codec}, {profile}"))
}

fn tracer_name(stream: &Stream) -> String {
    match stream.codec.tracer() {
        Some(tracer) => format!("{tracer} {}", commit(tracer)),
        None if obstacle(stream).is_none() => "none needed".into(),
        None => "none".into(),
    }
}

/// Codec, size, depth and rate in one line.
fn summary(stream: &Stream, format: &VideoFormat, picture: Option<&Picture>) -> String {
    let mut parts = vec![
        stream.codec_name.clone(),
        format!("{} \u{d7} {}", format.width, format.height),
    ];
    let depth = picture.map(|picture| picture.depth.0);
    let depth = depth.or_else(|| Some(sample_format(stream)?.depth.0));
    parts.extend(depth.map(|depth| format!("{depth}-bit")));
    if let Some(duration) = format.frame_duration.filter(|&duration| duration > 0) {
        parts.push(format!("{} fps", decimals(1e9 / duration as f64, 3)));
    }
    parts.join(", ")
}

/// What the file says about the pictures, next to what the tracer gives.
fn compare_rows(
    stream: &Stream,
    format: &VideoFormat,
    picture: Option<&Picture>,
) -> Vec<[Cell; 3]> {
    let size = |width: usize, height: usize| Some(format!("{width} \u{d7} {height}"));
    let file = format.color;
    let coded = picture.map(|picture| picture.color);
    let range = |color: Color| {
        let is_full = color.full_range?;
        Some(if is_full { "full" } else { "limited" }.to_owned())
    };
    let rows = [
        (
            "Size",
            size(format.width as usize, format.height as usize),
            picture.and_then(|picture| size(picture.width, picture.height)),
        ),
        (
            "Samples",
            sample_format(stream).map(samples_name),
            picture.map(|picture| {
                samples_name(SampleFormat {
                    depth: picture.depth,
                    chroma_shift: (picture.planes.len() > 1).then_some(picture.chroma_shift),
                })
            }),
        ),
        ("Range", range(file), coded.and_then(range)),
        (
            "Matrix",
            matrix_name(file.matrix),
            coded.and_then(|color| matrix_name(color.matrix)),
        ),
        (
            "Primaries",
            primaries_name(file.primaries),
            coded.and_then(|color| primaries_name(color.primaries)),
        ),
        (
            "Transfer",
            transfer_name(file.transfer),
            coded.and_then(|color| transfer_name(color.transfer)),
        ),
    ];
    let rows = rows.map(|(name, file, tracer)| {
        let differs = file.is_some() && tracer.is_some() && file != tracer;
        let color = trouble_if(differs);
        let field = |words: Option<String>| match words {
            Some(words) => cell(words, Style { color, ..VALUE }),
            None => cell("not given", LABEL),
        };
        [cell(name, LABEL), field(file), field(tracer)]
    });
    let titles = head(["", "File says", "Tracer says"], 3);
    [titles].into_iter().chain(rows).collect()
}

fn samples_name(format: SampleFormat) -> String {
    let depth = match format.depth {
        (luma, chroma) if luma == chroma || format.chroma_shift.is_none() => {
            format!("{luma}-bit")
        }
        (luma, chroma) => format!("{luma}/{chroma}-bit"),
    };
    let chroma = match format.chroma_shift {
        None => "grey",
        Some((1, 1)) => "4:2:0",
        Some((1, 0)) => "4:2:2",
        Some((0, 0)) => "4:4:4",
        Some((0, 1)) => "4:4:0",
        Some((2, 0)) => "4:1:1",
        Some((2, 2)) => "4:1:0",
        Some(_) => "other",
    };
    format!("{depth} {chroma}")
}

/// The names of ITU-T H.273, or nothing if it is unspecified.
fn code_name(code: u8, name: &str) -> Option<String> {
    match (code, name) {
        (2, _) => None,
        (code, "") => Some(format!("code {code}")),
        (_, name) => Some(name.into()),
    }
}

fn primaries_name(code: u8) -> Option<String> {
    let name = match code {
        1 => "BT.709",
        4 => "BT.470 M",
        5 => "BT.601 PAL",
        6 => "BT.601 NTSC",
        7 => "SMPTE 240M",
        8 => "film",
        9 => "BT.2020",
        10 => "XYZ",
        11 => "DCI-P3",
        12 => "Display P3",
        _ => "",
    };
    code_name(code, name)
}

fn transfer_name(code: u8) -> Option<String> {
    let name = match code {
        1 => "BT.709",
        4 => "gamma 2.2",
        5 => "gamma 2.8",
        6 => "BT.601",
        7 => "SMPTE 240M",
        8 => "linear",
        13 => "sRGB",
        14 | 15 => "BT.2020",
        16 => "PQ (HDR)",
        18 => "HLG (HDR)",
        _ => "",
    };
    code_name(code, name)
}

fn matrix_name(code: u8) -> Option<String> {
    let name = match code {
        0 => "RGB",
        1 => "BT.709",
        5 | 6 => "BT.601",
        7 => "SMPTE 240M",
        8 => "YCgCo",
        9 => "BT.2020",
        10 => "BT.2020 CL",
        14 => "ICtCp",
        _ => "",
    };
    code_name(code, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_numbers() {
        assert_eq!(decimals(24000.0 / 1001.0, 3), "23.976");
        assert_eq!(decimals(25.0, 3), "25");
        assert_eq!(decimals(100.0, 0), "100");
        assert_eq!(percent(0.004), "0.4%");
        assert_eq!(percent(1.241), "124%");
        assert_eq!(size_name(3 << 29), "1.50 GiB");
    }

    #[test]
    fn counts_refreshes() {
        assert_eq!(refreshes(59.95 / 23.976), "stays 2 or 3 refreshes");
        assert_eq!(refreshes(59.94 / 59.94), "stays 1 refresh");
        assert_eq!(refreshes(120.0 / 24.0), "stays 5 refreshes");
        assert_eq!(refreshes(60.0 / 120.0), "shorter than a refresh");
    }

    #[test]
    fn slow_pictures_fit_into_the_graph() {
        let picture = |millis| Decoded {
            time: None,
            millis,
            bytes: 0,
            is_key: false,
        };
        assert_eq!(graph_top(&[picture(10.0)], 40.0), 48.0);
        assert_eq!(graph_top(&[picture(80.0)], 40.0), 84.0);
        assert_eq!(graph_top(&[picture(4000.0)], 40.0), 120.0);
    }

    #[test]
    fn names_samples() {
        let name = |depth, chroma_shift| {
            samples_name(SampleFormat {
                depth,
                chroma_shift,
            })
        };
        assert_eq!(name((10, 10), Some((1, 1))), "10-bit 4:2:0");
        assert_eq!(name((8, 10), Some((0, 0))), "8/10-bit 4:4:4");
        assert_eq!(name((8, 8), None), "8-bit grey");
        assert_eq!(transfer_name(2), None);
        assert_eq!(transfer_name(16).unwrap(), "PQ (HDR)");
    }
}
