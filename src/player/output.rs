//! Hands the sound to the sound card, and lets it set the clock.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, OutputCallbackInfo, SampleFormat, SizedSample};

use super::clock::Clock;

const SECOND: i64 = 1_000_000_000;
/// Sound that is this far from its time still follows the previous sound
/// without a gap. The clock then follows it.
const TOLERANCE: i64 = 40_000_000;

/// Sound for the sound card, with its channels and sample rate.
pub struct Block {
    /// When it starts, in nanoseconds.
    pub time: i64,
    pub samples: Vec<f32>,
}

/// What the player shares with the callback of the sound card.
pub struct Queue {
    pub clock: Clock,
    /// Whether to play as soon as there is enough to play.
    pub is_playing: bool,
    /// Whether playing waits for the decoders.
    pub is_waiting: bool,
    /// Whether more sound is on its way, so that it pays to wait for it.
    pub is_more_coming: bool,
    /// Counts the jumps, so that nothing from before the last one gets in.
    pub generation: u64,
    /// How often playing had to wait because the sound came too late.
    pub pauses: u64,
    pub volume: f32,
    /// The volume right now, which follows the other one without clicks.
    current_volume: f32,
    blocks: VecDeque<Block>,
    /// Samples of each channel that were taken from the first block.
    taken: usize,
    channels: usize,
    sample_rate: u32,
    /// Set when the sound card is gone.
    is_broken: bool,
}

impl Queue {
    fn new(channels: usize, sample_rate: u32) -> Queue {
        Queue {
            clock: Clock::stopped_at(0),
            is_playing: false,
            is_waiting: true,
            is_more_coming: false,
            generation: 0,
            pauses: 0,
            volume: 1.0,
            current_volume: 1.0,
            blocks: VecDeque::new(),
            taken: 0,
            channels,
            sample_rate,
            is_broken: false,
        }
    }

    fn nanos(&self, samples: usize) -> i64 {
        samples as i64 * SECOND / i64::from(self.sample_rate)
    }

    fn samples(&self, nanos: i64) -> usize {
        (nanos.max(0) as i128 * i128::from(self.sample_rate) / i128::from(SECOND)) as usize
    }

    pub fn push(&mut self, block: Block) {
        self.blocks.push_back(block);
    }

    pub fn clear(&mut self) {
        self.blocks.clear();
        self.taken = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// How long the sound in here lasts, in nanoseconds.
    pub fn length(&self) -> i64 {
        let samples: usize = self.blocks.iter().map(|block| block.samples.len()).sum();
        self.nanos((samples / self.channels).saturating_sub(self.taken))
    }

    /// Leaves out what should have been heard before a time.
    pub fn skip_to(&mut self, time: i64) {
        while let Some(block) = self.blocks.front() {
            let length = block.samples.len() / self.channels;
            let skip = self.samples(time - block.time);
            if skip < length {
                self.taken = self.taken.max(skip);
                break;
            }
            self.blocks.pop_front();
            self.taken = 0;
        }
    }

    /// Writes the next sound to `output`. The first sample of it is heard after
    /// `delay`.
    fn fill(&mut self, output: &mut [f32], delay: Duration, now: Instant) {
        output.fill(0.0);
        if !self.clock.is_running() {
            return;
        }
        let expected = self.clock.at(now + delay);
        let frames = output.len() / self.channels;
        let mut done = 0;
        let mut follows = false;
        while done < frames {
            let Some(block) = self.blocks.front() else {
                if self.is_more_coming {
                    // The decoder or the disk is too slow. Go on together later.
                    self.clock.stop(now);
                    self.is_waiting = true;
                    self.pauses += 1;
                }
                break;
            };
            let start = block.time + self.nanos(self.taken);
            let ahead = start - (expected + self.nanos(done));
            if !follows && ahead > TOLERANCE {
                // The stream has a gap here.
                done += self.samples(ahead).max(1);
                continue;
            }
            if !follows && ahead < -TOLERANCE {
                let late = expected + self.nanos(done);
                self.skip_to(late);
                follows = true;
                continue;
            }
            if done == 0 {
                // Small differences are mostly not real, large ones are.
                let correction = if ahead.abs() < TOLERANCE / 4 {
                    ahead / 16
                } else {
                    ahead / 2
                };
                self.clock.shift(correction);
            }
            let from = self.taken * self.channels;
            let count = (block.samples.len() - from).min((frames - done) * self.channels);
            output[done * self.channels..][..count]
                .copy_from_slice(&block.samples[from..][..count]);
            done += count / self.channels;
            self.taken += count / self.channels;
            if self.taken * self.channels >= block.samples.len() {
                self.blocks.pop_front();
                self.taken = 0;
                // Whether the next block follows is seen from its time.
                follows = false;
            }
        }
        let step = 1.0 / (0.02 * self.sample_rate as f32);
        for frame in output.chunks_exact_mut(self.channels) {
            // Loudness is not heard linearly.
            let target = self.volume.powi(2);
            let change = (target - self.current_volume).clamp(-step, step);
            self.current_volume += change;
            frame
                .iter_mut()
                .for_each(|sample| *sample *= self.current_volume);
        }
    }
}

/// The way to the sound card, or a stand-in for it.
pub struct Output {
    pub shared: Arc<Shared>,
    /// Plays as long as it exists.
    stream: Option<cpal::Stream>,
}

pub struct Shared {
    queue: Mutex<Queue>,
    /// Tells the decoder that there is room.
    room: Condvar,
    pub channels: usize,
    pub sample_rate: u32,
}

impl Shared {
    pub fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for room, but not for long.
    pub fn wait<'a>(&self, queue: MutexGuard<'a, Queue>) -> MutexGuard<'a, Queue> {
        let result = self.room.wait_timeout(queue, Duration::from_millis(50));
        result.unwrap_or_else(PoisonError::into_inner).0
    }

    pub fn notify(&self) {
        self.room.notify_all();
    }
}

