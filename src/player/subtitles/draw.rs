//! The thread that draws the subtitles.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use ass_tracer::{Frame, Renderer, StyleOverrides};
use subtitle_tracer::{Item, Picture};

use super::super::{Shared, Step};
use super::fonts::Fonts;
use super::timeline::{Pictures, Timeline};
use super::{Overlay, OverlayPart, SubtitleId, SubtitleView};
use crate::media::{SubtitleDecoder, Trouble};

/// Draws until the player closes.
pub fn draw(shared: &Shared) {
    let subtitles = &shared.subtitles;
    let mut artist = Artist::default();
    loop {
        let mut state = subtitles.lock();
        while !state.is_closing && !state.is_dirty {
            state = subtitles.wait(state);
        }
        if state.is_closing {
            return;
        }
        state.is_dirty = false;
        let selected = state.selected;
        let view = state.view.filter(|_| state.is_shown);
        drop(state);
        let mut troubles = Vec::new();
        let overlay = match (view, selected) {
            (Some(view), Some(_)) => {
                let mut timeline = subtitles.timeline();
                let start = Instant::now();
                let overlay = artist.draw(&mut timeline, view, &mut troubles);
                drop(timeline);
                let time = start.elapsed();
                shared.lock().measures.add(Step::Subtitles, time);
                overlay
            }
            _ => artist.clear(),
        };
        for (trouble, time) in troubles {
            if let Some(stream) = stream_of(shared, selected) {
                shared.add_subtitle_gap(&stream, trouble, Some(time));
            }
        }
        let Some(overlay) = overlay else { continue };
        let mut state = subtitles.lock();
        // Another track may have been chosen in the meantime.
        if state.selected == selected {
            state.overlay = Arc::new(overlay);
            state.version += 1;
            // What is too much for one picture comes with the next one, which
            // nothing else asks for while paused.
            state.is_dirty = true;
            drop(state);
            (shared.wake)();
        }
    }
}

fn stream_of(shared: &Shared, id: Option<SubtitleId>) -> Option<crate::media::Stream> {
    let subtitles = &shared.subtitles;
    let index = id?.stream;
    let streams = subtitles.streams.get(index).cloned();
    streams.or_else(|| {
        let file = index.checked_sub(subtitles.streams.len())?;
        subtitles
            .lock()
            .files
            .get(file)
            .map(|(stream, _)| stream.clone())
    })
}

/// What stays the same between two pictures.
#[derive(Default)]
struct Artist {
    epoch: u64,
    text: Option<Text>,
    pictures: Option<PictureCursor>,
    /// Whether the last overlay was empty.
    is_empty: bool,
    /// Which picture was drawn last, and how.
    last: Option<(u64, SubtitleView)>,
}

struct Text {
    fonts: Fonts,
    /// How many events were searched for fonts.
    searched: usize,
    /// How many fonts the renderer has.
    given: usize,
    renderer: Renderer,
    /// Whether the last picture is still to be seen.
    is_shown: bool,
}

impl Artist {
    /// Nothing is to be seen. Returns an empty overlay if that is new.
    fn clear(&mut self) -> Option<Overlay> {
        self.last = None;
        if let Some(text) = &mut self.text {
            text.is_shown = false;
        }
        self.finish(Vec::new())
    }

    fn finish(&mut self, parts: Vec<OverlayPart>) -> Option<Overlay> {
        let was_empty = std::mem::replace(&mut self.is_empty, parts.is_empty());
        (!was_empty || !self.is_empty).then_some(Overlay { parts })
    }

