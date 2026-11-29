//! Random parity scenarios against Vanilla (#132); started by `cargo xtask parity fuzz`, which
//! compiles the Java recorder and passes its class path.
//!
//! Each round generates scenarios from consecutive seeds ([`vanillite_test::fuzz::generate`]),
//! records them in Vanilla (the recorder on the pinned jar, several JVMs in parallel), runs
//! them in Vanillite and compares the traces tick by tick. A divergence is shrunk: smaller
//! variants are recorded and run again, and the smallest one that still shows the same
//! divergence is written to `<out>/found/<name>.json`, ready to go into
//! `crates/vanillite-test/scenarios/`. `<out>/summary.md` lists what was found.
//!
//! ```text
//! parity-fuzz --java <java> --agent <agent.jar> --classpath <cp> --work-dir <dir> --out <dir>
//!             [--seed N] [--count N] [--minutes N] [--jobs N] [--heap SIZE] [--shrink-rounds N]
//!             [--replay <scenario.json>...] [--session <recording dir>... [--ticks N]]
//!             [--coverage <coverage.json>] [--fluids <sites.json>|synthetic]
//!             [--profiles vanilla,paper,performance]
//! ```
//!
//! `--jobs` is the number of recorder JVMs and of the scenarios Vanillite runs at once; `--heap`
//! is each recorder's `-Xmx` (default 1536m). The recorders stay up while Vanillite runs, so
//! both are bounded: on the 6 GiB nightly host a JVM per core next to a Vanillite world per core
//! ran out of memory (#347).
//!
//! `--fluids` generates fluid scenarios instead (#372, [`vanillite_test::fluid_fuzz`]): on the
//! prepared sites of `sites.json` (written by `cargo xtask parity fluids`) and the synthetic
//! ones, `--ticks` long (default 300), named `fluid_<seed>`. `--profiles` (default `vanilla`;
//! with `--fluids` all three) runs Vanillite in each profile against the Vanilla recording;
//! a divergence of another profile has the signature `[<profile>] ...`. A fresh site
//! (`world.generated`) whose chunks Vanilla generates differently from run to run (#388) is
//! recorded again, up to five times (no more once the first three agree), until Vanillite
//! equals one recording exactly (#406). The names of the scenarios that equal Vanilla in every
//! profile go to `<out>/equal.txt`.
//!
//! `--coverage` weights the generated scenarios towards the behaviours, mobs, items and blocks
//! whose Vanilla code the parity scenarios exercise least (`cargo xtask parity coverage`, #257).
//!
//! `--session` replays a recorded server session (`cargo xtask parity replay`, #152): the
//! recording becomes a scenario on its world snapshot ([`vanillite_test::session`]), written
//! to `<out>/sessions/<name>.json`, then compared and shrunk like a random one. `--ticks`
//! replays only the first ticks of a long session.
//!
//! `--segments` (#392) replays a recording with checkpoints as segments, one from each
//! checkpoint to the next, all in one batch ([`vanillite_test::session::segment`]); ticks in
//! the results count from the session's start. `--resyncs N` (default 0): after a segment's
//! first divergence at tick t, Vanilla records it again up to t and saves its state there, and
//! the rest of the segment replays from that state in both (up to N times per segment); what
//! diverges after a resync says so. One JSON line per replayed scenario goes to
//! `<out>/sessions.jsonl` (`session`, `scenario`, `segment`, `start`, `end`, `resyncs`,
//! `result`: equal, diverges, vanilla-error, vanillite-error or bedrock-only, `divergence_tick`,
//! `signature`, `text`, `bedrock_players`). Bedrock players are not replayed (#434): a session
//! of Bedrock players alone is not replayed at all (`bedrock-only`), the text of the others
//! names them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;
use vanillite_test::fluid_fuzz;
use vanillite_test::fuzz;
use vanillite_test::runner;
use vanillite_test::scenario::Scenario;
use vanillite_test::trace::Trace;
use vanillite_test::world::Execution;

/// Differences kept per result.
const DIFF_LIMIT: usize = 12;

struct Args {
    java: String,
    agent: String,
    classpath: String,
    work_dir: PathBuf,
    out: PathBuf,
    seed: u64,
    count: Option<u64>,
    minutes: Option<u64>,
    jobs: usize,
    heap: String,
    shrink_rounds: usize,
    replay: Vec<PathBuf>,
    sessions: Vec<PathBuf>,
    ticks: Option<u32>,
    /// Sessions in segments from their checkpoints (`--segments`, #392).
    segments: bool,
    /// Resyncs per segment after a divergence (`--resyncs`, #392).
    resyncs: u32,
    /// Weights from the coverage of Vanilla's code (`--coverage <coverage.json>`, #257).
    bias: Option<fuzz::Bias>,
    /// Fluid scenarios on these sites (`--fluids`, #372).
    fluids: Option<Vec<fluid_fuzz::Site>>,
    /// The profiles Vanillite runs every scenario in.
    profiles: Vec<String>,
}

