//! Finds newer versions of the player and its tracers, builds them on this
//! computer, and puts the result in the place of the program that runs.
//!
//! All of them are in one program, so an update builds that. The code comes from
//! GitHub, and the work happens in a folder of its own. If anything goes wrong,
//! the program stays as it was.

use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use crate::gaps::commit;

/// The name of the first row, which is not a tracer.
pub const PLAYER: &str = "Tracer Player";
const OWNER: &str = "Xzpy909";
const USUAL_SOURCE: &str = "main";
const MANIFEST: &str = include_str!("../Cargo.toml");
const LOCK: &str = include_str!("../Cargo.lock");
/// What a build of the player needs, besides the tracers.
const PARTS_OF_SOURCE: [&str; 4] = ["Cargo.toml", "Cargo.lock", "build.rs", "src"];
/// Less optimized than a release build, which would take several times as long.
const PROFILE: &str = "fast";

/// A version number and the start of a commit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Version {
    pub number: String,
    pub commit: String,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let short: String = self.commit.chars().take(7).collect();
        match (self.number.is_empty(), short.is_empty()) {
            (true, true) => write!(f, "unknown"),
            (true, false) => write!(f, "{short}"),
            (false, true) => write!(f, "{}", self.number),
            (false, false) => write!(f, "{} · {short}", self.number),
        }
    }
}

/// Where an update gets something from.
#[derive(Debug, Clone, PartialEq)]
enum Place {
    Commit(String),
    Folder(PathBuf),
}

/// What an update would get.
#[derive(Debug, Clone, PartialEq)]
pub struct Latest {
    pub version: Version,
    place: Place,
}

/// The player or a tracer.
#[derive(Debug, Clone)]
pub struct Row {
    pub name: String,
    /// A branch, a commit or a folder.
    pub source: String,
    pub used: Version,
    /// Nothing until it was looked up, or why that did not work.
    pub latest: Option<Result<Latest, String>>,
}

impl Row {
    /// Whether an update would change it.
    pub fn is_fresh(&self) -> bool {
        let Some(Ok(latest)) = &self.latest else {
            return false;
        };
        match &latest.place {
            // Nobody knows what has changed in there.
            Place::Folder(_) => true,
            Place::Commit(commit) => {
                let used = &self.used.commit;
                used.is_empty() || !(commit.starts_with(used) || used.starts_with(commit))
            }
        }
    }
}

/// Why an update did not work.
#[derive(Debug, Clone, PartialEq)]
pub struct Trouble {
    pub title: &'static str,
    pub message: String,
}

impl Trouble {
    fn new(message: impl Into<String>) -> Trouble {
        Trouble {
            title: "The update did not work",
            message: message.into(),
        }
    }
}

impl From<String> for Trouble {
    fn from(message: String) -> Trouble {
        Trouble::new(message)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    /// Looks for new versions.
    Checking,
    /// The rows say what an update would get.
    Checked,
    /// Gets the code. How much there is to do is not known yet.
    Preparing,
    /// How many parts are done, and how many there are.
    Building(usize, usize),
    /// The new program is in its place, and only has to be started.
    Built,
    Failed(Trouble),
}

pub struct State {
    pub stage: Stage,
    pub rows: Vec<Row>,
}

struct Shared {
    state: Mutex<State>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes something, unless the job was cancelled in the meantime.
    fn change(&self, job: &Job, change: impl FnOnce(&mut State)) {
        let mut state = self.lock();
        if !job.is_cancelled() {
            change(&mut state);
            drop(state);
            (self.wake)();
        }
    }
}

/// Work on another thread, with the program that runs for it.
#[derive(Default)]
struct Job {
    is_cancelled: AtomicBool,
    child: Mutex<Option<Child>>,
}

impl Job {
    fn is_cancelled(&self) -> bool {
        self.is_cancelled.load(Ordering::Relaxed)
    }

    fn child(&self) -> MutexGuard<'_, Option<Child>> {
        self.child.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cancel(&self) {
        let mut child = self.child();
        self.is_cancelled.store(true, Ordering::Relaxed);
        if let Some(child) = child.as_mut() {
            #[cfg(windows)]
            {
                // Cargo has started others, which would go on.
                let mut command = quiet(system("taskkill"));
                let id = child.id().to_string();
                let _ = command.args(["/T", "/F", "/PID", &id]).output();
            }
            let _ = child.kill();
        }
    }