    /// Returns the overlay if it is not the same as before.
    fn draw(
        &mut self,
        timeline: &mut Timeline,
        view: SubtitleView,
        troubles: &mut Vec<(Trouble, i64)>,
    ) -> Option<Overlay> {
        if self.epoch != timeline.epoch {
            *self = Artist {
                epoch: timeline.epoch,
                ..Artist::default()
            };
        }
        if let Some(pictures) = &timeline.pictures {
            return self.draw_picture(pictures, view, troubles);
        }
        let text = self.text.get_or_insert_with(|| {
            let mut fonts = Fonts::new(timeline.language.as_deref());
            timeline.fonts.drain(..).for_each(|font| fonts.add(font));
            fonts.add_for_styles(&timeline.script);
            let mut renderer = Renderer::new(view.size.0, view.size.1);
            renderer.set_default_font("Roboto");
            Text {
                fonts,
                searched: 0,
                given: 0,
                renderer,
                is_shown: false,
            }
        });
        let frame = text.draw(timeline, view)?;
        let parts = crop(frame).into_iter().collect();
        self.finish(parts)
    }

    fn draw_picture(
        &mut self,
        pictures: &Pictures,
        view: SubtitleView,
        troubles: &mut Vec<(Trouble, i64)>,
    ) -> Option<Overlay> {
        let cursor = self.pictures.get_or_insert_with(PictureCursor::default);
        let found = cursor.at(pictures, view.time, troubles);
        let number = found.map_or(0, |(number, _)| number);
        // The time alone changes nothing.
        let key = (number, SubtitleView { time: 0, ..view });
        if self.last == Some(key) {
            return None;
        }
        self.last = Some(key);
        let parts = found.map_or(Vec::new(), |(_, picture)| {
            place_picture(picture, pictures.size, view)
        });
        self.finish(parts)
    }
}

impl Text {
    fn draw(&mut self, timeline: &mut Timeline, view: SubtitleView) -> Option<Frame> {
        for event in &timeline.script.events[self.searched..] {
            self.fonts.add_for_event(event);
        }
        self.searched = timeline.script.events.len();
        for font in &self.fonts.data[self.given..] {
            self.renderer.add_font(font);
        }
        self.given = self.fonts.data.len();
        self.renderer.set_size(view.size.0, view.size.1);
        let mut overrides = StyleOverrides::default();
        overrides.raised = f64::from(view.covered / view.size.1.max(1) as f32).min(1.0);
        self.renderer.set_overrides(overrides);
        let time = view.time / 1_000_000;
        if std::mem::replace(&mut self.is_shown, true) {
            self.renderer.render_if_changed(&timeline.script, time)
        } else {
            // It may be the same as before it was hidden.
            Some(self.renderer.render(&timeline.script, time))
        }
    }
}

/// Cuts off what is empty around the text. Nothing is left if there is none.
fn crop(frame: Frame) -> Option<OverlayPart> {
    let (width, height) = (frame.width as usize, frame.height as usize);
    let row = |y: usize| &frame.pixels[y * width * 4..(y + 1) * width * 4];
    let is_used = |y: &usize| row(*y).iter().any(|&byte| byte != 0);
    let top = (0..height).find(is_used)?;
    let bottom = (top..height).rev().find(is_used)? + 1;
    let (mut left, mut right) = (width, 0);
    for y in top..bottom {
        let mut pixels = row(y).as_chunks::<4>().0.iter();
        if let Some(x) = pixels.position(|pixel| *pixel != [0; 4]) {
            left = left.min(x);
        }
        let mut pixels = row(y).as_chunks::<4>().0.iter();
        if let Some(x) = pixels.rposition(|pixel| *pixel != [0; 4]) {
            right = right.max(x + 1);
        }
    }
    let rows = (top..bottom).flat_map(|y| &row(y)[left * 4..right * 4]);
    Some(OverlayPart {
        place: [
            left as f32 / width as f32,
            top as f32 / height as f32,
            (right - left) as f32 / width as f32,
            (bottom - top) as f32 / height as f32,
        ],
        size: [right - left, bottom - top],
        pixels: rows.copied().collect(),
    })
}