fn args() -> Result<Args, String> {
    let mut a = Args {
        java: "java".to_owned(),
        agent: String::new(),
        classpath: String::new(),
        work_dir: PathBuf::from("."),
        out: PathBuf::from("target/parity-fuzz"),
        seed: 1,
        count: None,
        minutes: None,
        jobs: std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 8)),
        heap: "1536m".to_owned(),
        shrink_rounds: 40,
        replay: Vec::new(),
        sessions: Vec::new(),
        ticks: None,
        segments: false,
        resyncs: 0,
        bias: None,
        fluids: None,
        profiles: Vec::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        if k == "--segments" {
            a.segments = true;
            continue;
        }
        let mut v = || it.next().ok_or_else(|| format!("{k} needs a value"));
        match k.as_str() {
            "--resyncs" => a.resyncs = v()?.parse().map_err(|e| format!("--resyncs: {e}"))?,
            "--java" => a.java = v()?,
            "--agent" => a.agent = v()?,
            "--classpath" => a.classpath = v()?,
            "--work-dir" => a.work_dir = PathBuf::from(v()?),
            "--out" => a.out = PathBuf::from(v()?),
            "--seed" => a.seed = v()?.parse().map_err(|e| format!("--seed: {e}"))?,
            "--count" => a.count = Some(v()?.parse().map_err(|e| format!("--count: {e}"))?),
            "--minutes" => a.minutes = Some(v()?.parse().map_err(|e| format!("--minutes: {e}"))?),
            "--jobs" => a.jobs = v()?.parse().map_err(|e| format!("--jobs: {e}"))?,
            "--heap" => a.heap = v()?,
            "--shrink-rounds" => {
                a.shrink_rounds = v()?.parse().map_err(|e| format!("--shrink-rounds: {e}"))?;
            }
            "--replay" => a.replay.push(PathBuf::from(v()?)),
            "--session" => a.sessions.push(PathBuf::from(v()?)),
            "--ticks" => a.ticks = Some(v()?.parse().map_err(|e| format!("--ticks: {e}"))?),
            "--coverage" => {
                let path = v()?;
                let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
                let json: Value =
                    serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
                a.bias = Some(fuzz::Bias::from_coverage(&json));
            }
            "--fluids" => {
                let path = v()?;
                let mut sites = fluid_fuzz::Site::synthetic();
                if path != "synthetic" {
                    sites.extend(fluid_fuzz::Site::read(Path::new(&path))?);
                }
                a.fluids = Some(sites);
            }
            "--profiles" => {
                a.profiles = v()?.split(',').map(str::to_owned).collect();
                if let Some(p) = a
                    .profiles
                    .iter()
                    .find(|p| vanillite_config::Profile::parse(p).is_none())
                {
                    return Err(format!("--profiles: unknown profile {p}"));
                }
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if a.count.is_none() && a.minutes.is_none() && a.replay.is_empty() && a.sessions.is_empty() {
        a.count = Some(20);
    }
    if a.profiles.is_empty() {
        a.profiles = if a.fluids.is_some() {
            vec!["vanilla".into(), "paper".into(), "performance".into()]
        } else {
            vec!["vanilla".into()]
        };
    }
    // Vanilla first: a divergence there is the one to shrink.
    a.profiles.sort_by_key(|p| p != "vanilla");
    Ok(a)
}

/// What a scenario did on both sides.
#[derive(Clone, Debug)]
enum Outcome {
    Same,
    /// First divergent tick, signature, differences.
    Diverges(u32, String, Vec<String>),
    /// Vanilla rejected the scenario (an invalid input, not a Vanillite bug).
    VanillaError(String),
    /// Vanillite failed where Vanilla ran.
    VanilliteError(String),
}

impl Outcome {
    fn signature(&self) -> Option<String> {
        match self {
            Outcome::Diverges(_, s, _) => Some(s.clone()),
            Outcome::VanilliteError(e) => Some(format!("error: {}", first_words(e))),
            _ => None,
        }
    }
}

fn first_words(s: &str) -> String {
    s.split_whitespace()
        .take_while(|w| !w.chars().any(|c| c.is_ascii_digit()))
        .take(6)
        .collect::<Vec<_>>()
        .join(" ")
}

/// A recorder JVM that stays up (`ScenarioRecorder --serve`): one Vanilla bootstrap for all
/// scenarios it records.
struct Recorder {
    child: std::process::Child,
    input: Option<std::process::ChildStdin>,
    output: std::io::BufReader<std::process::ChildStdout>,
}

impl Recorder {
    fn start(args: &Args) -> Result<Self, String> {
        let mut child = Command::new(&args.java)
            .current_dir(&args.work_dir)
            .arg(format!("-javaagent:{}", args.agent))
            .arg(format!("-Xmx{}", args.heap))
            .arg("-cp")
            .arg(&args.classpath)
            .arg("dev.vanillite.extractor.golden.ScenarioRecorder")
            .arg("--serve")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("java: {e}"))?;
        let input = child.stdin.take().ok_or("no recorder stdin")?;
        let output = std::io::BufReader::new(child.stdout.take().ok_or("no recorder stdout")?);
        Ok(Self {
            child,
            input: Some(input),
            output,
        })
    }

    /// Records one scenario; `Err` if the JVM is gone.
    fn record(&mut self, scenario: &Path, trace: &Path) -> Result<(), String> {
        use std::io::{BufRead, Write};
        let input = self.input.as_mut().ok_or("recorder: no stdin")?;
        writeln!(input, "{}\t{}", scenario.display(), trace.display())
            .and_then(|()| input.flush())
            .map_err(|e| format!("recorder: {e}"))?;
        let mut line = String::new();
        loop {
            line.clear();
            let n = self
                .output
                .read_line(&mut line)
                .map_err(|e| format!("recorder: {e}"))?;
            if n == 0 {
                return Err("the recorder JVM ended".to_owned());
            }
            if line.starts_with("@@done ") {
                return Ok(());
            }
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // The end of its input ends the recorder normally, so a Java agent's shutdown hook
        // (the coverage of `cargo xtask parity coverage`) still writes its data.
        drop(self.input.take());
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The recorder JVMs, one per job; a JVM that died is started again.
struct Recorders(Vec<std::sync::Mutex<Option<Recorder>>>);

impl Recorders {
    fn new(jobs: usize) -> Self {
        Self(
            (0..jobs.max(1))
                .map(|_| std::sync::Mutex::new(None))
                .collect(),
        )
    }
}

/// Records the scenarios in Vanilla on the recorder JVMs; returns per scenario the trace text
/// or the error.
fn record_vanilla(
    args: &Args,
    recorders: &Recorders,
    dir: &Path,
    names: &[String],
) -> Vec<Result<String, String>> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for slot in &recorders.0 {
            let next = &next;
            s.spawn(move || {
                let mut guard = slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(n) = names.get(i) else {
                        return;
                    };
                    let scenario = dir.join(format!("{n}.json"));
                    let trace = dir.join(format!("{n}.trace.json"));
                    for _attempt in 0..2 {
                        if guard.is_none() {
                            match Recorder::start(args) {
                                Ok(r) => *guard = Some(r),
                                Err(e) => {
                                    let _ = std::fs::write(
                                        dir.join(format!("{n}.trace.json.error")),
                                        e,
                                    );
                                    break;
                                }
                            }
                        }
                        let Some(r) = guard.as_mut() else {
                            break;
                        };
                        match r.record(&scenario, &trace) {
                            Ok(()) => break,
                            Err(_) => *guard = None,
                        }
                    }
                }
            });
        }
    });
    names
        .iter()
        .map(|n| {
            let trace = dir.join(format!("{n}.trace.json"));
            let error = dir.join(format!("{n}.trace.json.error"));
            if let Ok(e) = std::fs::read_to_string(&error) {
                Err(e)
            } else {
                std::fs::read_to_string(&trace).map_err(|e| format!("no Vanilla trace: {e}"))
            }
        })
        .collect()
}

