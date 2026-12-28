//! Files that hold nothing but subtitles.

use std::fs;
use std::path::{Path, PathBuf};

use ass_tracer::Script;
use subtitle_tracer::{
    Cue, Format, Options, TextFile, Track, WarningKind, read_sup, read_ttml_pictures, read_vobsub,
};

use crate::media::{Codec, Stream, StreamKind, Trouble, TroubleKind, subtitle_name};

/// Larger files are something else.
const LARGEST: u64 = 512 << 20;

/// What a file has, ready for the timeline.
pub enum Content {
    Script(Script),
    Text(Vec<Cue>),
    Packets(Track),
    Nothing,
}

pub struct File {
    pub stream: Stream,
    pub content: Content,
    pub troubles: Vec<Trouble>,
}

/// Extensions that nothing else uses.
const NAMES: [&str; 20] = [
    "srt", "ass", "ssa", "vtt", "sup", "idx", "sub", "ttml", "dfxp", "smi", "sami", "rt", "jss",
    "pjs", "aqt", "stl", "usf", "scc", "mcc", "textst",
];

fn extension(path: &Path) -> String {
    let extension = path.extension().unwrap_or_default();
    extension.to_string_lossy().to_ascii_lowercase()
}

/// Whether a file that the user chose has subtitles, by its name.
pub fn is_subtitle_name(path: &Path) -> bool {
    let extension = extension(path);
    NAMES.contains(&extension.as_str()) || ["xml", "txt", "lrc"].contains(&extension.as_str())
}

/// The files with subtitles that have the name of the video, with or without
/// something after it, such as `Moonforge.en.srt` for `Moonforge.mkv`.
pub fn find_beside(video: &Path) -> Vec<PathBuf> {
    let (Some(folder), Some(name)) = (video.parent(), video.file_stem()) else {
        return Vec::new();
    };
    let folder = if folder.as_os_str().is_empty() {
        Path::new(".")
    } else {
        folder
    };
    let name = name.to_string_lossy();
    let is_ours = |path: &PathBuf| {
        let extension = extension(path);
        let file = path.file_stem().unwrap_or_default().to_string_lossy();
        let rest = file.strip_prefix(&*name);
        let is_named = rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'));
        let has_index = || extension == "sub" && index_of(path).is_some();
        is_named
            && (NAMES.contains(&extension.as_str()) || extension == "lrc")
            && !has_index()
            && path.is_file()
    };
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut files: Vec<PathBuf> = entries.map(|entry| entry.path()).filter(is_ours).collect();
    files.sort();
    files
}

/// The `.idx` file that belongs to a `.sub` file.
fn index_of(path: &Path) -> Option<PathBuf> {
    let names = ["idx", "IDX"].map(|extension| path.with_extension(extension));
    names.into_iter().find(|path| path.is_file())
}

/// Reads a file, which can have several tracks. What cannot be read is a track
/// that says why.
pub fn load(path: &Path, frame_rate: Option<f64>) -> Vec<File> {
    let title = path.file_name().unwrap_or_default().to_string_lossy();
    match read(path, frame_rate) {
        Ok(mut files) => {
            for file in &mut files {
                let inside = file.stream.title.take();
                file.stream.title = Some(match inside {
                    Some(inside) => format!("{title}, {inside}"),
                    None => title.to_string(),
                });
            }
            files
        }
        Err(trouble) => {
            let name = extension(path).to_uppercase();
            let mut stream = stream(Codec::Other, &name);
            stream.title = Some(title.into_owned());
            stream.blocked = Some(trouble.what);
            // Not the container is to blame.
            vec![File {
                stream,
                content: Content::Nothing,
                troubles: Vec::new(),
            }]
        }
    }
}

fn stream(codec: Codec, name: &str) -> Stream {
    Stream {
        index: 0,
        kind: StreamKind::Subtitle,
        codec,
        codec_name: name.to_owned(),
        config: None,
        language: None,
        title: None,
        is_default: false,
        is_forced: false,
        video: None,
        audio: None,
        captions: None,
        has_start_codes: false,
        blocked: None,
    }
}