/// Splits a picture where at least `gap` rows are empty. A sign at the top and a
/// line at the bottom often come as one tall picture.
fn split_rows(pixels: &[u8], width: usize, gap: usize) -> Vec<Range<usize>> {
    let mut blocks: Vec<Range<usize>> = Vec::new();
    for (row, pixels) in pixels.chunks_exact(width * 4).enumerate() {
        if pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0) {
            continue;
        }
        match blocks.last_mut() {
            Some(last) if row - last.end < gap.max(1) => last.end = row + 1,
            _ => blocks.push(row..row + 1),
        }
    }
    // The outer edges stay, or lines would jump with the height of their letters.
    if let Some(first) = blocks.first_mut() {
        first.start = 0;
    }
    if let Some(last) = blocks.last_mut() {
        last.end = pixels.len() / (width * 4);
    }
    blocks
}

/// Finds the place of a picture on the video. It can be made for a larger video
/// whose black bars were cut off.
fn place_picture(
    picture: &Picture,
    video: Option<(u32, u32)>,
    view: SubtitleView,
) -> Vec<OverlayPart> {
    let (width, height) = (picture.width.max(1) as f32, picture.height.max(1) as f32);
    let (video_width, video_height) =
        video.map_or((width, height), |(w, h)| (w.max(1) as f32, h.max(1) as f32));
    // The pictures of a DVD fill any video, whatever the shape of their pixels.
    let is_dvd = picture.width == 720 && matches!(picture.height, 480 | 576);
    let (across, down) = (video_width / width, video_height / height);
    let (across, down) = if is_dvd {
        (across, down)
    } else {
        (across.max(down), across.max(down))
    };
    // As parts of the video from here on.
    let scale = [across / video_width, down / video_height];
    let start = [
        (1.0 - width * scale[0]) / 2.0,
        (1.0 - height * scale[1]) / 2.0,
    ];
    let border = [
        view.border.0 / view.size.0.max(1) as f32,
        view.border.1 / view.size.1.max(1) as f32,
    ];
    // Everything has to stay inside of the window, and above the controls.
    let least = [-border[0], -border[1]];
    let covered = view.covered / view.size.1.max(1) as f32;
    let most = [
        1.0 + border[0],
        if covered > 0.0 {
            1.0 - covered
        } else {
            1.0 + border[1]
        },
    ];
    let parts = picture.parts.iter();
    let parts = parts.filter(|part| {
        let count = part.width as usize * part.height as usize * 4;
        count > 0 && count == part.pixels.len()
    });
    let mut parts: Vec<OverlayPart> = parts
        .flat_map(|part| {
            let width = part.width as usize;
            let blocks = split_rows(&part.pixels, width, picture.height as usize / 5);
            blocks.into_iter().map(move |rows| OverlayPart {
                place: [
                    start[0] + part.x as f32 * scale[0],
                    start[1] + (part.y as f32 + rows.start as f32) * scale[1],
                    part.width as f32 * scale[0],
                    rows.len() as f32 * scale[1],
                ],
                size: [width, rows.len()],
                pixels: part.pixels[rows.start * width * 4..rows.end * width * 4].to_vec(),
            })
        })
        .collect();
    // Lines can be parts of their own, so those at the top move together, and those
    // at the bottom too.
    let (mut top, mut bottom): (Vec<_>, Vec<_>) = parts
        .iter_mut()
        .partition(|part| part.place[1] + part.place[3] / 2.0 < 0.5);
    for group in [&mut top, &mut bottom] {
        for axis in 0..2 {
            let ends = group
                .iter()
                .map(|part| part.place[axis] + part.place[axis + 2]);
            let end = ends.fold(f32::MIN, f32::max);
            let first = group.iter().map(|part| part.place[axis]);
            let first = first.fold(f32::MAX, f32::min);
            let by = (most[axis] - end).min(0.0).max(least[axis] - first);
            group.iter_mut().for_each(|part| part.place[axis] += by);
        }
    }
    parts
}

/// Decodes the packets around the current time.
#[derive(Default)]
struct PictureCursor {
    decoder: Option<SubtitleDecoder>,
    /// The packet that was decoded last.
    at: Option<(i64, u32)>,
    /// The time that was last asked for.
    time: i64,
    /// What came out, with a number for each.
    decoded: VecDeque<(u64, Picture)>,
    count: u64,
}

