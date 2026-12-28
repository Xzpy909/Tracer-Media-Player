//! Compares what a tracer decodes with what FFmpeg makes of the same video.
//!
//! FFmpeg is a program of its own, which the user has to have. It sends its
//! pictures through a pipe, in the simple YUV4MPEG2 format. Their times come
//! from the log of its `showinfo` filter.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, channel, sync_channel};
use std::thread;
use std::time::Duration;

use crate::check::add_source_error;
use crate::gaps::GapLog;
use crate::media::{
    Color, EXTENSIONS, Picture, Plane, Samples, Source, Stream, StreamKind, Trouble, VideoDecoder,
    VideoFormat,
};

const SECOND: i64 = 1_000_000_000;
/// Times are rounded in different ways, but not by more than this.
const NEAR: i64 = SECOND / 500;

/// What to compare, and how strictly.
#[derive(Debug, Clone)]
pub struct Settings {
    pub ffmpeg: PathBuf,
    /// Times in nanoseconds.
    pub start: i64,
    pub until: Option<i64>,
    /// Samples may differ by this much.
    pub tolerance: u32,
}

/// The outcome for one picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Verdict {
    pub time: i64,
    pub result: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    Same,
    Different(Difference),
    /// Only FFmpeg has a picture for this time.
    Missing,
    /// Only the tracer has a picture for this time.
    Extra,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Difference {
    /// The largest one between two samples.
    pub largest: u32,
    /// How many of the samples differ by more than the tolerance, from 0 to 1.
    pub share: f32,
    /// How close the pictures are over all, in dB.
    pub psnr: f32,
}

/// All outcomes of a video, in the order of time.
#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub same: u64,
    /// Those that are not the same.
    pub others: Vec<Verdict>,
    /// What the tracer reported on the way.
    pub gaps: GapLog,
}

impl Summary {
    pub fn add(&mut self, verdict: Verdict) {
        match verdict.result {
            Outcome::Same => self.same += 1,
            _ => self.others.push(verdict),
        }
    }

    /// How many pictures there were.
    pub fn count(&self) -> u64 {
        self.same + self.others.len() as u64
    }
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.others.is_empty() {
            return write!(f, "all {} pictures are the same", self.same);
        }
        let count = |test: fn(&Outcome) -> bool| {
            self.others
                .iter()
                .filter(|verdict| test(&verdict.result))
                .count()
        };
        let different = count(|result| matches!(result, Outcome::Different(_)));
        let missing = count(|result| *result == Outcome::Missing);
        let extra = count(|result| *result == Outcome::Extra);
        write!(f, "{} the same, {different} different", self.same)?;
        if missing > 0 {
            write!(f, ", {missing} only from FFmpeg")?;
        }
        if extra > 0 {
            write!(f, ", {extra} only from the tracer")?;
        }
        Ok(())
    }
}

/// Finds FFmpeg next to the player, or where the system looks for programs.
/// The environment variable `TRACER_FFMPEG` overrides that.
pub fn find_ffmpeg() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("TRACER_FFMPEG") {
        return Some(path.into());
    }
    let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
    let own = std::env::current_exe().ok();
    let own = own.as_deref().and_then(Path::parent).map(Path::to_owned);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let folders = own.into_iter().chain(std::env::split_paths(&path));
    folders
        .map(|folder| folder.join(&name))
        .find(|file| file.is_file())
}

/// Decodes the pictures of the first video in a file, with their times.
struct Pictures {
    source: Source,
    stream: Stream,
    decoder: VideoDecoder,
    /// Start and end, and whether the file has no time for it.
    times: HashMap<i64, (i64, i64, bool)>,
    last_end: i64,
    next_tag: i64,
    next_time: i64,
    start: i64,
    is_flushed: bool,
    errors: u32,
    gaps: GapLog,
}

/// The video that the player shows: the default one, or else the first.
fn choose_video(streams: &[Stream]) -> Option<&Stream> {
    let videos = streams
        .iter()
        .filter(|stream| stream.kind == StreamKind::Video);
    videos.min_by_key(|stream| (crate::media::obstacle(stream).is_some(), !stream.is_default))
}

