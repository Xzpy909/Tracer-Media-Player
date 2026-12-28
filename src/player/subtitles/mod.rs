//! Subtitles: those in the file, captions inside of the video, and files.
//!
//! Two more threads work for them. One reads the chosen track with a reader of
//! its own, first around the current time and then all the rest, so that the
//! ones that started long before a jump are there too. The other draws, so that
//! the pictures never wait for it.

mod draw;
mod files;
mod fonts;
mod read;
mod timeline;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use subtitle_tracer::Channel;

use crate::media::{Stream, StreamKind, Trouble, obstacle};
pub(super) use draw::draw;
pub use files::is_subtitle_name;
use files::{Content, find_beside, load};
pub(super) use read::read;
use timeline::Timeline;

/// One choice of subtitles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SubtitleId {
    /// Index of the stream, which can be a video with captions. Files come after
    /// all streams.
    pub stream: usize,
    /// Which captions, if there can be several.
    pub channel: Option<Channel>,
}

/// Subtitles that can be chosen, or that would be if a tracer could read them.
#[derive(Debug, Clone)]
pub struct SubtitleTrack {
    pub id: SubtitleId,
    /// What it is, for people to read.
    pub label: String,
    /// The same without the format.
    pub name: String,
    pub format: String,
    /// The tracer that reads it.
    pub tracer: Option<&'static str>,
    /// Why it cannot be shown.
    pub obstacle: Option<String>,
    pub is_default: bool,
}

/// How the video is shown right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubtitleView {
    /// The time of the picture, in nanoseconds.
    pub time: i64,
    /// Size of the video in the window, in pixels.
    pub size: (u32, u32),
    /// How far the window goes beyond the video, on the left and right, and
    /// at the top and bottom.
    pub border: (f32, f32),
    /// How much of the lower part of the video something else covers. Text
    /// without a place of its own goes above that.
    pub covered: f32,
}

/// A picture to lay over the video.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayPart {
    /// Left, top, width and height, as parts of the size of the video.
    pub place: [f32; 4],
    /// Width and height of the picture.
    pub size: [usize; 2],
    /// Premultiplied RGBA.
    pub pixels: Vec<u8>,
}

/// All that is to be seen at a moment.
#[derive(Debug, Default)]
pub struct Overlay {
    pub parts: Vec<OverlayPart>,
}

#[derive(Default)]
struct State {
    is_closing: bool,
    /// Counts jumps and changes of the track.
    change: u64,
    target: i64,
    selected: Option<SubtitleId>,
    is_shown: bool,
    view: Option<SubtitleView>,
    /// Whether there is something new to draw.
    is_dirty: bool,
    overlay: Arc<Overlay>,
    /// Counts the changes of the overlay.
    version: u64,
    /// Files with subtitles, as streams after those of the video.
    files: Vec<(Stream, Arc<Content>)>,
    channels: BTreeSet<SubtitleId>,
}

/// What the threads share.
pub(super) struct Shared {
    path: PathBuf,
    streams: Vec<Stream>,
    state: Mutex<State>,
    changed: Condvar,
    /// Only for the two threads. Whoever needs both locks takes this one first.
    timeline: Mutex<Timeline>,
    /// Makes the reader stop looking for the next packet.
    is_stopped: Arc<AtomicBool>,
    /// The time that was last asked for.
    position: AtomicI64,
}

