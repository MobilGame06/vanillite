//! `cargo xtask parity fuzz`: random parity scenarios against Vanilla (#132); `cargo xtask
//! parity replay`: recorded server sessions against Vanilla (#152); `cargo xtask parity
//! soak`: long scenarios against Vanilla (#166); `cargo xtask parity quick`: the quick tier of
//! the parity scenarios for the quick check (#257).
//!
//! Compiles the Java recorder on the pinned jar (like `golden regen`) and runs the
//! `parity_fuzz` binary of `soulshale-test` with its class path; that binary generates (or
//! converts a session recording), records, compares and shrinks (see
//! `crates/soulshale-test/src/bin/parity_fuzz.rs`). Results go to `target/parity-fuzz/`
//! (`found/*.json`, `summary.md`).

use std::path::Path;
use std::process::Command;

use crate::Result;
use crate::golden;
use crate::vanilla::{java_tool, remove_dir, run};

/// Harness sources the scenario recorder needs.
const RECORDER: &[&str] = &[
    "ScenarioRecorder",
    "ScenarioEntities",
    "ParityServer",
    "ParityHooks",
    "ParityAgent",
];

/// `cargo xtask parity replay <recording>... [args]`: local recording folders, or
/// `<port>:<name>` / `<port>:latest` of the test server, fetched into `target/recordings/`.
pub fn replay(root: &Path, args: &[&str]) -> Result<()> {
    let split = args
        .iter()
        .position(|a| a.starts_with("--"))
        .unwrap_or(args.len());
    let (recordings, args) = args.split_at(split);
    if recordings.is_empty() {
        return Err("usage: cargo xtask parity replay <recording>... [--ticks N]".to_owned());
    }
    let mut sessions = Vec::new();
    for recording in recordings {
        let dir = match recording.split_once(':') {
            Some((port, name)) if port.parse::<u16>().is_ok() && !Path::new(recording).exists() => {
                fetch_recording(root, port, name)?
            }
            _ => std::path::PathBuf::from(recording),
        };
        if !dir.join("packets.jsonl").is_file() {
            return Err(format!("{} is no session recording", dir.display()));
        }
        let dir = std::fs::canonicalize(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        sessions.push(dir.to_string_lossy().into_owned());
    }
    let mut pass = Vec::new();
    for session in &sessions {
        pass.extend(["--session", session.as_str()]);
    }
    pass.extend_from_slice(args);
    driver(root, &pass, None)
}

/// Copies a recording of the test server instance on `port` into `target/recordings/`.
fn fetch_recording(root: &Path, port: &str, name: &str) -> Result<std::path::PathBuf> {
    let host = crate::devenv::host();
    let remote = format!("/opt/soulshale/{port}/recordings");
    let name = if name == "latest" {
        let out = Command::new("ssh")
            .args([host.as_str(), &format!("ls -1 {remote} | sort | tail -n 1")])
            .output()
            .map_err(|e| format!("ssh: {e}"))?;
        let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if name.is_empty() {
            return Err(format!("no recordings in {host}:{remote}"));
        }
        name
    } else {
        name.to_owned()
    };
    let local = root
        .join("target/recordings")
        .join(format!("{port}-{name}"));
    if !local.exists() {
        std::fs::create_dir_all(root.join("target/recordings")).map_err(|e| e.to_string())?;
        println!("fetching {host}:{remote}/{name}");
        run(Command::new("scp").args([
            "-r",
            "-q",
            &format!("{host}:{remote}/{name}"),
            &local.to_string_lossy(),
        ]))?;
    } else {
        // A session that was still running when fetched has more packets now.
        run(Command::new("scp").args([
            "-q",
            &format!("{host}:{remote}/{name}/packets.jsonl"),
            &local.join("packets.jsonl").to_string_lossy(),
        ]))?;
    }
    Ok(local)
}

/// The compiled recorder: its classes with the class path, the agent jar and the work dir.
pub(crate) fn recorder(root: &Path) -> Result<(String, std::path::PathBuf, std::path::PathBuf)> {
    let key = golden::Key::current(root)?;
    let (classes, cp, broken) = golden::harness(root, &key)?;
    let recorder_broken = broken.files.iter().any(|f| {
        f.file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| RECORDER.contains(&s))
    });
    if recorder_broken {
        return Err(format!(
            "the scenario recorder does not compile against {}:\n{}",
            key.minecraft, broken.errors
        ));
    }
    let work_dir = root.join("target/vanilla").join(&key.minecraft);
    let agent = golden::agent_jar(&classes, &work_dir)?;
    let sep = if cfg!(windows) { ";" } else { ":" };
    Ok((format!("{}{sep}{cp}", classes.display()), agent, work_dir))
}