impl Pictures {
    fn open(path: &Path, start: i64) -> Result<Pictures, String> {
        let mut source = Source::open(path).map_err(|error| error.to_string())?;
        let stream = choose_video(source.streams())
            .ok_or("the file has no video")?
            .clone();
        let failed = |trouble: Trouble| match stream.codec.tracer() {
            Some(tracer) => format!("{tracer} cannot decode it: {}", trouble.what),
            None => format!("there is no tracer for {}", stream.codec_name),
        };
        let decoder = VideoDecoder::new(&stream).map_err(failed)?;
        source.select(&[stream.index]);
        source.seek(start).map_err(|error| error.to_string())?;
        Ok(Pictures {
            source,
            stream,
            decoder,
            times: HashMap::new(),
            last_end: start,
            next_tag: 0,
            next_time: start,
            start,
            is_flushed: false,
            errors: 0,
            gaps: GapLog::default(),
        })
    }

    /// Start, end and picture. At the end there is nothing more.
    fn next(&mut self) -> Option<(i64, i64, Picture)> {
        loop {
            match self.decoder.next_picture() {
                Ok(Some(picture)) => {
                    let times = match picture.tag {
                        Some(tag) => self.times.remove(&tag),
                        None => Some((0, self.usual().unwrap_or(SECOND / 24), true)),
                    };
                    let Some((mut start, mut end, is_open)) = times else {
                        continue;
                    };
                    if is_open {
                        // It follows the one before.
                        (start, end) = (self.last_end, self.last_end + end - start);
                    }
                    self.last_end = end;
                    if picture.is_damaged {
                        self.report(Trouble::damaged_picture(), start);
                    }
                    if start >= self.start - SECOND / 2000 && start < end {
                        return Some((start, end, picture));
                    }
                    continue;
                }
                Ok(None) => {}
                Err(trouble) => {
                    self.report(trouble, self.next_time);
                    continue;
                }
            }
            if self.is_flushed {
                return None;
            }
            match self.source.next_packet() {
                Ok(Some(packet)) => {
                    let time = packet.time.unwrap_or(self.next_time);
                    let duration = packet
                        .duration
                        .or(self.usual())
                        .filter(|&length| length > 0);
                    self.next_time = time + duration.unwrap_or(SECOND / 24);
                    let shown = time.max(packet.shown.start)..self.next_time.min(packet.shown.end);
                    let tag = self.next_tag;
                    self.next_tag += 1;
                    let is_open = packet.time.is_none();
                    self.times.insert(tag, (shown.start, shown.end, is_open));
                    self.times.retain(|&known, _| known + 256 > tag);
                    if let Err(trouble) = self.decoder.decode(&packet.data, tag, packet.time) {
                        self.report(trouble, time);
                    }
                }
                Ok(None) => self.flush(),
                Err(error) => {
                    self.errors += 1;
                    let is_final = error.is_final || self.errors > 1000;
                    add_source_error(&mut self.gaps, &self.source, error);
                    if is_final {
                        self.flush();
                    }
                }
            }
        }
    }

    /// How long a picture is shown, if the file tells.
    fn usual(&self) -> Option<i64> {
        self.stream.video.as_ref()?.frame_duration
    }

    fn flush(&mut self) {
        self.decoder.flush();
        self.is_flushed = true;
    }

    fn report(&mut self, trouble: Trouble, time: i64) {
        let packet = (self.start == 0).then(|| self.next_tag.max(1) as u64 - 1);
        self.gaps
            .add_trouble(&self.stream, trouble, Some(time), packet);
    }
}

/// Pictures from a running FFmpeg.
struct Ffmpeg {
    child: Child,
    pictures: BufReader<ChildStdout>,
    /// The number of each picture, and its time.
    times: Receiver<(u64, i64)>,
    /// How many pictures came so far.
    count: u64,
    /// The last lines that are not about pictures.
    messages: Receiver<String>,
    format: Option<Format>,
}