impl Shared {
    pub fn new(path: &Path, streams: &[Stream]) -> Shared {
        Shared {
            path: path.to_owned(),
            streams: streams.to_vec(),
            state: Mutex::default(),
            changed: Condvar::new(),
            timeline: Mutex::default(),
            is_stopped: Arc::default(),
            position: AtomicI64::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn timeline(&self) -> MutexGuard<'_, Timeline> {
        self.timeline.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The video of the file.
    fn video(&self) -> Option<&Stream> {
        let mut streams = self.streams.iter();
        streams.find(|stream| stream.kind == StreamKind::Video)
    }

    /// Pictures of the video in a second.
    fn frame_rate(&self) -> Option<f64> {
        let duration = self.video()?.video.as_ref()?.frame_duration?;
        Some(1e9 / duration as f64)
    }

    /// Tells the drawer that there is more to see.
    fn redraw(&self) {
        self.lock().is_dirty = true;
        self.changed.notify_all();
    }

    pub fn close(&self) {
        let mut state = self.lock();
        state.is_closing = true;
        self.is_stopped.store(true, Ordering::Relaxed);
        drop(state);
        self.changed.notify_all();
    }

    /// Goes to a time.
    pub fn jump(&self, time: i64) {
        self.position.store(time, Ordering::Relaxed);
        let mut state = self.lock();
        state.target = time;
        self.restart(&mut state);
    }

    fn restart(&self, state: &mut State) {
        state.change += 1;
        self.is_stopped.store(true, Ordering::Relaxed);
        self.changed.notify_all();
    }

    pub fn selected(&self) -> Option<SubtitleId> {
        let state = self.lock();
        state.selected.filter(|_| state.is_shown)
    }

    pub fn last(&self) -> Option<SubtitleId> {
        self.lock().selected
    }

    pub fn select(&self, id: Option<SubtitleId>) {
        let mut state = self.lock();
        state.is_shown = id.is_some();
        state.is_dirty = true;
        if id.is_some() && state.selected != id {
            state.selected = id;
            state.target = self.position.load(Ordering::Relaxed);
            state.overlay = Arc::default();
            state.version += 1;
            self.restart(&mut state);
        }
        drop(state);
        self.changed.notify_all();
    }

    /// Notes captions that were found in a video. Returns whether they are
    /// new.
    pub fn add_channel(&self, stream: usize, channel: Channel) -> bool {
        let channel = Some(channel);
        self.lock().channels.insert(SubtitleId { stream, channel })
    }

    /// Everything that can be chosen: first the tracks of the file, then
    /// captions in the video, then other files.
    pub fn tracks(&self) -> Vec<SubtitleTrack> {
        let state = self.lock();
        let mut channels: BTreeMap<usize, Vec<SubtitleId>> = BTreeMap::new();
        for id in &state.channels {
            channels.entry(id.stream).or_default().push(*id);
        }
        let track = |stream: &Stream, id: SubtitleId| {
            let mut label = stream.describe();
            let mut name = stream.name();
            let mut format = stream.codec_name.clone();
            let mut tracer = stream.codec.tracer();
            if let Some(channel) = id.channel {
                let channel = channel_name(channel);
                (label, name) = match stream.kind {
                    StreamKind::Video => (format!("{channel}, in the video"), channel),
                    _ => (format!("{label}, {channel}"), format!("{name}, {channel}")),
                };
                if stream.kind == StreamKind::Video {
                    format = "in the video".into();
                    tracer = Some("subtitle-tracer");
                }
            }
            SubtitleTrack {
                id,
                label,
                name,
                format,
                tracer,
                obstacle: obstacle(stream).map(|trouble| trouble.what),
                is_default: stream.is_default
                    && !stream.is_forced
                    && stream.kind == StreamKind::Subtitle,
            }
        };
        let rows = |stream: &Stream| -> Vec<SubtitleTrack> {
            let only = SubtitleId {
                stream: stream.index,
                channel: None,
            };
            let ids = match channels.get(&stream.index) {
                Some(ids) if ids.len() > 1 || stream.kind == StreamKind::Video => &ids[..],
                None if stream.kind == StreamKind::Video => &[],
                _ => &[only],
            };
            ids.iter().map(|&id| track(stream, id)).collect()
        };
        let of_kind = |kind| self.streams.iter().filter(move |s| s.kind == kind);
        of_kind(StreamKind::Subtitle)
            .chain(of_kind(StreamKind::Video))
            .chain(state.files.iter().map(|(stream, _)| stream))
            .flat_map(rows)
            .collect()
    }

    /// Asks for what is to be seen. The answer comes a little later as a new
    /// version.
    pub fn look(&self, view: SubtitleView) {
        self.position.store(view.time, Ordering::Relaxed);
        let mut state = self.lock();
        if state.view != Some(view) {
            state.view = Some(view);
            state.is_dirty = true;
            drop(state);
            self.changed.notify_all();
        }
    }

    /// The newest picture, and its version.
    pub fn overlay(&self) -> (Arc<Overlay>, u64) {
        let state = self.lock();
        (state.overlay.clone(), state.version)
    }
}

/// The name of captions for people to read.
fn channel_name(channel: Channel) -> String {
    match channel {
        Channel::Cea608(number) => format!("captions CC{number}"),
        Channel::Cea708(number) => format!("captions, service {number}"),
        Channel::Teletext(page) => format!("page {page}"),
        Channel::Arib(number) => format!("language {number}"),
        Channel::AribNotice(number) => format!("notices {number}"),
        _ => "captions".into(),
    }
}

impl super::Shared {
    /// Logs what a tracer could not do with subtitles.
    fn add_subtitle_gap(&self, stream: &Stream, trouble: Trouble, time: Option<i64>) {
        self.lock().gaps.add_trouble(stream, trouble, time, None);
        (self.wake)();
    }

    /// Reads files with subtitles. The first new track is shown if `selects`.
    pub(super) fn add_subtitle_files(&self, paths: &[PathBuf], selects: bool) {
        let subtitles = &self.subtitles;
        let mut first = None;
        for path in paths {
            for file in load(path, subtitles.frame_rate()) {
                let mut stream = file.stream;
                let mut state = subtitles.lock();
                if state.is_closing {
                    return;
                }
                stream.index = subtitles.streams.len() + state.files.len();
                let id = SubtitleId {
                    stream: stream.index,
                    channel: None,
                };
                state.files.push((stream.clone(), Arc::new(file.content)));
                drop(state);
                if let Some(trouble) = obstacle(&stream) {
                    self.add_subtitle_gap(&stream, trouble, None);
                } else {
                    first.get_or_insert(id);
                }
                for trouble in file.troubles {
                    self.add_subtitle_gap(&stream, trouble, None);
                }
            }
        }
        if selects && first.is_some() {
            subtitles.select(first);
        }
        (self.wake)();
    }

    /// Reads the files that lie beside the video and have its name.
    pub(super) fn find_subtitle_files(&self) {
        self.add_subtitle_files(&find_beside(&self.subtitles.path), false);
    }
}
