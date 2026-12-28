//! Tells the program which commit it was built from. The updater needs that to
//! know whether there is a newer one.

use std::path::Path;
use std::process::Command;

const GIVEN: &str = "TRACER_PLAYER_COMMIT";

fn main() {
    println!("cargo::rerun-if-env-changed={GIVEN}");
    println!("cargo::rerun-if-changed=build.rs");
    // It gets a line with each commit, and when another branch is checked out.
    let log = ".git/logs/HEAD";
    if Path::new(log).exists() {
        println!("cargo::rerun-if-changed={log}");
    }
    // Without Git, the updater offers the newest version, whatever this one is.
    let commit = std::env::var(GIVEN).ok().or_else(ask_git);
    println!(
        "cargo::rustc-env=PLAYER_COMMIT={}",
        commit.unwrap_or_default()
    );
}

fn ask_git() -> Option<String> {
    let output = Command::new("git").args(["rev-parse", "HEAD"]).output();
    let output = output.ok().filter(|output| output.status.success())?;
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}