/// Runs a scenario in Vanillite in `profile`.
fn run_vanillite(name: &str, text: &str, profile: &str) -> Result<Trace, String> {
    let scenario = if profile == "vanilla" {
        Scenario::parse(name, text)?
    } else {
        let mut json: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        json["profile"] = Value::String(profile.to_owned());
        Scenario::parse(name, &json.to_string())?
    };
    let run = std::panic::catch_unwind(|| {
        runner::record(
            &scenario,
            vanillite_test::server_world::factory,
            Execution::Serial,
        )
    });
    match run {
        Ok(r) => r,
        Err(p) => Err(p
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_else(|| "panic".to_owned())),
    }
}

/// Writes, records and runs a batch of scenarios; returns their outcomes in order.
fn evaluate(
    args: &Args,
    recorders: &Recorders,
    dir: &Path,
    batch: &[(String, Value)],
) -> Vec<Outcome> {
    let _ = std::fs::create_dir_all(dir);
    let mut texts = Vec::new();
    for (name, json) in batch {
        let text = serde_json::to_string_pretty(json).unwrap_or_default() + "\n";
        let _ = std::fs::write(dir.join(format!("{name}.json")), &text);
        let _ = std::fs::remove_file(dir.join(format!("{name}.trace.json")));
        let _ = std::fs::remove_file(dir.join(format!("{name}.trace.json.error")));
        texts.push(text);
    }
    let names: Vec<String> = batch.iter().map(|b| b.0.clone()).collect();
    let started = Instant::now();
    let vanilla = record_vanilla(args, recorders, dir, &names);
    let vanilla_time = started.elapsed();
    // Vanillite runs as many scenarios at once as there are recorders: the recorder JVMs stay
    // up meanwhile, and a Vanillite world per core next to them does not fit a small host (#347).
    let next = std::sync::atomic::AtomicUsize::new(0);
    let threads = if args.fluids.is_some() {
        // Snapshot terrain holds a hundred chunks and more per run.
        (args.jobs * 2).max(1)
    } else {
        args.jobs.max(1)
    };
    // Fresh sites (`world.generated`) whose Vanillite traces differ from the recording keep
    // them, with every Vanilla recording so far, for the next recordings (#406).
    let retry = std::sync::Mutex::new(BTreeMap::<usize, Retry>::new());
    let mut outcomes: Vec<(usize, Outcome)> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads.min(batch.len()))
            .map(|_| {
                s.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(name) = names.get(i) else {
                            return done;
                        };
                        let outcome = match &vanilla[i] {
                            Err(e) => Outcome::VanillaError(e.clone()),
                            Ok(expected) => match Trace::parse(expected) {
                                Err(e) => Outcome::VanillaError(format!("bad trace: {e}")),
                                Ok(mut expected) => {
                                    let generated = Scenario::parse(name, &texts[i])
                                        .is_ok_and(|s| s.world.generated);
                                    if generated {
                                        expected.sort_ticks();
                                    }
                                    let mut runs = Runs::new(&args.profiles, generated);
                                    let expected = vec![expected];
                                    let outcome = compare(&mut runs, &expected, name, &texts[i]);
                                    if generated && matches!(outcome, Outcome::Diverges(..)) {
                                        retry
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                                            .insert(i, Retry { runs, expected });
                                    }
                                    outcome
                                }
                            },
                        };
                        done.push((i, outcome));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
            .collect()
    });
    outcomes.sort_by_key(|o| o.0);
    let mut retry = retry
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let first_round = started.elapsed();
    // Vanilla generates fresh chunks differently from run to run (its feature order, #388):
    // record such a scenario again, up to `FRESH_RECORDINGS` times, until Vanillite equals one
    // recording exactly. `AGREE` equal first recordings mean Vanilla is deterministic there.
    let mut recordings = 1;
    while !retry.is_empty() && recordings < FRESH_RECORDINGS {
        recordings += 1;
        let pending: Vec<usize> = retry.keys().copied().collect();
        let again: Vec<String> = pending.iter().map(|&i| names[i].clone()).collect();
        for n in &again {
            let _ = std::fs::remove_file(dir.join(format!("{n}.trace.json")));
            let _ = std::fs::remove_file(dir.join(format!("{n}.trace.json.error")));
        }
        let recorded = record_vanilla(args, recorders, dir, &again);
        for (i, text) in pending.into_iter().zip(recorded) {
            let Some(mut trace) = text.ok().and_then(|t| Trace::parse(&t).ok()) else {
                retry.remove(&i);
                continue;
            };
            trace.sort_ticks();
            let r = retry.get_mut(&i).expect("pending retry");
            let known = r
                .expected
                .iter()
                .any(|e| e.first_divergence(&trace).is_none());
            if known {
                if recordings == AGREE && r.expected.len() == 1 {
                    retry.remove(&i);
                }
                continue;
            }
            r.expected.push(trace);
            let outcome = compare(&mut r.runs, &r.expected, &names[i], &texts[i]);
            if matches!(outcome, Outcome::Same) {
                retry.remove(&i);
            }
            outcomes[i].1 = outcome;
        }
    }
    eprintln!(
        "parity-fuzz: {} scenario(s): Vanilla {:.1} s, Vanillite {:.1} s{}",
        batch.len(),
        vanilla_time.as_secs_f64(),
        (first_round - vanilla_time).as_secs_f64(),
        if recordings > 1 {
            format!(
                ", fresh sites recorded up to {recordings} times {:.1} s",
                (started.elapsed() - first_round).as_secs_f64()
            )
        } else {
            String::new()
        }
    );
    outcomes.into_iter().map(|o| o.1).collect()
}