/// What FFmpeg does with the pictures. YUV4MPEG2 has no transparency, and no way to
/// say that pictures are red, green and blue. FFmpeg would turn these into other
/// colors, so with a depth for them, the planes are relabeled.
fn filter(rgb_depth: Option<u8>) -> String {
    const LOG: &str = "showinfo=checksum=0";
    if let Some(depth) = rgb_depth {
        let depth = match depth {
            8 => String::new(),
            depth => format!("{depth}le"),
        };
        return format!(
            "{LOG},format=gbrp{depth},extractplanes=g+b+r[g][b][r];\
             [g][b][r]mergeplanes=0x00102000:yuv444p{depth}"
        );
    }
    // Those that fit stay as they are.
    let mut formats: Vec<String> = ["gray", "yuv411p", "yuvj420p", "yuvj422p", "yuvj444p"]
        .map(String::from)
        .into();
    for depth in ["", "9le", "10le", "12le", "14le", "16le"] {
        formats.extend(["420", "422", "444"].map(|chroma| format!("yuv{chroma}p{depth}")));
    }
    formats.extend(["9le", "10le", "12le", "16le"].map(|depth| format!("gray{depth}")));
    format!("{LOG},format={}", formats.join("|"))
}

/// The depth of a picture with green, blue and red planes.
fn rgb_depth(picture: &Picture) -> Option<u8> {
    let is_rgb = picture.color.matrix == 0 && picture.planes.len() == 3;
    is_rgb.then_some(picture.depth.0)
}

/// What the header of YUV4MPEG2 says.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Format {
    width: usize,
    height: usize,
    chroma_shift: Option<(u8, u8)>,
    depth: u8,
}

