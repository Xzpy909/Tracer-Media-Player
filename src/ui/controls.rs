//! The controls on top of the video, and what is shown without a video.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::emath::GuiRounding as _;
use egui::{
    Align2, Color32, FontId, Id, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};

use super::compare::{Comparison, Look};
use super::folder::FolderCheck;
use super::frame;
use super::inspector::Inspector;
use super::ring::{self, Sign};
use crate::gaps::{Gap, GapKind};
use crate::media::{Stream, StreamKind, obstacle};
use crate::player::{Player, SubtitleId, SubtitleTrack};

const PILL: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 107);
pub(super) const HOVER: Color32 = Color32::from_rgba_premultiplied(28, 28, 28, 28);
pub(super) const CREAM: Color32 = Color32::from_rgb(0xff, 0xf1, 0xcf);
pub(super) const FAINT: Color32 = Color32::from_rgb(0xb8, 0xae, 0xa4);
pub(super) const DARK: Color32 = Color32::from_rgb(0x1f, 0x1a, 0x17);
pub(super) const VIDEO: Color32 = Color32::from_rgb(0xf0, 0x44, 0x1c);
/// The played part of the seek bar, and what it fades to at its end.
pub(super) const PLAYED: Color32 = Color32::from_rgb(0xff, 0x00, 0x33);
pub(super) const PLAYED_END: Color32 = Color32::from_rgb(0xff, 0x27, 0x91);
/// Where that fade starts.
const FADE_START: f32 = 0.8;
pub(super) const SOUND: Color32 = Color32::from_rgb(0xff, 0xcc, 0x12);
pub(super) const SUBTITLES: Color32 = Color32::from_rgb(0x12, 0xd6, 0xc8);
pub(super) const WARNING: Color32 = Color32::from_rgb(0xff, 0x9a, 0x2b);

/// Height of a pill, and of the buttons in it.
const HEIGHT: f32 = 48.0;
/// How much wider the volume button gets for its slider.
const VOLUME_SLIDER: f32 = 72.0;
/// How long the seek bar takes to grow under the mouse, in seconds.
const SEEK_GROW: f32 = 0.15;
/// The box for the picture above the seek bar.
const THUMBNAIL: Vec2 = vec2(240.0, 180.0);
/// How far that picture and the time are above the seek bar.
const THUMBNAIL_ABOVE: f32 = 56.0;
const TIME_ABOVE: f32 = 34.0;
const THUMBNAIL_CORNER: f32 = 12.0;
/// How long the playhead tells how far the keyboard has jumped.
const SKIP_SHOWN: Duration = Duration::from_millis(900);
/// How long the playhead takes to get there, in seconds.
const GLIDE_TIME: f32 = 0.25;
/// How long it takes to grow for that, and to bounce when a jump is added.
const SKIP_GROW: f32 = 0.2;
/// How long the sign for play or pause in the middle takes to appear, when it
/// starts to go, and how long that takes, in seconds.
const FLASH_IN: f32 = 0.39;
const FLASH_STAY: f32 = 0.79;
const FLASH_OUT: f32 = 0.25;
/// Its size.
const FLASH_RADIUS: f32 = 52.0;
/// How close to the border between both pictures the mouse can grab it.
const SPLIT_GRIP: f32 = 24.0;
/// Distance from the edge of the window.
pub(super) const EDGE: f32 = 12.0;
/// How much of the lower part of the window the controls need.
pub(super) const COVERED: f32 = EDGE + HEIGHT + 16.0 + 12.0;
/// The darkness of the shadow around white signs, and how far it spreads.
const SHADOW: f32 = 0.97;
const SHADOW_SIZE: f32 = 1.0;

/// What a click asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    TogglePlay,
    /// To a time in nanoseconds.
    Seek(i64),
    Volume(f32),
    ToggleMute,
    ToggleFullscreen,
    Minimize,
    ToggleMaximize,
    CloseWindow,
    /// Lets the window follow the mouse.
    MoveWindow,
    /// Shows the menu of the window at a place in it.
    WindowMenu(Pos2),
    TogglePanel,
    Audio(usize),
    /// Shows other subtitles, or none.
    Subtitles(Option<SubtitleId>),
    /// Turns the last ones on or off.
    ToggleSubtitles,
    OpenFile,
    Copy(String),
    /// Writes a text to a file of the user's choice.
    Save(String),
    /// Opens a file at a time in nanoseconds.
    Open(PathBuf, i64),
    ChooseFolder,
    /// Checks a folder, and whether to check whole files.
    CheckFolder(PathBuf, bool),
    ShowFolder,
    CloseFolder,
    ToggleCompare,
    /// Goes to the next difference, or to the one before.
    Difference(bool),
    Tolerance(u32),
    ToggleLook,
    /// Moves the border between both pictures, from 0 to 1.
    Split(f32),
    /// Looks for updates, or shows the one that is being made.
    ShowUpdate,
    CloseUpdate,
    /// Plays on while an update is being made.
    KeepWatching,
    /// Starts the new version in the place of this one.
    Restart,
}

/// What the controls need to know besides the player.
pub struct View<'a> {
    pub name: &'a str,
    pub volume: f32,
    pub is_muted: bool,
    pub is_fullscreen: bool,
    pub is_panel_open: bool,
    /// From 0 for hidden to 1.
    pub opacity: f32,
    /// Why the last file could not be opened.
    pub error: Option<&'a str>,
    pub comparison: Option<&'a Comparison>,
    /// Whether there is a checked folder to go back to.
    pub has_folder: bool,
    /// Where the video is, as left, top, width and height in pixels.
    pub area: [f32; 4],
    /// How often the screen shows something new in a second.
    pub refresh_rate: Option<f64>,
    /// In bytes.
    pub file_size: Option<u64>,
    /// A file or folder that is held above the window.
    pub held: Option<&'a Path>,
    /// How much of the top right corner is taken.
    pub taken: f32,
}

/// A jump with the keyboard, or a few in a row.
struct Skip {
    seconds: i64,
    last: Instant,
    /// Whether it adds to one that was shown already.
    is_more: bool,
}

/// The way of the playhead after a jump.
struct Glide {
    /// How far it was behind at the start, in nanoseconds.
    offset: f64,
    start: Instant,
}

impl Glide {
    /// How far it is behind now, or nothing if it has arrived.
    fn rest(&self) -> Option<f64> {
        let part = self.start.elapsed().as_secs_f32() / GLIDE_TIME;
        (part < 1.0).then(|| self.offset * f64::from(1.0 - egui::emath::easing::cubic_out(part)))
    }
}

impl Skip {
    fn is_shown(&self) -> bool {
        self.last.elapsed() < SKIP_SHOWN
    }
}

/// What stays the same between two frames.
#[derive(Default)]
pub struct Controls {
    /// Where the seek bar is dragged to, in nanoseconds.
    drag: Option<i64>,
    /// The last time that dragging has jumped to.
    reached: Option<i64>,
    /// Where the mouse was last on the seek bar.
    hover: f32,
    /// The small picture above the seek bar, and the time of its key frame.
    thumbnail: Option<(i64, egui::TextureHandle)>,
    skip: Option<Skip>,
    glide: Option<Glide>,
    /// Whether it plays since the last change, and when that was.
    flash: Option<(bool, Instant)>,
    /// When the video was clicked, while that may become a double click.
    click: Option<f64>,
    is_split_dragged: bool,
    is_volume_open: bool,
    is_volume_dragged: bool,
    menu: Option<Menu>,
    inspector: Inspector,
}

/// A menu that is open.
#[derive(Clone, Copy, PartialEq)]
enum Menu {
    Audio,
    Subtitles,
}

impl Controls {
    /// Forgets what was about the last file.
    pub fn start_again(&mut self) {
        *self = Controls {
            inspector: std::mem::take(&mut self.inspector),
            ..Controls::default()
        };
        self.inspector.start_again();
    }

    fn toggle_menu(&mut self, menu: Menu) {
        self.menu = if self.menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
    }

    /// Whether something is going on that needs the controls.
    pub fn is_busy(&self) -> bool {
        self.drag.is_some() || self.is_volume_dragged || self.menu.is_some()
    }

    /// Whether the mouse holds the volume slider.
    pub fn is_volume_dragged(&self) -> bool {
        self.is_volume_dragged
    }