/// Vanilla recordings of a fresh site at most (#406).
const FRESH_RECORDINGS: usize = 5;
/// Equal first recordings after which a fresh site counts as deterministic in Vanilla: two
/// agree often where it is not (fluid_1036, #406).
const AGREE: usize = 3;

/// A fresh-site scenario recorded again: Vanillite's traces and Vanilla's recordings so far.
struct Retry {
    runs: Runs,
    expected: Vec<Trace>,
}

/// Vanillite's traces of a scenario per profile, run when first needed.
struct Runs {
    profiles: Vec<(String, Option<Result<Trace, String>>)>,
    /// `world.generated`: ticks compare as sets (#396).
    generated: bool,
}

impl Runs {
    fn new(profiles: &[String], generated: bool) -> Self {
        Self {
            profiles: profiles.iter().map(|p| (p.clone(), None)).collect(),
            generated,
        }
    }
}

/// Vanillite in every profile against the Vanilla recordings: the first profile that equals
/// none of them exactly (its difference from the recording it follows longest).
fn compare(runs: &mut Runs, expected: &[Trace], name: &str, text: &str) -> Outcome {
    let generated = runs.generated;
    for (profile, run) in &mut runs.profiles {
        let tag = |s: String| {
            if profile == "vanilla" {
                s
            } else {
                format!("[{profile}] {s}")
            }
        };
        let run = run.get_or_insert_with(|| {
            let mut run = run_vanillite(name, text, profile);
            if generated && let Ok(t) = &mut run {
                t.sort_ticks();
            }
            run
        });
        let actual = match run {
            Err(e) => return Outcome::VanilliteError(tag(e.clone())),
            Ok(a) => &*a,
        };
        let firsts: Vec<Option<u32>> = expected
            .iter()
            .map(|e| e.first_divergence(actual))
            .collect();
        if firsts.iter().any(Option::is_none) {
            continue;
        }
        let (e, t) = expected
            .iter()
            .zip(firsts)
            .filter_map(|(e, t)| t.map(|t| (e, t)))
            .rev()
            .max_by_key(|(_, t)| *t)
            .expect("at least one recording");
        let diff = e.diff(actual, DIFF_LIMIT);
        return Outcome::Diverges(t, tag(fuzz::signature(&diff)), diff);
    }
    Outcome::Same
}