impl Ffmpeg {
    /// `video` counts the videos in the file. With a `limit`, it stops after so
    /// many pictures from `start` on. FFmpeg's times in this file are `shift` later
    /// than those of the tracer, unless they are the same. `rgb_depth` is for
    /// [`filter`].
    fn start(
        program: &Path,
        path: &Path,
        video: usize,
        start: i64,
        limit: Option<u32>,
        shift: Option<i64>,
        rgb_depth: Option<u8>,
    ) -> Result<Ffmpeg, String> {
        let is_shifted = shift.is_some();
        let shift = shift.unwrap_or(0);
        let mut command = Command::new(program);
        command.args([
            "-hide_banner",
            "-nostdin",
            "-nostats",
            "-noautorotate",
            "-copyts",
            // Otherwise it takes some shortcuts for speed.
            "-flags",
            "+bitexact",
        ]);
        let mut filter = filter(rgb_depth);
        if start > 0 {
            let seconds = |time: i64| format!("{}.{:09}", time / SECOND, time % SECOND);
            let mut jump = (start + shift).max(0);
            if is_shifted {
                // FFmpeg may jump too far where the file has no index.
                filter = format!("select=gte(t\\,{}),{filter}", seconds(jump));
                jump = (jump - 10 * SECOND).max(0);
            }
            if jump > 0 {
                command.args(["-seek_timestamp", "1", "-ss", &seconds(jump)]);
            }
        }
        command.arg("-i").arg(path);
        command.args(["-map", &format!("0:v:{video}"), "-vf", &filter]);
        command.args(["-fps_mode", "passthrough"]);
        if let Some(limit) = limit {
            command.args(["-frames:v", &limit.to_string()]);
        }
        command.args(["-strict", "-1", "-f", "yuv4mpegpipe", "-"]);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            // The player goes first.
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
            command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("FFmpeg does not start: {error}"))?;
        let (output, log) = (child.stdout.take(), child.stderr.take());
        let (Some(output), Some(log)) = (output, log) else {
            return Err("FFmpeg has no output".into());
        };
        let (time_sender, times) = channel();
        let (message_sender, messages) = channel();
        thread::spawn(move || {
            let mut time_base = None;
            for line in BufReader::new(log).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line);
                if let Some(base) = value_after(&line, "config in time_base:") {
                    time_base = parse_time_base(base);
                } else if !line.contains("showinfo") {
                    let _ = message_sender.send(line.trim().to_owned());
                }
                let Some((part, whole)) = time_base else {
                    continue;
                };
                for (number, time) in parse_times(&line) {
                    let time = i128::from(time) * i128::from(part) * i128::from(SECOND);
                    let time = (time / i128::from(whole)) as i64 - shift;
                    let _ = time_sender.send((number, time));
                }
            }
        });
        let pictures = BufReader::with_capacity(1 << 20, output);
        Ok(Ffmpeg {
            child,
            pictures,
            times,
            count: 0,
            messages,
            format: None,
        })
    }

    /// The next picture and its time.
    fn next(&mut self) -> Result<Option<(i64, Picture)>, String> {
        let broken = |error: io::Error| format!("the output of FFmpeg cannot be read: {error}");
        let mut line = Vec::new();
        self.pictures.read_until(b'\n', &mut line).map_err(broken)?;
        if self.format.is_none() {
            if line.is_empty() {
                return Err(self.last_words());
            }
            let header = String::from_utf8_lossy(&line);
            let format = parse_header(header.trim_end());
            self.format =
                Some(format.ok_or_else(|| format!("unknown pictures from FFmpeg: {header}"))?);
            return self.next();
        }
        let Some(format) = self.format.filter(|_| line.starts_with(b"FRAME")) else {
            return Ok(None);
        };
        let mut planes = Vec::new();
        for index in 0..if format.chroma_shift.is_some() { 3 } else { 1 } {
            let (x, y) = if index == 0 {
                (0, 0)
            } else {
                format.chroma_shift.unwrap_or_default()
            };
            let width = format.width.div_ceil(1 << x);
            let height = format.height.div_ceil(1 << y);
            let size = width * height * if format.depth > 8 { 2 } else { 1 };
            let mut bytes = vec![0; size];
            self.pictures.read_exact(&mut bytes).map_err(broken)?;
            let samples = if format.depth > 8 {
                let (pairs, _) = bytes.as_chunks::<2>();
                let words = pairs.iter().map(|&pair| u16::from_le_bytes(pair));
                Samples::Words(words.collect())
            } else {
                Samples::Bytes(bytes)
            };
            planes.push(Plane {
                width,
                height,
                samples,
            });
        }
        let time = self.next_time()?;
        let picture = Picture {
            tag: None,
            width: format.width,
            height: format.height,
            chroma_shift: format.chroma_shift.unwrap_or_default(),
            depth: (format.depth, format.depth),
            planes,
            // The tracer knows this.
            color: Color::UNKNOWN,
            is_chroma_at_edge: (true, false),
            is_damaged: false,
        };
        Ok(Some((time, picture)))
    }

    /// The time of the picture that was just read.
    fn next_time(&mut self) -> Result<i64, String> {
        // It is in the log before the picture is written.
        const PATIENCE: Duration = Duration::from_secs(10);
        while let Ok((number, time)) = self.times.recv_timeout(PATIENCE) {
            if number == self.count {
                self.count += 1;
                return Ok(time);
            }
        }
        Err("FFmpeg gave no time for a picture".into())
    }

    /// Why nothing came.
    fn last_words(&mut self) -> String {
        let _ = self.child.wait();
        let is_error = |line: &String| {
            let line = line.to_lowercase();
            [
                "error",
                "invalid",
                "unable",
                "no such",
                "matches no",
                "not ",
            ]
            .iter()
            .any(|word| line.contains(word))
        };
        let last = self.messages.iter().filter(is_error).last();
        format!(
            "FFmpeg gave no pictures: {}",
            last.unwrap_or_else(|| "it does not say why".into())
        )
    }
}

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        // It may be done already.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Numbers and times of pictures in a line of the log, such as
/// `n:   7 pts:    512 pts_time:0.04`. FFmpeg may write several messages into
/// one line, or leave out the name of the filter at its start.
fn parse_times(line: &str) -> Vec<(u64, i64)> {
    let pieces: Vec<&str> = line.split(" pts:").collect();
    let times = pieces.windows(2).filter_map(|pair| {
        let number = pair[0].rsplit([' ', ':']).next()?;
        let time = pair[1].split_whitespace().next()?;
        Some((number.parse().ok()?, time.parse().ok()?))
    });
    times.collect()
}

fn value_after<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = line.split_once(name)?;
    rest.split_whitespace()
        .next()
        .map(|value| value.trim_end_matches(','))
}

fn parse_time_base(text: &str) -> Option<(i64, i64)> {
    let (part, whole) = text.split_once('/')?;
    Some((part.parse().ok()?, whole.parse().ok()?)).filter(|&(_, whole)| whole > 0)
}