    /// Shows a jump by some seconds. Those in the same direction add up while
    /// they are shown.
    pub fn skip(&mut self, seconds: i64) {
        let before = self
            .skip
            .as_ref()
            .filter(|skip| skip.is_shown() && skip.seconds.signum() == seconds.signum());
        self.skip = Some(Skip {
            seconds: seconds + before.map_or(0, |skip| skip.seconds),
            last: Instant::now(),
            is_more: before.is_some(),
        });
    }

    /// Lets the playhead move to another time instead of appearing there.
    pub fn glide(&mut self, from: i64, to: i64) {
        // It may still be on its way from the last jump.
        let rest = self.glide.as_ref().and_then(Glide::rest).unwrap_or(0.0);
        self.glide = Some(Glide {
            offset: (from - to) as f64 + rest,
            start: Instant::now(),
        });
    }

    /// Shows in the middle that it plays from now on, or pauses.
    pub fn flash(&mut self, is_playing: bool) {
        let now = Instant::now();
        // One that is still there only changes its sign.
        let age = self.flash.map_or(0.0, |(_, start)| flash_age(start));
        let age = if age < FLASH_STAY {
            age.min(FLASH_IN)
        } else {
            0.0
        };
        let start = now.checked_sub(Duration::from_secs_f32(age));
        self.flash = Some((is_playing, start.unwrap_or(now)));
    }