/// `cargo xtask parity soak`: the soak scenarios against Vanilla (#166), see
/// `crates/soulshale-test/src/soak.rs`. Results go to `target/parity-soak/`.
pub fn soak(root: &Path, args: &[&str]) -> Result<()> {
    let (classpath, agent, work_dir) = recorder(root)?;
    let out = root.join("target/parity-soak");
    remove_dir(&out)?;
    run(
        Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .current_dir(root)
            .args([
                "run",
                "-q",
                "--profile",
                "release-fast",
                "-p",
                "soulshale-test",
                "--bin",
                "parity_soak",
                "--",
            ])
            .arg("--java")
            .arg(java_tool("java"))
            .arg("--agent")
            .arg(&agent)
            .arg("--classpath")
            .arg(classpath)
            .arg("--work-dir")
            .arg(&work_dir)
            .arg("--out")
            .arg(&out)
            .args(args),
    )
}

/// `cargo xtask parity quick [-- <command>...]`: the fast scenarios without the slow ones of
/// `crates/soulshale-test/scenarios/quick-skip.txt` against their goldens (no Java needed) and
/// the stream identity check. The workspace crates build at opt-level 1 (the ones the dev
/// profile optimises further keep their level; debug assertions and overflow checks stay on):
/// the scenarios then need half the CPU time for a few seconds more build time (#400).
///
/// Both test binaries are built once; then three processes run side by side: the scenarios that
/// share the process, the data pack scenarios that must run alone in theirs
/// (`SOULSHALE_SCENARIO_ALONE`), and the stream identity check. A given `command` (the quick
/// check's clippy) runs beside them once the build is done, so it does not wait for the tests
/// nor they for it; it fails the run like a failing test.
pub fn quick(root: &Path, beside: &[&str]) -> Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let build = Command::new(&cargo)
        .current_dir(root)
        .args([
            "test",
            "-q",
            "-p",
            "soulshale-test",
            "--locked",
            "--config",
            "profile.dev.opt-level=1",
            "--test",
            "parity",
            "--test",
            "stream_identity",
            "--no-run",
            "--message-format",
            "json-render-diagnostics",
        ])
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| format!("{cargo}: {e}"))?;
    if !build.status.success() {
        let mut err = format!("building the parity tests failed: {}", build.status);
        if let Err(e) = run_beside(root, beside) {
            err = format!("{err}; {e}");
        }
        return Err(err);
    }
    let executable = |name: &str| -> Result<String> {
        String::from_utf8_lossy(&build.stdout)
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .find(|m| {
                m["reason"] == "compiler-artifact"
                    && m["target"]["name"] == name
                    && m["executable"].is_string()
            })
            .and_then(|m| m["executable"].as_str().map(str::to_owned))
            .ok_or_else(|| format!("cargo reported no test binary `{name}`"))
    };
    let (parity, stream) = (executable("parity")?, executable("stream_identity")?);
    // libtest runs each binary in its package directory, like `cargo test`.
    let dir = root.join("crates/soulshale-test");
    let test = |bin: &str, name: &str, alone: Option<&str>| {
        let mut cmd = Command::new(bin);
        cmd.current_dir(&dir)
            .args(["--ignored", "--exact", name])
            .stdin(std::process::Stdio::null());
        if let Some(a) = alone {
            cmd.env("SOULSHALE_SCENARIO_ALONE", a);
        }
        cmd
    };
    let mut runs = [
        (
            "quick_scenarios",
            test(&parity, "quick_scenarios", Some("skip")),
        ),
        (
            "quick_scenarios (data pack scenarios, alone)",
            test(&parity, "quick_scenarios", Some("only")),
        ),
        (
            "stream_identity_16_players",
            test(&stream, "stream_identity_16_players", None),
        ),
    ];
    let failed: Vec<String> = std::thread::scope(|scope| {
        let tests: Vec<_> = runs
            .iter_mut()
            .map(|(label, cmd)| {
                let label = *label;
                scope.spawn(move || (label, cmd.output()))
            })
            .collect();
        let mut failed: Vec<String> = run_beside(root, beside).err().into_iter().collect();
        for t in tests {
            let (label, out) = t.join().unwrap_or_else(|p| std::panic::resume_unwind(p));
            println!("== {label}");
            match out {
                Ok(out) => {
                    print!("{}", String::from_utf8_lossy(&out.stdout));
                    eprint!("{}", String::from_utf8_lossy(&out.stderr));
                    if !out.status.success() {
                        failed.push(format!("{label}: {}", out.status));
                    }
                }
                Err(e) => failed.push(format!("{label}: {e}")),
            }
        }
        failed
    });
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("parity quick failed: {}", failed.join("; ")))
    }
}