fn parse_header(line: &str) -> Option<Format> {
    let mut words = line.split(' ');
    if words.next() != Some("YUV4MPEG2") {
        return None;
    }
    let (mut width, mut height, mut colors) = (0, 0, "420jpeg");
    for word in words {
        match word.split_at_checked(1)? {
            ("W", value) => width = value.parse().ok()?,
            ("H", value) => height = value.parse().ok()?,
            ("C", value) => colors = value,
            _ => {}
        }
    }
    let (chroma_shift, rest) = if let Some(rest) = colors.strip_prefix("mono") {
        (None, rest)
    } else {
        let (name, rest) = colors.split_at_checked(3)?;
        let shift = match name {
            "420" => (1, 1),
            "422" => (1, 0),
            "444" => (0, 0),
            "411" => (2, 0),
            _ => return None,
        };
        (Some(shift), rest)
    };
    let depth = match rest.trim_start_matches('p') {
        "" | "jpeg" | "mpeg2" | "aldv" => 8,
        depth => depth.parse().ok()?,
    };
    let is_valid = width > 0 && height > 0 && (8..=16).contains(&depth);
    is_valid.then_some(Format {
        width,
        height,
        chroma_shift,
        depth,
    })
}

/// The times of the first two pictures, if FFmpeg gives later ones to the same
/// pictures. That happens where the file only tells when to decode them: FFmpeg
/// takes the time of the packet that made it give out a picture, which is the
/// next one if there are B pictures.
fn find_lag(ffmpeg: &Path, path: &Path, stream: &Stream) -> Result<Option<[i64; 2]>, String> {
    let has_lag = |video: &VideoFormat| video.coding.has_decoding_times;
    if !stream.video.as_ref().is_some_and(has_lag) {
        return Ok(None);
    }
    let mut own = Pictures::open(path, 0)?;
    let (Some((first, ..)), Some((second, ..))) = (own.next(), own.next()) else {
        return Ok(None);
    };
    let video = video_number(own.source.streams(), stream.index);
    let mut other = Ffmpeg::start(ffmpeg, path, video, 0, Some(2), None, None)?;
    let other = other.next()?.and(other.next()?);
    let is_later = other.is_some_and(|(time, _)| time > second + SECOND / 200);
    Ok(is_later.then_some([first, second]))
}

/// Turns the times of FFmpeg into those of the file, see [`find_lag`]. Each is that
/// of the picture before. `known` are those of the first pictures.
struct LagUndoer {
    known: VecDeque<i64>,
    last: Option<i64>,
}

impl LagUndoer {
    fn undo(&mut self, time: i64) -> i64 {
        let last = self.last.replace(time).unwrap_or(time);
        self.known.pop_front().unwrap_or(last)
    }
}

