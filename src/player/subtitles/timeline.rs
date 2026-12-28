//! The subtitles of one track, as far as they were read.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use ass_tracer::{Event, Script};
use subtitle_tracer::{AssWriter, Cue, Format, Screen};

const MILLI: i64 = 1_000_000;

/// Everything that is known about a track.
#[derive(Default)]
pub struct Timeline {
    /// Changes when it starts again from nothing.
    pub epoch: u64,
    /// Text, with its styles.
    pub script: Script,
    /// Whether the styles are those of the file.
    pub is_styled: bool,
    /// Fonts that come with the subtitles.
    pub fonts: Vec<Vec<u8>>,
    /// The language, which decides between fonts.
    pub language: Option<String>,
    /// For subtitles that are pictures.
    pub pictures: Option<Pictures>,
    writer: Option<AssWriter>,
    /// Events that last until the next change, as places in the script.
    open: Vec<usize>,
    /// When something new appears, in milliseconds.
    changes: BTreeSet<i64>,
    /// Marks of all events, because some are read twice.
    seen: HashSet<u64>,
}

/// Packets that turn into pictures when they are needed.
pub struct Pictures {
    pub format: Format,
    pub config: Vec<u8>,
    /// Size of the video.
    pub size: Option<(u32, u32)>,
    /// By time, and in the order of the file for the same time.
    pub packets: BTreeMap<(i64, u32), PicturePacket>,
    seen: HashSet<u64>,
}

pub struct PicturePacket {
    pub duration: Option<i64>,
    pub data: Vec<u8>,
}

fn mark(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

impl Timeline {
    /// Starts again with a track of plain text, for a video that is shown in
    /// this size.
    pub fn start_text(&mut self, size: (u32, u32)) {
        let writer = AssWriter::new(size.0, size.1);
        self.start_script(Script::parse(writer.header().as_bytes()));
        self.is_styled = false;
        self.writer = Some(writer);
    }

    /// Starts again with a script, or the header of one.
    pub fn start_script(&mut self, script: Script) {
        *self = Timeline {
            epoch: self.epoch + 1,
            fonts: script.fonts.iter().map(|font| font.data.clone()).collect(),
            script,
            is_styled: true,
            ..Timeline::default()
        };
    }

    pub fn start_pictures(&mut self, format: Format, config: &[u8], size: Option<(u32, u32)>) {
        self.start_script(Script::default());
        self.pictures = Some(Pictures {
            format,
            config: config.to_vec(),
            size,
            packets: BTreeMap::new(),
            seen: HashSet::new(),
        });
    }

    /// Adds an event of an ASS track.
    pub fn add_event(&mut self, event: Event) {
        let key = (event.read_order, event.layer, event.start, &event.text);
        if self.seen.insert(mark(key)) {
            self.script.events.push(event);
        }
    }

    /// Adds a text. One without an end stays until something else appears.
    pub fn add_cue(&mut self, cue: &Cue) {
        self.change(cue.start / MILLI);
        self.put(cue);
    }

    /// Replaces everything by what captions show from some time on.
    pub fn add_screen(&mut self, screen: &Screen) {
        self.change(screen.start / MILLI);
        for cue in &screen.cues {
            self.put(cue);
        }
    }

    fn put(&mut self, cue: &Cue) {
        let Some(writer) = &self.writer else { return };
        let order = self.script.events.len() as u32;
        let packet = writer.packet(cue, order);
        let start = cue.start / MILLI;
        let end = cue.end.map(|end| end / MILLI);
        // The order differs when the same one comes again.
        let fields = packet.split_once(',').map(|(_, fields)| fields);
        if !self.seen.insert(mark((start, end, fields))) {
            return;
        }
        let next = || self.changes.range(start + 1..).next().copied();
        let known_end = end.or_else(next);
        let duration = known_end.unwrap_or(i64::MAX).saturating_sub(start);
        let event = Event::from_matroska(packet.as_bytes(), start, duration);
        let Some(event) = event else { return };
        if end.is_none() {
            self.open.push(self.script.events.len());
        }
        self.script.events.push(event);
    }

    /// Ends what was open before a time.
    pub fn change(&mut self, time: i64) {
        if !self.changes.insert(time) {
            return;
        }
        for &index in &self.open {
            let event = &mut self.script.events[index];
            if event.start < time && time < event.end {
                event.end = time;
            }
        }
    }
}

impl Pictures {
    pub fn add(&mut self, time: i64, duration: Option<i64>, data: Vec<u8>) {
        if !self.seen.insert(mark((time, &data))) {
            return;
        }
        let last = self.packets.range(..=(time, u32::MAX)).next_back();
        let number = match last {
            Some((&(same, number), _)) if same == time => number + 1,
            _ => 0,
        };
        let packet = PicturePacket { duration, data };
        self.packets.insert((time, number), packet);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use subtitle_tracer::Span;

    fn cue(start: i64, end: Option<i64>, text: &str) -> Cue {
        let mut span = Span::default();
        span.text = text.to_owned();
        let mut cue = Cue::default();
        cue.start = start * MILLI;
        cue.end = end.map(|end| end * MILLI);
        cue.text.push(span);
        cue
    }

    fn times(timeline: &Timeline) -> Vec<(i64, i64)> {
        let events = timeline.script.events.iter();
        events.map(|event| (event.start, event.end)).collect()
    }

    #[test]
    fn text_without_an_end_stays_until_the_next() {
        let mut timeline = Timeline::default();
        timeline.start_text((640, 360));
        timeline.add_cue(&cue(5000, None, "third"));
        timeline.add_cue(&cue(1000, None, "first"));
        // Two texts at once do not end each other.
        timeline.add_cue(&cue(1000, None, "also first"));
        assert_eq!(times(&timeline)[1..], [(1000, 5000), (1000, 5000)]);
        timeline.add_cue(&cue(2000, Some(3000), "second"));
        let expected = [(5000, i64::MAX), (1000, 2000), (1000, 2000), (2000, 3000)];
        assert_eq!(times(&timeline), expected);
    }

    #[test]
    fn takes_nothing_twice() {
        let mut timeline = Timeline::default();
        timeline.start_text((640, 360));
        for _ in 0..2 {
            timeline.add_cue(&cue(1000, Some(2000), "Moonforge"));
            timeline.add_cue(&cue(1000, Some(2000), "Calypso"));
        }
        assert_eq!(timeline.script.events.len(), 2);
        timeline.start_pictures(Format::Pgs, &[], None);
        let pictures = timeline.pictures.as_mut().unwrap();
        for data in [1, 2, 1] {
            pictures.add(7, None, vec![data]);
        }
        let keys: Vec<_> = pictures.packets.keys().copied().collect();
        assert_eq!(keys, [(7, 0), (7, 1)]);
    }
}