impl PictureCursor {
    /// The picture that is visible at a time, and its number.
    fn at(
        &mut self,
        pictures: &Pictures,
        time: i64,
        troubles: &mut Vec<(Trouble, i64)>,
    ) -> Option<(u64, &Picture)> {
        if time < self.time {
            self.at = None;
            self.decoded.clear();
        }
        self.time = time;
        let (&last, _) = pictures.packets.range(..=(time, u32::MAX)).next_back()?;
        if self.at.is_none_or(|at| at < last) {
            self.decode(pictures, last, troubles);
        }
        // What starts later is kept.
        while self.decoded.get(1).is_some_and(|next| next.1.start <= time) {
            self.decoded.pop_front();
        }
        let (number, picture) = self.decoded.front()?;
        let is_visible = picture.start <= time && picture.end.is_none_or(|end| time < end);
        is_visible.then_some((*number, picture))
    }

    fn decode(
        &mut self,
        pictures: &Pictures,
        last: (i64, u32),
        troubles: &mut Vec<(Trouble, i64)>,
    ) {
        if self.decoder.is_none() {
            let made =
                SubtitleDecoder::with_format(pictures.format, &pictures.config, pictures.size);
            match made {
                Ok(decoder) => self.decoder = Some(decoder),
                Err(trouble) => troubles.push((trouble, last.0)),
            }
        }
        let Some(decoder) = &mut self.decoder else {
            // One report is enough.
            self.at = Some((i64::MAX, 0));
            return;
        };
        // Back to where nothing before matters, or to where it stopped.
        let mut first = None;
        for (&key, packet) in pictures.packets.range(..=last).rev() {
            if self.at.is_some_and(|at| key <= at) {
                break;
            }
            first = Some(key);
            if pictures.format.is_key(&packet.data) {
                decoder.reset();
                break;
            }
        }
        let Some(first) = first else { return };
        for (&(time, number), packet) in pictures.packets.range(first..=last) {
            let result = decoder.decode_data(&packet.data, None, time, packet.duration);
            if let Err(trouble) = result {
                troubles.push((trouble, time));
            }
            while let Some(item) = decoder.next_item() {
                if let Item::Picture(picture) = item {
                    self.count += 1;
                    self.decoded.push_back((self.count, picture));
                }
            }
            self.at = Some((time, number));
        }
    }
}

#[cfg(test)]
mod tests {
    use ass_tracer::Script;

    use super::*;

    fn view(size: (u32, u32), border: (f32, f32)) -> SubtitleView {
        SubtitleView {
            time: 0,
            size,
            border,
            covered: 0.0,
        }
    }

    fn picture(size: (u32, u32), place: [u32; 4]) -> Picture {
        let mut part = subtitle_tracer::Part::default();
        [part.x, part.y, part.width, part.height] = place;
        part.pixels = vec![255; (place[2] * place[3] * 4) as usize];
        let mut picture = Picture::default();
        (picture.width, picture.height) = size;
        picture.parts.push(part);
        picture
    }

    fn close(place: [f32; 4], expected: [f32; 4]) {
        let mut pairs = place.iter().zip(expected);
        assert!(pairs.all(|(a, b)| (a - b).abs() < 1e-4), "{place:?}");
    }

    #[test]
    fn keeps_text_above_the_controls() {
        let mut timeline = Timeline::default();
        let script = "[Script Info]\nPlayResX: 640\nPlayResY: 360\n[Events]\n\
            Dialogue: 0,0:00:00.00,0:01:00.00,Default,,0,0,0,,Whiplash\n";
        timeline.start_script(Script::parse(script.as_bytes()));
        let mut artist = Artist::default();
        let mut draw = |view: SubtitleView| artist.draw(&mut timeline, view, &mut Vec::new());
        let bottom = |overlay: Option<Overlay>| {
            let place = overlay.unwrap().parts[0].place;
            place[1] + place[3]
        };
        let low = view((640, 360), (0.0, 0.0));
        let high = SubtitleView {
            covered: 72.0,
            ..low
        };
        let first = bottom(draw(low));
        assert!(first > 0.85, "{first}");
        assert!(draw(low).is_none());
        let raised = bottom(draw(high));
        assert!(raised < 0.8, "{raised}");
        assert_eq!(bottom(draw(low)), first);
        // Another size of the window.
        let larger = bottom(draw(view((1280, 720), (0.0, 0.0))));
        assert!((larger - first).abs() < 0.01, "{larger}");
    }

