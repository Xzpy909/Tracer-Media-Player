//! Small pictures of the whole video, to show above the seek bar.
//!
//! One thread makes them, apart from those that play, with a reader and decoders
//! of its own. First it decodes key frames all over the video, because each of
//! them can be decoded alone. Where the mouse points, it makes the very picture
//! that is shown at that time. In the time left, it fills the gaps between the
//! key frames, closest to the mouse first. The pictures are JPEG files in the
//! temporary folder until the video is closed.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use super::SECOND;
use crate::media::{
    Packet, Picture, SinglePictures, SmallPicture, Source, Stream, VideoDecoder, VideoFormat,
    shrink,
};

/// At most so many places of the video get a picture.
const MOST_PLACES: i64 = 200;
/// Places are not closer together than this.
const CLOSEST_PLACES: i64 = SECOND / 2;
/// How far from its time a picture may be shown.
const NEAR: i64 = 60 * SECOND;
const QUALITY: u8 = 95;
/// How long someone who points at the seek bar waits for playing, at most.
const PATIENCE: Duration = Duration::from_millis(250);
/// Pictures that come out on the way to another are not kept closer than this.
const CLOSEST_PICTURES: i64 = SECOND / 5;
/// How long to fill gaps between key frames, in total.
const FILLING: Duration = Duration::from_secs(180);
/// How long the mouse has to be still before gaps are filled.
const STILL: Duration = Duration::from_millis(400);
/// After so long without another move, the mouse is where it should be.
const MOVING: Duration = Duration::from_millis(60);
/// How many packets to look at for a key frame.
const KEY_SEARCH: usize = 600;
/// How many packets it may take to get a picture out.
const PICTURE_SEARCH: usize = 40;
/// After so many failures without any picture, there is no hope.
const HOPELESS: u32 = 8;
/// The file that is locked while its folder is in use.
const LOCK: &str = "in use";

/// What was done for a place in the video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Open,
    /// It has the picture of the key frame before it.
    HasKey,
    /// There is nothing more to do.
    Done,
}

/// A finished picture.
struct Made {
    path: PathBuf,
    /// Until when the video shows it.
    end: i64,
}

/// What to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Task {
    /// The key frame for a place.
    Key(usize),
    /// The very picture at a time.
    Exact(i64),
    /// Any picture close to the middle of a place.
    Fill(usize),
}

#[derive(Default)]
struct State {
    is_closing: bool,
    /// The box that the pictures have to fit in, once they are asked for.
    most: Option<(usize, usize)>,
    /// The time under the mouse.
    wanted: Option<i64>,
    /// The last one of these, and when it came.
    last_wanted: Option<(i64, Instant)>,
    /// A time for which there is no better picture.
    given_up: Option<i64>,
    duration: i64,
    places: Vec<Place>,
    /// The finished pictures by the times at which they are shown.
    made: BTreeMap<i64, Made>,
    /// How long gaps were filled.
    filled: Duration,
    folder: Option<Folder>,
}

impl State {
    fn place_at(&self, time: i64) -> Option<usize> {
        let last = self.places.len().checked_sub(1)?;
        let part = time.max(0) as f64 / self.duration as f64;
        Some(((part * self.places.len() as f64) as usize).min(last))
    }

    /// The middle of a place.
    fn time_of(&self, place: usize) -> i64 {
        let part = (place as f64 + 0.5) / self.places.len() as f64;
        (part * self.duration as f64) as i64
    }

    /// How far from its middle the picture of a place may be.
    fn slack(&self) -> i64 {
        self.duration / self.places.len().max(1) as i64 / 4
    }

    /// The picture that the video shows at a time, if it is finished.
    fn exact(&self, time: i64) -> Option<i64> {
        let (&start, made) = self.made.range(..=time).next_back()?;
        (made.end > time).then_some(start)
    }

    /// Whether a picture is that close to a time.
    fn has_near(&self, time: i64, distance: i64) -> bool {
        let mut near = self.made.range(time - distance..=time + distance);
        near.next().is_some()
    }

