//! The thread that reads the chosen subtitles.

use std::sync::atomic::Ordering;
use std::time::Duration;

use ass_tracer::{Event, Script};
use subtitle_tracer::{Cue, Format, Item, Writing};

use super::super::{SECOND, Shared};
use super::SubtitleId;
use super::files::Content;
use crate::media::{
    Codec, Packet, Source, Stream, StreamKind, SubtitleDecoder, Trouble, TroubleKind,
};

/// How far before a jump to look first for text that is still visible.
const TEXT_LEAD: i64 = 60 * SECOND;
/// The same for captions, which are sent before they are shown.
const CAPTIONS_LEAD: i64 = 10 * SECOND;
/// How far to read ahead of the pictures for captions inside of the video.
const CAPTIONS_AHEAD: i64 = 20 * SECOND;
/// A jump by less than this waits for the reader to get there.
const SHORT: i64 = 10 * SECOND;

/// Reads until the player closes.
pub fn read(shared: &Shared) {
    let subtitles = &shared.subtitles;
    let mut change = 0;
    let mut track: Option<Track> = None;
    loop {
        let mut state = subtitles.lock();
        let is_idle = track.as_ref().is_none_or(|track| track.is_done);
        while !state.is_closing && state.change == change && is_idle {
            state = subtitles.wait(state);
        }
        if state.is_closing {
            return;
        }
        if state.change != change {
            change = state.change;
            let target = state.target;
            let selected = state.selected;
            subtitles.is_stopped.store(false, Ordering::Relaxed);
            drop(state);
            if track.as_ref().map(|track| track.id) != selected {
                track = selected.and_then(|id| Track::open(shared, id));
            }
            if let Some(track) = &mut track {
                track.go_to(target);
            }
            subtitles.redraw();
            continue;
        }
        let Some(track) = &mut track else { continue };
        if track.is_far_ahead() {
            // The time goes on without telling.
            let wait = Duration::from_millis(250);
            let _ = subtitles.changed.wait_timeout(state, wait);
            continue;
        }
        drop(state);
        if track.step() {
            subtitles.redraw();
        }
    }
}

/// What to do with the packets.
enum Work {
    Ass,
    /// Text and captions are decoded when they are read.
    Decode(Box<SubtitleDecoder>),
    /// Pictures only when they are drawn.
    Keep(Format),
}

struct Track<'a> {
    shared: &'a Shared,
    id: SubtitleId,
    stream: Stream,
    source: Option<(Source, Work)>,
    /// Captions inside of the video are only read around the current time,
    /// because that takes the whole video.
    is_video: bool,
    is_done: bool,
    /// What was read, as times in order that do not touch.
    known: Vec<(i64, i64)>,
    /// Where reading started, and how far it got.
    run: (i64, i64),
    /// A packet that was only looked at.
    waiting: Option<Packet>,
    errors: u32,
}

/// Formats that consist of pictures.
fn is_picture(format: Format) -> bool {
    matches!(
        format,
        Format::Pgs
            | Format::VobSub
            | Format::DvbSub
            | Format::Xsub
            | Format::Svcd
            | Format::Cvd
            | Format::TtmlPictures
    )
}

/// Formats without packets to start with.
fn has_screens(format: Format) -> bool {
    matches!(
        format,
        Format::Cea608Mp4
            | Format::Cea708Mp4
            | Format::Arib
            | Format::Teletext
            | Format::H264Captions
            | Format::HevcCaptions
            | Format::Mpeg2Captions
    )
}