    /// Draws everything, and returns what was asked for.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        player: Option<&Player>,
        folder: Option<&mut FolderCheck>,
        view: &View,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        let window = ui.max_rect();
        if let Some(folder) = folder {
            frame::body(ui, window, view, &mut actions);
            folder.show(ui, window, &mut actions);
            frame::buttons(ui, window, view, &mut actions);
            return actions;
        }
        let Some(player) = player else {
            frame::body(ui, window, view, &mut actions);
            start_screen(ui, window, view, &mut actions);
            frame::buttons(ui, window, view, &mut actions);
            return actions;
        };
        let background = ui.interact(window, Id::unique("video"), Sense::click_and_drag());
        let split = view.comparison.filter(|comparison| {
            // Only the border moves the border, and the rest moves the window.
            let border = egui::lerp(window.x_range(), comparison.split);
            let origin = ui.input(|input| input.pointer.press_origin());
            let is_near = origin.is_some_and(|origin| (origin.x - border).abs() < SPLIT_GRIP);
            comparison.look == Look::Split && (is_near || self.is_split_dragged)
        });
        self.is_split_dragged = split.is_some() && background.dragged();
        if !self.is_split_dragged {
            frame::grab(&background, view, &mut actions);
        } else if let Some(pointer) = background.interact_pointer_pos() {
            let split = (pointer.x - window.left()) / window.width();
            actions.push(Action::Split(split.clamp(0.0, 1.0)));
        }
        self.click_video(ui, &background, &mut actions);
        frame::top(ui, window, view, &mut actions);
        if let Some(gap) = player.missing_video() {
            gap_screen(ui, window, player, &gap, &mut actions);
        } else if player
            .streams()
            .iter()
            .all(|stream| stream.kind != StreamKind::Video)
        {
            let place = window.center();
            text(
                ui,
                place,
                Align2::CENTER_CENTER,
                "This file has only sound",
                20.0,
                FAINT,
            );
        } else if player.current().is_none() && player.is_waiting() {
            // It goes on where the start screen had its circle.
            ring::draw_turning(ui, window.center());
        }
        if let Some(comparison) = view.comparison {
            let shown = player.current().map(|shown| &**shown);
            comparison.show(ui, window, shown, player.is_playing(), &mut actions);
        }
        if view.opacity > 0.0 {
            // The panel stays bright.
            let mut back = ui.new_child(egui::UiBuilder::new().max_rect(window));
            back.multiply_opacity(view.opacity);
            shade(&back, window);
        }
        if view.is_panel_open {
            let top = if view.comparison.is_some() {
                frame::BELOW + 120.0
            } else {
                frame::BELOW
            };
            self.inspector
                .show(ui, window, top, player, view, &mut actions);
        }
        if player.missing_video().is_none() {
            self.draw_flash(ui, window.center());
        }
        let is_skipping = self.skip.as_ref().is_some_and(Skip::is_shown);
        let skip_opacity =
            ui.ctx()
                .animate_bool_with_time(Id::unique("skip bar"), is_skipping, SKIP_GROW);
        if view.opacity > 0.0 {
            ui.multiply_opacity(view.opacity);
            self.bar(ui, window, player, view, &mut actions);
        } else if skip_opacity > 0.0 {
            // A jump with the keyboard shows where it went, and nothing else.
            ui.multiply_opacity(skip_opacity);
            let y = seek_bar_y(window);
            self.seek_bar(ui, window, y, player, view, &mut actions);
        }
        actions
    }

    /// One click plays or pauses, and two switch full screen. One click has to
    /// wait until it is clear that there is no second one.
    fn click_video(&mut self, ui: &Ui, video: &egui::Response, actions: &mut Vec<Action>) {
        let now = ui.input(|input| input.time);
        if video.double_clicked() {
            self.click = None;
            actions.push(Action::ToggleFullscreen);
        } else if video.clicked() && !video.triple_clicked() && self.menu.take().is_none() {
            self.click = Some(now);
        }
        let Some(click) = self.click else { return };
        let delay = ui
            .ctx()
            .options(|options| options.input_options.max_double_click_delay);
        let left = click + delay - now;
        if left > 0.0 {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(left));
        } else {
            self.click = None;
            actions.push(Action::TogglePlay);
        }
    }

    /// A round sign that pops up after playing or pausing, stays for a moment,
    /// and shrinks while it fades.
    fn draw_flash(&mut self, ui: &Ui, center: Pos2) {
        let Some((is_playing, start)) = self.flash else {
            return;
        };
        let age = flash_age(start);
        if age >= FLASH_STAY + FLASH_OUT {
            self.flash = None;
            return;
        }
        if (FLASH_IN..FLASH_STAY).contains(&age) {
            let left = Duration::from_secs_f32(FLASH_STAY - age);
            ui.ctx().request_repaint_after(left);
        } else {
            ui.ctx().request_repaint();
        }
        let presence = flash_presence(age);
        let painter = ui.painter();
        let radius = FLASH_RADIUS * egui::lerp(0.75..=1.0, presence);
        let shade = 0.6 * presence;
        let byte = |part: f32| (part * 255.0).round() as u8;
        painter.circle_filled(center, radius, Color32::from_black_alpha(byte(shade)));
        // The sign fades together with the circle, so it takes back the shade
        // below it. Otherwise it would turn gray.
        let white = byte(presence);
        let cover = byte(1.0 - (1.0 - presence) / (1.0 - shade));
        let white = Color32::from_rgba_premultiplied(white, white, white, cover);
        if is_playing {
            let points = rounded_triangle(center, radius);
            let shape = egui::Shape::convex_polygon(points, white, Stroke::NONE);
            painter.add(shape);
        } else {
            for side in [-1.0, 1.0] {
                let bar = center + vec2(side * radius * 0.26, 0.0);
                let bar = Rect::from_center_size(bar, vec2(0.29, 1.04) * radius);
                painter.rect_filled(bar, radius * 0.08, white);
            }
        }
    }

    fn bar(
        &mut self,
        ui: &mut Ui,
        window: Rect,
        player: &Player,
        view: &View,
        actions: &mut Vec<Action>,
    ) {
        let name = window.min + vec2(EDGE + 8.0, EDGE + 10.0);
        let right = window.right() - view.taken - 8.0;
        frame::buttons(ui, window, view, actions);
        let mut width = right - name.x - 8.0;
        if view.has_folder {
            let place = pos2(right - 150.0, window.top() + EDGE - 2.0);
            width -= 160.0;
            if word_button(ui, place, "Back to folder", false).1 {
                actions.push(Action::ShowFolder);
            }
        }
        let galley = layout_line(ui, view.name, 17.0, CREAM, width);
        ui.painter().galley(name, galley, CREAM);

        let top = window.bottom() - EDGE - HEIGHT;
        self.seek_bar(ui, window, seek_bar_y(window), player, view, actions);

        // From the left: play, volume, time.
        let mut left = window.left() + EDGE;
        let place = Rect::from_min_size(pos2(left, top), Vec2::splat(HEIGHT));
        pill(ui, place);
        if button(ui, place, "play") {
            actions.push(Action::TogglePlay);
        }
        let center = place.center();
        if player.is_playing() {
            sign(ui, draw_pause(center));
        } else {
            sign(ui, draw_play(center));
        }
        left += HEIGHT + 8.0;

        let volume = self.volume(ui, pos2(left, top), view, actions);
        left = volume.right() + 8.0;

        let duration = player.duration();
        let position = self
            .drag
            .unwrap_or_else(|| player.position())
            .min(duration.max(0));
        let label = format!("{} / {}", clock(position), clock(duration));
        let width = 14.0 * 0.56 * label.len() as f32 + 32.0;
        let time = Rect::from_min_size(pos2(left, top), vec2(width, HEIGHT));

        // From the right: one pill with full screen, the panel, comparing, subtitles
        // and sound tracks.
        let audio = player
            .streams()
            .iter()
            .filter(|stream| stream.kind == StreamKind::Audio);
        let audio: Vec<&Stream> = audio.collect();
        let count = 4 + usize::from(audio.len() > 1);
        let group = Rect::from_min_max(
            pos2(window.right() - EDGE - HEIGHT * count as f32, top),
            pos2(window.right() - EDGE, top + HEIGHT),
        );
        if time.right() < group.left() - 8.0 {
            pill(ui, time);
            let font = FontId::proportional(14.0);
            let label = ui.painter().layout_no_wrap(label, font, Color32::WHITE);
            let start = time.center() - label.size() / 2.0;
            sign(ui, vec![egui::Shape::galley(start, label, Color32::WHITE)]);
        }
        pill(ui, group);
        let place = |index: usize| {
            let right = group.right() - HEIGHT * index as f32;
            Rect::from_min_size(pos2(right - HEIGHT, top), Vec2::splat(HEIGHT))
        };
        if button(ui, place(0), "fullscreen") {
            actions.push(Action::ToggleFullscreen);
        }
        sign(ui, draw_arrows(place(0).center(), view.is_fullscreen, 1.0));
        if button(ui, place(1), "panel") {
            actions.push(Action::TogglePanel);
        }
        let gaps = player.gaps().list().len();
        draw_tracer(ui, place(1).center(), gaps);
        if button(ui, place(2), "compare") {
            actions.push(Action::ToggleCompare);
        }
        sign(
            ui,
            draw_compare(place(2).center(), view.comparison.is_some()),
        );
        let tracks = player.subtitle_tracks();
        self.subtitle_button(ui, place(3), &tracks, player.subtitles(), actions);
        if audio.len() > 1 {
            if button(ui, place(4), "audio") {
                self.toggle_menu(Menu::Audio);
            }
            sign(ui, draw_note(place(4).center()));
        }
        let corner = group.right_top();
        match self.menu {
            Some(Menu::Audio) => {
                let row = |stream: &&Stream| Row {
                    label: stream.describe(),
                    obstacle: obstacle(stream).map(|trouble| trouble.what),
                    is_on: player.audio() == Some(stream.index),
                    action: Action::Audio(stream.index),
                };
                let rows = audio.iter().map(row).collect();
                menu(ui, corner, rows, SOUND, actions);
            }
            Some(Menu::Subtitles) => {
                let rows = subtitle_rows(tracks, player.subtitles());
                menu(ui, corner, rows, SUBTITLES, actions);
            }
            None => {}
        }
        if actions
            .iter()
            .any(|action| matches!(action, Action::Audio(_) | Action::Subtitles(_)))
        {
            self.menu = None;
        }
        if player.is_waiting() && player.is_playing() && player.current().is_some() {
            spinner(ui, window.center());
        }
    }

    /// Turns subtitles on and off, or opens a menu if there are several.
    fn subtitle_button(
        &mut self,
        ui: &Ui,
        place: Rect,
        tracks: &[SubtitleTrack],
        current: Option<SubtitleId>,
        actions: &mut Vec<Action>,
    ) {
        let center = place.center();
        let is_hovered = ui.rect_contains_pointer(place) && self.menu.is_none();
        let above = center - vec2(0.0, HEIGHT / 2.0 + 44.0);
        if tracks.is_empty() {
            // Nobody has to wonder why nothing happens.
            ui.painter().add(draw_captions(ui, center, false, 0.35));
            if is_hovered {
                hint(ui, above, "No subtitles", None);
            }
            return;
        }
        if button(ui, place, "subtitles") {
            match tracks {
                [only] if only.obstacle.is_none() => actions.push(Action::ToggleSubtitles),
                _ => self.toggle_menu(Menu::Subtitles),
            }
        }
        sign(ui, draw_captions(ui, center, current.is_some(), 1.0));
        if is_hovered {
            hint(ui, above, "Subtitles", Some("C"));
        }
    }

    /// A round button, which widens into a slider under the mouse. Returns the
    /// place it takes up right now.
    fn volume(&mut self, ui: &mut Ui, min: Pos2, view: &View, actions: &mut Vec<Action>) -> Rect {
        let id = Id::unique("volume");
        let place_at = |openness: f32| {
            Rect::from_min_size(min, vec2(HEIGHT + VOLUME_SLIDER * openness, HEIGHT))
        };
        let openness = |ui: &Ui, is_open: bool| {
            let ease = egui::emath::easing::cubic_out;
            ui.ctx()
                .animate_bool_with_time_and_easing(id.with("open"), is_open, 0.15, ease)
        };
        // As wide as it was last drawn, to find out whether the mouse is on it.
        let place = place_at(openness(ui, self.is_volume_open));
        let area = ui.interact(place, id.with("area"), Sense::hover());
        let speaker = Rect::from_min_size(min, Vec2::splat(HEIGHT));
        let mute = ui.interact(speaker, id.with("mute"), Sense::click());
        // The slider stays where it is, and the pill uncovers it.
        let full = place_at(1.0);
        let track = Rect::from_min_max(
            pos2(speaker.right(), full.top() + 8.0),
            full.max - vec2(16.0, 8.0),
        );
        let slider = ui.interact(track.intersect(place), id, Sense::click_and_drag());
        self.is_volume_dragged = slider.is_pointer_button_down_on();
        // Dragging something else across it does not open it.
        let is_free = ui.ctx().dragged_id().is_none();
        self.is_volume_open = self.is_volume_dragged || is_free && area.contains_pointer();
        let openness = openness(ui, self.is_volume_open);
        let place = place_at(openness);

        if mute.clicked() {
            actions.push(Action::ToggleMute);
        }
        if let Some(pointer) = slider.interact_pointer_pos() {
            let value = (pointer.x - track.left()) / track.width();
            actions.push(Action::Volume(value.clamp(0.0, 1.0)));
        }
        let level = if view.is_muted { 0.0 } else { view.volume };
        pill(ui, place);
        if self.is_volume_open {
            ui.painter()
                .rect_filled(place.shrink(4.0), HEIGHT / 2.0 - 4.0, HOVER);
        }
        sign(ui, draw_speaker(speaker.center(), level));
        if openness > 0.0 {
            let mut painter = ui.painter_at(place.with_max_x(place.right() - 8.0));
            painter.multiply_opacity(openness);
            let line = Rect::from_center_size(track.center(), vec2(track.width(), 4.0));
            let end = line.left() + line.width() * level;
            painter.rect_filled(line, 2.0, Color32::from_white_alpha(70));
            painter.rect_filled(line.with_max_x(end), 2.0, Color32::WHITE);
            painter.circle_filled(pos2(end, line.center().y), 6.0, Color32::WHITE);
        }
        if self.is_volume_open {
            let is_on_speaker = !self.is_volume_dragged && ui.rect_contains_pointer(speaker);
            let (x, label, key) = match (is_on_speaker, level > 0.0) {
                (false, _) => (full.center().x, "Volume", None),
                (true, true) => (speaker.center().x, "Mute", Some("M")),
                (true, false) => (speaker.center().x, "Unmute", Some("M")),
            };
            hint(ui, pos2(x, min.y - 44.0), label, key);
        }
        place
    }

    fn seek_bar(
        &mut self,
        ui: &mut Ui,
        window: Rect,
        y: f32,
        player: &Player,
        view: &View,
        actions: &mut Vec<Action>,
    ) {
        let duration = player.duration();
        if duration <= 0 {
            return;
        }
        let (left, right) = (window.left() + EDGE, window.right() - EDGE);
        let area = Rect::from_min_max(pos2(left, y - 10.0), pos2(right, y + 10.0));
        let response = ui
            .interact(area, Id::unique("seek"), Sense::click_and_drag())
            .on_hover_and_drag_cursor(egui::CursorIcon::PointingHand);
        let time_at = |x: f32| {
            let part = ((x - left) / (right - left)).clamp(0.0, 1.0);
            (f64::from(part) * duration as f64) as i64
        };
        if let Some(pointer) = response.interact_pointer_pos() {
            let time = time_at(pointer.x);
            // While dragging, the next jump waits until the last one is there.
            if self.drag != Some(time) && !player.is_waiting() {
                actions.push(Action::Seek(time));
                self.reached = Some(time);
            }
            self.drag = Some(time);
        } else if let Some(time) = self.drag.take()
            && self.reached.take() != Some(time)
        {
            actions.push(Action::Seek(time));
        }
        let is_active = response.hovered() || self.drag.is_some();
        // The bar and its dot grow under the mouse.
        let part = ui
            .ctx()
            .animate_bool_with_time(response.id.with("grow"), is_active, SEEK_GROW);
        let growth = egui::emath::easing::cubic_out(part);
        let label_opacity = egui::emath::easing::quadratic_out(part);
        let height = egui::lerp(4.0..=6.0, growth);
        let line = Rect::from_center_size(area.center(), vec2(area.width(), height));
        let mut position = self.drag.unwrap_or_else(|| player.position()) as f64;
        let rest = self.glide.as_ref().and_then(Glide::rest);
        if let Some(rest) = rest.filter(|_| self.drag.is_none()) {
            position += rest;
            ui.ctx().request_repaint();
        } else {
            self.glide = None;
        }
        let part = (position / duration as f64).clamp(0.0, 1.0) as f32;
        let end = left + (right - left) * part;
        ui.painter()
            .rect_filled(line, height / 2.0, Color32::from_white_alpha(60));
        draw_played(ui, line.with_max_x(end));
        let x_at = |time: i64| {
            left + (right - left) * (time as f64 / duration as f64).clamp(0.0, 1.0) as f32
        };
        for gap in player.gaps().list() {
            let Some(first) = gap.first else { continue };
            let mark = Rect::from_center_size(pos2(x_at(first), y), vec2(3.0, height + 6.0));
            ui.painter().rect_filled(mark, 1.0, WARNING);
        }
        if let Some(comparison) = view.comparison {
            // How far it is, on a line of its own.
            let line = Rect::from_min_max(pos2(left, y - 12.0), pos2(right, y - 9.0));
            let done = line.with_max_x(x_at(comparison.reached()));
            ui.painter()
                .rect_filled(line, 1.0, Color32::from_white_alpha(40));
            ui.painter().rect_filled(done, 1.0, SUBTITLES);
            let mut last = f32::NEG_INFINITY;
            for time in comparison.differences() {
                let x = x_at(time);
                // Thousands of marks at the same place look like one.
                if x - last >= 1.0 {
                    let mark = Rect::from_center_size(pos2(x, y - 10.5), vec2(2.0, 9.0));
                    ui.painter().rect_filled(mark, 0.0, WARNING);
                    last = x;
                }
            }
        }
        let radius = egui::lerp(6.0..=10.0, growth);
        self.playhead(ui, window, pos2(end, y), radius);
        let pointer = response.interact_pointer_pos().or(response.hover_pos());
        if let Some(pointer) = pointer {
            self.hover = pointer.x.clamp(left, right);
        }
        let time = time_at(self.hover);
        player.want_thumbnail(is_active.then_some(time));
        if label_opacity > 0.0 {
            // It fades where the mouse was last.
            let mut painter = ui.painter().clone();
            painter.multiply_opacity(label_opacity);
            self.thumbnail(&painter, window, y, player, time);
            let size = vec2(64.0, 28.0);
            let center = pos2(beside(self.hover, size.x, left, right), y - TIME_ABOVE);
            let place = Rect::from_center_size(center, size);
            painter.rect_filled(place, size.y / 2.0, Color32::from_black_alpha(170));
            painter.text(
                place.center(),
                Align2::CENTER_CENTER,
                clock(time),
                FontId::proportional(14.0),
                Color32::WHITE,
            );
        }
    }

    /// Draws what the video shows around a time, above that time.
    fn thumbnail(
        &mut self,
        painter: &egui::Painter,
        window: Rect,
        y: f32,
        player: &Player,
        time: i64,
    ) {
        let context = painter.ctx();
        let best = player.best_thumbnail(time);
        if let Some(key) = best
            && self
                .thumbnail
                .as_ref()
                .is_none_or(|(shown, _)| *shown != key)
            && let Some(picture) = player.load_thumbnail(key)
        {
            let size = [picture.width, picture.height];
            let image = egui::ColorImage::from_rgb(size, &picture.rgb);
            let options = egui::TextureOptions::LINEAR;
            let texture = context.load_texture("thumbnail", image, options);
            self.thumbnail = Some((key, texture));
        }
        // The last one stays while it fades.
        let id = Id::unique("thumbnail");
        let opacity = context.animate_bool_with_time(id, best.is_some(), SEEK_GROW);
        let Some((_, texture)) = &self.thumbnail else {
            return;
        };
        let bottom = y - THUMBNAIL_ABOVE;
        let room = THUMBNAIL.min(vec2(
            window.width() - 2.0 * EDGE,
            bottom - window.top() - 8.0,
        ));
        if opacity == 0.0 || room.min_elem() < 40.0 {
            return;
        }
        let size = texture.resolution_vec2();
        let size = (size * (room / size).min_elem()).round();
        let (left, right) = (window.left() + EDGE, window.right() - EDGE);
        let center = beside(self.hover, size.x, left, right);
        let place = Rect::from_min_size(pos2(center - size.x / 2.0, bottom - size.y), size);
        let place = place.round_to_pixels(context.pixels_per_point());
        let mut painter = painter.clone();
        painter.multiply_opacity(opacity);
        let shadow = egui::Shadow {
            offset: [0, 2],
            blur: 12,
            spread: 0,
            color: Color32::from_black_alpha(115),
        };
        painter.add(shadow.as_shape(place, THUMBNAIL_CORNER));
        let whole = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        painter.add(
            egui::epaint::RectShape::filled(place, THUMBNAIL_CORNER, Color32::WHITE)
                .with_texture(texture.id(), whole),
        );
        let border = Stroke::new(2.0, Color32::from_white_alpha(235));
        painter.rect_stroke(place, THUMBNAIL_CORNER, border, StrokeKind::Inside);
    }

    /// A dot, which grows to show how far the keyboard has jumped.
    fn playhead(&self, ui: &Ui, window: Rect, center: Pos2, radius: f32) {
        let shown = self.skip.as_ref().filter(|skip| skip.is_shown());
        if let Some(skip) = shown {
            let left = SKIP_SHOWN.saturating_sub(skip.last.elapsed());
            ui.ctx().request_repaint_after(left);
        }
        let part = ui
            .ctx()
            .animate_bool_with_time(Id::unique("skip"), shown.is_some(), SKIP_GROW);
        let growth = egui::emath::easing::cubic_out(part);
        let Some(skip) = self.skip.as_ref().filter(|_| growth > 0.0) else {
            ui.painter().circle_filled(center, radius, PLAYED);
            return;
        };
        let mut job = egui::text::LayoutJob::default();
        let format = egui::TextFormat {
            font_id: FontId::proportional(14.0),
            color: Color32::WHITE,
            coords: egui::epaint::text::VariationCoords::new([(b"wght", 700.0)]),
            ..Default::default()
        };
        job.append(&skip_label(skip.seconds), 0.0, format);
        let label = ui.fonts_mut(|fonts| fonts.layout_job(job));
        let full = vec2((label.size().x + 18.0).max(38.0), 32.0);
        // It swells a little beyond its size, at first and with each jump more.
        let bounce = if skip.is_more {
            skip.last.elapsed().as_secs_f32() / SKIP_GROW
        } else {
            part
        };
        if bounce < 1.0 {
            ui.ctx().request_repaint();
        }
        let swell = 1.0 + 0.14 * (bounce.min(1.0) * std::f32::consts::PI).sin();
        let size = Vec2::splat(2.0 * radius) * (1.0 - growth) + full * growth * swell;
        // It stays inside the window at both ends of the bar.
        let room = window.shrink2(vec2(size.x / 2.0 + 2.0, 0.0));
        let center = pos2(center.x.max(room.left()).min(room.right()), center.y);
        let place = Rect::from_center_size(center, size);
        let start = egui::lerp(place.x_range(), FADE_START);
        ui.painter_at(place.expand(1.0).with_max_x(start))
            .rect_filled(place, size.y / 2.0, PLAYED);
        // The rest of the shape in thin strips, each a bit more pink. Nothing
        // overlaps, which would show while it fades.
        let strips = 8;
        let x_at = |strip: i32| egui::lerp(start..=place.right(), strip as f32 / strips as f32);
        for strip in 0..strips {
            let clip =
                place
                    .expand(1.0)
                    .with_min_x(x_at(strip))
                    .with_max_x(if strip + 1 == strips {
                        place.right() + 1.0
                    } else {
                        x_at(strip + 1)
                    });
            let part = (strip + 1) as f32 / strips as f32 * growth;
            let color = PLAYED.lerp_to_gamma(PLAYED_END, part);
            ui.painter_at(clip).rect_filled(place, size.y / 2.0, color);
        }
        let mut painter = ui.painter().clone();
        painter.multiply_opacity(growth);
        painter.galley(center - label.size() / 2.0, label, Color32::WHITE);
    }
}