    /// What is missing under the mouse.
    fn wanted_task(&self) -> Option<Task> {
        let time = self.wanted?;
        let place = self.place_at(time)?;
        if self.exact(time).is_some() {
            return None;
        }
        if self.places[place] == Place::Open && !self.has_near(time, self.slack()) {
            return Some(Task::Key(place));
        }
        (self.given_up != Some(time)).then_some(Task::Exact(time))
    }

    /// The gap to fill that is closest to where the mouse was last.
    fn gap(&self) -> Option<Task> {
        let (time, _) = self.last_wanted.filter(|_| self.filled < FILLING)?;
        let has_gap = |place: &usize| self.places[*place] == Place::HasKey;
        let gaps = (0..self.places.len()).filter(has_gap);
        gaps.min_by_key(|&place| (self.time_of(place) - time).abs())
            .map(Task::Fill)
    }

    /// The best finished picture for a time.
    fn best(&self, time: i64) -> Option<i64> {
        let near = NEAR.max(self.duration / MOST_PLACES * 2);
        let before = self.made.range(..=time).next_back();
        let after = self.made.range(time..).next();
        // One that comes later can be from another scene, which often starts with
        // a key frame.
        let distance = |key: i64| {
            if key > time {
                3 * (key - time)
            } else {
                time - key
            }
        };
        let both = before.into_iter().chain(after).map(|(&key, _)| key);
        self.exact(time).or_else(|| {
            both.filter(|key| (key - time).abs() <= near)
                .min_by_key(|&key| distance(key))
        })
    }
}

#[derive(Default)]
pub(super) struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// Makes reading fail, to close at once.
    is_stopped: Arc<AtomicBool>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts to make pictures that fit in a box. Later calls do nothing.
    pub fn start(&self, most: (usize, usize)) {
        let mut state = self.lock();
        if state.most.is_none() {
            state.most = Some(most);
            self.changed.notify_all();
        }
    }

    pub fn want(&self, time: Option<i64>) {
        let mut state = self.lock();
        if state.wanted != time {
            state.wanted = time;
            if let Some(time) = time {
                state.last_wanted = Some((time, Instant::now()));
            }
            self.changed.notify_all();
        }
    }

    pub fn best(&self, time: i64) -> Option<i64> {
        self.lock().best(time)
    }

    pub fn load(&self, key: i64) -> Option<SmallPicture> {
        let path = self.lock().made.get(&key)?.path.clone();
        let image = jpeg_tracer::decode(&fs::read(path).ok()?).ok()?;
        Some(SmallPicture {
            width: image.width as usize,
            height: image.height as usize,
            rgb: image.to_rgb8(),
        })
    }

    /// Ends the work and deletes the files.
    pub fn close(&self) {
        self.is_stopped.store(true, Ordering::Relaxed);
        let mut state = self.lock();
        state.is_closing = true;
        state.made.clear();
        // The thread writes only while it has the lock, so nothing comes later.
        state.folder = None;
        self.changed.notify_all();
    }

    /// Waits until pictures are asked for. The result is the box for them.
    fn wait_for_start(&self) -> Option<(usize, usize)> {
        let mut state = self.lock();
        while !state.is_closing && state.most.is_none() {
            let changed = self.changed.wait(state);
            state = changed.unwrap_or_else(PoisonError::into_inner);
        }
        state.most.filter(|_| !state.is_closing)
    }

    /// Waits while playing needs the processor. Returns whether to go on.
    fn wait_for_player(&self, player: &super::Shared) -> bool {
        let start = Instant::now();
        while !player.has_time_to_spare() {
            let state = self.lock();
            if state.is_closing {
                return false;
            }
            if state.wanted_task().is_some() && start.elapsed() > PATIENCE {
                return true;
            }
            let short = Duration::from_millis(10);
            drop(self.changed.wait_timeout(state, short));
        }
        !self.lock().is_closing
    }
}

