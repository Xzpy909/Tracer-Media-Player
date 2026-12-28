#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;

use tracer_player::compare::{self, Outcome, Settings, Summary};
use tracer_player::folder::{FolderReport, find_videos};
use tracer_player::{check, ui};

const HELP: &str = "\
Plays MKV, MP4, MOV, AVI, TS and many other video files with the tracers.

TracerPlayer [FILE] [--at TIME] [--paused]
    TIME is in seconds, or like 1:23 or 1:02:03.5

TracerPlayer --check [--until TIME] [--report TEXTFILE] FILE_OR_FOLDER...
    Decodes the files without a window, and lists what the tracers cannot do.
    The exit code is 1 if there is anything on the list. The report is the same
    list without the names of the files.

TracerPlayer --compare [--at TIME] [--until TIME] [--tolerance N] FILE...
    Compares every picture with FFmpeg, which has to be installed. The exit code
    is 1 if one differs by more than the tolerance, which is 0 without the option.
";

#[derive(Debug, Default)]
struct Arguments {
    files: Vec<PathBuf>,
    at: Option<i64>,
    until: Option<i64>,
    is_paused: bool,
    is_updated: bool,
    is_check: bool,
    is_compare: bool,
    tolerance: u32,
    report: Option<PathBuf>,
    is_help: bool,
}