/// Something to choose in a menu.
struct Row {
    label: String,
    /// Why it cannot be chosen.
    obstacle: Option<String>,
    is_on: bool,
    action: Action,
}

/// A list above a button that opens it. `corner` is the top right one of the
/// controls.
fn menu(ui: &mut Ui, corner: Pos2, rows: Vec<Row>, color: Color32, actions: &mut Vec<Action>) {
    const ROW: f32 = 40.0;
    let window = ui.max_rect();
    let bottom = corner.y - 32.0;
    let most = (bottom - window.top() - EDGE).max(ROW);
    let height = (ROW * rows.len() as f32 + 16.0).min(most);
    let width = 360f32.min(window.width() - 2.0 * EDGE);
    let place = Rect::from_min_max(
        pos2(corner.x - width, bottom - height),
        pos2(corner.x, bottom),
    );
    ui.interact(place, Id::unique("menu"), Sense::click());
    ui.painter()
        .rect_filled(place, 12.0, Color32::from_black_alpha(215));
    let inside = place.shrink2(vec2(0.0, 8.0));
    let mut content = ui.new_child(egui::UiBuilder::new().max_rect(inside));
    content.spacing_mut().item_spacing = Vec2::ZERO;
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(&mut content, |ui| {
            for row in rows {
                let can_choose = row.obstacle.is_none();
                let sense = if can_choose {
                    Sense::click()
                } else {
                    Sense::hover()
                };
                let (place, response) = ui.allocate_exact_size(vec2(width, ROW), sense);
                if can_choose && response.hovered() {
                    ui.painter().rect_filled(place, 0.0, HOVER);
                }
                if response.clicked() {
                    actions.push(row.action);
                }
                let start = place.left_center() + vec2(34.0, 0.0);
                if row.is_on {
                    ui.painter()
                        .circle_filled(start - vec2(16.0, 0.0), 4.0, color);
                }
                let room = width - 34.0 - 14.0;
                let ink = if can_choose { Color32::WHITE } else { FAINT };
                let label = layout_line(ui, &row.label, 14.0, ink, room);
                let mut lines = vec![label];
                if let Some(obstacle) = &row.obstacle {
                    lines.push(layout_line(ui, obstacle, 11.0, WARNING, room));
                }
                let height: f32 = lines.iter().map(|line| line.size().y).sum();
                let mut y = start.y - height / 2.0;
                for line in lines {
                    let next = y + line.size().y;
                    ui.painter().galley(pos2(start.x, y), line, ink);
                    y = next;
                }
            }
        });
}

