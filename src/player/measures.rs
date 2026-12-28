//! How long everything takes, for people who want to know.

use std::collections::VecDeque;
use std::time::Duration;

use super::SECOND;

/// Of how many pictures to remember what they took.
const KEPT: usize = 240;
/// How long a picture lasts if nobody knows, as in film.
const USUAL: i64 = SECOND / 24;

/// Something that is done again for each picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Reading the packets of all streams that are played.
    Read,
    Video,
    Sound,
    /// Drawing the subtitles.
    Subtitles,
    /// Handing the picture to the graphics card.
    Upload,
    /// Drawing the window, without waiting for the screen.
    Window,
}

impl Step {
    pub const ALL: [Step; 6] = [
        Step::Read,
        Step::Video,
        Step::Sound,
        Step::Subtitles,
        Step::Upload,
        Step::Window,
    ];
}

/// What it took to get one more picture out of the decoder.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Decoded {
    /// When the picture is shown, in nanoseconds, if that is known.
    pub time: Option<i64>,
    /// In milliseconds.
    pub millis: f32,
    /// How much data the picture has in the file.
    pub bytes: usize,
    /// Whether decoding can start with it.
    pub is_key: bool,
}

/// The last times of a step, in milliseconds for each picture.
#[derive(Debug, Clone, Default)]
pub struct Times {
    list: VecDeque<f32>,
    /// What was not enough for a whole picture so far.
    spent: Duration,
    covered: i64,
}

impl Times {
    fn push(&mut self, millis: f32) {
        push(&mut self.list, millis);
    }

    /// Adds work for a piece of the file that lasts `covered`. It is put
    /// together or spread to what one picture needs.
    fn add_for(&mut self, spent: Duration, covered: i64, picture: i64) {
        self.spent += spent;
        self.covered += covered.max(0);
        if self.covered >= picture {
            let part = picture as f64 / self.covered as f64;
            self.push((self.spent.as_secs_f64() * 1000.0 * part) as f32);
            (self.spent, self.covered) = (Duration::ZERO, 0);
        }
    }

    pub fn last(&self) -> Option<f32> {
        self.list.back().copied()
    }

    pub fn average(&self) -> Option<f32> {
        let sum: f32 = self.list.iter().sum();
        (!self.list.is_empty()).then_some(sum / self.list.len() as f32)
    }

    pub fn slowest(&self) -> Option<f32> {
        self.list.iter().copied().reduce(f32::max)
    }
}

/// What the player knows about its own work.
#[derive(Debug, Clone, Default)]
pub struct Measures {
    /// The last pictures, from the oldest on.
    pub pictures: VecDeque<Decoded>,
    /// How many of them came out of the decoder together.
    together: usize,
    steps: [Times; Step::ALL.len()],
    /// How long a picture lasts, in nanoseconds.
    duration: Option<i64>,
    /// Pictures that came out of the decoder after their time.
    pub late: u64,
    /// Time from one place where decoding can start to the next.
    pub key_distance: Option<i64>,
    /// The last of these places, since the last jump.
    last_key: Option<i64>,
    /// How long the last jump took until there was a picture.
    pub jump: Option<Duration>,
}

impl Measures {
    pub fn new(duration: Option<i64>) -> Measures {
        Measures {
            duration: duration.filter(|&duration| duration > 0),
            ..Measures::default()
        }
    }

    pub fn step(&self, step: Step) -> &Times {
        &self.steps[step as usize]
    }

    /// The time there is for a picture, in nanoseconds.
    pub fn limit(&self) -> i64 {
        self.duration.unwrap_or(USUAL)
    }

    /// Learns how long pictures last if the file does not tell.
    pub(super) fn learn_duration(&mut self, duration: i64) {
        if duration > 0 {
            self.duration.get_or_insert(duration);
        }
    }

    /// Adds what a step took for one picture.
    pub(super) fn add(&mut self, step: Step, time: Duration) {
        self.steps[step as usize].push(time.as_secs_f32() * 1000.0);
    }

    /// Adds what a step took for a piece of the file.
    pub(super) fn add_for(&mut self, step: Step, time: Duration, covered: i64) {
        let picture = self.limit();
        self.steps[step as usize].add_for(time, covered, picture);
    }

