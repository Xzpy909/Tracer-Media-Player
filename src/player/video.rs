//! The thread that decodes the pictures.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{Decoded, Lane, SECOND, Shared, Shown, State};
use crate::gaps::{Gap, GapKind};
use crate::media::{Packet, Picture, SubtitleDecoder, Trouble, TroubleKind, VideoDecoder};
use subtitle_tracer::Item;

/// Pictures to have ready.
pub(super) const PICTURES_AHEAD: usize = 6;
/// After so many packets without a picture there is no hope, if all failed.
const HOPELESS: u32 = 8;
/// So many late pictures in a row are not an accident.
const TOO_MANY_LATE: u32 = 48;

/// What to know about a packet until its picture comes out.
struct Times {
    /// `None` if it is not to be shown.
    shown: Option<(i64, i64)>,
    /// Whether the file has no time for it. Then it follows the picture that is
    /// shown before it, whatever the order in the file.
    is_open: bool,
    bytes: usize,
    is_key: bool,
}

struct Work<'a> {
    shared: &'a Shared,
    decoder: Option<VideoDecoder>,
    /// Finds out which captions there are.
    captions: Option<SubtitleDecoder>,
    stream: usize,
    generation: u64,
    target: i64,
    times: HashMap<i64, Times>,
    next_tag: i64,
    /// Where a packet without a time goes.
    next_time: i64,
    /// When the last picture ends that came out.
    last_end: i64,
    frame_duration: Option<i64>,
    /// The newest picture before the target. If there are no more, it is the
    /// one to show.
    skipped: Option<Arc<Shown>>,
    /// Whether a picture came out since the last jump.
    has_picture: bool,
    /// Packets that failed before any picture came out at all.
    failed: u32,
    has_ever_worked: bool,
    late: u32,
    /// Time that decoding took lately, and how many pictures that gave.
    busy: Duration,
    decoded: u32,
    /// Time that decoding took since the last picture.
    spent: Duration,
    /// Whether the last picture came out just before, without another packet.
    is_together: bool,
}

/// Decodes until the player closes.
pub(super) fn decode(shared: &Shared) {
    let stream = shared.lock().video.stream.clone();
    let Some(stream) = stream else { return };
    let decoder = match VideoDecoder::new(&stream) {
        Ok(decoder) => Some(decoder),
        Err(trouble) => {
            let mut state = shared.lock();
            state.gaps.add_trouble(&stream, trouble, None, None);
            state.is_video_hopeless = true;
            None
        }
    };
    let mut work = Work {
        shared,
        decoder,
        captions: SubtitleDecoder::for_captions(&stream),
        stream: stream.index,
        generation: 0,
        target: 0,
        times: HashMap::new(),
        next_tag: 0,
        next_time: 0,
        last_end: 0,
        frame_duration: stream.video.as_ref().and_then(|video| video.frame_duration),
        skipped: None,
        has_picture: false,
        failed: 0,
        has_ever_worked: false,
        late: 0,
        busy: Duration::ZERO,
        decoded: 0,
        spent: Duration::ZERO,
        is_together: false,
    };
    work.run();
}