/// Compares all pictures. `report` gets each verdict, and returns whether to go
/// on. An error means that nothing can be compared.
pub fn compare(
    path: &Path,
    settings: &Settings,
    mut report: impl FnMut(Verdict) -> bool,
) -> Result<GapLog, String> {
    let mut pictures = Pictures::open(path, settings.start)?;
    let video = video_number(pictures.source.streams(), pictures.stream.index);
    let ffmpeg = &settings.ffmpeg;
    let mut first = pictures.next();
    let rgb_depth = first.as_ref().and_then(|(.., picture)| rgb_depth(picture));
    let mut start = settings.start;
    let mut lag = None;
    if let Some(known) = find_lag(ffmpeg, path, &pictures.stream)? {
        let mut known = VecDeque::from(known);
        if let Some(&(time, ..)) = first.as_ref().filter(|_| start > 0) {
            known = [time].into();
            // The picture before that has this time.
            start = time + NEAR;
        }
        lag = Some(LagUndoer { known, last: None });
    }
    let shift = shift(ffmpeg, path, &pictures.source, video)?;
    let mut ffmpeg = Ffmpeg::start(ffmpeg, path, video, start, None, shift, rgb_depth)?;
    let is_over = |time: i64| settings.until.is_some_and(|until| time >= until);
    thread::scope(|scope| {
        // Both sides work at the same time, a few pictures ahead.
        let (own_sender, own) = sync_channel(4);
        let (other_sender, other) = sync_channel(4);
        let reader = scope.spawn(move || {
            while let Some(picture) = first.take().or_else(|| pictures.next()) {
                if is_over(picture.0) || own_sender.send(picture).is_err() {
                    break;
                }
            }
            pictures.gaps
        });
        let watcher = scope.spawn(move || {
            while let Some((time, picture)) = ffmpeg.next()? {
                let time = lag.as_mut().map_or(time, |lag| lag.undo(time));
                let picture = (time, picture);
                if is_over(picture.0) || other_sender.send(picture).is_err() {
                    break;
                }
            }
            Ok(())
        });
        let mut problem = None;
        let mut has_own = false;
        let (mut left, mut right) = (own.recv().ok(), other.recv().ok());
        loop {
            has_own |= left.is_some();
            if !has_own {
                // Everything would be missing, which the gaps tell already.
                break;
            }
            let (time, result) = match (&left, &right) {
                (None, None) => break,
                (Some((start, ..)), None) => (*start, Outcome::Extra),
                (None, Some((time, _))) => (*time, Outcome::Missing),
                (Some((start, end, picture)), Some((time, reference))) => {
                    // Times are rounded in different ways.
                    let near = ((end - start) / 2).max(NEAR);
                    if *time < start - near {
                        (*time, Outcome::Missing)
                    } else if *time > start + near {
                        (*start, Outcome::Extra)
                    } else {
                        match difference(picture, reference, settings.tolerance) {
                            Ok(None) => (*start, Outcome::Same),
                            Ok(Some(difference)) => (*start, Outcome::Different(difference)),
                            Err(why) => {
                                problem = Some(why);
                                break;
                            }
                        }
                    }
                }
            };
            if !report(Verdict { time, result }) {
                break;
            }
            if result != Outcome::Missing {
                left = own.recv().ok();
            }
            if result != Outcome::Extra {
                right = other.recv().ok();
            }
        }
        // This also stops the threads.
        drop((own, other));
        let gaps = reader.join().map_err(|_| "the tracer crashed")?;
        let watched: Result<(), String> = watcher.join().map_err(|_| "reading FFmpeg failed")?;
        match problem {
            Some(problem) => Err(problem),
            None if has_own => watched.map(|()| gaps),
            None => match gaps.list().first() {
                Some(gap) => Err(format!("the tracer gives no picture: {}", gap.what)),
                None => Err("the tracer gives no picture".into()),
            },
        }
    })
}

/// How much later FFmpeg's times are than those of the tracer.
/// `video-container-tracer` counts from the start of the file, while a
/// recording of a broadcast may start at any time.
fn shift(ffmpeg: &Path, path: &Path, source: &Source, video: usize) -> Result<Option<i64>, String> {
    if source.tracer() != "video-container-tracer" {
        return Ok(None);
    }
    let first = Pictures::open(path, 0)?.next();
    let other = Ffmpeg::start(ffmpeg, path, video, 0, Some(1), None, None)?.next()?;
    Ok(match (first, other) {
        (Some((start, ..)), Some((time, _))) => Some(time - start),
        _ => Some(0),
    })
}

/// How many videos come before a stream.
fn video_number(streams: &[Stream], index: usize) -> usize {
    streams[..index]
        .iter()
        .filter(|stream| stream.kind == StreamKind::Video)
        .count()
}

/// FFmpeg's version of the picture that starts at a time. If there is none, it
/// is the next one, with its own time. `own` is what the tracer made of it.
pub fn reference(
    ffmpeg: &Path,
    path: &Path,
    time: i64,
    own: Option<&Picture>,
) -> Result<(i64, Picture), String> {
    let source = Source::open(path).map_err(|error| error.to_string())?;
    let stream = choose_video(source.streams()).ok_or("the file has no video")?;
    let video = video_number(source.streams(), stream.index);
    let rgb_depth = own.and_then(rgb_depth);
    let start =
        |start, shift| Ffmpeg::start(ffmpeg, path, video, start, Some(1), shift, rgb_depth)?.next();
    let next = if find_lag(ffmpeg, path, stream)?.is_some() {
        // The next time is the one that it has there.
        start(time + NEAR, None)?.map(|(_, picture)| (time, picture))
    } else {
        // A little earlier, because times are rounded in different ways.
        start((time - NEAR).max(0), shift(ffmpeg, path, &source, video)?)?
    };
    next.ok_or_else(|| "FFmpeg has no picture here".into())
}