    /// Adds a picture. Decoders with several threads give a few at once, and
    /// the first one seems to take all of the time. It is shared among those
    /// that come `together` with the one before.
    pub(super) fn add_picture(&mut self, picture: Decoded, together: bool) {
        let before = if together { self.together } else { 0 };
        self.together = (before + 1).min(KEPT);
        push(&mut self.pictures, picture);
        let times = &mut self.steps[Step::Video as usize].list;
        push(times, picture.millis);
        let last = self.pictures.len() - self.together;
        let sum: f32 = times.range(last..).sum();
        let share = sum / self.together as f32;
        times.range_mut(last..).for_each(|time| *time = share);
        let pictures = self.pictures.range_mut(last..);
        pictures.for_each(|picture| picture.millis = share);
    }

    /// Notes a place where decoding can start.
    pub(super) fn add_key(&mut self, time: i64) {
        if let Some(last) = self.last_key.replace(time)
            && time > last
        {
            self.key_distance = Some(time - last);
        }
    }

    pub(super) fn forget_key(&mut self) {
        self.last_key = None;
    }

    /// Bits of video per second, over the last pictures.
    pub fn bit_rate(&self) -> Option<f64> {
        let bytes: usize = self.pictures.iter().map(|picture| picture.bytes).sum();
        let seconds = self.pictures.len() as f64 * self.limit() as f64 / SECOND as f64;
        (seconds > 0.0).then_some(bytes as f64 * 8.0 / seconds)
    }
}

/// What is ready to be decoded, shown and heard.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Ready {
    /// Packets of the video, or of the sound if there is no video.
    pub packets: usize,
    pub wanted_packets: usize,
    /// How long these packets last, in nanoseconds.
    pub packets_length: i64,
    pub pictures: usize,
    pub wanted_pictures: usize,
    /// In nanoseconds.
    pub sound: i64,
    pub wanted_sound: i64,
    /// How often playing had to wait for more sound.
    pub pauses: u64,
}

fn push<T>(list: &mut VecDeque<T>, new: T) {
    if list.len() >= KEPT {
        list.pop_front();
    }
    list.push_back(new);
}

#[cfg(test)]
mod tests {
    use super::*;

    const MILLI: i64 = 1_000_000;

    #[test]
    fn counts_for_each_picture() {
        let mut measures = Measures::new(Some(40 * MILLI));
        // Two packets of 20 ms make one picture.
        for millis in [1, 3, 5] {
            measures.add_for(Step::Sound, Duration::from_millis(millis), 20 * MILLI);
        }
        let sound = measures.step(Step::Sound);
        assert_eq!((sound.last(), sound.slowest()), (Some(4.0), Some(4.0)));
        // One of 80 ms is enough for two.
        measures.add_for(Step::Read, Duration::from_millis(6), 80 * MILLI);
        assert_eq!(measures.step(Step::Read).average(), Some(3.0));
        assert_eq!(measures.step(Step::Window).average(), None);
    }

    #[test]
    fn keeps_only_the_last_pictures() {
        let mut measures = Measures::new(Some(SECOND / 25));
        for index in 0..1000 {
            let picture = Decoded {
                time: None,
                millis: index as f32,
                bytes: 1000,
                is_key: false,
            };
            measures.add_picture(picture, false);
        }
        assert_eq!(measures.pictures.len(), KEPT);
        assert_eq!(measures.pictures[KEPT - 1].millis, 999.0);
        assert_eq!(measures.bit_rate(), Some(200_000.0));
    }

    #[test]
    fn shares_the_time_of_pictures_that_come_together() {
        let mut measures = Measures::new(None);
        for (millis, together) in [(5.0, false), (30.0, false), (0.0, true), (0.0, true)] {
            let picture = Decoded {
                time: None,
                millis,
                bytes: 0,
                is_key: false,
            };
            measures.add_picture(picture, together);
        }
        let times: Vec<f32> = measures.pictures.iter().map(|p| p.millis).collect();
        assert_eq!(times, [5.0, 10.0, 10.0, 10.0]);
        assert_eq!(measures.step(Step::Video).slowest(), Some(10.0));
    }

    #[test]
    fn measures_between_keys() {
        let mut measures = Measures::new(None);
        measures.add_key(0);
        assert_eq!(measures.key_distance, None);
        measures.add_key(5 * SECOND);
        assert_eq!(measures.key_distance, Some(5 * SECOND));
        // A jump is no distance.
        measures.forget_key();
        measures.add_key(90 * SECOND);
        assert_eq!(measures.key_distance, Some(5 * SECOND));
    }
}