/// Runs the command given to [`quick`] (none: nothing).
fn run_beside(root: &Path, beside: &[&str]) -> Result<()> {
    let Some((program, args)) = beside.split_first() else {
        return Ok(());
    };
    println!("== {}", beside.join(" "));
    match Command::new(program).current_dir(root).args(args).status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("{}: {s}", beside.join(" "))),
        Err(e) => Err(format!("{program}: {e}")),
    }
}

pub fn fuzz(root: &Path, args: &[&str]) -> Result<()> {
    let adopt = args.contains(&"--adopt");
    let mut pass: Vec<&str> = args
        .iter()
        .copied()
        .filter(|a| *a != "--adopt" && *a != "--no-coverage")
        .collect();
    // The coverage of Vanilla's code by the scenarios (`parity coverage`, #257) steers the
    // generated scenarios towards what is least exercised.
    let coverage = crate::coverage::out_dir(root).join("coverage.json");
    let coverage = coverage.to_string_lossy();
    if !args.contains(&"--no-coverage") && Path::new(coverage.as_ref()).is_file() {
        println!("fuzz: weighting the scenarios by {coverage}");
        pass.extend(["--coverage", coverage.as_ref()]);
    }
    driver(root, &pass, None)?;
    if !adopt {
        return Ok(());
    }
    adopt_found(root)
}

/// Runs the `parity_fuzz` driver with the recorder's class path, with an extra environment
/// variable (the coverage agent of `parity coverage`) if given; built with the cargo profile
/// `SOULSHALE_PARITY_PROFILE` (default `dev`; the nightly replays with `release-fast`).
pub(crate) fn driver(root: &Path, pass: &[&str], env: Option<(&str, String)>) -> Result<()> {
    driver_to(root, "parity-fuzz", pass, env)
}

/// [`driver`] with its results in `target/<out>/`.
pub(crate) fn driver_to(
    root: &Path,
    out: &str,
    pass: &[&str],
    env: Option<(&str, String)>,
) -> Result<()> {
    let (classpath, agent, work_dir) = recorder(root)?;
    let out = root.join("target").join(out);
    remove_dir(&out)?;
    let profile = std::env::var("SOULSHALE_PARITY_PROFILE").unwrap_or_else(|_| "dev".to_owned());
    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
    if let Some((k, v)) = env {
        cmd.env(k, v);
    }
    run(cmd
        .current_dir(root)
        .args([
            "run",
            "-q",
            "--profile",
            &profile,
            "-p",
            "soulshale-test",
            "--bin",
            "parity_fuzz",
            "--",
        ])
        .arg("--java")
        .arg(java_tool("java"))
        .arg("--agent")
        .arg(&agent)
        .arg("--classpath")
        .arg(classpath)
        .arg("--work-dir")
        .arg(&work_dir)
        .arg("--out")
        .arg(&out)
        .args(pass))
}

/// The found scenarios become fixed ones with their Vanilla goldens.
fn adopt_found(root: &Path) -> Result<()> {
    let out = root.join("target/parity-fuzz");
    let scenarios = root.join("crates/soulshale-test/scenarios");
    let mut names = Vec::new();
    let found = out.join("found");
    let mut files: Vec<_> = std::fs::read_dir(&found)
        .map_err(|e| format!("{}: {e}", found.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    for f in files {
        let name = f
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("bad file name")?
            .to_owned();
        std::fs::copy(&f, scenarios.join(format!("{name}.json")))
            .map_err(|e| format!("{}: {e}", f.display()))?;
        names.push(name);
    }
    if names.is_empty() {
        return Ok(());
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    golden::regen(root, &refs)?;
    println!(
        "adopted {} scenario(s): add scenarios/divergences/<name>.toml with tick, cause and \
         owner for each: {}",
        names.len(),
        names.join(", ")
    );
    Ok(())
}