/// Compares the samples of two pictures.
pub fn difference(
    picture: &Picture,
    reference: &Picture,
    tolerance: u32,
) -> Result<Option<Difference>, String> {
    let shape = |picture: &Picture| {
        let planes = picture
            .planes
            .iter()
            .map(|plane| (plane.width, plane.height));
        (picture.depth, planes.collect::<Vec<_>>())
    };
    // One of them may add empty color planes to a grey picture.
    if shape(picture) != shape(reference)
        && (picture.depth.0 != reference.depth.0
            || (picture.width, picture.height) != (reference.width, reference.height)
            || picture.planes.len() == reference.planes.len())
    {
        let name = |picture: &Picture| {
            let (width, height) = (picture.width, picture.height);
            let color = picture.planes.get(1).map_or(String::new(), |plane| {
                format!(" and {}x{} for color", plane.width, plane.height)
            });
            format!("{width}x{height}{color} with {} bits", picture.depth.0)
        };
        return Err(format!(
            "the pictures have different formats: {} here, {} from FFmpeg",
            name(picture),
            name(reference)
        ));
    }
    let mut total = Sums::default();
    for (own, other) in picture.planes.iter().zip(&reference.planes) {
        total.add(match (&own.samples, &other.samples) {
            (Samples::Bytes(own), Samples::Bytes(other)) => sums(own, other, tolerance),
            (Samples::Words(own), Samples::Bytes(other)) => sums(own, other, tolerance),
            (Samples::Words(own), Samples::Words(other)) => sums(own, other, tolerance),
            (Samples::Bytes(own), Samples::Words(other)) => sums(own, other, tolerance),
        });
    }
    if total.different == 0 {
        return Ok(None);
    }
    let most = f64::from((1u32 << picture.depth.0) - 1);
    let mean = total.squares as f64 / total.count as f64;
    Ok(Some(Difference {
        largest: total.largest,
        share: total.different as f32 / total.count as f32,
        psnr: (10.0 * (most * most / mean).log10()) as f32,
    }))
}

#[derive(Default)]
struct Sums {
    count: u64,
    different: u64,
    squares: u64,
    largest: u32,
}

impl Sums {
    fn add(&mut self, other: Sums) {
        self.count += other.count;
        self.different += other.different;
        self.squares += other.squares;
        self.largest = self.largest.max(other.largest);
    }
}

fn sums<A, B>(own: &[A], other: &[B], tolerance: u32) -> Sums
where
    A: Copy + Into<u32>,
    B: Copy + Into<u32>,
{
    let mut total = Sums {
        count: own.len() as u64,
        ..Sums::default()
    };
    // Pieces are small enough for sums in 32 bits, which are faster.
    for (own, other) in own.chunks(4096).zip(other.chunks(4096)) {
        let (mut different, mut largest) = (0u32, 0u32);
        for (&a, &b) in own.iter().zip(other) {
            let by = a.into().abs_diff(b.into());
            different += u32::from(by > tolerance);
            largest = largest.max(by);
        }
        if largest > 0 {
            let square = |(&a, &b): (&A, &B)| u64::from(a.into().abs_diff(b.into())).pow(2);
            total.squares += own.iter().zip(other).map(square).sum::<u64>();
        }
        total.different += u64::from(different);
        total.largest = total.largest.max(largest);
    }
    total
}

/// A grey picture that is bright where two pictures differ.
pub fn difference_picture(picture: &Picture, reference: &Picture) -> Option<Picture> {
    let (own, other) = (picture.planes.first()?, reference.planes.first()?);
    if (own.width, own.height) != (other.width, other.height) || picture.depth != reference.depth {
        return None;
    }
    let sample = |plane: &Plane, index: usize| match &plane.samples {
        Samples::Bytes(samples) => u32::from(samples[index]),
        Samples::Words(samples) => u32::from(samples[index]),
    };
    let mut bright = vec![0u8; own.width * own.height];
    let (x_shift, y_shift) = picture.chroma_shift;
    for (index, (own, other)) in picture.planes.iter().zip(&reference.planes).enumerate() {
        let (x_shift, y_shift) = if index == 0 {
            (0, 0)
        } else {
            (x_shift, y_shift)
        };
        for (place, bright) in bright.iter_mut().enumerate() {
            let (x, y) = (place % picture.width, place / picture.width);
            let place = (y >> y_shift) * own.width + (x >> x_shift);
            let by = sample(own, place).abs_diff(sample(other, place));
            // Even a difference of 1 has to be seen.
            let by = if by == 0 {
                0
            } else {
                (40 + 16 * (by - 1)).min(255)
            };
            *bright = (*bright).max(by as u8);
        }
    }
    Some(Picture {
        tag: None,
        width: own.width,
        height: own.height,
        chroma_shift: (0, 0),
        depth: (8, 8),
        planes: vec![Plane {
            width: own.width,
            height: own.height,
            samples: Samples::Bytes(bright),
        }],
        color: Color {
            primaries: 1,
            transfer: 1,
            matrix: 1,
            full_range: Some(true),
        },
        is_chroma_at_edge: (true, false),
        is_damaged: false,
    })
}

