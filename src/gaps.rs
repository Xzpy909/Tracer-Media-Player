//! What the tracers cannot do yet.

use std::fmt::Write;

use crate::media::{Stream, Trouble, TroubleKind};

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
    /// The words of the tracer, or an explanation.
    pub what: String,
    /// Time in the file where it happened first, in nanoseconds.
    pub first: Option<i64>,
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
    pub fn add_trouble(&mut self, stream: &Stream, trouble: Trouble, time: Option<i64>) {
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
            what,
            first: time,
            count: 1,
        });
    }

    /// A list to paste somewhere. It names neither the file nor its title.
    pub fn report(&self) -> String {
        let mut text = String::new();
        for gap in &self.gaps {
            if let Some(tracer) = gap.tracer {
                let _ = write!(text, "{tracer} | ");
            }
            let _ = write!(text, "{} | {}: {}", gap.codec, gap.kind.label(), gap.what);
            if let Some(time) = gap.first {
                let _ = write!(text, " | first at {:.3} s", time as f64 / 1e9);
            }
            if gap.count > 1 {
                let _ = write!(text, " | {} times", gap.count);
            }
            text.push('\n');
        }
        text
    }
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
            what: what.into(),
            first: Some(first),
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
        assert!(report.starts_with(
            "r264-tracer | H.264 | not supported: moonlight | first at 1.000 s | 2 times\n"
        ));
    }
}
