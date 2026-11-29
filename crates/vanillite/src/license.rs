//! The licence files of the release archives, embedded: `vanillite --license` prints them, and
//! on Windows, where the server is also downloaded as a bare `vanillite.exe`, the start writes
//! the missing ones into the server folder.

use std::path::Path;

const LICENSE: &str = include_str!("../../../LICENSE");
const NOTICE: &str = include_str!("../../../NOTICE");
/// The template `scripts/release/package.sh` fills for the archives.
const README: &str = include_str!("../../../scripts/release/README.txt");

/// `vanillite license`: LICENSE, then NOTICE.
pub fn print() {
    println!("{LICENSE}\n{NOTICE}");
}

/// Writes LICENSE, NOTICE and README.txt into `dir` where they are missing; costs a few
/// `stat` calls once they exist. Failures only warn: the server runs without them.
pub fn write_missing(dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    for (name, text) in [
        ("LICENSE", LICENSE.to_owned()),
        ("NOTICE", NOTICE.to_owned()),
        ("README.txt", readme()),
    ] {
        let path = dir.join(name);
        if path.exists() {
            continue;
        }
        let text = if cfg!(windows) {
            text.replace('\n', "\r\n")
        } else {
            text
        };
        if let Err(e) = std::fs::write(&path, text) {
            log::warn!("Cannot write {}: {e}", path.display());
        }
    }
}

/// The README.txt of this build's archive, as `scripts/release/package.sh` writes it: the
/// placeholders filled and only the notes of this operating system kept.
fn readme() -> String {
    let (start, os) = if cfg!(windows) {
        ("vanillite.exe", "Windows:")
    } else if cfg!(target_os = "macos") {
        ("./vanillite", "macOS:")
    } else {
        ("./vanillite", "")
    };
    let text = README
        .replace("@VERSION@", env!("CARGO_PKG_VERSION"))
        .replace("@MC@", vanillite_data::version::VERSION_ID)
        .replace("@START@", start);
    let mut out = String::with_capacity(text.len());
    let mut skip = false;
    for line in text.lines() {
        if matches!(line, "Windows:" | "macOS:") && line != os {
            skip = true;
        }
        if !skip {
            out.push_str(line);
            out.push('\n');
        }
        if line.is_empty() {
            skip = false;
        }
    }
    out
}