/// Makes the pictures of a file until the player closes.
pub(super) fn make(player: &super::Shared, path: &Path) {
    let shared = &player.thumbnails;
    let Some(most) = shared.wait_for_start() else {
        return;
    };
    lower_priority();
    let stream = player.lock().video.stream.clone();
    let Some(stream) = stream else { return };
    let Some(format) = &stream.video else { return };
    // Whatever fails here, playing reports it too.
    let Ok(mut source) = Source::open_stoppable(path, shared.is_stopped.clone()) else {
        return;
    };
    let Some(duration) = source.duration() else {
        return;
    };
    let Ok(decoder) = VideoDecoder::without_threads(&stream) else {
        return;
    };
    source.select(&[stream.index]);
    let count = (duration / CLOSEST_PLACES).clamp(1, MOST_PLACES) as usize;
    {
        let mut state = shared.lock();
        if state.is_closing {
            return;
        }
        let Ok(folder) = Folder::create(&base_folder()) else {
            return;
        };
        state.folder = Some(folder);
        state.duration = duration;
        state.places = vec![Place::Open; count];
    }
    let mut work = Work {
        shared,
        stream: &stream,
        source,
        output: Output {
            player,
            format,
            most,
        },
        keys: decoder,
        exact: None,
        fill: None,
        failed: 0,
    };
    let mut order = spread(count);
    while let Some(task) = work.next(&mut order) {
        if !shared.wait_for_player(player) {
            return;
        }
        let is_useful = match task {
            Task::Key(place) => work.make_key(place),
            Task::Exact(time) => work.make_exact(time),
            Task::Fill(place) => work.fill(place),
        };
        if !is_useful {
            return;
        }
    }
}

struct Work<'a> {
    shared: &'a Shared,
    stream: &'a Stream,
    source: Source,
    output: Output<'a>,
    keys: VideoDecoder,
    /// For pictures under the mouse, as fast as possible. It takes much memory,
    /// so it is only there while the mouse points at the seek bar.
    exact: Option<SinglePictures>,
    /// For the gaps, on this thread alone.
    fill: Option<SinglePictures>,
    /// How many key frames gave no picture.
    failed: u32,
}