impl<'a> Track<'a> {
    /// Gets a track ready. If it cannot be read, that goes to the gaps.
    fn open(shared: &'a Shared, id: SubtitleId) -> Option<Track<'a>> {
        let subtitles = &shared.subtitles;
        let video = subtitles.video().and_then(|stream| stream.video.as_ref());
        let shown = video.map_or((1920, 1080), |video| video.shown_size());
        let size = video.map(|video| (video.width, video.height));
        let first_file = subtitles.streams.len();
        let track = |stream: &Stream, source: Option<(Source, Work)>| Track {
            shared,
            id,
            stream: stream.clone(),
            is_video: stream.kind == StreamKind::Video,
            is_done: false,
            source,
            known: Vec::new(),
            run: (0, 0),
            waiting: None,
            errors: 0,
        };

        if let Some(index) = id.stream.checked_sub(first_file) {
            let (stream, content) = subtitles.lock().files.get(index)?.clone();
            let mut track = track(&stream, None);
            track.is_done = true;
            let mut timeline = subtitles.timeline();
            match &*content {
                Content::Script(script) => timeline.start_script(script.clone()),
                Content::Text(cues) => {
                    timeline.start_text(shown);
                    cues.iter().for_each(|cue| timeline.add_cue(cue));
                    drop(timeline);
                    cues.iter().for_each(|cue| track.watch(cue));
                }
                Content::Packets(packets) => {
                    timeline.start_pictures(packets.format, &packets.config, size);
                    if let Some(pictures) = &mut timeline.pictures {
                        for packet in &packets.packets {
                            pictures.add(packet.start, packet.duration, packet.data.clone());
                        }
                    }
                }
                Content::Nothing => return None,
            }
            return Some(track);
        }

        let stream = subtitles.streams.get(id.stream)?;
        let fail = |trouble| {
            shared.add_subtitle_gap(stream, trouble, None);
            None
        };
        let source = Source::open_stoppable(&subtitles.path, subtitles.is_stopped.clone());
        let mut source = match source {
            Ok(source) => source,
            // Another change came in between, and tries again.
            Err(_) if subtitles.is_stopped.load(Ordering::Relaxed) => return None,
            Err(error) => return fail(Trouble::new(TroubleKind::Damaged, error)),
        };
        source.select(&[id.stream]);
        let config = stream.config.as_deref().unwrap_or_default();
        let fonts = match stream.codec {
            Codec::Ass => source.fonts(),
            _ => Vec::new(),
        };
        let mut timeline = subtitles.timeline();
        let work = match stream.codec {
            Codec::Ass => {
                timeline.start_script(Script::parse(config));
                timeline.fonts.extend(fonts);
                Work::Ass
            }
            Codec::Subtitle(format) if is_picture(format) => {
                timeline.start_pictures(format, config, size);
                Work::Keep(format)
            }
            _ => {
                timeline.start_text(shown);
                let decoder = if stream.kind == StreamKind::Video {
                    SubtitleDecoder::for_captions(stream).map(Ok)?
                } else {
                    SubtitleDecoder::new(stream, size)
                };
                match decoder {
                    Ok(decoder) => Work::Decode(Box::new(decoder)),
                    Err(trouble) => {
                        drop(timeline);
                        return fail(trouble);
                    }
                }
            }
        };
        timeline.language = stream.language.clone();
        drop(timeline);
        Some(track(stream, Some((source, work))))
    }

    /// Makes sure that the subtitles around a time come first.
    fn go_to(&mut self, time: i64) {
        if self.source.is_none() {
            return;
        }
        if self.is_video {
            let mut timeline = self.shared.subtitles.timeline();
            let shown = self.stream.video.as_ref().map(|video| video.shown_size());
            timeline.start_text(shown.unwrap_or((1920, 1080)));
            drop(timeline);
            self.start(time);
            return;
        }
        let (start, end) = self.run;
        let is_near =
            !self.is_done && end > 0 && (start..end.saturating_add(SHORT)).contains(&time);
        let is_known = self
            .known
            .iter()
            .any(|&(start, end)| (start..end).contains(&time));
        if !is_near && !is_known {
            if end > start {
                self.leave();
            }
            self.start(time);
        }
    }

    /// Notes what was read, before going somewhere else.
    fn leave(&mut self) {
        // What is open would otherwise stay up to the next one that is known.
        if self.run.1 < i64::MAX && matches!(&self.source, Some((_, Work::Decode(_)))) {
            let mut timeline = self.shared.subtitles.timeline();
            timeline.change(self.run.1 / 1_000_000 + 1);
        }
        self.known.push(self.run);
        self.known.sort_unstable();
        let mut merged: Vec<(i64, i64)> = Vec::new();
        for &(start, end) in &self.known {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        self.known = merged;
    }

    /// Starts to read early enough to know what is visible at a time.
    fn start(&mut self, time: i64) {
        self.is_done = false;
        self.waiting = None;
        let Some((source, work)) = &mut self.source else {
            return;
        };
        let mut lead = match work {
            Work::Keep(_) => 0,
            Work::Decode(decoder) => {
                decoder.reset();
                if has_screens(decoder.format()) {
                    CAPTIONS_LEAD
                } else {
                    TEXT_LEAD
                }
            }
            Work::Ass => TEXT_LEAD,
        };
        loop {
            let from = (time - lead).max(0);
            self.run = (from, from);
            if source.seek(from).is_err() {
                // Nothing counts as read, so that the next jump tries again.
                self.run = (0, 0);
                return;
            }
            let Work::Keep(format) = work else { return };
            // The first packet has to be one that needs none before it.
            let packet = match source.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return,
                Err(_) => {
                    self.run = (0, 0);
                    return;
                }
            };
            let is_key = format.is_key(&packet.data);
            let start = packet.time.unwrap_or(from);
            self.waiting = Some(packet);
            if is_key || from == 0 {
                self.run = (start.min(from), start.min(from));
                return;
            }
            lead = (lead * 4).max(CAPTIONS_LEAD);
        }
    }

    /// Whether captions were read far enough for now.
    fn is_far_ahead(&self) -> bool {
        let position = self.shared.subtitles.position.load(Ordering::Relaxed);
        self.is_video && self.run.1 > position.saturating_add(CAPTIONS_AHEAD)
    }

    /// Reads one packet. Returns whether that may change what is visible.
    fn step(&mut self) -> bool {
        let Some((source, _)) = &mut self.source else {
            return false;
        };
        let packet = match self.waiting.take() {
            Some(packet) => Ok(Some(packet)),
            None => source.next_packet(),
        };
        match packet {
            Ok(Some(packet)) => {
                let time = packet.time.unwrap_or(self.run.1);
                self.run.1 = self.run.1.max(time);
                self.take(packet, time);
                let (start, end) = self.run;
                let mut known = self.known.iter();
                if known.any(|&(from, to)| start < from && from <= end && end <= to) {
                    self.finish_run();
                }
                return true;
            }
            Ok(None) => {}
            Err(_) if self.shared.subtitles.is_stopped.load(Ordering::Relaxed) => return false,
            Err(error) => {
                // The reader of the video logs what is wrong with the file.
                self.errors += 1;
                if !error.is_final && self.errors < 1000 {
                    return false;
                }
            }
        }
        if let Some((_, Work::Decode(decoder))) = &mut self.source {
            decoder.finish();
        }
        self.drain();
        self.run.1 = i64::MAX;
        self.finish_run();
        true
    }

    /// Goes on with what is still unknown.
    fn finish_run(&mut self) {
        if self.is_video {
            self.is_done = true;
            return;
        }
        self.leave();
        let gap = match self.known[..] {
            [(start, _), ..] if start > 0 => 0,
            [(_, end), ..] if end < i64::MAX => end,
            _ => {
                self.is_done = true;
                return;
            }
        };
        self.start(gap);
        // Whatever comes first, there is nothing before it.
        self.run.0 = self.run.0.min(gap);
    }

    fn take(&mut self, packet: Packet, time: i64) {
        let subtitles = &self.shared.subtitles;
        let result = match &mut self.source {
            Some((_, Work::Keep(_))) => {
                if let Some(pictures) = &mut subtitles.timeline().pictures {
                    pictures.add(time, packet.duration, packet.data);
                }
                return;
            }
            Some((_, Work::Ass)) => {
                let duration = packet.duration.unwrap_or(0);
                // Both ends are rounded, and not the time in between.
                let (start, end) = (time / 1_000_000, (time + duration) / 1_000_000);
                match Event::from_matroska(&packet.data, start, end - start) {
                    Some(event) => {
                        subtitles.timeline().add_event(event);
                        Ok(())
                    }
                    None => {
                        let what = "a packet has too few fields";
                        Err(Trouble::new(TroubleKind::Damaged, what))
                    }
                }
            }
            Some((_, Work::Decode(decoder))) => decoder.decode(&packet, time),
            None => return,
        };
        if let Err(trouble) = result {
            let shared = self.shared;
            shared.add_subtitle_gap(&self.stream, trouble, Some(time));
        }
        self.drain();
    }

    fn drain(&mut self) {
        let subtitles = &self.shared.subtitles;
        loop {
            let Some((_, Work::Decode(decoder))) = &mut self.source else {
                return;
            };
            let Some(item) = decoder.next_item() else {
                return;
            };
            match item {
                Item::Text(cue) => {
                    self.watch(&cue);
                    subtitles.timeline().add_cue(&cue);
                }
                Item::Screen(screen) => {
                    if !self.is_video && !screen.cues.is_empty() {
                        subtitles.add_channel(self.id.stream, screen.channel);
                    }
                    let wanted = self.id.channel.or_else(|| self.first_channel());
                    if wanted == Some(screen.channel) {
                        screen.cues.iter().for_each(|cue| self.watch(cue));
                        subtitles.timeline().add_screen(&screen);
                    }
                }
                _ => {}
            }
        }
    }

    /// The captions to show if none were chosen.
    fn first_channel(&self) -> Option<subtitle_tracer::Channel> {
        let state = self.shared.subtitles.lock();
        let mut channels = state.channels.iter();
        channels.find(|id| id.stream == self.id.stream)?.channel
    }

    /// Notices text that is not drawn as it should be.
    fn watch(&self, cue: &Cue) {
        if cue.place.writing != Writing::Horizontal {
            let what = "vertical text, which is drawn in horizontal lines";
            let trouble = Trouble::new(TroubleKind::Unsupported, what);
            let shared = self.shared;
            shared.add_subtitle_gap(&self.stream, trouble, Some(cue.start));
        }
    }
}