fn read(path: &Path, frame_rate: Option<f64>) -> Result<Vec<File>, Trouble> {
    let unreadable = |error: std::io::Error| Trouble::new(TroubleKind::Damaged, error);
    let open = |path: &Path| {
        if fs::metadata(path).map_err(unreadable)?.len() > LARGEST {
            let what = "the file is too large for subtitles";
            return Err(Trouble::new(TroubleKind::Unsupported, what));
        }
        fs::read(path).map_err(unreadable)
    };
    let refused = |error: subtitle_tracer::Error| Trouble::new(TroubleKind::Damaged, error);
    let data = open(path)?;
    let start = String::from_utf8_lossy(&data[..data.len().min(4096)]).replace('\0', "");
    if ["ass", "ssa"].contains(&extension(path).as_str()) || start.contains("[Script Info]") {
        return Ok(vec![File {
            stream: stream(Codec::Ass, "ASS"),
            content: Content::Script(Script::parse(&data)),
            troubles: Vec::new(),
        }]);
    }
    let tracks = |tracks: Vec<Track>| {
        let files = tracks.into_iter().map(|track| {
            let mut stream = stream(Codec::Subtitle(track.format), subtitle_name(track.format));
            stream.language = track.language.clone().filter(|name| !name.is_empty());
            stream.title = track.name.clone();
            File {
                stream,
                content: Content::Packets(track),
                troubles: Vec::new(),
            }
        });
        Ok(files.collect::<Vec<File>>())
    };
    match Format::detect(&data) {
        Some(Format::Pgs) => return tracks(vec![read_sup(&data).map_err(refused)?]),
        Some(Format::VobSub) => {
            let (index, pictures) = if data.starts_with(&[0, 0, 1, 0xba]) {
                let what = "a .sub file with pictures needs its .idx file";
                let missing = || Trouble::new(TroubleKind::Missing, what);
                (open(&index_of(path).ok_or_else(missing)?)?, data)
            } else {
                let names = ["sub", "SUB"].map(|extension| path.with_extension(extension));
                let pictures = names.iter().find(|path| path.is_file());
                (data, open(pictures.unwrap_or(&names[0]))?)
            };
            return tracks(read_vobsub(&index, &pictures).map_err(refused)?);
        }
        _ => {}
    }
    let mut options = Options::default();
    options.frame_rate = frame_rate;
    let first = TextFile::parse(&data, &options).map_err(refused)?;
    if let Format::Ttml = first.format {
        let pictures = read_ttml_pictures(&data).ok();
        if let Some(track) = pictures.filter(|track| !track.packets.is_empty()) {
            return tracks(vec![track]);
        }
    }
    let mut files = Vec::new();
    let channels = first.channels.clone();
    let text = |file: TextFile, title: Option<String>| {
        let mut stream = stream(Codec::Subtitle(file.format), subtitle_name(file.format));
        stream.title = title;
        File {
            stream,
            troubles: warnings(&file),
            content: Content::Text(file.cues),
        }
    };
    if channels.len() < 2 {
        return Ok(vec![text(first, None)]);
    }
    for channel in channels {
        options.channel = Some(channel);
        let file = TextFile::parse(&data, &options).map_err(refused)?;
        files.push(text(file, Some(super::channel_name(channel))));
    }
    Ok(files)
}

/// What the tracer had to skip, each kind once.
fn warnings(file: &TextFile) -> Vec<Trouble> {
    let mut troubles: Vec<Trouble> = Vec::new();
    for warning in &file.warnings {
        let (kind, what) = match warning.kind {
            // These are guesses, which are usually right.
            WarningKind::Encoding | WarningKind::FrameRate => continue,
            WarningKind::BadTime => (TroubleKind::Damaged, "times that make no sense"),
            WarningKind::Picture => (TroubleKind::Unsupported, "pictures among the text"),
            WarningKind::TooComplex => (TroubleKind::Unsupported, "too much at the same time"),
            _ => (TroubleKind::Damaged, "lines that belong to nothing"),
        };
        let what = format!("{what}, first in line {}", warning.line);
        let start = what.split(", first").next().unwrap_or_default();
        if !troubles.iter().any(|known| known.what.starts_with(start)) {
            troubles.push(Trouble::new(kind, what));
        }
    }
    troubles
}
