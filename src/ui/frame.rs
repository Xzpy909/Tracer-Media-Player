//! What Windows would draw around the window: the buttons at the top right, what
//! moves the window, and the edges that resize it.

use egui::{Color32, Id, PointerButton, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use winit::window::ResizeDirection;

use super::controls::{Action, EDGE, HOVER, View};

/// Height of the buttons, and the width of each.
pub(super) const HEIGHT: f32 = 36.0;
const WIDTH: f32 = 40.0;
/// How much of the top right corner the buttons take up.
pub(super) const BUTTONS: f32 = 2.0 * WIDTH + EDGE;
/// Where things below the buttons can start.
pub(super) const BELOW: f32 = EDGE + HEIGHT + 8.0;
const CLOSE: Color32 = Color32::from_rgb(0xe8, 0x11, 0x23);
/// How close to the edge the mouse resizes the window, and near a corner in
/// both directions.
const GRIP: f32 = 5.0;
const CORNER: f32 = 14.0;

/// The empty parts of the window move it. What is drawn later lies above this.
pub(super) fn body(ui: &Ui, window: Rect, view: &View, actions: &mut Vec<Action>) {
    let response = ui.interact(window, Id::unique("move body"), Sense::drag());
    grab(&response, view, actions);
    top(ui, window, view, actions);
}

/// Dragging this moves the window.
pub(super) fn grab(area: &egui::Response, view: &View, actions: &mut Vec<Action>) {
    if !view.is_fullscreen && area.drag_started_by(PointerButton::Primary) {
        actions.push(Action::MoveWindow);
    }
}

/// The top of the window also does what a title bar does with clicks.
pub(super) fn top(ui: &Ui, window: Rect, view: &View, actions: &mut Vec<Action>) {
    if view.is_fullscreen {
        return;
    }
    let area = window.with_max_y(window.top() + EDGE + HEIGHT);
    let response = ui.interact(area, Id::unique("move window"), Sense::click_and_drag());
    grab(&response, view, actions);
    if response.double_clicked() {
        actions.push(Action::ToggleMaximize);
    } else if response.secondary_clicked()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        actions.push(Action::WindowMenu(pointer));
    }
}

/// Minimize and close.
pub(super) fn buttons(ui: &Ui, window: Rect, view: &View, actions: &mut Vec<Action>) {
    if view.is_fullscreen {
        return;
    }
    let corner = pos2(window.right() - BUTTONS, window.top() + EDGE);
    let minimize = Rect::from_min_size(corner, vec2(WIDTH, HEIGHT));
    let close = minimize.translate(vec2(WIDTH, 0.0));
    // They can be hit up to the edge of the screen.
    let areas = [
        minimize.with_min_y(window.top()),
        close.with_min_y(window.top()).with_max_x(window.right()),
    ];
    if button(ui, minimize, areas[0], "minimize", HOVER) {
        actions.push(Action::Minimize);
    }
    draw_minimize(ui, minimize.center());
    if button(ui, close, areas[1], "close", CLOSE) {
        actions.push(Action::CloseWindow);
    }
    draw_close(ui, close.center());
}

/// A button without a picture, which can be hit in all of `area`. Returns
/// whether it was clicked.
fn button(ui: &Ui, place: Rect, area: Rect, name: &str, hover: Color32) -> bool {
    let response = ui.interact(area, Id::unique(name), Sense::click());
    if response.hovered() {
        let spot = place.shrink(3.0);
        ui.painter().rect_filled(spot, spot.height() / 2.0, hover);
    }
    response.clicked()
}

const LINE: Stroke = Stroke {
    width: 1.5,
    color: Color32::WHITE,
};
/// Below each line, so that it can be seen on a bright picture.
const SHADOW: Stroke = Stroke {
    width: 4.0,
    color: Color32::from_black_alpha(55),
};

fn draw_minimize(ui: &Ui, center: Pos2) {
    for stroke in [SHADOW, LINE] {
        let size = vec2(11.0 + stroke.width - LINE.width, stroke.width);
        let line = Rect::from_center_size(center, size);
        ui.painter()
            .rect_filled(line, stroke.width / 2.0, stroke.color);
    }
}

fn draw_close(ui: &Ui, center: Pos2) {
    for stroke in [SHADOW, LINE] {
        for y in [-5.0, 5.0] {
            ui.painter()
                .line_segment([center + vec2(-5.0, y), center + vec2(5.0, -y)], stroke);
        }
    }
}

/// Which edge or corner of a window of this size the mouse is on.
pub(super) fn edge_at(
    x: f64,
    y: f64,
    width: u32,
    height: u32,
    scale: f64,
) -> Option<ResizeDirection> {
    let (grip, corner) = (f64::from(GRIP) * scale, f64::from(CORNER) * scale);
    let (right, bottom) = (f64::from(width) - x, f64::from(height) - y);
    if x.min(y).min(right).min(bottom) >= grip {
        return None;
    }
    let is_left = x < corner;
    let is_right = right <= corner;
    Some(match (y < corner, bottom <= corner) {
        (true, _) if is_left => ResizeDirection::NorthWest,
        (true, _) if is_right => ResizeDirection::NorthEast,
        (_, true) if is_left => ResizeDirection::SouthWest,
        (_, true) if is_right => ResizeDirection::SouthEast,
        (true, _) => ResizeDirection::North,
        (_, true) => ResizeDirection::South,
        _ if is_left => ResizeDirection::West,
        _ => ResizeDirection::East,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_edges_and_corners() {
        let at = |x, y| edge_at(x, y, 800, 600, 1.0);
        assert_eq!(at(400.0, 300.0), None);
        assert_eq!(at(10.0, 10.0), None);
        assert_eq!(at(400.0, 0.0), Some(ResizeDirection::North));
        assert_eq!(at(400.0, 599.0), Some(ResizeDirection::South));
        assert_eq!(at(0.0, 300.0), Some(ResizeDirection::West));
        assert_eq!(at(799.0, 300.0), Some(ResizeDirection::East));
        assert_eq!(at(10.0, 2.0), Some(ResizeDirection::NorthWest));
        assert_eq!(at(797.0, 12.0), Some(ResizeDirection::NorthEast));
        assert_eq!(at(2.0, 590.0), Some(ResizeDirection::SouthWest));
        assert_eq!(at(790.0, 598.0), Some(ResizeDirection::SouthEast));
        assert_eq!(
            edge_at(8.0, 300.0, 800, 600, 2.0),
            Some(ResizeDirection::West)
        );
    }
}
