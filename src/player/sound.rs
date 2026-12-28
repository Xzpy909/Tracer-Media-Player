//! The thread that decodes the sound.

use std::time::Instant;

use super::output::Block;
use super::{SECOND, Shared, State, Step};
use crate::media::{AudioDecoder, Mixer, Packet, Resampler, Sound, Stream, Trouble, TroubleKind};

/// How much sound to have ready, in nanoseconds.
pub(super) const SOUND_AHEAD: i64 = SECOND / 2;
/// Times in files are rounded. Packets this close still follow each other.
const TOLERANCE: i64 = SECOND / 50;
/// The same if a decoder keeps back a part of each packet.
const LATE_TOLERANCE: i64 = SECOND / 2;

struct Work<'a> {
    shared: &'a Shared,
    /// The stream it is for, by index.
    stream: Option<usize>,
    decoder: Option<AudioDecoder>,
    generation: u64,
    target: i64,
    /// When the next sample from the decoder is due.
    time: Option<i64>,
    /// When the next sample from the resampler is due.
    output_time: i64,
    mixer: Option<Mixer>,
    resampler: Option<Resampler>,
}

/// Decodes until the player closes.
pub(super) fn decode(shared: &Shared) {
    let mut work = Work {
        shared,
        stream: None,
        decoder: None,
        generation: 0,
        target: 0,
        time: None,
        output_time: 0,
        mixer: None,
        resampler: None,
    };
    loop {
        let mut state = shared.lock();
        while !state.is_closing
            && state.generation == work.generation
            && state.audio.packets.is_empty()
            && !(state.is_read && !state.is_audio_done)
        {
            // This also learns when nothing more comes for now.
            shared.start_if_ready(&state);
            state = shared.wait(state);
        }
        if state.is_closing {
            return;
        }
        if state.generation != work.generation {
            work.generation = state.generation;
            work.target = state.target;
            work.time = None;
            let stream = state.audio.stream.clone();
            drop(state);
            work.prepare(stream);
            continue;
        }
        let Some(packet) = state.audio.packets.pop_front() else {
            drop(state);
            work.finish();
            let mut state = shared.lock();
            if state.generation != work.generation {
                continue;
            }
            state.is_audio_done = true;
            shared.start_if_ready(&state);
            drop(state);
            (shared.wake)();
            continue;
        };
        drop(state);
        shared.changed.notify_all();
        work.take(&packet);
    }
}

/// How much of a packet is not to be heard at its start and its end.
///
/// This goes by the time and duration of the packet itself. Recorders often
/// round them, or write down when a packet arrived, so that they do not fit to
/// the sound in it. None of it may be cut for that.
fn hidden(packet: &Packet) -> (i64, i64) {
    if packet.shown.is_empty() {
        return (i64::MAX, 0);
    }
    let Some(time) = packet.time else {
        return (packet.trim_start, packet.trim_end);
    };
    let start = packet.shown.start.saturating_sub(time);
    let end = time + packet.duration.unwrap_or(0);
    let trim = end.saturating_sub(packet.shown.end).max(0);
    (start.max(packet.trim_start), trim.max(packet.trim_end))
}