/// What a session scenario replays (#392).
#[derive(Clone, Debug)]
struct Segment {
    dir: PathBuf,
    /// 0 from the session's start, `n` from its `n`th checkpoint.
    index: usize,
    start: vanillite_test::session::Start,
    /// The recording tick it ends before (the next checkpoint).
    end: Option<u64>,
    /// The player it replays alone.
    only: Option<String>,
    /// How many resyncs it starts after.
    resyncs: u32,
    /// The Bedrock players the replay leaves out (#434).
    bedrock: Vec<String>,
}

/// The scenarios of a segment: the whole one and, when its players go too far apart, one per
/// player alone.
fn session_variants(args: &Args, name: &str, segment: &Segment) -> Vec<(String, Value, Segment)> {
    use vanillite_test::session;
    let scenario = |only: Option<&str>| {
        session::scenario_from(&segment.dir, &segment.start, segment.end, args.ticks, only)
    };
    let json = match scenario(segment.only.as_deref()) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("parity-fuzz: {name}: {e}");
            return Vec::new();
        }
    };
    let mut variants = Vec::new();
    if session::is_cut(&json) && segment.only.is_none() {
        // Players far apart: each one alone in a region of its own as well.
        for p in session::players(&segment.dir) {
            match scenario(Some(&p)) {
                Ok(j) => variants.push((
                    format!("{name}_{p}"),
                    j,
                    Segment {
                        only: Some(p.clone()),
                        ..segment.clone()
                    },
                )),
                Err(e) => eprintln!("parity-fuzz: {e}"),
            }
        }
    }
    if json["ticks"].as_u64().unwrap_or(0) > 1 || variants.is_empty() {
        variants.insert(0, (name.to_owned(), json, segment.clone()));
    }
    let sessions = args.out.join("sessions");
    let _ = std::fs::create_dir_all(&sessions);
    for (name, json, _) in &variants {
        println!(
            "{name}: {} players, {} actions, {} ticks, region {} blocks",
            json["entities"].as_array().map_or(0, Vec::len),
            json["actions"].as_array().map_or(0, Vec::len),
            json["ticks"],
            session::region_volume(json)
        );
        if session::is_cut(json) {
            println!("{name}: {}", json["description"].as_str().unwrap_or(""));
        }
        let text = serde_json::to_string_pretty(json).unwrap_or_default() + "\n";
        let _ = std::fs::write(sessions.join(format!("{name}.json")), text);
    }
    variants
}

/// Resyncs diverged segments (#392): Vanilla records each again up to its first divergent
/// tick and saves its state there; the rest of the segment from that state is the new
/// scenario.
fn resyncs(
    args: &Args,
    recorders: &Recorders,
    work: &Path,
    diverged: Vec<(String, Value, Segment, u32)>,
    segments: &mut BTreeMap<String, Segment>,
) -> Vec<(String, Value, u64)> {
    if diverged.is_empty() {
        return Vec::new();
    }
    let _ = std::fs::create_dir_all(work);
    let mut names = Vec::new();
    for (name, json, _, tick) in &diverged {
        let mut json = json.clone();
        let dir = args.out.join("worlds").join(format!("{name}_vanilla"));
        let _ = std::fs::remove_dir_all(&dir);
        json["ticks"] = (*tick).into();
        json["checkpoint"] = serde_json::json!({"tick": tick, "dir": dir.display().to_string()});
        let checkpoint = format!("{name}_checkpoint");
        let text = serde_json::to_string_pretty(&json).unwrap_or_default() + "\n";
        let _ = std::fs::write(work.join(format!("{checkpoint}.json")), text);
        names.push(checkpoint);
    }
    let recorded = record_vanilla(args, recorders, work, &names);
    let mut out = Vec::new();
    for ((name, _, segment, tick), recorded) in diverged.into_iter().zip(recorded) {
        let dir = args.out.join("worlds").join(format!("{name}_vanilla"));
        let start = match recorded.and_then(|_| {
            vanillite_test::session::Start::checkpoint(segment.start.tick + u64::from(tick), &dir)
        }) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("parity-fuzz: no resync of {name}: {e}");
                continue;
            }
        };
        if segment.end.is_some_and(|e| start.tick >= e) {
            continue;
        }
        let base = name.split("_resync").next().unwrap_or(&name).to_owned();
        let next = Segment {
            start,
            resyncs: segment.resyncs + 1,
            ..segment
        };
        let new_name = format!("{base}_resync{}", next.resyncs);
        let json = match vanillite_test::session::scenario_from(
            &next.dir,
            &next.start,
            next.end,
            args.ticks,
            next.only.as_deref(),
        ) {
            Ok(j) => j,
            Err(e) => {
                eprintln!("parity-fuzz: no resync of {name}: {e}");
                continue;
            }
        };
        println!(
            "{new_name}: resync {} from Vanilla's state at tick {}",
            next.resyncs, next.start.tick
        );
        let sessions = args.out.join("sessions");
        let _ = std::fs::create_dir_all(&sessions);
        let text = serde_json::to_string_pretty(&json).unwrap_or_default() + "\n";
        let _ = std::fs::write(sessions.join(format!("{new_name}.json")), text);
        segments.insert(new_name.clone(), next);
        out.push((new_name, json, 0));
    }
    out
}

