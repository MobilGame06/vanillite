//! Embeds the short commit hash as `SOULSHALE_COMMIT`: from the environment variable of that
//! name (builds without `.git`, e.g. Docker), else from git, else `unknown`.
//!
//! Also puts the third-party licences into `OUT_DIR/THIRD-PARTY-LICENSES` for `license.rs`:
//! the file `SOULSHALE_THIRD_PARTY_LICENSES` names (release builds write it with
//! `scripts/release/third-party-licenses.py`), else a note; `SOULSHALE_THIRD_PARTY` says which.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=SOULSHALE_COMMIT");
    let commit = std::env::var("SOULSHALE_COMMIT")
        .ok()
        .filter(|commit| !commit.is_empty())
        .map(|commit| commit.chars().take(7).collect())
        .or_else(git_commit)
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=SOULSHALE_COMMIT={commit}");
    third_party();
}

fn third_party() {
    println!("cargo:rerun-if-env-changed=SOULSHALE_THIRD_PARTY_LICENSES");
    let out =
        PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("THIRD-PARTY-LICENSES");
    let source = std::env::var_os("SOULSHALE_THIRD_PARTY_LICENSES")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let embedded = match source {
        Some(path) => {
            println!("cargo:rerun-if-changed={}", path.display());
            let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
                panic!("SOULSHALE_THIRD_PARTY_LICENSES={}: {e}", path.display())
            });
            std::fs::write(&out, text).expect("write THIRD-PARTY-LICENSES");
            true
        }
        None => {
            std::fs::write(
                &out,
                "This build does not include the third-party licences. Release builds do; \
                 scripts/release/third-party-licenses.py writes them.\n",
            )
            .expect("write THIRD-PARTY-LICENSES");
            false
        }
    };
    println!(
        "cargo:rustc-env=SOULSHALE_THIRD_PARTY={}",
        if embedded { "1" } else { "" }
    );
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    (output.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
}

fn git_commit() -> Option<String> {
    // Rebuild when HEAD moves: a commit, checkout or reset writes HEAD or its reflog.
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={dir}/HEAD");
        println!("cargo:rerun-if-changed={dir}/logs/HEAD");
    }
    git(&["rev-parse", "--short=7", "HEAD"])
}
