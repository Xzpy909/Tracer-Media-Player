//! Checks all videos in a folder, and sorts what is missing by how many of
//! them it affects.

use std::fmt::Write;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::check::{Report, check};
use crate::compare::is_video_name;
use crate::gaps::Gap;
use crate::media::SourceError;

/// All videos in a folder and the folders in it, sorted by name.
pub fn find_videos(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut videos = Vec::new();
    let mut folders = vec![folder.to_owned()];
    let mut is_first = true;
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if is_first => return Err(error),
            // Some folders are only for the system.
            Err(_) => continue,
        };
        is_first = false;
        for entry in entries.flatten() {
            // Links are left out, because they could lead back here.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() && is_video_name(&entry.path()) && !is_script(&entry.path()) {
                videos.push(entry.path());
            }
        }
    }
    videos.sort();
    Ok(videos)
}

/// Whether it is TypeScript, whose files are named like transport streams.
fn is_script(path: &Path) -> bool {
    let is_open = path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("ts") || extension.eq_ignore_ascii_case("mts")
    });
    let mut start = Vec::new();
    is_open
        && File::open(path)
            .and_then(|file| file.take(4096).read_to_end(&mut start))
            .is_ok()
        // The tables at the start of a video have bytes that text never has.
        && !start.contains(&0)
}

/// The same gap in several files.
#[derive(Debug, Clone)]
pub struct SharedGap {
    /// How it looked in the first file.
    pub gap: Gap,
    /// The variants of the codec that have it.
    pub variants: Vec<String>,
    /// Which files, and when it is there first.
    pub files: Vec<(PathBuf, Option<i64>)>,
}

/// What came out of a folder so far.
#[derive(Debug, Clone, Default)]
pub struct FolderReport {
    /// The one that affects most files comes first.
    pub gaps: Vec<SharedGap>,
    pub clean: u64,
    pub checked: u64,
    /// Files that could not be opened, and why.
    pub unreadable: Vec<(PathBuf, String)>,
}

impl FolderReport {
    /// Checks a file, or its start up to `limit`, and adds the result.
    pub fn check_file(&mut self, path: &Path, limit: Option<i64>) {
        match check(path, limit) {
            Ok(report) => self.add_report(path, &report),
            Err(error) => self.add_unreadable(path, &error),
        }
    }

    pub fn add_report(&mut self, path: &Path, report: &Report) {
        self.checked += 1;
        self.clean += u64::from(report.is_clean());
        report
            .gaps
            .list()
            .iter()
            .for_each(|gap| self.add(path, gap));
    }

    pub fn add_unreadable(&mut self, path: &Path, error: &SourceError) {
        self.checked += 1;
        self.unreadable.push((path.to_owned(), error.to_string()));
    }

    fn add(&mut self, path: &Path, gap: &Gap) {
        let key = |gap: &Gap| (gap.kind, gap.tracer, gap.codec.clone(), gap.what.clone());
        let known = self
            .gaps
            .iter_mut()
            .find(|known| key(&known.gap) == key(gap));
        let known = match known {
            Some(known) => known,
            None => {
                self.gaps.push(SharedGap {
                    gap: gap.clone(),
                    variants: Vec::new(),
                    files: Vec::new(),
                });
                let last = self.gaps.len() - 1;
                &mut self.gaps[last]
            }
        };
        if !gap.variant.is_empty() && !known.variants.contains(&gap.variant) {
            known.variants.push(gap.variant.clone());
        }
        // Several tracks can have the same gap.
        if known.files.last().is_none_or(|(last, _)| last != path) {
            known.files.push((path.to_owned(), gap.first));
        }
        self.gaps
            .sort_by_key(|gap| std::cmp::Reverse(gap.files.len()));
    }

    /// A list to send to somebody. It names no files.
    pub fn text(&self) -> String {
        let mut text = format!(
            "Tracer gaps, found by Tracer Player {}\n{} files, {} without a gap",
            env!("CARGO_PKG_VERSION"),
            self.checked,
            self.clean
        );
        if !self.unreadable.is_empty() {
            let _ = write!(text, ", {} could not be opened", self.unreadable.len());
        }
        text.push('\n');
        for shared in &self.gaps {
            let count = shared.files.len();
            let files = if count == 1 { "file" } else { "files" };
            // One file stands for all, so its number of times says little.
            let gap = Gap {
                count: 1,
                variant: String::new(),
                ..shared.gap.clone()
            };
            let _ = write!(text, "\n{count} {files}: {gap}\n");
            for variant in &shared.variants {
                let _ = writeln!(text, "  {variant}");
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_scripts_from_videos() {
        let clips = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/clips");
        assert!(!is_script(&clips.join("h264_ac3.ts")));
        assert!(!is_script(&clips.join("README.md")));
        let name = format!("tracer-player-{}.ts", std::process::id());
        let script = std::env::temp_dir().join(name);
        std::fs::write(&script, "export const whiplash = 1;\n").unwrap();
        assert!(is_script(&script));
        std::fs::remove_file(&script).unwrap();
    }
}