impl Output {
    /// Opens the default sound card. Without one, the sound is decoded but not
    /// heard.
    pub fn open() -> Output {
        Output::try_open().unwrap_or_else(Output::silent)
    }

    fn try_open() -> Option<Output> {
        let device = cpal::default_host().default_output_device()?;
        let config = device.default_output_config().ok()?;
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::new(config.channels().into(), config.sample_rate())),
            room: Condvar::new(),
            channels: config.channels().into(),
            sample_rate: config.sample_rate(),
        });
        let stream = build_any(&device, &config, &shared)?;
        Some(Output {
            shared,
            stream: Some(stream),
        })
    }

    /// Plays nothing.
    pub fn silent() -> Output {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::new(2, 48000)),
            room: Condvar::new(),
            channels: 2,
            sample_rate: 48000,
        });
        Output {
            shared,
            stream: None,
        }
    }

    /// Whether there is a sound card.
    pub fn is_heard(&self) -> bool {
        self.stream.is_some()
    }

    /// Does what the sound card would do, if there is none. Call it regularly.
    pub fn tick(&mut self) {
        let mut queue = self.shared.lock();
        if queue.is_broken {
            queue.is_broken = false;
            drop(queue);
            // The old one has to be gone first.
            self.stream = None;
            self.stream = reopen(&self.shared);
            return;
        }
        if self.stream.is_none() && queue.clock.is_running() {
            let time = queue.clock.at(Instant::now());
            queue.skip_to(time);
            drop(queue);
            self.shared.notify();
        }
    }
}

/// Another sound card for sound that is already prepared.
fn reopen(shared: &Arc<Shared>) -> Option<cpal::Stream> {
    let device = cpal::default_host().default_output_device()?;
    let fits = |config: &cpal::SupportedStreamConfig| {
        usize::from(config.channels()) == shared.channels
            && config.sample_rate() == shared.sample_rate
    };
    let config = device.default_output_config().ok().filter(fits)?;
    build_any(&device, &config, shared)
}

