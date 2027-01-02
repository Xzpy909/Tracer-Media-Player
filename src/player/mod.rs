//! Plays a file in time.
//!
//! Three threads work for the player: one reads the file, one decodes the
//! pictures and one the sound. Subtitles have two of their own, and one makes
//! small pictures for the seek bar. Short queues join them. A jump raises the
//! generation, empties the queues and makes each thread start again.

mod clock;
mod measures;
mod output;
mod sound;
mod subtitles;
mod thumbnails;
mod video;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::check::add_source_error;
use crate::gaps::{Gap, GapLog};
use crate::media::{
    Packet, Picture, SmallPicture, Source, SourceError, Stream, StreamKind, obstacle,
};
use clock::Clock;
pub use measures::{Decoded, Measures, Ready, Step, Times};
use output::Output;
pub use subtitles::{
    Overlay, OverlayPart, SubtitleId, SubtitleTrack, SubtitleView, is_subtitle_name,
};
pub use thumbnails::clean_up_thumbnails;

const SECOND: i64 = 1_000_000_000;

/// How many packets to read ahead for each stream, at least.
const PACKETS_AHEAD: usize = 60;
/// How far to read ahead if one stream has nothing for a long time.
const MOST_AHEAD: usize = 1200;
const FAR_AHEAD: i64 = 10 * SECOND;
const MOST_BYTES: usize = 192 << 20;
/// How much sound there must be to start.
const SOUND_TO_START: i64 = SECOND / 10;

/// A picture and when to show it.
pub struct Shown {
    pub picture: Picture,
    pub time: i64,
    /// When the next one follows.
    pub end: i64,
}

/// What the threads and the player share.
struct State {
    is_closing: bool,
    /// Counts the jumps.
    generation: u64,
    /// Where the last jump goes.
    target: i64,
    video: Lane,
    audio: Lane,
    /// Whether the file was read to its end.
    is_read: bool,
    /// Whether enough packets are there for now.
    is_full: bool,
    pictures: VecDeque<Arc<Shown>>,
    /// Whether there are no more pictures, or never any.
    is_video_done: bool,
    /// Whether the first tries of the video tracer all failed.
    is_video_hopeless: bool,
    is_audio_done: bool,
    gaps: GapLog,
    measures: Measures,
    /// The end of the last picture or sound so far.
    last: i64,
}

/// Packets on the way to a decoder.
#[derive(Default)]
struct Lane {
    stream: Option<Stream>,
    packets: VecDeque<Packet>,
}

struct Shared {
    state: Mutex<State>,
    /// Tells all threads that something changed.
    changed: Condvar,
    output: Arc<output::Shared>,
    subtitles: subtitles::Shared,
    thumbnails: thumbnails::Shared,
    /// Tells the window that there is something new to see.
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether playing goes well enough for other work.
    fn has_time_to_spare(&self) -> bool {
        let state = self.lock();
        let queue = self.output.lock();
        state.is_video_done
            || state.is_video_hopeless
            || state.pictures.len() >= video::PICTURES_AHEAD / 2
            || !(queue.is_playing || queue.is_waiting)
    }

    /// Lets the clock run if it should, and if there is enough to play.
    ///
    /// Whoever needs both locks has to take that of the output last.
    fn start_if_ready(&self, state: &State) {
        let mut queue = self.output.lock();
        // Without packets for it, the sound has a gap and is not late.
        queue.is_more_coming = !state.is_audio_done
            && !(state.audio.packets.is_empty() && (state.is_full || state.is_read));
        let is_video_ready =
            !state.pictures.is_empty() || state.is_video_done || state.is_video_hopeless;
        let is_sound_ready = !queue.is_more_coming || queue.length() >= SOUND_TO_START;
        if queue.is_waiting && is_video_ready && is_sound_ready {
            queue.is_waiting = false;
            if queue.is_playing {
                queue.clock.start(Instant::now());
            }
        }
    }
}

/// Plays one file.
pub struct Player {
    shared: Arc<Shared>,
    output: Output,
    threads: Vec<JoinHandle<()>>,
    streams: Vec<Stream>,
    container: &'static str,
    format: &'static str,
    duration: Option<i64>,
    current: Option<Arc<Shown>>,
    /// Pictures that were never shown because the next one was due.
    dropped: u64,
    /// Whether the next picture is due whatever its time, as after a jump.
    wants_picture: bool,
    /// When the last jump was, until there is a picture.
    jumped: Option<Instant>,
}