/// Size of a scenario for shrinking: actions, setup steps, entities, ticks.
fn size(s: &Value) -> usize {
    let n = |k: &str| s[k].as_array().map_or(0, Vec::len);
    n("actions") + n("setup") + n("entities") + s["ticks"].as_u64().unwrap_or(0) as usize
}

/// Shrinks a diverging scenario: returns the smallest variant with the same signature and its
/// outcome.
fn shrink(
    deadline: Option<Instant>,
    args: &Args,
    recorders: &Recorders,
    dir: &Path,
    name: &str,
    start: Value,
    outcome: Outcome,
) -> (Value, Outcome) {
    let Some(signature) = outcome.signature() else {
        return (start, outcome);
    };
    let (mut best, mut best_outcome) = (start, outcome);
    let mut granularity = 2;
    for round in 0..args.shrink_rounds {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            break;
        }
        let first = match &best_outcome {
            Outcome::Diverges(t, ..) => *t,
            _ => best["ticks"].as_u64().unwrap_or(0) as u32,
        };
        let candidates = fuzz::shrink_candidates(&best, first, granularity);
        if candidates.is_empty() {
            break;
        }
        let batch: Vec<(String, Value)> = candidates
            .into_iter()
            .enumerate()
            .map(|(i, c)| (format!("{name}_r{round}_{i}"), c))
            .collect();
        let outcomes = evaluate(args, recorders, dir, &batch);
        let hit = batch
            .into_iter()
            .zip(outcomes)
            .find(|(_, o)| o.signature().as_deref() == Some(signature.as_str()));
        match hit {
            Some(((_, s), o)) if size(&s) < size(&best) => {
                best = s;
                best_outcome = o;
                granularity = 2.max(granularity - 1);
            }
            _ => {
                let longest = ["actions", "setup", "entities"]
                    .iter()
                    .map(|k| best[*k].as_array().map_or(0, Vec::len))
                    .max()
                    .unwrap_or(0);
                if granularity >= longest {
                    break;
                }
                granularity = (granularity * 2).min(longest);
            }
        }
    }
    (best, best_outcome)
}