impl Work<'_> {
    /// Waits for the next task, until the player closes.
    fn next(&mut self, order: &mut impl Iterator<Item = usize>) -> Option<Task> {
        let mut state = self.shared.lock();
        loop {
            if state.is_closing {
                return None;
            }
            if let Some(task) = state.wanted_task() {
                return Some(task);
            }
            if state.wanted.is_none() {
                self.exact = None;
            }
            let is_open = |place: &usize| state.places[*place] == Place::Open;
            if let Some(place) = order.find(is_open) {
                return Some(Task::Key(place));
            }
            // The mouse hardly ever stops after one pixel.
            let since = state.last_wanted.map(|(_, moved)| moved.elapsed());
            let since = since.filter(|_| state.wanted.is_some());
            if let Some(rest) = since.and_then(|since| STILL.checked_sub(since)) {
                let changed = self.shared.changed.wait_timeout(state, rest);
                state = changed.unwrap_or_else(PoisonError::into_inner).0;
                continue;
            }
            if let Some(gap) = state.gap() {
                return Some(gap);
            }
            self.fill = None;
            let changed = self.shared.changed.wait(state);
            state = changed.unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Makes the picture of the key frame for a place. Returns whether there is
    /// hope for more.
    fn make_key(&mut self, place: usize) -> bool {
        let time = self.shared.lock().time_of(place);
        let key = find_key(&mut self.source, self.stream.index, time);
        let key = key.map(|key| (key.time.unwrap_or(time), key));
        let is_made = key.is_some_and(|(start, key)| {
            if self.shared.lock().made.contains_key(&start) {
                return true;
            }
            let duration = key.duration.or(self.output.format.frame_duration);
            let shown = start..start + duration.unwrap_or(0).max(1);
            decode(&mut self.keys, &mut self.source, &key)
                .is_some_and(|picture| self.output.keep(shown, &picture))
        });
        let mut state = self.shared.lock();
        state.places[place] = if is_made { Place::HasKey } else { Place::Done };
        self.failed += u32::from(!is_made);
        self.failed < HOPELESS || !state.made.is_empty()
    }

    /// Makes the picture under the mouse.
    fn make_exact(&mut self, time: i64) -> bool {
        let mut exact = match self.exact.take() {
            Some(exact) => exact,
            None => match VideoDecoder::new(self.stream) {
                Ok(decoder) => SinglePictures::new(self.stream, decoder),
                Err(_) => return false,
            },
        };
        // What is decoded for one time mostly helps for others close to it.
        // So it goes on while the mouse moves, but not once it rests elsewhere.
        let is_close = |state: &State, range: &Range<i64>| {
            let is_moving = (state.last_wanted).is_some_and(|(_, moved)| moved.elapsed() < MOVING);
            state
                .wanted
                .is_some_and(|wanted| wanted == time || is_moving && range.contains(&wanted))
        };
        let is_done = self.decode(&mut exact, time, 0, is_close);
        self.exact = Some(exact);
        let mut state = self.shared.lock();
        if is_done && state.exact(time).is_none() {
            state.given_up = Some(time);
        }
        true
    }

    /// Makes a picture for a place that only has a key frame from before it.
    fn fill(&mut self, place: usize) -> bool {
        let start = Instant::now();
        let (time, slack) = {
            let mut state = self.shared.lock();
            let (time, slack) = (state.time_of(place), state.slack());
            if state.has_near(time, slack) {
                state.places[place] = Place::Done;
                return true;
            }
            (time, slack)
        };
        let mut fill = match self.fill.take() {
            Some(fill) => fill,
            None => match VideoDecoder::without_threads(self.stream) {
                Ok(decoder) => SinglePictures::new(self.stream, decoder),
                Err(_) => return false,
            },
        };
        let is_free = |state: &State, _: &Range<i64>| state.wanted_task().is_none();
        let is_done = self.decode(&mut fill, time, slack, is_free);
        self.fill = Some(fill);
        let mut state = self.shared.lock();
        if is_done {
            state.places[place] = Place::Done;
        }
        state.filled += start.elapsed();
        true
    }

    /// Decodes up to a time and keeps what comes out. Returns whether it got to
    /// the end, and did not stop because something else is more important.
    fn decode(
        &mut self,
        pictures: &mut SinglePictures,
        time: i64,
        slack: i64,
        is_best: impl Fn(&State, &Range<i64>) -> bool,
    ) -> bool {
        let mut is_interrupted = false;
        let mut goes_on = |range: &Range<i64>| {
            let goes_on = self.shared.wait_for_player(self.output.player)
                && is_best(&self.shared.lock(), range);
            is_interrupted |= !goes_on;
            goes_on
        };
        let mut give = |shown: Range<i64>, picture: &Picture| {
            let is_new = !self.shared.lock().has_near(shown.start, CLOSEST_PICTURES);
            if is_new || shown.contains(&time) {
                self.output.keep(shown, picture);
            }
        };
        pictures.decode(&mut self.source, time, slack, &mut goes_on, &mut give);
        !is_interrupted
    }
}

/// Where the finished pictures go.
struct Output<'a> {
    player: &'a super::Shared,
    format: &'a VideoFormat,
    most: (usize, usize),
}

impl Output<'_> {
    /// Writes a picture that is shown at that time. Returns whether it worked.
    fn keep(&self, shown: Range<i64>, picture: &Picture) -> bool {
        let Some(jpeg) = to_jpeg(&shrink(picture, self.format, self.most)) else {
            return false;
        };
        let mut state = self.player.thumbnails.lock();
        let (Some(folder), false) = (&state.folder, state.is_closing) else {
            return false;
        };
        let path = folder.path.join(format!("{}.jpg", shown.start));
        if fs::write(&path, jpeg).is_err() {
            return false;
        }
        let end = shown.end;
        state.made.insert(shown.start, Made { path, end });
        let is_awaited = state.wanted.is_some();
        drop(state);
        if is_awaited {
            (self.player.wake)();
        }
        true
    }
}