impl Player {
    /// Opens a file and gets ready to play it. `wake` is called from other
    /// threads when there is something new to see.
    pub fn open(
        path: &Path,
        start: i64,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Player, SourceError> {
        let source = Source::open(path)?;
        let streams = source.streams().to_vec();
        let mut gaps = GapLog::default();
        for stream in &streams {
            if let Some(trouble) = obstacle(stream) {
                gaps.add_trouble(stream, trouble, None, None);
            }
        }
        // The default one if it can be decoded, or else any that can.
        let choose = |kind| {
            let all = streams
                .iter()
                .filter(move |s| s.kind == kind && obstacle(s).is_none());
            all.min_by_key(|stream| !stream.is_default).cloned()
        };
        let video = choose(StreamKind::Video);
        let format = video.as_ref().and_then(|stream| stream.video.as_ref());
        let frame_duration = format.and_then(|format| format.frame_duration);
        let video = Lane {
            stream: video,
            ..Lane::default()
        };
        let audio = Lane {
            stream: choose(StreamKind::Audio),
            ..Lane::default()
        };
        let output = if audio.stream.is_some() {
            Output::open()
        } else {
            Output::silent()
        };
        let duration = source.duration();
        let container = source.tracer();
        let format_name = source.format();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                is_closing: false,
                generation: 0,
                target: 0,
                is_video_done: video.stream.is_none(),
                is_audio_done: audio.stream.is_none(),
                video,
                audio,
                is_read: false,
                is_full: false,
                pictures: VecDeque::new(),
                is_video_hopeless: false,
                gaps,
                measures: Measures::new(frame_duration),
                last: 0,
            }),
            changed: Condvar::new(),
            output: output.shared.clone(),
            subtitles: subtitles::Shared::new(path, &streams),
            thumbnails: thumbnails::Shared::default(),
            wake: Box::new(wake),
        });
        let spawn = |name: &str, work: Box<dyn FnOnce(&Shared) + Send>| {
            let shared = shared.clone();
            let thread = thread::Builder::new().name(name.into());
            thread
                .spawn(move || work(&shared))
                .map_err(SourceError::from)
        };
        let threads = vec![
            spawn("read", Box::new(move |shared| read(shared, source)))?,
            spawn("video", Box::new(video::decode))?,
            spawn("sound", Box::new(sound::decode))?,
            spawn("subtitles", Box::new(subtitles::read))?,
        ];
        // Closing does not wait for these, which can be busy for a moment.
        spawn("draw subtitles", Box::new(subtitles::draw))?;
        spawn(
            "subtitle files",
            Box::new(|shared| shared.find_subtitle_files()),
        )?;
        let file = path.to_owned();
        spawn(
            "thumbnails",
            Box::new(move |shared| thumbnails::make(shared, &file)),
        )?;
        let mut player = Player {
            shared,
            output,
            threads,
            streams,
            container,
            format: format_name,
            duration,
            current: None,
            dropped: 0,
            wants_picture: true,
            jumped: None,
        };
        player.seek(start);
        Ok(player)
    }

    pub fn streams(&self) -> &[Stream] {
        &self.streams
    }

    /// The tracer that reads the file.
    pub fn container(&self) -> &'static str {
        self.container
    }

    /// The kind of file, such as `MKV`.
    pub fn format(&self) -> &'static str {
        self.format
    }

    /// How long the file plays, or as far as is known.
    pub fn duration(&self) -> i64 {
        self.duration.unwrap_or_else(|| self.shared.lock().last)
    }

    /// The time in the file, in nanoseconds.
    pub fn position(&self) -> i64 {
        self.output.shared.lock().clock.at(Instant::now()).max(0)
    }

    /// Whether it plays, or will as soon as the decoders are ready.
    pub fn is_playing(&self) -> bool {
        self.output.shared.lock().is_playing
    }

    /// Whether playing or jumping waits for the decoders.
    pub fn is_waiting(&self) -> bool {
        self.output.shared.lock().is_waiting
    }

    pub fn is_heard(&self) -> bool {
        self.output.is_heard()
    }

    pub fn play(&mut self) {
        if self.is_at_end() {
            self.seek(0);
        }
        let mut queue = self.output.shared.lock();
        queue.is_playing = true;
        if !queue.is_waiting {
            queue.clock.start(Instant::now());
        }
    }

    pub fn pause(&mut self) {
        let mut queue = self.output.shared.lock();
        queue.is_playing = false;
        queue.clock.stop(Instant::now());
    }

    /// From 0 to 1.
    pub fn set_volume(&mut self, volume: f32) {
        self.output.shared.lock().volume = volume.clamp(0.0, 1.0);
    }

    /// Goes to a time.
    pub fn seek(&mut self, time: i64) {
        let time = time.clamp(0, self.duration.unwrap_or(i64::MAX));
        self.jump(time, |_| {});
    }

    fn jump(&mut self, time: i64, change: impl FnOnce(&mut State)) {
        let mut state = self.shared.lock();
        change(&mut state);
        state.generation += 1;
        state.target = time;
        state.video.packets.clear();
        state.audio.packets.clear();
        state.pictures.clear();
        state.measures.forget_key();
        state.is_read = false;
        state.is_full = false;
        state.is_video_done = state.video.stream.is_none();
        state.is_audio_done = state.audio.stream.is_none();
        let mut queue = self.output.shared.lock();
        queue.clear();
        queue.generation = state.generation;
        queue.clock = Clock::stopped_at(time);
        queue.is_waiting = true;
        queue.is_more_coming = !state.is_audio_done;
        drop(queue);
        drop(state);
        self.wants_picture = true;
        self.jumped = Some(Instant::now());
        self.shared.subtitles.jump(time);
        self.shared.changed.notify_all();
        self.output.shared.notify();
    }

    /// The stream that is seen.
    pub fn video(&self) -> Option<usize> {
        let state = self.shared.lock();
        state.video.stream.as_ref().map(|stream| stream.index)
    }

    /// The stream that is heard.
    pub fn audio(&self) -> Option<usize> {
        self.shared
            .lock()
            .audio
            .stream
            .as_ref()
            .map(|stream| stream.index)
    }

    /// Changes to another sound track.
    pub fn select_audio(&mut self, index: usize) {
        let Some(stream) = self.streams.get(index).cloned() else {
            return;
        };
        if stream.kind == StreamKind::Audio && obstacle(&stream).is_none() {
            let time = self.position();
            self.jump(time, |state| state.audio.stream = Some(stream));
        }
    }

    /// The subtitles that can be chosen, and those that no tracer can read.
    pub fn subtitle_tracks(&self) -> Vec<SubtitleTrack> {
        self.shared.subtitles.tracks()
    }

    /// The subtitles that are shown.
    pub fn subtitles(&self) -> Option<SubtitleId> {
        self.shared.subtitles.selected()
    }

    /// The subtitles that were chosen last, even if they are off.
    pub fn last_subtitles(&self) -> Option<SubtitleId> {
        self.shared.subtitles.last()
    }

    /// Shows other subtitles, or none.
    pub fn select_subtitles(&mut self, id: Option<SubtitleId>) {
        self.shared.subtitles.select(id);
    }

    /// Reads a file with subtitles, and shows them when they are ready.
    pub fn add_subtitles(&mut self, file: PathBuf) {
        let shared = self.shared.clone();
        thread::spawn(move || shared.add_subtitle_files(&[file], true));
    }

    /// Tells how the video is shown, and gives the newest subtitles for it, with
    /// a number that changes with them.
    pub fn look_at_subtitles(&self, mut view: SubtitleView) -> (Arc<Overlay>, u64) {
        view.time = match &self.current {
            Some(shown) => shown.time,
            None => self.position(),
        };
        self.shared.subtitles.look(view);
        self.shared.subtitles.overlay()
    }

    /// Starts to make small pictures of the whole video that fit in a box, given
    /// in pixels. Only the first call counts.
    pub fn start_thumbnails(&self, most: (usize, usize)) {
        self.shared.thumbnails.start(most);
    }

    /// Tells which time is pointed at, so that its small picture comes first.
    /// The window is woken up when there are new ones.
    pub fn want_thumbnail(&self, time: Option<i64>) {
        self.shared.thumbnails.want(time);
    }

    /// The small picture to show for a time, as the time at which the video shows it.
    /// At first it can be another one that is close.
    pub fn best_thumbnail(&self, time: i64) -> Option<i64> {
        self.shared.thumbnails.best(time)
    }

    /// Reads the small picture for a time that [`best_thumbnail`](Self::best_thumbnail) gave.
    pub fn load_thumbnail(&self, key: i64) -> Option<SmallPicture> {
        self.shared.thumbnails.load(key)
    }

    /// Whether everything was played.
    pub fn is_at_end(&self) -> bool {
        let state = self.shared.lock();
        let queue = self.output.shared.lock();
        let end = match &self.current {
            Some(shown) => shown.end,
            // The time goes on even if nothing can be decoded.
            None if state.is_video_hopeless => self.duration.unwrap_or(0),
            None => 0,
        };
        state.is_video_done
            && state.pictures.is_empty()
            && state.is_audio_done
            && queue.is_empty()
            && !queue.is_waiting
            && queue.clock.at(Instant::now()) >= end
    }

    /// Goes on in time. Call this at least a few times per second while
    /// playing. The result is the picture to show, if it changed.
    pub fn tick(&mut self) -> Option<Arc<Shown>> {
        self.output.tick();
        let time = self.output.shared.lock().clock.at(Instant::now());
        let mut state = self.shared.lock();
        let mut next: Option<Arc<Shown>> = None;
        while let Some(front) = state.pictures.front()
            && (front.time <= time || self.wants_picture)
        {
            self.wants_picture = false;
            self.dropped += u64::from(next.is_some());
            next = state.pictures.pop_front();
        }
        if let Some(shown) = &next {
            state.measures.learn_duration(shown.end - shown.time);
            if let Some(jumped) = self.jumped.take() {
                state.measures.jump = Some(jumped.elapsed());
            }
        }
        self.shared.start_if_ready(&state);
        drop(state);
        if next.is_some() {
            self.shared.changed.notify_all();
            self.current = next.clone();
        }
        if self.is_playing() && self.is_at_end() {
            self.pause();
        }
        next
    }

    /// When the next picture is due, in nanoseconds of the file.
    pub fn next_time(&self) -> Option<i64> {
        self.shared.lock().pictures.front().map(|shown| shown.time)
    }

    /// Shows the next picture, while paused.
    pub fn step_forward(&mut self) {
        let time = self.next_time();
        if let Some(time) = time {
            self.output.shared.lock().clock = Clock::stopped_at(time);
        }
    }

    /// Shows the previous picture, while paused.
    pub fn step_back(&mut self) {
        if let Some(shown) = &self.current {
            let time = shown.time;
            self.seek(time - 1);
        }
    }

    /// The picture that is shown.
    pub fn current(&self) -> Option<&Arc<Shown>> {
        self.current.as_ref()
    }

    /// How long the work took lately.
    pub fn measures(&self) -> Measures {
        self.shared.lock().measures.clone()
    }

    /// Adds what the window did for a picture.
    pub fn add_time(&self, step: Step, time: Duration) {
        self.shared.lock().measures.add(step, time);
    }

    /// What is ready to be decoded, shown and heard.
    pub fn ready(&self) -> Ready {
        let state = self.shared.lock();
        let lane = if state.video.stream.is_some() {
            &state.video
        } else {
            &state.audio
        };
        let times = || lane.packets.iter().filter_map(|packet| packet.time);
        let length = times().max().zip(times().min());
        let queue = self.output.shared.lock();
        Ready {
            packets: lane.packets.len(),
            wanted_packets: PACKETS_AHEAD,
            packets_length: length.map_or(0, |(last, first)| last - first),
            pictures: state.pictures.len(),
            wanted_pictures: video::PICTURES_AHEAD,
            sound: queue.length(),
            wanted_sound: sound::SOUND_AHEAD,
            pauses: queue.pauses,
        }
    }

    /// Channels and samples per second of the sound card.
    pub fn sound_card(&self) -> Option<(usize, u32)> {
        let output = &self.output.shared;
        let is_heard = self.output.is_heard();
        is_heard.then_some((output.channels, output.sample_rate))
    }

    pub fn gaps(&self) -> GapLog {
        self.shared.lock().gaps.clone()
    }

    /// Why there is no picture although the file has video.
    pub fn missing_video(&self) -> Option<Gap> {
        let index = self
            .streams
            .iter()
            .position(|stream| stream.kind == StreamKind::Video)?;
        let state = self.shared.lock();
        let is_missing = state.video.stream.is_none() || state.is_video_hopeless;
        let index = state
            .video
            .stream
            .as_ref()
            .map_or(index, |stream| stream.index);
        let mut gaps = state
            .gaps
            .list()
            .iter()
            .filter(|gap| gap.stream == Some(index));
        if is_missing {
            gaps.next().cloned()
        } else {
            None
        }
    }

    /// How many pictures came too late to be shown.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.lock().is_closing = true;
        self.shared.changed.notify_all();
        self.shared.subtitles.close();
        self.shared.thumbnails.close();
        self.output.shared.notify();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// Reads packets until the player closes.