    /// Runs a program, and gives everything that it says about its work to
    /// `hear`. Returns whether it was successful.
    fn run(&self, command: &mut Command, mut hear: impl FnMut(&[u8])) -> std::io::Result<bool> {
        command.stdin(Stdio::null()).stdout(Stdio::null());
        command.stderr(Stdio::piped());
        let mut output = {
            let mut place = self.child();
            if self.is_cancelled() {
                return Ok(false);
            }
            let mut child = command.spawn()?;
            let output = child.stderr.take();
            *place = Some(child);
            output
        };
        let mut buffer = [0; 4096];
        while let Some(output) = &mut output {
            match output.read(&mut buffer) {
                Ok(0) => break,
                Ok(length) => hear(&buffer[..length]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        match self.child().take() {
            Some(mut child) => Ok(child.wait()?.success()),
            None => Ok(false),
        }
    }
}

/// Looks for updates and makes them, on threads of its own.
pub struct Updater {
    shared: Arc<Shared>,
    job: Arc<Job>,
    /// Where the code and the builds are, and which sources were chosen.
    folder: PathBuf,
    /// The program that runs, under the name that it was started with.
    program: PathBuf,
}

impl Updater {
    /// Knows what is in use, but does nothing yet. `wake` is called when there is
    /// news.
    pub fn new(
        folder: PathBuf,
        program: PathBuf,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Updater {
        let chosen = fs::read_to_string(folder.join("sources.txt")).unwrap_or_default();
        let state = State {
            stage: Stage::Checked,
            rows: rows(&chosen),
        };
        Updater {
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                wake: Box::new(wake),
            }),
            job: Arc::default(),
            folder,
            program,
        }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.shared.lock()
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    fn start(&mut self) -> (Arc<Shared>, Arc<Job>) {
        self.job.cancel();
        self.job = Arc::default();
        (self.shared.clone(), self.job.clone())
    }

    /// Looks for new versions of everything.
    pub fn check(&mut self) {
        let (shared, job) = self.start();
        let mut state = self.state();
        state.stage = Stage::Checking;
        let rows = state.rows.clone();
        drop(state);
        thread::spawn(move || {
            let answers = thread::scope(|scope| {
                let look = |row| scope.spawn(move || look_up(row));
                let threads: Vec<_> = rows.iter().map(look).collect();
                let answers = threads.into_iter().map(|thread| {
                    let answer = thread.join();
                    answer.unwrap_or_else(|_| Err("it crashed".into()))
                });
                answers.collect::<Vec<_>>()
            });
            // Folders are found without the internet, but nothing else is.
            let asked: Vec<bool> = rows
                .iter()
                .zip(&answers)
                .filter(|(row, _)| !Path::new(&row.source).is_absolute())
                .map(|(_, answer)| answer.is_ok())
                .collect();
            let is_online = asked.is_empty() || asked.contains(&true);
            shared.change(&job, |state| {
                state.stage = match is_online {
                    true => Stage::Checked,
                    false => Stage::Failed(Trouble {
                        title: "New versions cannot be looked up",
                        message: answers
                            .iter()
                            .find_map(|answer| answer.as_ref().err().cloned())
                            .unwrap_or_default(),
                    }),
                };
                for (row, answer) in state.rows.iter_mut().zip(answers) {
                    row.latest = Some(answer);
                }
            });
        });
    }

    /// Changes where something comes from, and looks for its new version.
    pub fn set_source(&mut self, index: usize, source: &str) {
        let source = match source.trim().trim_matches('"') {
            "" => USUAL_SOURCE,
            source => source,
        };
        let mut state = self.shared.lock();
        let Some(row) = state.rows.get_mut(index) else {
            return;
        };
        if row.source == source {
            return;
        }
        row.source = source.into();
        row.latest = None;
        let row = row.clone();
        let chosen = chosen_sources(&state.rows);
        drop(state);
        // If this fails, the choice only lasts until the player is closed.
        let _ = fs::create_dir_all(&self.folder);
        let _ = fs::write(self.folder.join("sources.txt"), chosen);
        let (shared, job) = (self.shared.clone(), self.job.clone());
        thread::spawn(move || {
            let answer = look_up(&row);
            shared.change(&job, |state| {
                let now = &mut state.rows[index];
                // It may have been changed again.
                if now.source == row.source {
                    now.latest = Some(answer);
                }
            });
        });
    }

    /// Builds the new version and puts it in the place of this one.
    pub fn build(&mut self) {
        let (shared, job) = self.start();
        let mut state = self.state();
        state.stage = Stage::Preparing;
        let rows = state.rows.clone();
        drop(state);
        let (folder, program) = (self.folder.clone(), self.program.clone());
        thread::spawn(move || {
            let result = build(&folder, &rows, &job, |done, total| {
                shared.change(&job, |state| state.stage = Stage::Building(done, total));
            });
            let result = result.and_then(|new| {
                if job.is_cancelled() {
                    return Ok(());
                }
                install(&new, &program).map_err(Trouble::from)
            });
            shared.change(&job, |state| {
                state.stage = match result {
                    Ok(()) => Stage::Built,
                    Err(trouble) => Stage::Failed(trouble),
                };
            });
        });
    }

    /// Stops what is going on.
    pub fn cancel(&mut self) {
        self.start();
        self.state().stage = Stage::Checked;
    }
}

impl Drop for Updater {
    fn drop(&mut self) {
        self.job.cancel();
    }
}

/// Where updates are made.
pub fn usual_folder() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("HOME").map(|home| Path::new(&home).join(".cache"))
    };
    let base = base.unwrap_or_else(std::env::temp_dir);
    base.join("Tracer Player").join("update")
}

/// The name of the tracer in a line such as `opus-tracer = { … }`.
fn name_in(line: &str) -> Option<&str> {
    let (name, rest) = line.split_once(" = ")?;
    (name.ends_with("-tracer") && rest.starts_with('{')).then_some(name)
}

/// The version number of a package in Cargo.lock.
fn number_in(lock: &str, name: &str) -> String {
    let title = format!("name = \"{name}\"");
    let mut packages = lock.split("[[package]]");
    let package = packages.find(|package| package.lines().any(|line| line == title));
    package.and_then(first_number).unwrap_or_default()
}

/// The first version number in a manifest or a part of Cargo.lock.
fn first_number(text: &str) -> Option<String> {
    let mut lines = text.lines();
    let number = lines.find_map(|line| line.strip_prefix("version = \""))?;
    Some(number.split('"').next()?.to_owned())
}

/// The player and all tracers, with what is in use. `chosen` has lines such as
/// `av1-tracer = 5b92098` for those that do not come from the usual branch.
fn rows(chosen: &str) -> Vec<Row> {
    let source_of = |name: &str| {
        let mut lines = chosen.lines().filter_map(|line| line.split_once(" = "));
        let source = lines.find_map(|(key, source)| (key == name).then_some(source));
        source.unwrap_or(USUAL_SOURCE).to_owned()
    };
    let row = |name: &str, number: String, commit: &str| Row {
        name: name.into(),
        source: source_of(name),
        used: Version {
            number,
            commit: commit.into(),
        },
        latest: None,
    };
    let player = row(
        PLAYER,
        env!("CARGO_PKG_VERSION").into(),
        env!("PLAYER_COMMIT"),
    );
    let tracers = MANIFEST.lines().filter_map(name_in);
    let tracers = tracers.map(|name| {
        let commit = commit(name);
        let commit = if commit.starts_with('(') {
            "local"
        } else {
            commit
        };
        row(name, number_in(LOCK, name), commit)
    });
    std::iter::once(player).chain(tracers).collect()
}

fn chosen_sources(rows: &[Row]) -> String {
    let chosen = rows.iter().filter(|row| row.source != USUAL_SOURCE);
    chosen
        .map(|row| format!("{} = {}\n", row.name, row.source))
        .collect()
}

fn is_commit(source: &str) -> bool {
    (7..=40).contains(&source.len()) && source.chars().all(|digit| digit.is_ascii_hexdigit())
}

fn repository(name: &str) -> &str {
    if name == PLAYER {
        "Tracer-Player"
    } else {
        name
    }
}

/// A program that opens no window, and that leaves the computer to the player
/// while both have work to do.
fn quiet(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    command
}

/// A program that is part of Windows. Others with the same name may understand
/// paths differently.
fn system(name: &str) -> PathBuf {
    match std::env::var_os("SystemRoot").filter(|_| cfg!(windows)) {
        Some(root) => Path::new(&root)
            .join("System32")
            .join(format!("{name}.exe")),
        None => name.into(),
    }
}

fn curl(address: &str) -> Command {
    let mut command = quiet(system("curl"));
    command.args(["--silent", "--show-error", "--fail", "--location"]);
    command.args(["--connect-timeout", "15", "--retry", "2", address]);
    command
}

fn download(address: &str) -> Result<Vec<u8>, String> {
    let output = curl(address).args(["--max-time", "40"]).output();
    let output = output.map_err(|error| format!("curl: {error}"))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let message = String::from_utf8_lossy(&output.stderr);
    Err(format!("{}\n{address}", message.trim()))
}

/// Finds what an update would get.
fn look_up(row: &Row) -> Result<Latest, String> {
    let folder = Path::new(&row.source);
    if folder.is_absolute() {
        let manifest = folder.join("Cargo.toml");
        let manifest = fs::read_to_string(&manifest)
            .map_err(|error| format!("{}: {error}", manifest.display()))?;
        return Ok(Latest {
            version: Version {
                number: first_number(&manifest).unwrap_or_default(),
                commit: "local".into(),
            },
            place: Place::Folder(folder.into()),
        });
    }
    let repository = format!("{OWNER}/{}", repository(&row.name));
    let commit = if is_commit(&row.source) {
        row.source.clone()
    } else {
        // This is what Git asks for first.
        let address =
            format!("https://github.com/{repository}.git/info/refs?service=git-upload-pack");
        let answer = download(&address)?;
        find_branch(&answer, &row.source)
            .ok_or_else(|| format!("{} has no branch {}", row.name, row.source))?
    };
    let used = &row.used;
    let number = if !used.commit.is_empty() && commit.starts_with(&used.commit) {
        used.number.clone()
    } else {
        let address = format!("https://raw.githubusercontent.com/{repository}/{commit}/Cargo.toml");
        let manifest = download(&address)?;
        first_number(&String::from_utf8_lossy(&manifest)).unwrap_or_default()
    };
    Ok(Latest {
        version: Version {
            number,
            commit: commit.clone(),
        },
        place: Place::Commit(commit),
    })
}

/// The commit of a branch in the list that Git gets from a server.
fn find_branch(answer: &[u8], branch: &str) -> Option<String> {
    let answer = String::from_utf8_lossy(answer);
    let end = format!(" refs/heads/{branch}");
    // Each line starts with its length, and the commit is before the name.
    let line = answer
        .lines()
        .find_map(|line| line.split('\0').next()?.strip_suffix(&end))?;
    let commit = line.get(line.len().checked_sub(40)?..)?;
    is_commit(commit).then(|| commit.to_owned())
}

/// The manifest with other sources for the tracers.
fn with_places(manifest: &str, rows: &[Row]) -> String {
    let mut result = String::new();
    for line in manifest.lines() {
        let place = name_in(line).and_then(|name| {
            let row = rows.iter().find(|row| row.name == name)?;
            let latest = row.latest.as_ref()?.as_ref().ok()?;
            Some((name, &latest.place))
        });
        match place {
            Some((name, Place::Commit(commit))) => {
                result += &format!(
                    "{name} = {{ git = \"https://github.com/{OWNER}/{name}\", rev = \"{commit}\" }}"
                );
            }
            Some((name, Place::Folder(folder))) => {
                result += &format!("{name} = {{ path = '{}' }}", folder.display());
            }
            None => result += line,
        }
        result.push('\n');
    }
    result
}

fn with_path(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
}

fn make_empty(folder: &Path) -> Result<(), String> {
    if folder.exists() {
        fs::remove_dir_all(folder).map_err(with_path(folder))?;
    }
    fs::create_dir_all(folder).map_err(with_path(folder))
}

fn copy_all(from: &Path, to: &Path) -> Result<(), String> {
    if !from.is_dir() {
        return fs::copy(from, to).map(drop).map_err(with_path(from));
    }
    fs::create_dir_all(to).map_err(with_path(to))?;
    for entry in fs::read_dir(from).map_err(with_path(from))? {
        let entry = entry.map_err(with_path(from))?;
        copy_all(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(())
}

/// Puts the code of the player into `source`.
fn get_player(folder: &Path, source: &Path, place: &Place, job: &Job) -> Result<(), String> {
    match place {
        Place::Folder(from) => {
            make_empty(source)?;
            for part in PARTS_OF_SOURCE {
                copy_all(&from.join(part), &source.join(part))?;
            }
        }
        Place::Commit(commit) => {
            // Git would do as well, but Windows does not have it.
            let new = folder.join("new");
            make_empty(&new)?;
            let archive = "player.tar.gz";
            let repository = repository(PLAYER);
            let address =
                format!("https://codeload.github.com/{OWNER}/{repository}/tar.gz/{commit}");
            let mut command = curl(&address);
            command.args(["--output", archive]).current_dir(&new);
            run_small(job, &mut command, "curl")?;
            let mut command = quiet(system("tar"));
            // The files count as new, whatever the time of the commit was.
            command.args(["-xzmf", archive, "--strip-components=1"]);
            run_small(job, command.current_dir(&new), "tar")?;
            if source.exists() {
                fs::remove_dir_all(source).map_err(with_path(source))?;
            }
            fs::rename(&new, source).map_err(with_path(source))?;
        }
    }
    Ok(())
}

/// Runs a program that says nothing unless it fails.
fn run_small(job: &Job, command: &mut Command, name: &str) -> Result<(), String> {
    let mut words = Vec::new();
    let is_good = job
        .run(command, |part| words.extend_from_slice(part))
        .map_err(|error| format!("{name}: {error}"))?;
    if is_good {
        return Ok(());
    }
    Err(format!(
        "{name}: {}",
        String::from_utf8_lossy(&words).trim()
    ))
}

/// Cargo, also if it was installed after Windows was started.
fn cargo() -> PathBuf {
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let user = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let home = home.or_else(|| user.map(|user| Path::new(&user).join(".cargo")));
    let name = format!("cargo{}", std::env::consts::EXE_SUFFIX);
    let path = home.map(|home| home.join("bin").join(name));
    path.filter(|path| path.is_file())
        .unwrap_or_else(|| "cargo".into())
}

/// Builds the player with other tracers. Returns the new program.
fn build(
    folder: &Path,
    rows: &[Row],
    job: &Job,
    mut tell: impl FnMut(usize, usize),
) -> Result<PathBuf, Trouble> {
    let player = rows.iter().find(|row| row.name == PLAYER);
    let player = player.and_then(|row| row.latest.as_ref()?.as_ref().ok());
    let player = player.ok_or_else(|| Trouble::new("The new version is not known."))?;
    let source = folder.join("source");
    get_player(folder, &source, &player.place, job)?;
    let path = source.join("Cargo.toml");
    let manifest = fs::read_to_string(&path).map_err(with_path(&path))?;
    fs::write(&path, with_places(&manifest, rows)).map_err(with_path(&path))?;

    let target = folder.join("target");
    let mut command = quiet(cargo());
    command.current_dir(&source);
    command.args(["build", "--bin", "TracerPlayer", "--color", "never"]);
    command.args(["--profile", PROFILE, "--target-dir"]);
    command.arg(&target);
    // It only counts for people, unless it is told to.
    command.args(["--config", "term.progress.when='always'"]);
    command.args(["--config", "term.progress.width=100"]);
    // The program must end up in `target`, whatever is usual on this computer.
    for name in ["CARGO_BUILD_TARGET", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"] {
        command.env_remove(name);
    }
    let commit = match &player.place {
        Place::Commit(commit) => commit,
        Place::Folder(_) => "local",
    };
    command.env("TRACER_PLAYER_COMMIT", commit);
    let mut words = Vec::new();
    let mut last = None;
    let result = job.run(&mut command, |part| {
        words.extend_from_slice(part);
        let progress = find_progress(&String::from_utf8_lossy(part));
        if let Some((done, total)) = progress
            && progress != last
        {
            last = progress;
            tell(done, total);
        }
    });
    let is_good = result.map_err(|error| match error.kind() {
        ErrorKind::NotFound => Trouble {
            title: "Rust is needed for updates",
            message: "They are built on this computer. Get Rust from https://rustup.rs with the \
                      MSVC build tools, and try again."
                .into(),
        },
        _ => Trouble::new(format!("cargo: {error}")),
    })?;
    if !is_good {
        let words = String::from_utf8_lossy(&words);
        let is_code = words.contains("could not compile") && !words.contains("linker");
        let message = complaint(&words);
        return Err(match is_code {
            true => Trouble {
                title: "The new code does not fit yet",
                message,
            },
            false => Trouble::new(message),
        });
    }
    let name = format!("TracerPlayer{}", std::env::consts::EXE_SUFFIX);
    Ok(target.join(PROFILE).join(name))
}

/// The last count in a line such as `Building [===>   ] 118/183: egui`.
fn find_progress(words: &str) -> Option<(usize, usize)> {
    let (_, after) = words.rsplit_once("Building [")?;
    let (_, after) = after.split_once("] ")?;
    let (count, _) = after.split_once(':').unwrap_or((after, ""));
    let (done, total) = count.trim().split_once('/')?;
    Some((done.parse().ok()?, total.parse().ok()?))
}

/// The part of Cargo's output that says what is wrong.
fn complaint(output: &str) -> String {
    const LENGTH: usize = 1500;
    let lines = output.split(['\n', '\r']);
    let lines = lines.map(|line| line.trim_start_matches("\u{1b}[K").trim_end());
    let lines: Vec<&str> = lines
        .filter(|line| !line.is_empty() && !line.contains("Building ["))
        .collect();
    let first = lines.iter().position(|line| line.starts_with("error"));
    let first = first.unwrap_or(lines.len().saturating_sub(15));
    lines[first..].join("\n").chars().take(LENGTH).collect()
}

/// The names that a replaced program can get. One may still be running under the
/// first.
fn old_names(program: &Path) -> impl Iterator<Item = PathBuf> {
    (1..=9).map(move |number| program.with_extension(format!("old{number}")))
}

/// Puts a new program in the place of the one that runs. Windows does not let
/// anyone overwrite that, but it can be renamed.
fn install(new: &Path, program: &Path) -> Result<(), String> {
    let ready = program.with_extension("new");
    fs::copy(new, &ready).map_err(with_path(&ready))?;
    let old = old_names(program).find(|old| fs::rename(program, old).is_ok());
    let Some(old) = old else {
        let _ = fs::remove_file(&ready);
        return Err(format!("{} cannot be replaced.", program.display()));
    };
    fs::rename(&ready, program).map_err(|error| {
        let _ = fs::rename(&old, program);
        with_path(program)(error)
    })
}

/// Deletes what an update has replaced, as soon as it no longer runs.
pub fn clean_up(program: PathBuf) {
    if !old_names(&program).any(|old| old.exists()) {
        return;
    }
    thread::spawn(move || {
        for _ in 0..40 {
            let rest = old_names(&program).filter(|old| old.exists());
            if rest.filter(|old| fs::remove_file(old).is_err()).count() == 0 {
                return;
            }
            thread::sleep(Duration::from_millis(250));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEW: &str = "334744f4c0ffee00000000000000000000000000";

    fn temporary(name: &str) -> PathBuf {
        let folder = format!("tracer player {name} {}", std::process::id());
        let folder = std::env::temp_dir().join(folder);
        make_empty(&folder).unwrap();
        folder
    }

    fn found(place: Place) -> Option<Result<Latest, String>> {
        let version = Version::default();
        Some(Ok(Latest { version, place }))
    }

    #[test]
    fn knows_what_is_in_use() {
        let rows = rows("av1-tracer = 5b92098\n");
        assert_eq!(rows[0].name, PLAYER);
        let count = MANIFEST.matches("-tracer = {").count();
        assert_eq!(rows.len(), count + 1);
        for row in &rows[1..] {
            assert!(row.used.number.contains('.'), "{row:?}");
            assert!(is_commit(&row.used.commit), "{row:?}");
        }
        let source = |name: &str| &rows.iter().find(|row| row.name == name).unwrap().source;
        assert_eq!(source("av1-tracer"), "5b92098");
        assert_eq!(source("aac-tracer"), "main");
        assert_eq!(chosen_sources(&rows), "av1-tracer = 5b92098\n");
    }

    #[test]
    fn tells_what_is_new() {
        let mut row = rows("").remove(1);
        assert!(!row.is_fresh());
        row.latest = found(Place::Commit(NEW.into()));
        assert!(row.is_fresh());
        for used in [NEW, &NEW[..8]] {
            row.used.commit = used.into();
            assert!(!row.is_fresh());
        }
        row.latest = found(Place::Commit(NEW[..7].into()));
        assert!(!row.is_fresh());
        row.latest = Some(Err("no".into()));
        assert!(!row.is_fresh());
    }

    #[test]
    fn finds_branches() {
        let line = |name: &str| format!("0055{NEW} refs/heads/{name}\n");
        let answer = format!(
            "001e# service=git-upload-pack\n00000159{NEW} HEAD\0symref=HEAD:refs/heads/main\n{}{}0000",
            line("wip/seeking"),
            line("main")
        );
        let find = |branch| find_branch(answer.as_bytes(), branch);
        assert_eq!(find("main").as_deref(), Some(NEW));
        assert_eq!(find("wip/seeking").as_deref(), Some(NEW));
        assert_eq!(find("seeking"), None);
    }

    #[test]
    fn changes_only_the_tracers() {
        let mut rows = rows("");
        let folder = std::env::temp_dir().join("opus-tracer");
        for row in &mut rows {
            row.latest = match row.name.as_str() {
                "av1-tracer" => found(Place::Commit(NEW.into())),
                "opus-tracer" => found(Place::Folder(folder.clone())),
                _ => None,
            };
        }
        let new = with_places(MANIFEST, &rows);
        let changed: Vec<&str> = new
            .lines()
            .zip(MANIFEST.lines())
            .filter_map(|(new, old)| (new != old).then_some(new))
            .collect();
        let av1 = format!(
            "av1-tracer = {{ git = \"https://github.com/Xzpy909/av1-tracer\", rev = \"{NEW}\" }}"
        );
        let opus = format!("opus-tracer = {{ path = '{}' }}", folder.display());
        assert_eq!(changed, [av1, opus]);
    }

    #[test]
    fn follows_cargo() {
        let words = "    Building [=>  ] 3/183: egui\r    Building [==> ] 118/183: wgpu, naga\r";
        assert_eq!(find_progress(words), Some((118, 183)));
        assert_eq!(find_progress("   Compiling egui v0.38.1\n"), None);
        let output = "   Compiling thiserror v2\n    Building [==> ] 118/183: wgpu\r\u{1b}[Kerror[E0432]: \
                      unresolved import\n --> a.rs\n    Building [==> ] 119/183\r";
        assert_eq!(
            complaint(output),
            "error[E0432]: unresolved import\n --> a.rs"
        );
        assert_eq!(complaint("one\ntwo"), "one\ntwo");
    }

    #[test]
    fn replaces_the_program() {
        let folder = temporary("install");
        let (program, new) = (folder.join("TracerPlayer.exe"), folder.join("built.exe"));
        fs::write(&program, "one").unwrap();
        fs::write(&new, "two").unwrap();
        install(&new, &program).unwrap();
        assert_eq!(fs::read_to_string(&program).unwrap(), "two");
        let old = old_names(&program).next().unwrap();
        assert_eq!(fs::read_to_string(old).unwrap(), "one");
        // Without a new one, everything stays.
        assert!(install(&folder.join("missing"), &program).is_err());
        assert_eq!(fs::read_to_string(&program).unwrap(), "two");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn stops_programs() {
        let job = Arc::new(Job::default());
        let other = job.clone();
        let thread = thread::spawn(move || {
            let mut command = if cfg!(windows) {
                let mut command = quiet(system("ping"));
                command.args(["-n", "30", "127.0.0.1"]);
                command
            } else {
                let mut command = quiet("sleep");
                command.arg("30");
                command
            };
            other.run(&mut command, |_| {})
        });
        while job.child().is_none() {
            thread::sleep(Duration::from_millis(5));
        }
        job.cancel();
        assert!(!thread.join().unwrap().unwrap());
        // Nothing else starts after that.
        assert!(!job.run(&mut quiet("does not exist"), |_| {}).unwrap());
    }
}