/// How far a jump went, such as +5.
fn skip_label(seconds: i64) -> String {
    let sign = if seconds < 0 { '\u{2212}' } else { '+' };
    format!("{sign}{}", seconds.abs())
}

/// A time for people to read, such as 1:02:03.
pub fn clock(nanos: i64) -> String {
    let seconds = nanos.max(0) / 1_000_000_000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

pub(super) fn text(
    ui: &Ui,
    place: Pos2,
    align: Align2,
    text: &str,
    size: f32,
    color: Color32,
) -> Rect {
    ui.painter()
        .text(place, align, text, FontId::proportional(size), color)
}

/// Words on one line, which are cut if they are too long.
pub(super) fn layout_line(
    ui: &Ui,
    words: &str,
    size: f32,
    color: Color32,
    width: f32,
) -> Arc<egui::Galley> {
    let font = FontId::proportional(size);
    let mut job = egui::text::LayoutJob::simple_singleline(words.into(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    ui.fonts_mut(|fonts| fonts.layout_job(job))
}

fn pill(ui: &Ui, place: Rect) {
    ui.painter().rect_filled(place, HEIGHT / 2.0, PILL);
}

/// A round button without a picture. Returns whether it was clicked.
fn button(ui: &Ui, place: Rect, name: &str) -> bool {
    let response = ui.interact(place, Id::unique(name), Sense::click());
    if response.hovered() {
        ui.painter()
            .circle_filled(place.center(), HEIGHT / 2.0 - 4.0, HOVER);
    }
    response.clicked()
}

/// What a button does, and its key, in a small box around `center`.
pub(super) fn hint(ui: &Ui, center: Pos2, label: &str, key: Option<&str>) {
    let layout = |words: &str, size: f32| {
        let font = FontId::proportional(size);
        ui.painter()
            .layout_no_wrap(words.into(), font, Color32::WHITE)
    };
    let label = layout(label, 13.0);
    let key = key.map(|key| layout(key, 11.0));
    let key_width = key.as_ref().map_or(0.0, |_| 24.0);
    let size = vec2(label.size().x + key_width + 20.0, 24.0);
    let place = Rect::from_center_size(center, size);
    ui.painter()
        .rect_filled(place, 12.0, Color32::from_black_alpha(170));
    let start = place.left_center() + vec2(10.0, -label.size().y / 2.0);
    ui.painter().galley(start, label, Color32::WHITE);
    if let Some(key) = key {
        let frame = place.right_center() - vec2(18.0, 0.0);
        let frame = Rect::from_center_size(frame, Vec2::splat(16.0));
        let stroke = Stroke::new(1.0, Color32::from_white_alpha(150));
        ui.painter()
            .rect_stroke(frame, 4.0, stroke, StrokeKind::Inside);
        let start = frame.center() - key.size() / 2.0;
        ui.painter().galley(start, key, Color32::WHITE);
    }
}

/// The middle for something of this width, which should be at `x` but has to stay
/// between two edges.
fn beside(x: f32, width: f32, left: f32, right: f32) -> f32 {
    let first = left + width / 2.0;
    x.clamp(first, (right - width / 2.0).max(first))
}

/// The box for the pictures above the seek bar in pixels. They are a little larger
/// than they are shown, so that they stay sharp.
pub(super) fn thumbnail_box(scale: f32) -> (usize, usize) {
    let size = THUMBNAIL * scale.max(4.0 / 3.0);
    (size.x.round() as usize, size.y.round() as usize)
}

fn seek_bar_y(window: Rect) -> f32 {
    window.bottom() - EDGE - HEIGHT - 16.0
}

/// A button with words on it, which starts at `min`.
pub(super) fn word_button(ui: &Ui, min: Pos2, label: &str, is_main: bool) -> (Rect, bool) {
    let color = if is_main { Color32::WHITE } else { CREAM };
    let galley = ui
        .painter()
        .layout_no_wrap(label.into(), FontId::proportional(15.0), color);
    let place = Rect::from_min_size(min, vec2(galley.size().x + 36.0, 40.0));
    let response = ui.interact(place, Id::unique(label), Sense::click());
    let fill = match (is_main, response.hovered()) {
        (true, false) => VIDEO,
        (true, true) => Color32::from_rgb(0xff, 0x5a, 0x30),
        (false, false) => Color32::from_white_alpha(20),
        (false, true) => Color32::from_white_alpha(40),
    };
    ui.painter().rect_filled(place, 20.0, fill);
    ui.painter()
        .galley(place.center() - galley.size() / 2.0, galley, color);
    (place, response.clicked())
}

/// Makes the picture darker behind the controls.
fn shade(ui: &Ui, window: Rect) {
    let gradient = |from: f32, to: f32, strength: u8| {
        let mut mesh = egui::Mesh::default();
        for (y, color) in [
            (from, Color32::TRANSPARENT),
            (to, Color32::from_black_alpha(strength)),
        ] {
            mesh.colored_vertex(pos2(window.left(), y), color);
            mesh.colored_vertex(pos2(window.right(), y), color);
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(1, 2, 3);
        ui.painter().add(mesh);
    };
    gradient(window.bottom() - 150.0, window.bottom(), 150);
    gradient(window.top() + 90.0, window.top(), 130);
}

/// The played part of the seek bar, which turns pink towards its end.
fn draw_played(ui: &Ui, line: Rect) {
    let painter = ui.painter();
    let fade = line.with_min_x(egui::lerp(line.x_range(), FADE_START));
    // Rectangles are moved to whole pixels, but not meshes.
    let fade = fade.round_to_pixels(ui.ctx().pixels_per_point());
    let round = (line.height() / 2.0) as u8;
    let corners = egui::CornerRadius {
        nw: round,
        sw: round,
        ..Default::default()
    };
    // The playhead covers the other end.
    painter.rect_filled(line.with_max_x(fade.left()), corners, PLAYED);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(fade.left_top(), PLAYED);
    mesh.colored_vertex(fade.left_bottom(), PLAYED);
    mesh.colored_vertex(fade.right_top(), PLAYED_END);
    mesh.colored_vertex(fade.right_bottom(), PLAYED_END);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    painter.add(mesh);
}

/// Draws a sign with a soft shadow around it, so that it can be seen on
/// anything.
fn sign(ui: &Ui, shapes: Vec<egui::Shape>) {
    let shadow = (-2..=2).flat_map(|x| (-2..=2).map(move |y| (x, y)));
    for (x, y) in shadow {
        // Many faint copies look like a blurred one.
        let weight = |by: i32| {
            let bell = |by: i32| (-0.5 * (by * by) as f32).exp();
            bell(by) / (-2..=2).map(bell).sum::<f32>()
        };
        let part = 1.0 - (-SHADOW * weight(x) * weight(y)).exp();
        let black = Color32::from_black_alpha((part * 255.0).round() as u8);
        for shape in &shapes {
            let mut shape = shape.clone();
            shape.translate(vec2(x as f32, y as f32) * SHADOW_SIZE);
            if let egui::Shape::Text(text) = &mut shape {
                text.override_text_color = Some(black);
            } else {
                egui::epaint::shape_transform::adjust_colors(&mut shape, move |color| {
                    if *color != Color32::TRANSPARENT {
                        *color = black;
                    }
                });
            }
            ui.painter().add(shape);
        }
    }
    ui.painter().extend(shapes);
}

fn draw_play(center: Pos2) -> Vec<egui::Shape> {
    let points = [vec2(-6.0, -9.0), vec2(10.0, 0.0), vec2(-6.0, 9.0)].map(|by| center + by);
    vec![egui::Shape::convex_polygon(
        points.into(),
        Color32::WHITE,
        Stroke::NONE,
    )]
}

/// For how many seconds the sign in the middle has been there.
fn flash_age(start: Instant) -> f32 {
    start.elapsed().as_secs_f32()
}

/// How far the sign in the middle is there, from 0 to 1.
fn flash_presence(age: f32) -> f32 {
    // Fast at first, and then slower and slower.
    let ease = |part: f32| 1.0 - (1.0 - part.clamp(0.0, 1.0)).powi(5);
    ease(age / FLASH_IN) - ease((age - FLASH_STAY) / FLASH_OUT)
}

/// A sign for play with all sides alike, for a circle of this radius. The
/// corners on the left are round, and the tip is nearly sharp.
pub(super) fn rounded_triangle(center: Pos2, radius: f32) -> Vec<Pos2> {
    use std::f32::consts::{FRAC_PI_3, PI};
    // Where the corners are rounded from, by how much, and between which
    // directions the outline turns there.
    let corners = [
        (vec2(-0.328, -0.444), 0.076, -PI, -FRAC_PI_3),
        (vec2(0.55, 0.0), 0.015, -FRAC_PI_3, FRAC_PI_3),
        (vec2(-0.328, 0.444), 0.076, FRAC_PI_3, PI),
    ];
    let steps = 8;
    let mut points = Vec::new();
    for (corner, round, from, to) in corners {
        for step in 0..=steps {
            let angle = egui::lerp(from..=to, step as f32 / steps as f32);
            points.push(center + (corner + round * Vec2::angled(angle)) * radius);
        }
    }
    points
}

fn draw_pause(center: Pos2) -> Vec<egui::Shape> {
    let bar = |x| {
        let bar = Rect::from_center_size(center + vec2(x, 0.0), vec2(5.0, 18.0));
        egui::Shape::rect_filled(bar, 1.0, Color32::WHITE)
    };
    [-5.0, 5.0].map(bar).into()
}

fn arc(center: Pos2, radius: f32, from: f32, to: f32, stroke: Stroke) -> egui::Shape {
    let steps = 16;
    let point = |step: i32| {
        let angle = from + (to - from) * step as f32 / steps as f32;
        center + radius * Vec2::angled(angle)
    };
    egui::Shape::line((0..=steps).map(point).collect(), stroke)
}

fn draw_speaker(center: Pos2, level: f32) -> Vec<egui::Shape> {
    let white = Color32::WHITE;
    let stroke = Stroke::new(2.0, white);
    let cone = [
        vec2(-10.0, -3.0),
        vec2(-1.0, -9.0),
        vec2(-1.0, 9.0),
        vec2(-10.0, 3.0),
    ];
    let cone = cone.map(|by| center + by).to_vec();
    if level <= 0.0 {
        let cross = center + vec2(8.0, 0.0);
        let line = |y: f32| {
            egui::Shape::line_segment([cross + vec2(-3.5, -y), cross + vec2(3.5, y)], stroke)
        };
        return vec![
            egui::Shape::closed_line(cone, stroke),
            line(-3.5),
            line(3.5),
        ];
    }
    let mut shapes = vec![
        egui::Shape::convex_polygon(cone, white, stroke),
        arc(center + vec2(1.0, 0.0), 4.5, -1.0, 1.0, stroke),
    ];
    if level > 0.5 {
        shapes.push(arc(center + vec2(1.0, 0.0), 9.0, -1.0, 1.0, stroke));
    }
    shapes
}

/// Two arrows, away from each other to make something larger, or towards each
/// other to make it smaller.
pub(super) fn draw_arrows(center: Pos2, is_large: bool, scale: f32) -> Vec<egui::Shape> {
    let stroke = Stroke::new(2.0, Color32::WHITE);
    // How far the point and the other end are from the center.
    let (point, end, arm) = if is_large {
        (1.0, 9.0, 6.5)
    } else {
        (9.0, 2.0, -5.5)
    };
    let arrow = |sign: Vec2| {
        let tip = center + sign * point * scale;
        let head = vec![
            tip + vec2(sign.x * arm * scale, 0.0),
            tip,
            tip + vec2(0.0, sign.y * arm * scale),
        ];
        [
            egui::Shape::line_segment([tip, center + sign * end * scale], stroke),
            egui::Shape::line(head, stroke),
        ]
    };
    [vec2(1.0, -1.0), vec2(-1.0, 1.0)]
        .into_iter()
        .flat_map(arrow)
        .collect()
}

/// "CC" in a frame, which is filled while subtitles are on.
fn draw_captions(ui: &Ui, center: Pos2, is_on: bool, opacity: f32) -> Vec<egui::Shape> {
    let white = Color32::WHITE.gamma_multiply(opacity);
    let frame = Rect::from_center_size(center, vec2(22.0, 17.0));
    let ink = if is_on { DARK } else { white };
    let frame = if is_on {
        egui::Shape::rect_filled(frame.expand(1.0), 2.5, white)
    } else {
        let stroke = Stroke::new(2.0, white);
        egui::Shape::rect_stroke(frame, 1.5, stroke, StrokeKind::Middle)
    };
    let format = egui::TextFormat {
        font_id: FontId::proportional(10.5),
        color: ink,
        coords: egui::epaint::text::VariationCoords::new([(b"wght", 800.0)]),
        extra_letter_spacing: 0.5,
        ..Default::default()
    };
    let mut job = egui::text::LayoutJob::default();
    job.append("CC", 0.0, format);
    let label = ui.fonts_mut(|fonts| fonts.layout_job(job));
    // The box of the letters has room for others, so their own one counts.
    let start = center - label.mesh_bounds.center().to_vec2();
    vec![frame, egui::Shape::galley(start, label, ink)]
}

/// What can be chosen, with "Off" first.
fn subtitle_rows(tracks: Vec<SubtitleTrack>, current: Option<SubtitleId>) -> Vec<Row> {
    let off = Row {
        label: "Off".into(),
        obstacle: None,
        is_on: current.is_none(),
        action: Action::Subtitles(None),
    };
    let rows = tracks.into_iter().map(|track| Row {
        label: track.label,
        obstacle: track.obstacle,
        is_on: current == Some(track.id),
        action: Action::Subtitles(Some(track.id)),
    });
    std::iter::once(off).chain(rows).collect()
}

/// A signal with a peak, and the number of gaps if there are any.
fn draw_tracer(ui: &Ui, center: Pos2, gaps: usize) {
    let points = [
        (-10.0, 2.0),
        (-5.0, 2.0),
        (-2.0, -8.0),
        (3.0, 8.0),
        (6.0, 2.0),
        (10.0, 2.0),
    ];
    let points = points.map(|(x, y)| center + vec2(x, y)).to_vec();
    let line = egui::Shape::line(points, Stroke::new(2.0, Color32::WHITE));
    sign(ui, vec![line]);
    if gaps > 0 {
        let place = center + vec2(11.0, -11.0);
        ui.painter().circle_filled(place, 8.0, WARNING);
        let label = if gaps > 9 {
            "9+".into()
        } else {
            gaps.to_string()
        };
        text(ui, place, Align2::CENTER_CENTER, &label, 11.0, DARK);
    }
}

/// Two halves of a picture.
fn draw_compare(center: Pos2, is_on: bool) -> Vec<egui::Shape> {
    let color = if is_on { SUBTITLES } else { Color32::WHITE };
    let frame = Rect::from_center_size(center, vec2(20.0, 15.0));
    let stroke = Stroke::new(2.0, color);
    vec![
        egui::Shape::rect_stroke(frame, 2.0, stroke, StrokeKind::Middle),
        egui::Shape::rect_filled(frame.with_min_x(center.x), 0.0, color),
    ]
}

fn draw_note(center: Pos2) -> Vec<egui::Shape> {
    let stroke = Stroke::new(2.0, Color32::WHITE);
    let line =
        |from: Vec2, to: Vec2| egui::Shape::line_segment([center + from, center + to], stroke);
    let dot = |at: Vec2| egui::Shape::circle_filled(center + at, 3.5, Color32::WHITE);
    vec![
        line(vec2(-3.0, 6.0), vec2(-3.0, -8.0)),
        line(vec2(8.0, 4.0), vec2(8.0, -10.0)),
        line(vec2(-3.0, -8.0), vec2(8.0, -10.0)),
        dot(vec2(-6.0, 6.0)),
        dot(vec2(5.0, 4.0)),
    ]
}

fn spinner(ui: &Ui, center: Pos2) {
    let start = ui.input(|input| input.time) as f32 * 5.0;
    ui.painter().add(arc(
        center,
        24.0,
        start,
        start + 4.5,
        Stroke::new(4.0, Color32::WHITE),
    ));
    ui.ctx().request_repaint();
}

/// The circle in the middle opens a file, and what else can be done is where the
/// controls would be.
fn start_screen(ui: &Ui, window: Rect, view: &View, actions: &mut Vec<Action>) {
    let center = ring::center(window, 52.0 + 40.0);
    let area = Rect::from_center_size(center, Vec2::splat(2.0 * ring::RADIUS));
    let response = ui
        .interact(area, Id::unique("open"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let is_held = view.held.is_some();
    let part = ui.ctx().animate_bool_with_time(
        response.id.with("swell"),
        response.hovered() || is_held,
        SEEK_GROW,
    );
    let growth = egui::emath::easing::cubic_out(part);
    let scale = 1.0 + 0.05 * growth;
    let white = (36.0 * growth).round() as u8;
    ui.painter().circle_filled(
        center,
        ring::RADIUS * scale,
        Color32::from_white_alpha(white),
    );
    let (sign, title, note, color) = match (view.held, view.error) {
        (Some(path), _) => {
            let title = if path.is_dir() {
                "Drop to check this folder"
            } else {
                "Drop to play"
            };
            let name = path.file_name().unwrap_or(path.as_os_str());
            let name = name.to_string_lossy().into_owned();
            (Sign::Drop, title, name, ring::GREY)
        }
        (None, Some(error)) => {
            let note = format!("{}: {error}", view.name);
            (Sign::Trouble, "This file cannot be opened", note, WARNING)
        }
        (None, None) => {
            let note = "or click the circle, Ctrl+O".to_owned();
            (Sign::Play, "Drop a video or a folder", note, ring::GREY)
        }
    };
    ring::draw(ui, center, sign, scale);
    ring::words(ui, center, title, &[(&note, color)]);
    if response.clicked() {
        actions.push(Action::OpenFile);
    }

    let mut right = window.right() - EDGE;
    let tools = [
        ("Update tracers", Action::ShowUpdate),
        ("Check a folder", Action::ChooseFolder),
    ];
    for (label, action) in tools {
        let words = layout_line(ui, label, 14.0, Color32::WHITE, f32::INFINITY);
        let size = vec2(14.0 + 22.0 + 10.0 + words.size().x + 18.0, HEIGHT);
        let place =
            Rect::from_min_size(pos2(right - size.x, window.bottom() - EDGE - HEIGHT), size);
        right = place.left();
        let response = ui.interact(place, Id::unique(label), Sense::click());
        if response.hovered() {
            ui.painter().rect_filled(place, HEIGHT / 2.0, HOVER);
        }
        let sign = place.left_center() + vec2(25.0, 0.0);
        ui.painter().extend(match action {
            Action::ShowUpdate => draw_update(sign, 1.0),
            _ => draw_folder(sign),
        });
        let start = pos2(place.left() + 46.0, place.center().y - words.size().y / 2.0);
        ui.painter().galley(start, words, Color32::WHITE);
        if response.clicked() {
            actions.push(action);
        }
    }
}

/// Two arrows that follow each other around a circle.
pub(super) fn draw_update(center: Pos2, scale: f32) -> Vec<egui::Shape> {
    let stroke = Stroke::new(2.0, Color32::WHITE);
    let half = |side: f32| {
        let at = |x: f32, y: f32| center + vec2(x, y) * side * scale;
        let from = if side > 0.0 {
            0.0
        } else {
            std::f32::consts::PI
        };
        let corner = vec![at(-6.7, -8.3), at(-6.7, -4.0), at(-2.4, -4.0)];
        [
            // From the right end over the top to the arrow on the left.
            arc(center, 7.8 * scale, from - 0.13, from - 2.6, stroke),
            egui::Shape::line(corner, stroke),
        ]
    };
    [1.0, -1.0].into_iter().flat_map(half).collect()
}

/// A folder with a tick.
fn draw_folder(center: Pos2) -> Vec<egui::Shape> {
    let stroke = Stroke::new(2.0, Color32::WHITE);
    let at = |x: f32, y: f32| center + vec2(x, y);
    let outline = [
        at(-8.5, -6.5),
        at(-3.0, -6.5),
        at(-0.8, -4.0),
        at(8.5, -4.0),
        at(8.5, 7.0),
        at(-8.5, 7.0),
    ];
    let tick = [at(-3.2, 1.5), at(-0.9, 3.8), at(3.6, -0.8)];
    vec![
        egui::Shape::closed_line(outline.to_vec(), stroke),
        egui::Shape::line(tick.to_vec(), stroke),
    ]
}

/// Tells which tracer stopped, and on what.
fn gap_screen(ui: &Ui, window: Rect, player: &Player, gap: &Gap, actions: &mut Vec<Action>) {
    let title = match gap.tracer {
        Some(tracer) => format!("{tracer} cannot play this yet"),
        None if gap.kind == GapKind::NoTracer => {
            format!("There is no tracer for {} yet", gap.codec)
        }
        // Uncompressed video needs none.
        None => format!("The player cannot show this {} yet", gap.codec),
    };
    let detail = match gap.tracer {
        Some(_) => format!("{}: {}", gap.codec, gap.what),
        None if gap.kind != GapKind::NoTracer => gap.what.clone(),
        None => "The file can be read, but nothing can decode its pictures".into(),
    };
    let has_sound = player
        .streams()
        .iter()
        .any(|stream| stream.kind == StreamKind::Audio);
    let rest = match player.audio() {
        Some(_) => "The sound plays on",
        None if has_sound => "The sound cannot be played either",
        None => "The file has no sound",
    };
    // The controls need the lower part.
    let center = ring::trouble(ui, window, 78.0 + 14.0 + 40.0 + COVERED);
    let detail = detail.lines().next().unwrap_or_default();
    let notes = [(detail, WARNING), (rest, ring::GREY)];
    let below = ring::words(ui, center, &title, &notes);
    let labels = ["Look for an update", "Copy gap list"];
    match ring::buttons(ui, pos2(center.x, below + 14.0), &labels) {
        Some(0) => actions.push(Action::ShowUpdate),
        Some(_) => actions.push(Action::Copy(player.gaps().report())),
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_times() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(754_900_000_000), "12:34");
        assert_eq!(clock(3_723_000_000_000), "1:02:03");
        assert_eq!(clock(-5), "0:00");
    }

    #[test]
    fn sign_pops_up_stays_and_goes() {
        assert_eq!(flash_presence(0.0), 0.0);
        assert!(flash_presence(0.05) > 0.4);
        assert_eq!(flash_presence(0.5), 1.0);
        assert!(flash_presence(FLASH_STAY + 0.05) < 0.5);
        assert_eq!(flash_presence(FLASH_STAY + FLASH_OUT), 0.0);
    }

    #[test]
    fn jumps_in_a_row_add_up() {
        let mut controls = Controls::default();
        let mut label = |seconds| {
            controls.skip(seconds);
            skip_label(controls.skip.as_ref().unwrap().seconds)
        };
        assert_eq!([5, 5, 10].map(&mut label), ["+5", "+10", "+20"]);
        assert_eq!([-5, -5].map(&mut label), ["\u{2212}5", "\u{2212}10"]);
        controls.skip.as_mut().unwrap().last -= SKIP_SHOWN;
        controls.skip(-5);
        assert_eq!(controls.skip.unwrap().seconds, -5);
    }

    #[test]
    fn playhead_glides_to_its_place() {
        let mut controls = Controls::default();
        controls.glide(10, 1_010);
        let rest = controls.glide.as_ref().unwrap().rest().unwrap();
        assert!((-1000.0..-500.0).contains(&rest), "{rest}");
        // Going back at once leaves nearly nothing to do.
        controls.glide(1_010, 10);
        let glide = controls.glide.as_mut().unwrap();
        assert!((0.0..500.0).contains(&glide.offset), "{}", glide.offset);
        glide.start -= Duration::from_secs(1);
        assert_eq!(glide.rest(), None);
    }

    /// The volume control alone in a window, with a mouse.
    struct Bench {
        context: egui::Context,
        controls: Controls,
        time: f64,
    }

    impl Bench {
        const MIN: Pos2 = pos2(68.0, 340.0);

        fn new() -> Bench {
            Bench {
                context: egui::Context::default(),
                controls: Controls::default(),
                time: 0.0,
            }
        }

        /// Lets half a second pass after the events.
        fn pass(&mut self, events: &[egui::Event]) -> (Rect, Vec<Action>) {
            let view = View {
                name: "Moonforge",
                volume: 0.5,
                is_muted: false,
                is_fullscreen: false,
                is_panel_open: false,
                area: [0.0; 4],
                refresh_rate: None,
                file_size: None,
                opacity: 1.0,
                error: None,
                comparison: None,
                has_folder: false,
                held: None,
                taken: 0.0,
            };
            let mut place = Rect::NOTHING;
            let mut actions = Vec::new();
            for frame in 0..10 {
                self.time += 0.05;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 400.0))),
                    time: Some(self.time),
                    events: if frame == 0 { events.to_vec() } else { vec![] },
                    ..Default::default()
                };
                let _ = self.context.run_ui(input, |ui| {
                    let volume = self.controls.volume(ui, Self::MIN, &view, &mut actions);
                    place = volume;
                });
            }
            (place, actions)
        }

        fn press(&mut self, pos: Pos2, pressed: bool) -> (Rect, Vec<Action>) {
            self.pass(&[egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }])
        }
    }

    /// Clicks the video a few times, and returns what was asked for in between
    /// and after each step of 50 ms.
    fn click_video(clicks: &[usize]) -> Vec<(usize, Action)> {
        let context = egui::Context::default();
        let mut controls = Controls::default();
        let mut found = Vec::new();
        let pos = pos2(400.0, 200.0);
        for frame in 0..40 {
            let mut events = vec![egui::Event::PointerMoved(pos)];
            if clicks.contains(&frame) {
                events.extend([true, false].map(|pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }));
            }
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 400.0))),
                time: Some(1.0 + frame as f64 * 0.05),
                events,
                ..Default::default()
            };
            let mut actions = Vec::new();
            let _ = context.run_ui(input, |ui| {
                let sense = Sense::click_and_drag();
                let video = ui.interact(ui.max_rect(), Id::unique("video"), sense);
                controls.click_video(ui, &video, &mut actions);
            });
            found.extend(actions.into_iter().map(|action| (frame, action)));
        }
        found
    }

    #[test]
    fn one_click_pauses_and_two_do_not() {
        let once = click_video(&[5]);
        assert!(
            matches!(once[..], [(11 | 12, Action::TogglePlay)]),
            "{once:?}"
        );
        assert_eq!(click_video(&[5, 9]), [(9, Action::ToggleFullscreen)]);
        // Slow clicks are single ones.
        let slow = click_video(&[5, 20]);
        assert_eq!(slow.len(), 2);
        assert!(slow.iter().all(|(_, action)| *action == Action::TogglePlay));
        // A third one belongs to the first two.
        assert_eq!(click_video(&[5, 8, 11]), [(8, Action::ToggleFullscreen)]);
    }

    const FULL: f32 = HEIGHT + VOLUME_SLIDER;

    #[test]
    fn volume_opens_only_under_the_mouse() {
        let mut bench = Bench::new();
        assert_eq!(bench.pass(&[]).0.size(), Vec2::splat(HEIGHT));
        // Where the slider would be, but the button is still round.
        let slider = Bench::MIN + vec2(90.0, 24.0);
        let moved = |pos| [egui::Event::PointerMoved(pos)];
        assert_eq!(bench.pass(&moved(slider)).0.width(), HEIGHT);
        let speaker = Bench::MIN + vec2(24.0, 24.0);
        assert_eq!(bench.pass(&moved(speaker)).0.width(), FULL);
        assert_eq!(bench.pass(&moved(slider)).0.width(), FULL);
        assert_eq!(bench.pass(&[egui::Event::PointerGone]).0.width(), HEIGHT);
    }

    #[test]
    fn volume_stays_open_while_dragged() {
        let mut bench = Bench::new();
        bench.pass(&[egui::Event::PointerMoved(Bench::MIN + vec2(24.0, 24.0))]);
        let slider = Bench::MIN + vec2(76.0, 24.0);
        bench.pass(&[egui::Event::PointerMoved(slider)]);
        let (_, actions) = bench.press(slider, true);
        assert_eq!(actions.last(), Some(&Action::Volume(0.5)));
        let away = pos2(700.0, 50.0);
        let (place, actions) = bench.pass(&[egui::Event::PointerMoved(away)]);
        assert_eq!(place.width(), FULL);
        assert_eq!(actions.last(), Some(&Action::Volume(1.0)));
        assert!(bench.controls.is_busy());
        assert_eq!(bench.press(away, false).0.width(), HEIGHT);
        assert!(!bench.controls.is_busy());
    }

    #[test]
    fn clicking_the_speaker_mutes() {
        let mut bench = Bench::new();
        let speaker = Bench::MIN + vec2(24.0, 24.0);
        bench.pass(&[egui::Event::PointerMoved(speaker)]);
        bench.press(speaker, true);
        assert_eq!(bench.press(speaker, false).1, [Action::ToggleMute]);
    }
}