fn read(shared: &Shared, mut source: Source) {
    let mut generation = 0;
    let mut selected = Vec::new();
    let mut errors = 0;
    // Time spent since the last packet that counts.
    let mut spent = Duration::ZERO;
    loop {
        let mut state = shared.lock();
        while !state.is_closing
            && state.generation == generation
            && (state.is_read || state.is_full || generation == 0)
        {
            state = shared.wait(state);
            state.is_full = is_full(&state);
        }
        if state.is_closing {
            return;
        }
        if state.generation != generation {
            generation = state.generation;
            let target = state.target;
            let lanes = [&state.video, &state.audio];
            let streams = lanes.iter().filter_map(|lane| lane.stream.as_ref());
            let streams: Vec<usize> = streams.map(|stream| stream.index).collect();
            drop(state);
            errors = 0;
            if selected != streams {
                source.select(&streams);
                selected = streams;
            }
            if let Err(error) = source.seek(target) {
                add_source_error(&mut shared.lock().gaps, &source, error);
            }
            continue;
        }
        drop(state);

        let start = Instant::now();
        let packet = source.next_packet();
        spent += start.elapsed();
        let mut state = shared.lock();
        if state.generation != generation {
            continue;
        }
        match packet {
            Ok(Some(packet)) => {
                let State {
                    video,
                    audio,
                    measures,
                    ..
                } = &mut *state;
                let lead = video.stream.as_ref().or(audio.stream.as_ref());
                if lead.is_some_and(|stream| stream.index == packet.stream) {
                    let length = packet.duration.unwrap_or_else(|| measures.limit());
                    measures.add_for(Step::Read, std::mem::take(&mut spent), length);
                }
                let lane = [video, audio].into_iter().find(|lane| {
                    lane.stream
                        .as_ref()
                        .is_some_and(|stream| stream.index == packet.stream)
                });
                if let Some(lane) = lane {
                    lane.packets.push_back(packet);
                }
                state.is_full = is_full(&state);
            }
            Ok(None) => state.is_read = true,
            Err(error) => {
                errors += 1;
                state.is_read = error.is_final || errors > 1000;
                add_source_error(&mut state.gaps, &source, error);
            }
        }
        drop(state);
        shared.changed.notify_all();
    }
}

/// Whether one stream has so much that waiting for the others makes no sense.
fn is_far_ahead(lane: &&Lane) -> bool {
    let time = |packet: Option<&Packet>| packet.and_then(|packet| packet.time);
    let times = time(lane.packets.front()).zip(time(lane.packets.back()));
    // Some packets have less than a thousandth of a second.
    lane.packets.len() >= MOST_AHEAD && times.is_none_or(|(first, last)| last - first >= FAR_AHEAD)
}

/// Whether there is enough to do for the decoders.
fn is_full(state: &State) -> bool {
    let used = [&state.video, &state.audio]
        .into_iter()
        .filter(|lane| lane.stream.is_some());
    let used: Vec<&Lane> = used.collect();
    let bytes = |lane: &&Lane| {
        lane.packets
            .iter()
            .map(|packet| packet.data.len())
            .sum::<usize>()
    };
    used.iter().all(|lane| lane.packets.len() >= PACKETS_AHEAD)
        || used.iter().any(is_far_ahead)
        || used.iter().map(bytes).sum::<usize>() > MOST_BYTES
}