fn main() -> ExitCode {
    let arguments = match parse(std::env::args_os().skip(1)) {
        Ok(arguments) => arguments,
        Err(error) => {
            attach_console();
            eprintln!("{error}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    if arguments.is_help {
        attach_console();
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if arguments.is_check || arguments.is_compare {
        attach_console();
        let is_clean = if arguments.is_check {
            check_files(&arguments)
        } else {
            compare_files(&arguments)
        };
        return ExitCode::from(u8::from(!is_clean));
    }
    let options = ui::Options {
        file: arguments.files.into_iter().next(),
        start: arguments.at.unwrap_or(0),
        is_paused: arguments.is_paused,
        is_updated: arguments.is_updated,
    };
    if let Err(error) = ui::run(options) {
        attach_console();
        eprintln!("The window cannot be opened: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Returns whether there was no gap at all.
fn check_files(arguments: &Arguments) -> bool {
    let mut is_clean = true;
    let mut files = Vec::new();
    for path in &arguments.files {
        if !path.is_dir() {
            files.push(path.clone());
            continue;
        }
        match find_videos(path) {
            Ok(videos) => files.extend(videos),
            Err(error) => {
                is_clean = false;
                println!("{}\n  cannot be opened: {error}", path.display());
            }
        }
    }
    let mut all = FolderReport::default();
    for file in &files {
        println!("{}", file.display());
        match check::check(file, arguments.until) {
            Ok(report) => {
                is_clean &= report.is_clean();
                print!("{}", report.text());
                all.add_report(file, &report);
            }
            Err(error) => {
                is_clean = false;
                println!("  cannot be opened: {error}");
                all.add_unreadable(file, &error);
            }
        }
    }
    if files.len() > 1 {
        println!("\n{}", all.text());
    }
    if let Some(path) = &arguments.report
        && let Err(error) = std::fs::write(path, all.text())
    {
        println!("The report cannot be written: {error}");
        return false;
    }
    is_clean
}

/// Returns whether all pictures were the same.
fn compare_files(arguments: &Arguments) -> bool {
    let Some(ffmpeg) = compare::find_ffmpeg() else {
        println!("FFmpeg was not found. Install it, or set TRACER_FFMPEG to its path.");
        return false;
    };
    let settings = Settings {
        ffmpeg,
        start: arguments.at.unwrap_or(0),
        until: arguments.until,
        tolerance: arguments.tolerance,
    };
    let mut is_clean = true;
    for file in &arguments.files {
        println!("{}", file.display());
        let mut summary = Summary::default();
        let result = compare::compare(file, &settings, |verdict| {
            summary.add(verdict);
            true
        });
        match result {
            Ok(gaps) => summary.gaps = gaps,
            Err(error) => {
                is_clean = false;
                println!("  cannot be compared: {error}");
                continue;
            }
        }
        is_clean &= summary.others.is_empty();
        println!("  {summary}");
        for verdict in summary.others.iter().take(20) {
            let time = verdict.time as f64 / 1e9;
            match verdict.result {
                Outcome::Different(by) => println!(
                    "  {time:.3} s: {:.3} % of the samples differ, by up to {}, PSNR {:.1} dB",
                    by.share * 100.0,
                    by.largest,
                    by.psnr
                ),
                Outcome::Missing => println!("  {time:.3} s: only FFmpeg has a picture"),
                _ => println!("  {time:.3} s: only the tracer has a picture"),
            }
        }
        if summary.others.len() > 20 {
            println!("  and {} more", summary.others.len() - 20);
        }
        for line in summary.gaps.report().lines() {
            println!("  GAP {line}");
        }
    }
    is_clean
}

fn parse(arguments: impl Iterator<Item = std::ffi::OsString>) -> Result<Arguments, String> {
    let mut parsed = Arguments::default();
    let mut arguments = arguments;
    while let Some(argument) = arguments.next() {
        let mut time = |name: &str| {
            let value = arguments.next().and_then(|value| value.into_string().ok());
            let time = value.as_deref().and_then(parse_time);
            time.map(Some)
                .ok_or_else(|| format!("{name} needs a time, such as 1:23"))
        };
        match argument.to_str() {
            Some("--at") => parsed.at = time("--at")?,
            Some("--until") => parsed.until = time("--until")?,
            Some("--paused") => parsed.is_paused = true,
            // The updater starts the new version with it.
            Some("--updated") => parsed.is_updated = true,
            Some("--check") => parsed.is_check = true,
            Some("--compare") => parsed.is_compare = true,
            Some("--report") => {
                parsed.report = Some(arguments.next().ok_or("--report needs a file name")?.into());
            }
            Some("--tolerance") => {
                let value = arguments
                    .next()
                    .and_then(|value| value.to_str()?.parse().ok());
                parsed.tolerance = value.ok_or("--tolerance needs a number")?;
            }
            Some("--help" | "-h") => parsed.is_help = true,
            Some(other) if other.starts_with("--") => {
                return Err(format!("{other} is unknown"));
            }
            _ => parsed.files.push(argument.into()),
        }
    }
    let works_on_files = parsed.is_check || parsed.is_compare;
    if works_on_files && parsed.files.is_empty() && !parsed.is_help {
        return Err("--check and --compare need a file".into());
    }
    Ok(parsed)
}

/// Reads seconds, or hours, minutes and seconds with colons. The result is in
/// nanoseconds.
fn parse_time(text: &str) -> Option<i64> {
    let mut seconds = 0.0;
    for part in text.split(':') {
        let part: f64 = part.parse().ok().filter(|part| *part >= 0.0)?;
        seconds = seconds * 60.0 + part;
    }
    Some((seconds * 1e9).round() as i64)
}

/// Windows gives programs with a window no console, not even the one that they
/// were started from. This asks for it, unless the output goes to a file.
fn attach_console() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
        };
        // SAFETY: neither function has requirements.
        unsafe {
            if GetStdHandle(STD_OUTPUT_HANDLE).is_null() {
                AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_times() {
        assert_eq!(parse_time("83"), Some(83_000_000_000));
        assert_eq!(parse_time("1:23"), Some(83_000_000_000));
        assert_eq!(parse_time("1:00:00.5"), Some(3_600_500_000_000));
        assert_eq!(parse_time("-1"), None);
        assert_eq!(parse_time("Calypso"), None);
    }

    #[test]
    fn reads_arguments() {
        let words = ["Moonforge.mkv", "--at", "1:23", "--paused"].map(Into::into);
        let parsed = parse(words.into_iter()).unwrap();
        assert_eq!(parsed.files, [PathBuf::from("Moonforge.mkv")]);
        assert_eq!((parsed.at, parsed.is_paused), (Some(83_000_000_000), true));
        assert!(parse(["--at"].map(Into::into).into_iter()).is_err());
        assert!(parse(["--check"].map(Into::into).into_iter()).is_err());
    }
}