/// Whether a file name is worth a try.
pub(crate) fn is_video_name(path: &Path) -> bool {
    let extension = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    let extension = extension.to_ascii_lowercase();
    EXTENSIONS.contains(&extension.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undoes_the_lag() {
        let lag = |known: &[i64]| {
            let mut lag = LagUndoer {
                known: known.iter().copied().collect(),
                last: None,
            };
            [40, 80, 120, 160].map(|time| lag.undo(time))
        };
        assert_eq!(lag(&[0, 40]), [0, 40, 80, 120]);
        assert_eq!(lag(&[0]), [0, 40, 80, 120]);
    }

    fn grey(samples: Vec<u8>) -> Picture {
        Picture {
            tag: None,
            width: samples.len(),
            height: 1,
            chroma_shift: (0, 0),
            depth: (8, 8),
            planes: vec![Plane {
                width: samples.len(),
                height: 1,
                samples: Samples::Bytes(samples),
            }],
            color: Color::UNKNOWN,
            is_chroma_at_edge: (true, false),
            is_damaged: false,
        }
    }

    #[test]
    fn reads_headers() {
        let format = |line: &str| parse_header(line).unwrap();
        let first = format("YUV4MPEG2 W193 H108 F25:1 Ip A1:1 C420mpeg2 XYSCSS=420MPEG2");
        assert_eq!((first.width, first.height, first.depth), (193, 108, 8));
        assert_eq!(first.chroma_shift, Some((1, 1)));
        assert_eq!(format("YUV4MPEG2 W2 H2 C422p10 XYSCSS=422P10").depth, 10);
        assert_eq!(format("YUV4MPEG2 W2 H2 Cmono12").chroma_shift, None);
        assert_eq!(format("YUV4MPEG2 W2 H2 C420paldv").depth, 8);
        assert_eq!(parse_header("Moonforge W2 H2"), None);
    }

    #[test]
    fn measures_differences() {
        let (a, b) = (grey(vec![10, 20, 30, 40]), grey(vec![10, 21, 30, 44]));
        assert_eq!(difference(&a, &a, 0), Ok(None));
        let found = difference(&a, &b, 0).unwrap().unwrap();
        assert_eq!((found.largest, found.share), (4, 0.5));
        assert!((found.psnr - 41.85).abs() < 0.01, "{}", found.psnr);
        assert_eq!(difference(&a, &b, 1).unwrap().unwrap().share, 0.25);
        assert_eq!(difference(&a, &b, 4), Ok(None));
        assert!(difference(&a, &grey(vec![1]), 0).is_err());
        let Samples::Bytes(bright) = &difference_picture(&a, &b).unwrap().planes[0].samples else {
            panic!("it has 8 bits");
        };
        assert_eq!(bright[..], [0, 40, 0, 88]);
    }

    #[test]
    fn reads_the_log() {
        let line = "[Parsed_showinfo_0 @ 0x1] n:   7 pts:    512 pts_time:0.04 duration: 512";
        assert_eq!(parse_times(line), [(7, 512)]);
        let line = "n:1000 pts:-1 pts_time:-1 type:B n:1001 pts:   0 pts_time:0";
        assert_eq!(parse_times(line), [(1000, -1), (1001, 0)]);
        assert_eq!(parse_times("n:  12 pts:NOPTS pts_time:NOPTS"), []);
        let line = "[Parsed_showinfo_0 @ 0x1] config in time_base: 1/12800, frame_rate: 25/1";
        let base = value_after(line, "config in time_base:").and_then(parse_time_base);
        assert_eq!(base, Some((1, 12800)));
    }
}