/// All places, first a few that are far apart, then those between them. Some
/// come twice.
fn spread(count: usize) -> impl Iterator<Item = usize> {
    let largest = count.next_power_of_two();
    let steps = std::iter::successors(Some(largest), |step| Some(step / 2).filter(|&s| s > 0));
    steps.flat_map(move |step| (step / 2..count).step_by(step))
}

/// The last key frame at or before a time, as far as the container knows.
fn find_key(source: &mut Source, stream: usize, time: i64) -> Option<Packet> {
    source.seek(time).ok()?;
    for _ in 0..KEY_SEARCH {
        let packet = source.next_packet().ok()??;
        if packet.stream == stream && packet.is_key {
            return Some(packet);
        }
    }
    None
}

/// Decodes a key frame, which was just read.
fn decode(decoder: &mut VideoDecoder, source: &mut Source, key: &Packet) -> Option<Picture> {
    const KEY: i64 = 0;
    let take = |decoder: &mut VideoDecoder| {
        while let Ok(Some(picture)) = decoder.next_picture() {
            if picture.tag == Some(KEY) {
                return Some(picture);
            }
        }
        None
    };
    decoder.reset();
    let _ = decoder.decode(&key.data, KEY, key.time);
    decoder.flush();
    let alone = take(decoder);
    if alone.as_ref().is_some_and(|picture| !picture.is_damaged) {
        return alone;
    }
    // Some need what comes next, such as the other field.
    decoder.reset();
    let _ = decoder.decode(&key.data, KEY, key.time);
    for tag in 1..=PICTURE_SEARCH {
        if let Some(picture) = take(decoder) {
            return Some(picture);
        }
        let Ok(Some(packet)) = source.next_packet() else {
            break;
        };
        let _ = decoder.decode(&packet.data, tag as i64, packet.time);
    }
    decoder.flush();
    take(decoder).or(alone)
}

fn to_jpeg(picture: &SmallPicture) -> Option<Vec<u8>> {
    let (width, height) = (picture.width as u32, picture.height as u32);
    jpeg_tracer::Encoder::new(width, height, jpeg_tracer::PixelFormat::Rgb8)
        .quality(QUALITY)
        .encode(&picture.rgb)
        .ok()
}

/// Everything else on the computer goes first, above all playing.
fn lower_priority() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
        };
        // If this fails, it is only less polite.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
    }
}

/// Where the folders for all open videos are.
fn base_folder() -> PathBuf {
    std::env::temp_dir().join("Tracer Player thumbnails")
}

/// A folder for the pictures of one video, which is deleted in the end.
struct Folder {
    path: PathBuf,
    /// Tells other players that this one still runs.
    lock: Option<File>,
}

impl Folder {
    fn create(base: &Path) -> io::Result<Folder> {
        let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let time = time.unwrap_or_default().as_nanos();
        let path = base.join(format!("{}-{time}", std::process::id()));
        fs::create_dir_all(&path)?;
        let lock = File::create(path.join(LOCK))?;
        lock.try_lock()?;
        Ok(Folder {
            path,
            lock: Some(lock),
        })
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // Windows does not delete open files.
        self.lock = None;
        // What is left, the next start deletes.
        let _ = fs::remove_dir_all(&self.path);
        if let Some(base) = self.path.parent() {
            // This only works without other folders in it.
            let _ = fs::remove_dir(base);
        }
    }
}

/// Deletes what is left of players that did not end as usual.
pub fn clean_up_thumbnails() {
    clean_up(&base_folder());
}