fn build_any(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    shared: &Arc<Shared>,
) -> Option<cpal::Stream> {
    let format = config.sample_format();
    let (config, shared) = (config.config(), shared.clone());
    match format {
        SampleFormat::F32 => build::<f32>(device, config, shared),
        SampleFormat::I16 => build::<i16>(device, config, shared),
        SampleFormat::U16 => build::<u16>(device, config, shared),
        SampleFormat::I24 => build::<cpal::I24>(device, config, shared),
        SampleFormat::I32 => build::<i32>(device, config, shared),
        SampleFormat::F64 => build::<f64>(device, config, shared),
        SampleFormat::U8 => build::<u8>(device, config, shared),
        _ => None,
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    shared: Arc<Shared>,
) -> Option<cpal::Stream> {
    let errors = shared.clone();
    let mut buffer = Vec::new();
    let callback = move |data: &mut [T], info: &OutputCallbackInfo| {
        let times = info.timestamp();
        let delay = times.playback.duration_since(times.callback);
        buffer.resize(data.len(), 0.0);
        shared.lock().fill(&mut buffer, delay, Instant::now());
        shared.notify();
        for (to, &from) in data.iter_mut().zip(&buffer) {
            *to = T::from_sample(from);
        }
    };
    let on_error = move |error: cpal::Error| {
        use cpal::ErrorKind::*;
        // The other kinds do not stop the sound.
        if matches!(error.kind(), DeviceNotAvailable | StreamInvalidated) {
            errors.lock().is_broken = true;
        }
    };
    let stream = device
        .build_output_stream(config, callback, on_error, None)
        .ok()?;
    stream.play().ok()?;
    Some(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One channel with 1000 samples per second, whose value is its time.
    fn queue(times: &[(i64, i64)]) -> Queue {
        let mut queue = Queue::new(1, 1000);
        for &(start, end) in times {
            let samples = (start..end).map(|time| time as f32).collect();
            queue.push(Block {
                time: start * 1_000_000,
                samples,
            });
        }
        queue
    }

    fn millis(clock: &Clock, now: Instant) -> f64 {
        clock.at(now) as f64 / 1e6
    }

    #[test]
    fn plays_in_time() {
        let mut queue = queue(&[(0, 100), (100, 200), (400, 500)]);
        let start = Instant::now();
        let mut output = [1.0; 50];
        queue.fill(&mut output, Duration::ZERO, start);
        assert_eq!(output, [0.0; 50], "it is not playing yet");

        queue.clock.start(start);
        let mut heard = Vec::new();
        for index in 0..10 {
            let now = start + Duration::from_millis(50 * index);
            queue.fill(&mut output, Duration::ZERO, now);
            heard.extend(output);
        }
        let expected: Vec<f32> = (1..200).map(|time| time as f32).collect();
        assert_eq!(heard[1..200], expected);
        assert!(heard[200..399].iter().all(|&sample| sample == 0.0));
        assert_eq!(heard[450], 450.0);
    }

    #[test]
    fn leaves_out_what_is_late() {
        let mut queue = queue(&[(0, 100), (100, 1000)]);
        queue.clock = Clock::stopped_at(500_000_000);
        let now = Instant::now();
        queue.clock.start(now);
        let mut output = [0.0; 10];
        queue.fill(&mut output, Duration::from_millis(20), now);
        assert_eq!(output[0], 520.0);
    }

    #[test]
    fn the_clock_follows_the_sound() {
        // The sound card needs 1 % longer than the system clock.
        let mut queue = queue(&[(0, 60000)]);
        let start = Instant::now();
        queue.clock.start(start);
        let mut output = [0.0; 10];
        for index in 0..4000 {
            let now = start + Duration::from_micros(10_100 * index);
            queue.fill(&mut output, Duration::ZERO, now);
            let difference = f64::from(output[0]) - millis(&queue.clock, now);
            assert!(
                difference.abs() < 11.0,
                "{difference} ms after {index} pieces"
            );
        }
        assert_eq!(output[0], 39990.0, "nothing may be left out or repeated");
    }

    #[test]
    fn waits_for_a_slow_decoder() {
        let mut queue = queue(&[(0, 20)]);
        queue.is_waiting = false;
        queue.is_more_coming = true;
        let now = Instant::now();
        queue.clock.start(now);
        queue.fill(&mut [0.0; 50], Duration::ZERO, now);
        assert!(queue.is_waiting && !queue.clock.is_running());
        assert_eq!(queue.pauses, 1);
    }
}
