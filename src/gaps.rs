//! What the tracers cannot do yet.

use std::fmt;

use crate::media::{Stream, Trouble, TroubleKind, profile};

/// Why something could not be played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapKind {
    /// No tracer decodes this at all, or not from this kind of file.
    NoTracer,
    /// The tracer says that it does not support a feature.
    Unsupported,
    /// The tracer calls the data damaged. That is a gap if other players show
    /// the file without a flaw.
    Damaged,
    /// The tracer panicked.
    Crashed,
    /// The tracer needs more time than the video lasts.
    Slow,
}

impl GapKind {
    /// A short name for people to read.
    pub fn label(self) -> &'static str {
        match self {
            GapKind::NoTracer => "no tracer",
            GapKind::Unsupported => "not supported",
            GapKind::Damaged => "error in the data",
            GapKind::Crashed => "crashed",
            GapKind::Slow => "too slow",
        }
    }
}

/// One thing that did not work, however often it happened.
#[derive(Debug, Clone, PartialEq)]
pub struct Gap {
    pub kind: GapKind,
    /// The tracer concerned, if there is one for this.
    pub tracer: Option<&'static str>,
    /// Index of the stream, or `None` if it is about the container.
    pub stream: Option<usize>,
    /// What the stream holds, such as `H.264`.
    pub codec: String,
    /// More about that, such as `High, level 4.1, 1920x1080`.
    pub variant: String,
    /// The words of the tracer, or an explanation.
    pub what: String,
    /// Time in the file where it happened first, in nanoseconds.
    pub first: Option<i64>,
    /// Number of the packet in the stream where that was, if it is known.
    pub packet: Option<u64>,
    /// How often it happened.
    pub count: u64,
}

/// All gaps of a file. The same one is only listed once.
#[derive(Debug, Clone, Default)]
pub struct GapLog {
    gaps: Vec<Gap>,
}

impl GapLog {
    /// The gaps in the order in which they came up.
    pub fn list(&self) -> &[Gap] {
        &self.gaps
    }

    /// Adds a gap, or counts it if it is known.
    pub fn add(&mut self, gap: Gap) {
        let same = |known: &&mut Gap| {
            (known.kind, known.tracer, known.stream) == (gap.kind, gap.tracer, gap.stream)
                && (known.what == gap.what || gap.kind == GapKind::Slow)
        };
        match self.gaps.iter_mut().find(same) {
            Some(known) => {
                known.count += 1;
                known.what = gap.what;
                known.first = match (known.first, gap.first) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
            None => self.gaps.push(gap),
        }
    }

    /// Adds what a decoder reported.
    pub fn add_trouble(
        &mut self,
        stream: &Stream,
        trouble: Trouble,
        time: Option<i64>,
        packet: Option<u64>,
    ) {
        // The kind says that already.
        let what = trouble
            .what
            .trim_start_matches("not supported: ")
            .to_owned();
        self.add(Gap {
            kind: match trouble.kind {
                TroubleKind::NoTracer => GapKind::NoTracer,
                TroubleKind::Unsupported => GapKind::Unsupported,
                TroubleKind::Damaged | TroubleKind::Missing => GapKind::Damaged,
                TroubleKind::Crashed => GapKind::Crashed,
            },
            tracer: stream.codec.tracer(),
            stream: Some(stream.index),
            codec: stream.codec_name.clone(),
            variant: variant(stream),
            what,
            first: time,
            packet,
            count: 1,
        });
    }

    /// A list to paste somewhere. It names neither the file nor its title.
    pub fn report(&self) -> String {
        self.gaps.iter().map(|gap| format!("{gap}\n")).collect()
    }
}

impl fmt::Display for Gap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(tracer) = self.tracer {
            write!(f, "{tracer} {} | ", commit(tracer))?;
        }
        write!(f, "{}", self.codec)?;
        if !self.variant.is_empty() {
            write!(f, " ({})", self.variant)?;
        }
        write!(f, " | {}: {}", self.kind.label(), self.what)?;
        if let Some(time) = self.first {
            write!(f, " | first at {:.3} s", time as f64 / 1e9)?;
        }
        if let Some(packet) = self.packet {
            write!(f, ", packet {packet}")?;
        }
        if self.count > 1 {
            write!(f, " | {} times", self.count)?;
        }
        Ok(())
    }
}

/// Profile and size of a stream, without its name or language.
fn variant(stream: &Stream) -> String {
    let mut parts: Vec<String> = profile(stream).into_iter().collect();
    if let Some(video) = &stream.video {
        parts.push(format!("{}x{}", video.width, video.height));
    }
    if let Some(audio) = &stream.audio {
        parts.push(format!("{} Hz", audio.sample_rate));
        let end = if audio.channels == 1 { "" } else { "s" };
        parts.push(format!("{} channel{end}", audio.channels));
    }
    parts.join(", ")
}

/// The start of the commit that a tracer is pinned to.
pub fn commit(tracer: &str) -> &'static str {
    const MANIFEST: &str = include_str!("../Cargo.toml");
    let is_patched =
        |line: &str| line.starts_with("[patch.") && line.contains(&format!("/{tracer}\""));
    if MANIFEST.lines().any(is_patched) {
        return "(local version)";
    }
    let line = MANIFEST.lines().find(|line| {
        line.strip_prefix(tracer)
            .is_some_and(|rest| rest.starts_with(" = "))
    });
    if line.is_some_and(|line| line.contains("path = ")) {
        return "(local version)";
    }
    let revision = line.and_then(|line| line.split("rev = \"").nth(1));
    let revision = revision.and_then(|rest| rest.split('"').next());
    revision.map_or("(not used)", |revision| {
        revision.get(..8).unwrap_or(revision)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gap(what: &str, first: i64) -> Gap {
        Gap {
            kind: GapKind::Unsupported,
            tracer: Some("r264-tracer"),
            stream: Some(0),
            codec: "H.264".into(),
            variant: "High, level 4.1".into(),
            what: what.into(),
            first: Some(first),
            packet: None,
            count: 1,
        }
    }

    #[test]
    fn counts_the_same_gap_once() {
        let mut log = GapLog::default();
        log.add(gap("moonlight", 2_000_000_000));
        log.add(gap("moonlight", 1_000_000_000));
        log.add(gap("starlight", 0));
        assert_eq!(log.list().len(), 2);
        assert_eq!(log.list()[0].count, 2);
        let report = log.report();
        let line = format!(
            "r264-tracer {} | H.264 (High, level 4.1) | not supported: moonlight \
             | first at 1.000 s | 2 times
",
            commit("r264-tracer")
        );
        assert!(report.starts_with(&line), "{report}");
        assert_eq!(commit("r264-tracer").len(), 8);
        assert_eq!(commit("mp3-tracer"), "(not used)");
    }
}