fn clean_up(base: &Path) {
    let Ok(folders) = fs::read_dir(base) else {
        return;
    };
    for folder in folders.flatten() {
        let path = folder.path();
        let is_used = File::open(path.join(LOCK)).is_ok_and(|lock| lock.try_lock().is_err());
        if !is_used {
            let _ = fs::remove_dir_all(path);
        }
    }
    // This only works if it is empty.
    let _ = fs::remove_dir(base);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(duration: i64, count: usize) -> State {
        State {
            duration: duration * SECOND,
            places: vec![Place::Open; count],
            ..State::default()
        }
    }

    #[test]
    fn spreads_the_places() {
        let first: Vec<_> = spread(147).take(5).collect();
        assert_eq!(first, [128, 64, 32, 96, 16]);
        for count in [1, 2, 3, 147, 200] {
            let mut all: Vec<_> = spread(count).collect();
            assert!(all.len() < 3 * count);
            all.sort_unstable();
            all.dedup();
            assert_eq!(all, (0..count).collect::<Vec<_>>());
        }
    }

    #[test]
    fn finds_places() {
        let state = state(100, 50);
        for (time, place) in [(-1, 0), (0, 0), (3, 1), (99, 49), (100, 49), (500, 49)] {
            assert_eq!(state.place_at(time * SECOND), Some(place), "{time} s");
        }
        assert_eq!(state.place_at(state.time_of(17)), Some(17));
        assert_eq!(State::default().place_at(5), None);
    }

    fn add(state: &mut State, start: i64, end: i64) {
        let made = Made {
            path: PathBuf::new(),
            end: end * SECOND,
        };
        state.made.insert(start * SECOND, made);
    }

    #[test]
    fn chooses_the_best_picture() {
        let mut state = state(1000, 100);
        assert_eq!(state.best(500 * SECOND), None);
        add(&mut state, 100, 101);
        add(&mut state, 480, 481);
        let best = |state: &State, time: i64| state.best(time * SECOND).map(|key| key / SECOND);
        assert_eq!(best(&state, 470), Some(480));
        assert_eq!(best(&state, 500), Some(480));
        // Too far away from both.
        assert_eq!(best(&state, 300), None);
        // What comes later has to be much closer.
        add(&mut state, 460, 461);
        assert_eq!(best(&state, 474), Some(460));
        assert_eq!(best(&state, 476), Some(480));
        // This one is shown for long, so it is right.
        add(&mut state, 440, 460);
        assert_eq!(best(&state, 459), Some(440));
    }

    #[test]
    fn first_looks_under_the_mouse() {
        let mut state = state(1000, 100);
        assert_eq!(state.wanted_task(), None);
        assert_eq!(state.gap(), None);
        let time = 474 * SECOND;
        (state.wanted, state.last_wanted) = (Some(time), Some((time, Instant::now())));
        assert_eq!(state.wanted_task(), Some(Task::Key(47)));
        state.places[47] = Place::HasKey;
        assert_eq!(state.wanted_task(), Some(Task::Exact(time)));
        state.given_up = Some(time);
        assert_eq!(state.wanted_task(), None);
        state.given_up = None;
        add(&mut state, 474, 475);
        assert_eq!(state.wanted_task(), None);

        state.places.fill(Place::HasKey);
        state.places[47] = Place::Done;
        assert_eq!(state.gap(), Some(Task::Fill(46)));
        state.filled = FILLING;
        assert_eq!(state.gap(), None);
    }

    #[test]
    fn deletes_only_what_is_left_over() {
        let base = std::env::temp_dir().join(format!("tracer thumbnails {}", std::process::id()));
        let used = Folder::create(&base).unwrap();
        let left = base.join("1-1");
        fs::create_dir_all(&left).unwrap();
        fs::write(left.join(LOCK), "").unwrap();
        fs::write(left.join("0.jpg"), "").unwrap();
        clean_up(&base);
        assert!(used.path.exists());
        assert!(!left.exists());
        drop(used);
        assert!(!base.exists());
    }
}