impl Work<'_> {
    fn prepare(&mut self, stream: Option<Stream>) {
        let index = stream.as_ref().map(|stream| stream.index);
        if self.stream == index {
            if let Some(decoder) = &mut self.decoder {
                decoder.reset();
            }
            return;
        }
        self.stream = index;
        self.decoder = None;
        if let Some(stream) = stream {
            match AudioDecoder::new(&stream) {
                Ok(mut decoder) => {
                    if self.target > 0 {
                        // It starts in the middle of the file.
                        decoder.reset();
                    }
                    self.decoder = Some(decoder);
                }
                Err(trouble) => {
                    self.report(trouble, None);
                    // Nobody has to wait for it then.
                    let mut state = self.shared.lock();
                    state.audio.stream = None;
                    state.audio.packets.clear();
                    state.is_audio_done = true;
                    self.shared.start_if_ready(&state);
                }
            }
        }
    }

    fn report(&self, trouble: Trouble, time: Option<i64>) {
        // The first packets after a jump may need some before it.
        if trouble.kind == TroubleKind::Missing && self.target > 0 {
            return;
        }
        let State { gaps, audio, .. } = &mut *self.shared.lock();
        if let Some(stream) = &audio.stream {
            gaps.add_trouble(stream, trouble, time, None);
        }
    }

    fn take(&mut self, packet: &Packet) {
        let Some(decoder) = &mut self.decoder else {
            return;
        };
        let start = Instant::now();
        let result = decoder.decode(&packet.data);
        let spent = start.elapsed();
        let is_late = decoder.is_late();
        let sound = match result {
            Ok(sound) => sound,
            Err(trouble) => {
                // What follows must not move to the place of this packet.
                self.time = None;
                return self.report(trouble, packet.time);
            }
        };
        let length = sound.len() as i64 * SECOND / i64::from(sound.sample_rate.max(1));
        if length > 0 {
            let mut state = self.shared.lock();
            state.measures.add_for(Step::Sound, spent, length);
        }
        let tolerance = if is_late { LATE_TOLERANCE } else { TOLERANCE };
        let follows = |&time: &i64| packet.time.is_none_or(|t| (t - time).abs() < tolerance);
        let continued = self.time.filter(follows);
        self.play(sound, continued, packet.time, hidden(packet));
    }

    /// Plays what the decoder kept back up to the end.
    fn finish(&mut self) {
        let Some(decoder) = &mut self.decoder else {
            return;
        };
        match decoder.finish() {
            Ok(sound) => self.play(sound, self.time, None, (0, 0)),
            Err(trouble) => self.report(trouble, None),
        }
    }

    /// Plays sound that goes on at a time, or else starts at another one.
    fn play(
        &mut self,
        mut sound: Sound,
        continued: Option<i64>,
        time: Option<i64>,
        (hidden_start, hidden_end): (i64, i64),
    ) {
        if let Some(trouble) = sound.trouble.take() {
            self.report(trouble, time);
        }
        if sound.is_empty() || sound.speakers.is_empty() {
            return;
        }
        let rate = i64::from(sound.sample_rate.max(1));
        let nanos = |samples: usize| samples as i64 * SECOND / rate;
        let Some(start) = continued.or(time) else {
            return;
        };
        if continued.is_none() {
            self.resampler = None;
        }
        let end = start + nanos(sound.len());
        self.time = Some(end);

        // Cut off what is not to be heard.
        let late = self.target.max(0) - start;
        let samples = |nanos: i64| (nanos.max(0) as i128 * rate as i128 / SECOND as i128) as usize;
        let cut_start = samples(hidden_start.max(late)).min(sound.len());
        let cut_end = samples(hidden_end).min(sound.len());
        if cut_start + cut_end >= sound.len() {
            self.resampler = None;
            return;
        }
        let channels = sound.speakers.len();
        sound.samples.truncate((sound.len() - cut_end) * channels);
        sound.samples.drain(..cut_start * channels);
        self.pass_on(&sound, start + nanos(cut_start));
        if cut_end > 0 {
            self.resampler = None;
        }
    }

    fn pass_on(&mut self, sound: &Sound, time: i64) {
        let output = &self.shared.output;
        if !self
            .mixer
            .as_ref()
            .is_some_and(|mixer| mixer.is_for(&sound.speakers))
        {
            self.mixer = Some(Mixer::new(&sound.speakers, output.channels));
        }
        if !self
            .resampler
            .as_ref()
            .is_some_and(|resampler| resampler.is_for(sound.sample_rate))
        {
            let new = Resampler::new(sound.sample_rate, output.sample_rate, output.channels);
            self.resampler = Some(new);
            self.output_time = time;
        }
        let (Some(mixer), Some(resampler)) = (&self.mixer, &mut self.resampler) else {
            return;
        };
        let samples = resampler.process(&mixer.mix(&sound.samples));
        let length = (samples.len() / output.channels) as i64 * SECOND;
        let block = Block {
            time: self.output_time,
            samples,
        };
        self.output_time += length / i64::from(output.sample_rate);

        let mut queue = output.lock();
        while queue.generation == self.generation && queue.length() >= SOUND_AHEAD {
            queue = output.wait(queue);
            // Closing is announced elsewhere.
            if queue.length() >= SOUND_AHEAD {
                drop(queue);
                if self.shared.lock().is_closing {
                    return;
                }
                queue = output.lock();
            }
        }
        if queue.generation != self.generation {
            return;
        }
        queue.push(block);
        drop(queue);
        let mut state = self.shared.lock();
        state.last = state.last.max(self.output_time);
        self.shared.start_if_ready(&state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::ALWAYS;

    fn packet(time: i64, duration: i64, shown: std::ops::Range<i64>) -> Packet {
        Packet {
            stream: 0,
            time: Some(time),
            duration: Some(duration),
            is_key: true,
            shown,
            trim_start: 0,
            trim_end: 0,
            addition: None,
            data: Vec::new(),
        }
    }

    #[test]
    fn cuts_only_what_is_hidden() {
        // The duration does not matter, as long as all of the packet is shown.
        for duration in [1, 21, 40] {
            assert_eq!(hidden(&packet(500, duration, 500..500 + duration)), (0, 0));
        }
        assert_eq!(hidden(&packet(-10, 20, 0..100)), (10, 0));
        assert_eq!(hidden(&packet(90, 20, 0..100)), (0, 10));
        assert_eq!(hidden(&packet(0, 20, 0..0)), (i64::MAX, 0));
        let trimmed = Packet {
            trim_end: 5,
            ..packet(0, 20, ALWAYS)
        };
        assert_eq!(hidden(&trimmed), (0, 5));
    }
}