    #[test]
    fn shows_the_same_text_again() {
        let mut timeline = Timeline::default();
        let script = "[Events]\nDialogue: 0,0:00:00.00,0:01:00.00,Default,,0,0,0,,Calypso\n";
        timeline.start_script(Script::parse(script.as_bytes()));
        let mut artist = Artist::default();
        let view = view((640, 360), (0.0, 0.0));
        let first = artist.draw(&mut timeline, view, &mut Vec::new()).unwrap();
        assert!(artist.clear().unwrap().parts.is_empty());
        let second = artist.draw(&mut timeline, view, &mut Vec::new()).unwrap();
        assert_eq!(first.parts[0].place, second.parts[0].place);
    }

    #[test]
    fn puts_pictures_on_the_video() {
        let picture = picture((1920, 1080), [480, 972, 960, 54]);
        let place = |video, view| place_picture(&picture, Some(video), view)[0].place;
        let same = place((1920, 1080), view((960, 540), (0.0, 0.0)));
        close(same, [0.25, 0.9, 0.5, 0.05]);
        // The black bars were cut off, and the window has them again.
        let bars = place((1920, 800), view((1920, 800), (0.0, 140.0)));
        close(bars, [0.25, 832.0 / 800.0, 0.5, 54.0 / 800.0]);
        // Without them there is less room.
        let tight = place((1920, 800), view((1920, 800), (0.0, 0.0)));
        close(tight, [0.25, 746.0 / 800.0, 0.5, 54.0 / 800.0]);
        // The controls cover the lower tenth.
        let mut covered = view((1920, 1080), (0.0, 0.0));
        covered.covered = 108.0;
        close(place((1920, 1080), covered), [0.25, 0.85, 0.5, 0.05]);
        // A smaller copy of the video.
        let small = place((1280, 720), view((1280, 720), (0.0, 0.0)));
        close(small, [0.25, 0.9, 0.5, 0.05]);
    }

    #[test]
    fn leaves_a_sign_at_the_top_in_place() {
        let mut both = picture((1920, 1080), [480, 972, 960, 54]);
        let sign = picture((1920, 1080), [480, 54, 960, 108]);
        both.parts.extend(sign.parts);
        let mut covered = view((1920, 1080), (0.0, 0.0));
        covered.covered = 108.0;
        let parts = place_picture(&both, Some((1920, 1080)), covered);
        close(parts[0].place, [0.25, 0.85, 0.5, 0.05]);
        close(parts[1].place, [0.25, 0.05, 0.5, 0.1]);
    }

    #[test]
    fn splits_a_sign_from_the_line_below() {
        let mut pixels = vec![0; 2 * 20 * 4];
        for row in [1, 2, 5, 17] {
            pixels[row * 2 * 4 + 3] = 255;
        }
        assert_eq!(split_rows(&pixels, 2, 4), [0..6, 17..20]);
        assert!(split_rows(&[0; 80], 2, 4).is_empty());
    }

    #[test]
    fn crops_to_what_is_visible() {
        let mut frame = Frame {
            width: 8,
            height: 4,
            pixels: vec![0; 8 * 4 * 4],
        };
        assert_eq!(crop(frame.clone()), None);
        frame.pixels[(8 + 2) * 4 + 3] = 9;
        frame.pixels[(16 + 5) * 4 + 3] = 9;
        let part = crop(frame).unwrap();
        assert_eq!(part.place, [0.25, 0.25, 0.5, 0.5]);
        assert_eq!(part.size, [4, 2]);
        assert_eq!(part.pixels[3], 9);
    }
}