fn main() -> std::process::ExitCode {
    let args = match args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("parity-fuzz: {e}");
            return std::process::ExitCode::from(2);
        }
    };
    let started = Instant::now();
    let deadline = args.minutes.map(|m| started + Duration::from_secs(m * 60));
    let work = args.out.join("work");
    let found_dir = args.out.join("found");
    let _ = std::fs::create_dir_all(&found_dir);
    let mut seed = args.seed;
    let mut ran = 0u64;
    let mut same = 0u64;
    let mut invalid = 0u64;
    // Smallest scenario per signature.
    let mut found: BTreeMap<String, (String, Value, Outcome, u64)> = BTreeMap::new();
    let batch_size = (args.jobs * 3).max(4) as u64;
    let recorders = Recorders::new(args.jobs);
    // One line per replayed session: name and result.
    let mut sessions: Vec<(String, String)> = Vec::new();
    // The marks of the replayed sessions per scenario name (#374).
    let mut marked: BTreeMap<String, String> = BTreeMap::new();
    // Recordings go in groups of as many as there are recorders: a session's scenario (its world
    // snapshot) and both traces are large, and all of a night's recordings at once ran out of
    // memory (#347).
    let mut next_session = 0;
    let mut replays_done = false;
    // The generated scenarios that equal Vanilla in every profile.
    let mut equal: Vec<String> = Vec::new();
    // The session scenarios by name (#392) and the resynced ones still to run.
    let mut segments: BTreeMap<String, Segment> = BTreeMap::new();
    let mut pending: Vec<(String, Value, u64)> = Vec::new();
    let mut results = String::new();
    loop {
        let mut batch = Vec::new();
        if !args.replay.is_empty() || !args.sessions.is_empty() {
            // The resyncs of the last group go first.
            if !pending.is_empty() {
                batch = std::mem::take(&mut pending);
            } else if replays_done && next_session >= args.sessions.len() {
                break;
            }
            let group = if batch.is_empty() {
                args.jobs.max(1)
            } else {
                0
            };
            let dirs = args.sessions.iter().skip(next_session).take(group);
            next_session += group;
            for dir in dirs {
                let stem = dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("session");
                let base = format!("session_{}", slug(stem));
                let bedrock = vanillite_test::session::bedrock_players(dir);
                if !bedrock.is_empty() && vanillite_test::session::players(dir).is_empty() {
                    let text = format!(
                        "not replayed: only Bedrock players ({}), not compared with Java \
                         Vanilla",
                        bedrock.join(", ")
                    );
                    println!("{base}: {text}");
                    results.push_str(
                        &serde_json::json!({
                            "session": dir.display().to_string(),
                            "scenario": base,
                            "segment": 0,
                            "start": 0,
                            "end": null,
                            "resyncs": 0,
                            "result": "bedrock-only",
                            "divergence_tick": null,
                            "signature": null,
                            "text": text,
                            "bedrock_players": bedrock,
                        })
                        .to_string(),
                    );
                    results.push('\n');
                    sessions.push((base, text));
                    continue;
                }
                let marks = vanillite_test::session::marks(dir)
                    .into_iter()
                    .map(|(t, note)| {
                        // Scenario ticks count from 1 at the snapshot.
                        let tick = t + 1;
                        if note.is_empty() {
                            format!("marked at tick {tick}")
                        } else {
                            format!("marked at tick {tick}: {note}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                // The segments: from the start and from each checkpoint to the next.
                let checkpoints = if args.segments {
                    vanillite_test::session::checkpoints(dir)
                } else {
                    Vec::new()
                };
                let mut bounds = vec![0];
                bounds.extend(&checkpoints);
                for (index, &from) in bounds.iter().enumerate() {
                    let start = if from == 0 {
                        vanillite_test::session::Start::session(dir)
                    } else {
                        let world = args.out.join("worlds").join(format!("{base}_s{index}"));
                        match vanillite_test::session::segment(dir, from, &world) {
                            Ok(s) => s,
                            Err(e) => {
                                eprintln!("parity-fuzz: {e}");
                                sessions.push((
                                    format!("{base}_s{index}"),
                                    format!("not replayed: {e}"),
                                ));
                                continue;
                            }
                        }
                    };
                    let segment = Segment {
                        dir: dir.clone(),
                        index,
                        start,
                        end: bounds.get(index + 1).copied(),
                        only: None,
                        resyncs: 0,
                        bedrock: bedrock.clone(),
                    };
                    let name = if index == 0 {
                        base.clone()
                    } else {
                        format!("{base}_s{index}")
                    };
                    for (name, json, segment) in session_variants(&args, &name, &segment) {
                        if !marks.is_empty() {
                            marked.insert(name.clone(), marks.clone());
                        }
                        segments.insert(name.clone(), segment);
                        batch.push((name, json, 0));
                    }
                }
            }
            for p in args.replay.iter().filter(|_| !replays_done) {
                let Ok(text) = std::fs::read_to_string(p) else {
                    eprintln!("parity-fuzz: cannot read {}", p.display());
                    continue;
                };
                let Ok(json) = serde_json::from_str::<Value>(&text) else {
                    eprintln!("parity-fuzz: {} is no JSON", p.display());
                    continue;
                };
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("replay");
                batch.push((stem.to_owned(), json, 0));
            }
            replays_done = true;
            // As many scenarios at once as recorders (a session's segments are many), the rest
            // after them.
            if batch.len() > args.jobs.max(1) {
                let rest = batch.split_off(args.jobs.max(1));
                pending.splice(0..0, rest);
            }
            if batch.is_empty() {
                continue;
            }
        } else {
            let left = args
                .count
                .map_or(batch_size, |c| c.saturating_sub(ran).min(batch_size));
            if left == 0 || deadline.is_some_and(|d| Instant::now() >= d) {
                break;
            }
            for _ in 0..left {
                match &args.fluids {
                    Some(sites) => {
                        match fluid_fuzz::generate(seed, sites, args.ticks.unwrap_or(300)) {
                            Ok(json) => batch.push((format!("fluid_{seed}"), json, seed)),
                            Err(e) => eprintln!("parity-fuzz: fluid seed {seed}: {e}"),
                        }
                    }
                    None => batch.push((
                        format!("fuzz_{seed}"),
                        fuzz::generate_biased(seed, args.bias.as_ref()),
                        seed,
                    )),
                }
                seed += 1;
            }
        }
        if batch.is_empty() {
            break;
        }
        let inputs: Vec<(String, Value)> =
            batch.iter().map(|b| (b.0.clone(), b.1.clone())).collect();
        let outcomes = evaluate(&args, &recorders, &work, &inputs);
        ran += batch.len() as u64;
        // Segments that diverged and resync: name, scenario, segment, first divergent tick.
        let mut resync = Vec::new();
        for ((name, json, seed), outcome) in batch.into_iter().zip(outcomes) {
            if let Some(segment) = segments.get(&name) {
                // Ticks from the session's start.
                let offset = segment.start.tick;
                let mut result = match &outcome {
                    Outcome::Same => "replays equal".to_owned(),
                    Outcome::VanillaError(e) => {
                        format!("Vanilla rejects it: {}", e.lines().next().unwrap_or(""))
                    }
                    Outcome::Diverges(t, sig, _) => {
                        format!("diverges at tick {}: {sig}", offset + u64::from(*t))
                    }
                    Outcome::VanilliteError(e) => {
                        format!("Vanillite fails: {}", e.lines().next().unwrap_or(""))
                    }
                };
                if segment.resyncs > 0 {
                    result = format!(
                        "after resync {} at tick {offset}: {result}",
                        segment.resyncs
                    );
                }
                if let Some(marks) = marked.get(&name) {
                    result = format!("{result} ({marks})");
                }
                if !segment.bedrock.is_empty() {
                    result = format!(
                        "{result} (Bedrock players not compared: {})",
                        segment.bedrock.join(", ")
                    );
                }
                let (kind, tick, signature) = match &outcome {
                    Outcome::Same => ("equal", None, None),
                    Outcome::VanillaError(_) => ("vanilla-error", None, None),
                    Outcome::Diverges(t, sig, _) => {
                        ("diverges", Some(offset + u64::from(*t)), Some(sig.clone()))
                    }
                    Outcome::VanilliteError(_) => ("vanillite-error", None, outcome.signature()),
                };
                results.push_str(
                    &serde_json::json!({
                        "session": segment.dir.display().to_string(),
                        "scenario": name,
                        "segment": segment.index,
                        "start": segment.start.tick,
                        "end": segment.end,
                        "resyncs": segment.resyncs,
                        "result": kind,
                        "divergence_tick": tick,
                        "signature": signature,
                        "text": result,
                        "bedrock_players": segment.bedrock,
                    })
                    .to_string(),
                );
                results.push('\n');
                sessions.push((name.clone(), result));
                if let Outcome::Diverges(t, ..) = &outcome
                    && segment.resyncs < args.resyncs
                    && *t > 0
                {
                    resync.push((name.clone(), json.clone(), segment.clone(), *t));
                }
            }
            match &outcome {
                Outcome::Same => {
                    same += 1;
                    equal.push(name.clone());
                }
                Outcome::VanillaError(e) => {
                    invalid += 1;
                    println!(
                        "{name}: invalid (Vanilla: {})",
                        e.lines().next().unwrap_or("")
                    );
                }
                Outcome::Diverges(t, sig, _) => println!("{name}: diverges at tick {t}: {sig}"),
                Outcome::VanilliteError(e) => {
                    println!(
                        "{name}: Vanillite fails: {}",
                        e.lines().next().unwrap_or("")
                    );
                }
            }
            let Some(sig) = outcome.signature() else {
                continue;
            };
            if let Some(known) = found.get(&sig)
                && size(&known.1) <= size(&json)
            {
                continue;
            }
            let (small, small_outcome) =
                shrink(deadline, &args, &recorders, &work, &name, json, outcome);
            println!(
                "{name}: shrunk to {} actions, {} setup steps, {} entities, {} ticks",
                small["actions"].as_array().map_or(0, Vec::len),
                small["setup"].as_array().map_or(0, Vec::len),
                small["entities"].as_array().map_or(0, Vec::len),
                small["ticks"]
            );
            found.insert(sig, (name, small, small_outcome, seed));
        }
        pending.extend(resyncs(&args, &recorders, &work, resync, &mut segments));
    }
    let _ = std::fs::write(args.out.join("sessions.jsonl"), &results);
    // The shrunk scenarios and the summary.
    let mut summary = format!(
        "# Parity fuzz{}\n\n{ran} scenarios (seeds from {}, profiles {}), {same} equal, {invalid} \
         invalid (Vanilla rejected them), {} distinct divergences, {:.0} s.\n\n",
        if args.fluids.is_some() {
            " (fluids, #372)"
        } else {
            ""
        },
        args.seed,
        args.profiles.join(", "),
        found.len(),
        started.elapsed().as_secs_f64()
    );
    if !sessions.is_empty() {
        summary.push_str("| session | result |\n|---|---|\n");
        for (name, result) in &sessions {
            let result = result.replace('|', "\\|");
            summary.push_str(&format!("| {name} | {result} |\n"));
        }
        summary.push('\n');
    }
    for (sig, (name, mut json, outcome, seed)) in found {
        let prefix = if name.starts_with("session_") {
            "session"
        } else if name.starts_with("fluid_") {
            "fluid_fuzz"
        } else {
            "fuzz"
        };
        let file_name = format!("{prefix}_{}", slug(&sig));
        if name.starts_with("fluid_") {
            let before = json["description"].as_str().unwrap_or_default().to_owned();
            json["description"] = Value::String(format!("{before} Shrunk: {sig}."));
        } else if !name.starts_with("session_") {
            json["description"] = Value::String(format!(
                "Random parity scenario (#132), seed {seed}, shrunk: {sig}."
            ));
        } else {
            json["description"] = Value::String(format!(
                "Session replay {name} (#152), shrunk: {sig}. Needs the recording's world \
                 snapshot (`world.snapshot`)."
            ));
        }
        let text = serde_json::to_string_pretty(&json).unwrap_or_default() + "\n";
        let path = found_dir.join(format!("{file_name}.json"));
        let _ = std::fs::write(&path, text);
        let _ = writeln_summary(&mut summary, &file_name, &name, &sig, &outcome);
    }
    let _ = std::fs::write(args.out.join("summary.md"), &summary);
    let _ = std::fs::write(args.out.join("equal.txt"), equal.join("\n") + "\n");
    println!("\n{summary}");
    std::process::ExitCode::SUCCESS
}

fn writeln_summary(
    out: &mut String,
    file: &str,
    from: &str,
    sig: &str,
    outcome: &Outcome,
) -> std::fmt::Result {
    use std::fmt::Write as _;
    writeln!(out, "## {file}\n\nFrom `{from}`: {sig}\n")?;
    match outcome {
        Outcome::Diverges(t, _, diff) => {
            writeln!(out, "First divergence at tick {t}:\n\n```")?;
            for d in diff {
                writeln!(out, "{d}")?;
            }
            writeln!(out, "```\n")
        }
        Outcome::VanilliteError(e) => writeln!(out, "Vanillite fails:\n\n```\n{e}\n```\n"),
        _ => Ok(()),
    }
}

/// A file name part of a signature.
fn slug(sig: &str) -> String {
    let mut s: String = sig
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    while s.contains("__") {
        s = s.replace("__", "_");
    }
    s.trim_matches('_').chars().take(48).collect()
}