impl Work<'_> {
    fn run(&mut self) {
        loop {
            let mut state = self.shared.lock();
            while !state.is_closing
                && state.generation == self.generation
                && state.video.packets.is_empty()
                && !(state.is_read && !state.is_video_done)
            {
                state = self.shared.wait(state);
            }
            if state.is_closing {
                return;
            }
            if state.generation != self.generation {
                self.generation = state.generation;
                self.target = state.target;
                self.next_time = state.target;
                self.last_end = state.target;
                drop(state);
                self.times.clear();
                self.skipped = None;
                self.has_picture = false;
                self.spent = Duration::ZERO;
                self.late = 0;
                if let Some(decoder) = &mut self.decoder {
                    decoder.reset();
                }
                if let Some(captions) = &mut self.captions {
                    captions.reset();
                }
                continue;
            }
            let packet = state.video.packets.pop_front();
            drop(state);
            self.shared.changed.notify_all();
            match packet {
                Some(packet) => {
                    self.find_captions(&packet);
                    self.take(packet);
                }
                None => self.finish(),
            }
        }
    }

    /// Looks for captions, so that they can be chosen. They are read again
    /// for that, because their time has nothing to do with that of the pictures
    /// around them.
    fn find_captions(&mut self, packet: &Packet) {
        let Some(captions) = &mut self.captions else {
            return;
        };
        let time = packet.time.unwrap_or(self.next_time);
        if captions.decode(packet, time).is_err() {
            self.captions = None;
            return;
        }
        while let Some(item) = captions.next_item() {
            if let Item::Screen(screen) = item
                && !screen.cues.is_empty()
                && self
                    .shared
                    .subtitles
                    .add_channel(self.stream, screen.channel)
            {
                (self.shared.wake)();
            }
        }
    }

    fn take(&mut self, packet: Packet) {
        let Some(decoder) = &mut self.decoder else {
            return;
        };
        let time = packet.time.unwrap_or(self.next_time);
        // Without any hint, it is film.
        let duration = packet.duration.or(self.frame_duration).filter(|&d| d > 0);
        let end = time + duration.unwrap_or(SECOND / 24);
        self.next_time = end;
        let shown = (time.max(packet.shown.start), end.min(packet.shown.end));
        let shown = Some(shown).filter(|(start, end)| start < end);
        let tag = self.next_tag;
        self.next_tag += 1;
        let times = Times {
            shown,
            is_open: packet.time.is_none(),
            bytes: packet.data.len(),
            is_key: packet.is_key,
        };
        self.times.insert(tag, times);
        // Packets that never give a picture must not pile up.
        self.times.retain(|&known, _| known + 256 > tag);
        if packet.is_key {
            self.shared.lock().measures.add_key(time);
        }
        let start = Instant::now();
        let result = decoder.decode(&packet.data, tag, packet.time);
        self.spend(start.elapsed());
        if let Err(trouble) = result {
            self.report(trouble, Some(time));
        }
        self.drain();
    }

    /// Passes on all pictures that are ready.
    fn drain(&mut self) {
        self.is_together = false;
        loop {
            let Some(decoder) = &mut self.decoder else {
                return;
            };
            let start = Instant::now();
            let next = decoder.next_picture();
            self.spend(start.elapsed());
            match next {
                Ok(Some(picture)) => {
                    if !self.pass_on(picture) {
                        return;
                    }
                }
                Ok(None) => return,
                Err(trouble) => return self.report(trouble, None),
            }
        }
    }

    /// Returns whether to go on, which makes no sense after a jump.
    fn pass_on(&mut self, picture: Picture) -> bool {
        self.has_picture = true;
        self.has_ever_worked = true;
        self.decoded += 1;
        let mut times = match picture.tag {
            Some(tag) => self.times.remove(&tag),
            None => Some(Times {
                shown: Some((0, self.frame_duration.unwrap_or(SECOND / 24))),
                is_open: true,
                bytes: 0,
                is_key: false,
            }),
        };
        if let Some(times) = &mut times
            && let Some((start, end)) = &mut times.shown
        {
            if times.is_open {
                (*start, *end) = (self.last_end, self.last_end + *end - *start);
            }
            self.last_end = *end;
        }
        self.keep_time(times.as_ref());
        let Some((time, end)) = times.and_then(|times| times.shown) else {
            return true;
        };
        if picture.is_damaged {
            self.report(Trouble::damaged_picture(), Some(time));
        }
        let shown = Arc::new(Shown { picture, time, end });
        if end <= self.target {
            self.skipped = Some(shown);
            return true;
        }
        self.skipped = None;
        self.push(shown)
    }

    fn spend(&mut self, time: Duration) {
        self.busy += time;
        self.spent += time;
    }

    /// Notes what a picture took.
    fn keep_time(&mut self, times: Option<&Times>) {
        let picture = Decoded {
            time: times.and_then(|times| times.shown).map(|(time, _)| time),
            millis: std::mem::take(&mut self.spent).as_secs_f32() * 1000.0,
            bytes: times.map_or(0, |times| times.bytes),
            is_key: times.is_some_and(|times| times.is_key),
        };
        let together = std::mem::replace(&mut self.is_together, true);
        let mut state = self.shared.lock();
        state.measures.add_picture(picture, together);
    }

    fn push(&mut self, shown: Arc<Shown>) -> bool {
        let mut state = self.shared.lock();
        while !state.is_closing
            && state.generation == self.generation
            && state.pictures.len() >= PICTURES_AHEAD
        {
            state = self.shared.wait(state);
        }
        if state.is_closing || state.generation != self.generation {
            return false;
        }
        state.last = state.last.max(shown.end);
        state.is_video_hopeless = false;
        self.watch_speed(&mut state, &shown);
        let is_first = state.pictures.is_empty();
        state.pictures.push_back(shown);
        self.shared.start_if_ready(&state);
        drop(state);
        if is_first {
            (self.shared.wake)();
        }
        true
    }

    /// Notices when the tracer cannot keep up.
    fn watch_speed(&mut self, state: &mut State, shown: &Shown) {
        let clock = self.shared.output.lock().clock;
        let is_late = clock.is_running() && shown.end < clock.at(Instant::now());
        self.late = if is_late { self.late + 1 } else { 0 };
        state.measures.late += u64::from(is_late);
        if self.late == TOO_MANY_LATE
            && let Some(stream) = &state.video.stream
        {
            let speed = f64::from(self.decoded) / self.busy.as_secs_f64().max(1e-9);
            let needed = SECOND as f64 / (shown.end - shown.time).max(1) as f64;
            let gap = Gap {
                kind: GapKind::Slow,
                tracer: stream.codec.tracer(),
                stream: Some(stream.index),
                codec: stream.codec_name.clone(),
                variant: String::new(),
                what: format!("{speed:.0} pictures per second, but it needs {needed:.0}"),
                first: Some(shown.time),
                packet: None,
                count: 1,
            };
            state.gaps.add(gap);
        }
        if self.busy > Duration::from_secs(5) {
            self.busy /= 2;
            self.decoded /= 2;
        }
    }

    fn report(&mut self, trouble: Trouble, time: Option<i64>) {
        // The first pictures after a jump may refer to some before it.
        if trouble.kind == TroubleKind::Missing && !self.has_picture && self.target > 0 {
            return;
        }
        let mut state = self.shared.lock();
        let State {
            gaps,
            video: Lane {
                stream: Some(stream),
                ..
            },
            ..
        } = &mut *state
        else {
            return;
        };
        gaps.add_trouble(stream, trouble, time, None);
        self.failed += u32::from(!self.has_ever_worked);
        let becomes_hopeless =
            !self.has_ever_worked && self.failed >= HOPELESS && !state.is_video_hopeless;
        if becomes_hopeless {
            state.is_video_hopeless = true;
            self.shared.start_if_ready(&state);
        }
        drop(state);
        if becomes_hopeless {
            (self.shared.wake)();
        }
    }

    /// Gets the last pictures out at the end of the file.
    fn finish(&mut self) {
        if let Some(decoder) = &mut self.decoder {
            decoder.flush();
        }
        self.drain();
        if let Some(shown) = self.skipped.take() {
            self.push(shown);
        }
        let mut state = self.shared.lock();
        if state.generation == self.generation {
            state.is_video_done = true;
            state.is_video_hopeless |= !self.has_ever_worked;
            self.shared.start_if_ready(&state);
        }
        drop(state);
        (self.shared.wake)();
    }
}
