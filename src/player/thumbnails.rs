//! Small pictures of the whole video, to show above the seek bar.
//!
//! One thread makes them, apart from those that play. It has a reader and a
//! decoder of its own, and only decodes key frames, because each of them can be
//! decoded alone. The time under the mouse comes first, then a few that are
//! spread over the whole video, then those between them. The pictures are JPEG
//! files in the temporary folder until the video is closed.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use super::SECOND;
use crate::media::{Packet, Picture, SmallPicture, Source, VideoDecoder, shrink};

/// At most so many places of the video get a picture.
const MOST_PLACES: i64 = 200;
/// Places are not closer together than this.
const CLOSEST_PLACES: i64 = SECOND / 2;
/// How far from its time a picture may be shown.
const NEAR: i64 = 60 * SECOND;
const QUALITY: u8 = 95;
/// How long someone who points at the seek bar waits for playing, at most.
const PATIENCE: Duration = Duration::from_millis(250);
/// How many packets to look at for a key frame.
const KEY_SEARCH: usize = 600;
/// How many packets it may take to get a picture out.
const PICTURE_SEARCH: usize = 40;
/// After so many failures without any picture, there is no hope.
const HOPELESS: u32 = 8;
/// The file that is locked while its folder is in use.
const LOCK: &str = "in use";

/// What is known about a place in the video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Open,
    /// The time of the key frame for it.
    Key(i64),
    Failed,
}

#[derive(Default)]
struct State {
    is_closing: bool,
    /// The box that the pictures have to fit in, once they are asked for.
    most: Option<(usize, usize)>,
    /// The time under the mouse.
    wanted: Option<i64>,
    duration: i64,
    places: Vec<Place>,
    /// The finished pictures by the times of their key frames.
    made: BTreeMap<i64, PathBuf>,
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

    /// The place under the mouse, if it has no picture yet.
    fn wanted_place(&self) -> Option<usize> {
        let place = self.place_at(self.wanted?)?;
        (self.places[place] == Place::Open).then_some(place)
    }

    /// The best finished picture for a time.
    fn best(&self, time: i64) -> Option<i64> {
        let near = NEAR.max(self.duration / MOST_PLACES * 2);
        let is_near = |key: &i64| (key - time).abs() <= near;
        let own = self
            .place_at(time)
            .and_then(|place| match self.places[place] {
                Place::Key(key) => Some(key),
                _ => None,
            });
        if let Some(key) = own.filter(is_near) {
            return Some(key);
        }
        let before = self.made.range(..=time).next_back();
        let after = self.made.range(time..).next();
        let both = before.into_iter().chain(after).map(|(&key, _)| key);
        both.min_by_key(|key| (key - time).abs()).filter(is_near)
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
        self.lock().wanted = time;
    }

    pub fn best(&self, time: i64) -> Option<i64> {
        self.lock().best(time)
    }

    pub fn load(&self, key: i64) -> Option<SmallPicture> {
        let path = self.lock().made.get(&key)?.clone();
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
            if state.wanted_place().is_some() && start.elapsed() > PATIENCE {
                return true;
            }
            let short = Duration::from_millis(10);
            drop(self.changed.wait_timeout(state, short));
        }
        !self.lock().is_closing
    }
}

/// Makes the pictures of a file until all are there or the player closes.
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
    let Ok(mut decoder) = VideoDecoder::without_threads(&stream) else {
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
    let mut order = spread(count);
    let mut failed = 0;
    while shared.wait_for_player(player) {
        let state = shared.lock();
        let is_open = |place: &usize| state.places[*place] == Place::Open;
        let Some(place) = state.wanted_place().or_else(|| order.find(is_open)) else {
            return;
        };
        let time = state.time_of(place);
        drop(state);

        let key = find_key(&mut source, stream.index, time);
        let key_time = key.as_ref().map(|key| key.time.unwrap_or(time));
        let is_known = key_time.is_some_and(|time| shared.lock().made.contains_key(&time));
        let jpeg = key.filter(|_| !is_known).and_then(|key| {
            let picture = decode(&mut decoder, &mut source, &key)?;
            to_jpeg(&shrink(&picture, format, most))
        });

        let mut state = shared.lock();
        let (Some(folder), false) = (&state.folder, state.is_closing) else {
            return;
        };
        let file = folder.path.join(format!("{place}.jpg"));
        let is_written = jpeg.is_some_and(|jpeg| fs::write(&file, jpeg).is_ok());
        state.places[place] = match key_time {
            Some(time) if is_written || is_known => Place::Key(time),
            _ => Place::Failed,
        };
        if let Some(time) = key_time.filter(|_| is_written) {
            state.made.insert(time, file);
        }
        failed += u32::from(state.places[place] == Place::Failed);
        if failed >= HOPELESS && state.made.is_empty() {
            return;
        }
        let is_awaited = state.wanted.is_some();
        drop(state);
        if is_awaited {
            (player.wake)();
        }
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

    #[test]
    fn chooses_the_best_picture() {
        let mut state = state(1000, 100);
        assert_eq!(state.best(500 * SECOND), None);
        for time in [100, 480] {
            state.made.insert(time * SECOND, PathBuf::new());
        }
        let best = |state: &State, time: i64| state.best(time * SECOND).map(|key| key / SECOND);
        assert_eq!(best(&state, 470), Some(480));
        assert_eq!(best(&state, 500), Some(480));
        // Too far away from both.
        assert_eq!(best(&state, 300), None);
        // Its own one is better than one that is closer.
        state.places[47] = Place::Key(440 * SECOND);
        assert_eq!(best(&state, 479), Some(440));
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
