#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use tracer_player::{check, ui};

const HELP: &str = "\
Plays MKV, WebM, MP4 and MOV files with the tracers.

TracerPlayer [FILE] [--at TIME] [--paused]
    TIME is in seconds, or like 1:23 or 1:02:03.5

TracerPlayer --check [--until TIME] FILE...
    Decodes the files without a window, and lists what the tracers cannot do.
    The exit code is 1 if there is anything on the list.
";

#[derive(Debug, Default)]
struct Arguments {
    files: Vec<PathBuf>,
    at: Option<i64>,
    until: Option<i64>,
    is_paused: bool,
    is_check: bool,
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
    if arguments.is_check {
        attach_console();
        return check_files(&arguments.files, arguments.until);
    }
    let options = ui::Options {
        file: arguments.files.into_iter().next(),
        start: arguments.at.unwrap_or(0),
        is_paused: arguments.is_paused,
    };
    if let Err(error) = ui::run(options) {
        attach_console();
        eprintln!("The window cannot be opened: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn check_files(files: &[PathBuf], until: Option<i64>) -> ExitCode {
    let mut is_clean = true;
    for file in files {
        println!("{}", Path::new(file).display());
        match check::check(file, until) {
            Ok(report) => {
                is_clean &= report.is_clean();
                print!("{}", report.text());
            }
            Err(error) => {
                is_clean = false;
                println!("  cannot be opened: {error}");
            }
        }
    }
    if is_clean {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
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
            Some("--check") => parsed.is_check = true,
            Some("--help" | "-h") => parsed.is_help = true,
            Some(other) if other.starts_with("--") => {
                return Err(format!("{other} is unknown"));
            }
            _ => parsed.files.push(argument.into()),
        }
    }
    if parsed.is_check && parsed.files.is_empty() && !parsed.is_help {
        return Err("--check needs a file".into());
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
