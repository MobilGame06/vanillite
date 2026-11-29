//! `cargo xtask parity worlds`: complex real-world worlds and schematics (redstone, farms,
//! machines) in Vanilla and Vanillite, compared tick by tick (#244).
//!
//! The corpus is `crates/vanillite-test/parity-worlds.toml` (format there): URL, SHA-256,
//! licence and contents of every world. Nothing of it is in the repository; the files are
//! downloaded into `<cache>/parity-worlds/<name>/` (`~/.cache/vanillite/parity-worlds/`) and
//! verified by their SHA-256.
//!
//! 1. Prepare (once per world, file and Minecraft version): the pinned Vanilla server upgrades
//!    the world (`--forceUpgrade`), or pastes the schematic (converted to a structure template
//!    by `golden/WorldPrep.java`) with `/place template` into a void world at [`ORIGIN`]; the
//!    game is frozen (`/tick freeze`) before anything ticks, the area is saved. That upgraded
//!    copy is the snapshot both servers start from.
//! 2. Each world becomes a soak scenario (`target/parity-worlds/scenarios/<name>.json`): the
//!    snapshot, its region, rules, triggers (actions) and ticks; frames hold the blocks, block
//!    and fluid ticks, the entities created while it runs and the block entities with their
//!    full data. `parity_soak --dir` runs them: Vanilla's per-tick checksums are recorded once
//!    into the bulk store, Vanillite compares every tick and the first diverging tick gets a
//!    full diff (`target/parity-worlds/<name>.md`, `summary.md`).

use std::io::{BufRead, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::Result;
use crate::golden;
use crate::vanilla::{download, java_tool, remove_dir, run, sha256_file};

/// Where a schematic's minimum corner is pasted.
pub const ORIGIN: [i32; 3] = [0, 0, 0];
/// Chunks around the region that the preparation loads and saves, so neither server generates
/// terrain next to the machine (the scenario worlds read up to 5 chunks around the region).
const PREPARE_MARGIN: i32 = 6;
/// Blocks around a schematic's box that its default region observes.
const REGION_MARGIN: i32 = 2;
/// Default length of a world's run.
const TICKS: u32 = 1200;

/// One world of the manifest.
struct World {
    name: String,
    group: String,
    url: String,
    sha256: String,
    format: String,
    contents: String,
    licence: String,
    source: String,
    world_path: Option<String>,
    seed: i64,
    region: Option<[[i32; 3]; 2]>,
    ticks: Option<u32>,
    rules: toml::Table,
    difficulty: Option<String>,
    actions: Vec<Value>,
    entities: Vec<Value>,
    /// Flip every lever of a schematic at `trigger_tick` when it has no actions.
    trigger: bool,
    trigger_tick: u32,
    /// The world's own entities load with its chunks (`world.entities`).
    snapshot_entities: bool,
    /// Where the scripted player stands (`player`; relative for schematics); `None` = the
    /// default spot, `Some(None)` = no player (`player = "none"`).
    player: Option<Option<[f64; 3]>>,
    /// A command or data pack world (`commands`, #352): it runs on the server with all
    /// dimensions, with its data packs and command saved data, frames hold the scoreboard and
    /// the command storage, and the activation fuzzer runs it once per seed of `fuzz`.
    commands: bool,
    /// The seeds of the activation fuzzer (`fuzz`; default [`FUZZ_SEEDS`] for command worlds).
    fuzz: Vec<u64>,
    /// Activations per fuzz run (`fuzz_events`, default [`FUZZ_EVENTS`]).
    fuzz_events: u32,
    /// The folder with `pack.mcmeta` inside a data pack's zip (`pack_path`; default the
    /// shallowest one).
    pack_path: Option<String>,
}

/// The fuzz seeds of a command world without `fuzz`.
const FUZZ_SEEDS: &[u64] = &[1, 2];
/// Activations per fuzz run.
const FUZZ_EVENTS: u32 = 24;
/// How far around the region the fuzzer looks for things to activate.
const FUZZ_REACH: i32 = 32;
/// The largest region a command world's command blocks may span (x and z) before the region
/// is cut to their densest part.
const COMMAND_REGION: i32 = 96;

/// `cargo xtask parity worlds [--ticks N] [--jobs N] [--minutes N] [--heap SIZE] [--prepare-only]
/// [<name>...]`.
pub fn worlds(root: &Path, args: &[&str]) -> Result<()> {
    let mut ticks = None;
    let mut pass: Vec<String> = Vec::new();
    let mut only = Vec::new();
    let mut prepare_only = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().copied().ok_or(format!("{name} needs a value"));
        match *arg {
            "--ticks" => {
                ticks = Some(
                    value("--ticks")?
                        .parse::<u32>()
                        .map_err(|e| format!("--ticks: {e}"))?,
                );
            }
            "--jobs" | "--minutes" | "--heap" => {
                let v = value(arg)?;
                pass.push((*arg).to_owned());
                pass.push(v.to_owned());
            }
            "--prepare-only" => prepare_only = true,
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            name => only.push(name.to_owned()),
        }
    }
    let manifest = root.join("crates/vanillite-test/parity-worlds.toml");
    let all = read_manifest(&manifest)?;
    if let Some(n) = only.iter().find(|n| !all.iter().any(|w| &w.name == *n)) {
        return Err(format!("no world {n} in {}", manifest.display()));
    }
    let todo: Vec<&World> = all
        .iter()
        .filter(|w| only.is_empty() || only.contains(&w.name))
        .collect();

    let (classpath, agent, work_dir) = crate::parity::recorder(root)?;
    let key = golden::Key::current(root)?;
    let cache = vanillite_datagen::cache::cache_root(root).join("parity-worlds");
    let out = root.join("target/parity-worlds");
    remove_dir(&out)?;
    let scenarios = out.join("scenarios");
    std::fs::create_dir_all(&scenarios).map_err(|e| format!("{}: {e}", scenarios.display()))?;

    let mut corpus = String::from(
        "\n## Corpus\n\n| world | group | contents | licence | prepared |\n|---|---|---|---|---|\n",
    );
    // A few Vanilla servers at a time.
    let parallel = std::thread::available_parallelism()
        .map_or(1, |n| (n.get() / 3).max(1))
        .min(4);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let rows: std::sync::Mutex<Vec<(usize, String, bool)>> = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..parallel.min(todo.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(w) = todo.get(i) else { return };
                    let started = Instant::now();
                    let result = prepare(
                        w,
                        &cache.join(&w.name),
                        &key.minecraft,
                        &work_dir,
                        &classpath,
                    )
                    .and_then(|p| {
                        let base = scenario(w, &p, ticks);
                        let write = |name: &str, s: &Value| {
                            let text =
                                serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
                            let file = scenarios.join(format!("{name}.json"));
                            std::fs::write(&file, text)
                                .map_err(|e| format!("{}: {e}", file.display()))
                        };
                        write(&w.name, &base)?;
                        for &seed in &w.fuzz {
                            if let Some((name, s, log)) = fuzz_scenario(w, &p, &base, seed) {
                                write(&name, &s)?;
                                let file = out.join("fuzz").join(format!("{name}.md"));
                                std::fs::create_dir_all(out.join("fuzz"))
                                    .map_err(|e| e.to_string())?;
                                std::fs::write(&file, log)
                                    .map_err(|e| format!("{}: {e}", file.display()))?;
                            }
                        }
                        Ok(())
                    });
                    let (status, ok) = match result {
                        Ok(()) => (format!("{:.0} s", started.elapsed().as_secs_f64()), true),
                        Err(e) => {
                            println!("parity worlds: {}: {e}", w.name);
                            (
                                format!("ERROR: {}", e.lines().next().unwrap_or_default()),
                                false,
                            )
                        }
                    };
                    let row = format!(
                        "| {} | {} | {} | {} | {status} |\n",
                        w.name,
                        w.group,
                        w.contents,
                        w.licence.replace('|', "/")
                    );
                    rows.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((i, row, ok));
                }
            });
        }
    });
    let mut rows = rows
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    rows.sort_by_key(|r| r.0);
    let prepared = rows.iter().filter(|r| r.2).count();
    for (_, row, _) in &rows {
        corpus.push_str(row);
    }
    println!(
        "parity worlds: {prepared} of {} worlds prepared",
        todo.len()
    );
    std::fs::write(out.join("corpus.md"), &corpus).map_err(|e| e.to_string())?;
    if prepare_only || prepared == 0 {
        return if prepared == todo.len() {
            Ok(())
        } else {
            Err("not every world could be prepared".to_owned())
        };
    }

    let result = run(
        Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .current_dir(root)
            .args([
                "run",
                "-q",
                "--profile",
                "release-fast",
                "-p",
                "vanillite-test",
                "--bin",
                "parity_soak",
                "--",
            ])
            .arg("--java")
            .arg(java_tool("java"))
            .arg("--agent")
            .arg(&agent)
            .arg("--classpath")
            .arg(&classpath)
            .arg("--work-dir")
            .arg(&work_dir)
            .arg("--out")
            .arg(&out)
            .arg("--dir")
            .arg(&scenarios)
            .args(["--title", "Parity worlds (#244)"])
            .args(&pass),
    );
    let summary = out.join("summary.md");
    let mut text = std::fs::read_to_string(&summary).unwrap_or_default();
    text.push_str(&corpus);
    std::fs::write(&summary, text).map_err(|e| format!("{}: {e}", summary.display()))?;
    println!("parity worlds: {}", summary.display());
    result?;
    if prepared == todo.len() {
        Ok(())
    } else {
        Err("not every world could be prepared".to_owned())
    }
}

fn read_manifest(path: &Path) -> Result<Vec<World>> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let table: toml::Table = text
        .parse()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let Some(entries) = table.get("world").and_then(toml::Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut worlds = Vec::new();
    for e in entries {
        let s = |k: &str| e.get(k).and_then(toml::Value::as_str).map(str::to_owned);
        let name = s("name").ok_or("a world without name")?;
        let need = |k: &str| s(k).ok_or(format!("world {name}: {k} is missing"));
        let url = need("url")?;
        let format = match s("format") {
            Some(f) => f,
            None => url
                .rsplit('.')
                .next()
                .map(|x| x.to_ascii_lowercase())
                .filter(|x| ["litematic", "schem", "schematic", "nbt", "zip"].contains(&x.as_str()))
                .map(|x| if x == "zip" { "world".to_owned() } else { x })
                .ok_or(format!("world {name}: set format"))?,
        };
        let commands = format == "datapack"
            || e.get("commands")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false);
        let fuzz = match e.get("fuzz") {
            None if commands => FUZZ_SEEDS.to_vec(),
            None => Vec::new(),
            Some(v) => v
                .as_array()
                .ok_or(format!("world {name}: fuzz is a list of seeds"))?
                .iter()
                .map(|s| {
                    s.as_integer()
                        .and_then(|s| u64::try_from(s).ok())
                        .ok_or(format!("world {name}: fuzz seeds are numbers"))
                })
                .collect::<Result<Vec<_>>>()?,
        };
        if !fuzz.is_empty() && !commands {
            return Err(format!("world {name}: fuzz needs commands = true"));
        }
        let json = |k: &str| -> Result<Vec<Value>> {
            e.get(k)
                .and_then(toml::Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|v| serde_json::to_value(v).map_err(|e| e.to_string()))
                        .collect()
                })
                .unwrap_or(Ok(Vec::new()))
        };
        let region = match e.get("region") {
            Some(r) => {
                let v: Vec<Vec<i32>> = r
                    .clone()
                    .try_into()
                    .map_err(|e| format!("world {name}: region: {e}"))?;
                match v.as_slice() {
                    [a, b] if a.len() == 3 && b.len() == 3 => {
                        Some([[a[0], a[1], a[2]], [b[0], b[1], b[2]]])
                    }
                    _ => return Err(format!("world {name}: region is [[x, y, z], [x, y, z]]")),
                }
            }
            None => None,
        };
        worlds.push(World {
            group: need("group")?,
            sha256: need("sha256")?.to_ascii_lowercase(),
            contents: need("contents")?,
            licence: need("licence")?,
            source: s("source").unwrap_or_else(|| url.clone()),
            world_path: s("world_path"),
            seed: e.get("seed").and_then(toml::Value::as_integer).unwrap_or(0),
            region,
            ticks: e
                .get("ticks")
                .and_then(toml::Value::as_integer)
                .and_then(|t| u32::try_from(t).ok()),
            rules: e
                .get("rules")
                .and_then(toml::Value::as_table)
                .cloned()
                .unwrap_or_default(),
            difficulty: s("difficulty"),
            actions: json("actions")?,
            entities: json("entities")?,
            trigger: s("trigger").is_none_or(|t| t != "none"),
            trigger_tick: e
                .get("trigger_tick")
                .and_then(toml::Value::as_integer)
                .and_then(|t| u32::try_from(t).ok())
                .unwrap_or(20),
            snapshot_entities: e
                .get("snapshot_entities")
                .and_then(toml::Value::as_bool)
                .unwrap_or(true),
            player: match e.get("player") {
                None => None,
                Some(toml::Value::String(s)) if s == "none" => Some(None),
                Some(v) => {
                    let p: Vec<f64> = v
                        .clone()
                        .try_into()
                        .map_err(|e| format!("world {name}: player: {e}"))?;
                    match p[..] {
                        [x, y, z] => Some(Some([x, y, z])),
                        _ => return Err(format!("world {name}: player is [x, y, z] or \"none\"")),
                    }
                }
            },
            commands,
            fuzz,
            fuzz_events: e
                .get("fuzz_events")
                .and_then(toml::Value::as_integer)
                .and_then(|t| u32::try_from(t).ok())
                .unwrap_or(FUZZ_EVENTS),
            pack_path: s("pack_path"),
            format,
            url,
            name,
        });
    }
    let mut names: Vec<&str> = worlds.iter().map(|w| w.name.as_str()).collect();
    names.sort_unstable();
    if let Some(d) = names.windows(2).find(|p| p[0] == p[1]) {
        return Err(format!("world {} is twice in the manifest", d[0]));
    }
    Ok(worlds)
}

/// An upgraded world, ready for both servers.
struct Prepared {
    /// The overworld folder with `region/` and `poi/`.
    snapshot: PathBuf,
    /// The pasted box of a schematic (inclusive).
    pasted: Option<[[i32; 3]; 2]>,
    /// The levers of a schematic (absolute) with their state flipped.
    levers: Vec<(BlockPos3, String)>,
    /// The buttons of a schematic (absolute).
    buttons: Vec<BlockPos3>,
    /// A world's player (or else spawn) position: the default region is around it.
    focus: Option<BlockPos3>,
    /// The world folder (with `level.dat`) of a command world.
    level: Option<PathBuf>,
    /// What a player could start a command world's logic with (`WorldPrep scan`).
    scan: Scan,
}

/// The output of `WorldPrep scan`.
#[derive(Default)]
struct Scan {
    /// Position, kind (`impulse`, `chain`, `repeating`), `auto`, an air block next to it.
    command_blocks: Vec<(BlockPos3, String, bool, Option<BlockPos3>)>,
    buttons: Vec<BlockPos3>,
    levers: Vec<BlockPos3>,
    plates: Vec<BlockPos3>,
    signs: Vec<BlockPos3>,
    triggers: Vec<String>,
}

impl Scan {
    fn parse(text: &str) -> Scan {
        let mut scan = Scan::default();
        for line in text.lines() {
            let parts: Vec<&str> = line.split(' ').collect();
            let at = |i: usize| -> Option<BlockPos3> {
                Some([
                    parts.get(i)?.parse().ok()?,
                    parts.get(i + 1)?.parse().ok()?,
                    parts.get(i + 2)?.parse().ok()?,
                ])
            };
            match (parts[0], at(1)) {
                ("command_block", Some(p)) => scan.command_blocks.push((
                    p,
                    parts.get(4).copied().unwrap_or("impulse").to_owned(),
                    parts.get(5) == Some(&"1"),
                    at(6),
                )),
                ("button", Some(p)) => scan.buttons.push(p),
                ("lever", Some(p)) => scan.levers.push(p),
                ("plate", Some(p)) => scan.plates.push(p),
                ("sign", Some(p)) => scan.signs.push(p),
                ("trigger", _) if parts.len() == 2 => scan.triggers.push(parts[1].to_owned()),
                _ => {}
            }
        }
        scan
    }
}

type BlockPos3 = [i32; 3];

/// Bumped when the preparation changes, so cached ones are made again.
const PREPARATION: u32 = 2;

/// Runs `golden/WorldPrep.java` and returns its output.
fn world_prep(work_dir: &Path, classpath: &str, args: &[&Path]) -> Result<String> {
    let output = Command::new(java_tool("java"))
        .current_dir(work_dir)
        // A bounded heap: the JVM's default (a quarter of the memory the host reports) is more
        // than a container may have, and the system kills it as soon as others need memory.
        .arg("-Xmx3G")
        .arg("-cp")
        .arg(classpath)
        .arg("dev.vanillite.extractor.golden.WorldPrep")
        .args(args)
        .output()
        .map_err(|e| format!("java: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "WorldPrep failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `<word> x y z [rest]` lines of WorldPrep's output.
fn positions<'a>(text: &'a str, word: &str) -> Vec<(BlockPos3, &'a str)> {
    text.lines()
        .filter_map(|l| {
            let mut parts = l.splitn(5, ' ');
            if parts.next()? != word {
                return None;
            }
            let mut c = || parts.next()?.parse::<f64>().ok().map(|v| v.floor() as i32);
            let pos = [c()?, c()?, c()?];
            Some((pos, parts.next().unwrap_or("")))
        })
        .collect()
}

/// Downloads, verifies and prepares a world in `dir` (cached).
fn prepare(
    w: &World,
    dir: &Path,
    minecraft: &str,
    work_dir: &Path,
    classpath: &str,
) -> Result<Prepared> {
    let downloads = dir.join("download");
    std::fs::create_dir_all(&downloads).map_err(|e| format!("{}: {e}", downloads.display()))?;
    let ext = if w.format == "world" || w.format == "datapack" {
        "zip"
    } else {
        w.format.as_str()
    };
    let file = downloads.join(format!("{}.{ext}", w.name));
    if !file.exists() || sha256_file(&file)? != w.sha256 {
        println!("parity worlds: downloading {}", w.url);
        download(&w.url, &file)?;
        let actual = sha256_file(&file)?;
        if actual != w.sha256 {
            let _ = std::fs::remove_file(&file);
            return Err(format!(
                "SHA-256 mismatch of {}: expected {}, got {actual}",
                w.url, w.sha256
            ));
        }
    }
    let prepared = dir.join(format!(
        "prepared-{minecraft}-{}-v{PREPARATION}",
        &w.sha256[..12]
    ));
    let marker = prepared.join("prepared.json");
    if let Ok(text) = std::fs::read_to_string(&marker) {
        let mut v: Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", marker.display()))?;
        let pasted: Option<[BlockPos3; 2]> = serde_json::from_value(v["pasted"].clone()).ok();
        // Preparations from before the buttons were listed: only the schematic is read again.
        if let Some([origin, _]) = pasted
            && v.get("buttons").is_none()
        {
            let scratch = prepared.join("buttons.nbt");
            let text = world_prep(work_dir, classpath, &[&file, &scratch])?;
            let _ = std::fs::remove_file(&scratch);
            v["buttons"] = json!(buttons(&text, origin));
            std::fs::write(&marker, v.to_string())
                .map_err(|e| format!("{}: {e}", marker.display()))?;
        }
        let snapshot = PathBuf::from(v["snapshot"].as_str().unwrap_or_default());
        let (level, scan) = scan_commands(w, &prepared, &snapshot, &mut v, work_dir, classpath)?;
        std::fs::write(&marker, v.to_string()).map_err(|e| format!("{}: {e}", marker.display()))?;
        return Ok(Prepared {
            snapshot,
            pasted,
            levers: serde_json::from_value(v["levers"].clone()).unwrap_or_default(),
            buttons: serde_json::from_value(v["buttons"].clone()).unwrap_or_default(),
            focus: serde_json::from_value(v["focus"].clone()).ok(),
            level,
            scan,
        });
    }
    // Earlier preparations (other versions or files) go.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            if e.file_name().to_string_lossy().starts_with("prepared-") {
                remove_dir(&e.path())?;
            }
        }
    }
    println!(
        "parity worlds: preparing {} with Vanilla {minecraft}",
        w.name
    );
    let run_dir = prepared.join("run");
    let world = run_dir.join("world");
    std::fs::create_dir_all(&run_dir).map_err(|e| format!("{}: {e}", run_dir.display()))?;
    let mut pasted = None;
    let mut levers = Vec::new();
    let mut buttons_at = Vec::new();
    let mut focus = None;
    let mut commands = vec!["tick freeze".to_owned()];
    if w.format == "datapack" {
        // A void world around the origin; the pack comes after the preparation, so its load
        // functions first run in the scenario.
        focus = Some([0, 1, 0]);
        commands.extend(forceload([0, 0], [0, 0]));
    } else if w.format == "world" {
        unpack_world(&file, w.world_path.as_deref(), &world)?;
        let text = world_prep(
            work_dir,
            classpath,
            &[Path::new("level"), &world.join("level.dat")],
        )?;
        focus = positions(&text, "focus").first().map(|p| p.0);
    } else {
        let structure = world
            .join("generated/minecraft/structure")
            .join(format!("parity_{}.nbt", w.name));
        let text = world_prep(work_dir, classpath, &[&file, &structure])?;
        let size: Vec<i32> = text
            .lines()
            .find_map(|l| l.strip_prefix("size "))
            .ok_or("WorldPrep printed no size")?
            .split(' ')
            .filter_map(|v| v.parse().ok())
            .collect();
        let [sx, sy, sz] = size[..] else {
            return Err("WorldPrep printed a bad size".to_owned());
        };
        if sx < 1 || sy < 1 || sz < 1 || sy > 384 {
            return Err(format!("the schematic's size {sx}x{sy}x{sz} does not fit"));
        }
        let origin = [ORIGIN[0], if sy > 320 { -64 } else { ORIGIN[1] }, ORIGIN[2]];
        let max = [origin[0] + sx - 1, origin[1] + sy - 1, origin[2] + sz - 1];
        pasted = Some([origin, max]);
        levers = positions(&text, "lever")
            .into_iter()
            .map(|(p, state)| {
                (
                    [p[0] + origin[0], p[1] + origin[1], p[2] + origin[2]],
                    state.to_owned(),
                )
            })
            .collect();
        buttons_at = buttons(&text, origin);
        commands.extend(forceload(
            [origin[0] >> 4, origin[2] >> 4],
            [max[0] >> 4, max[2] >> 4],
        ));
        commands.push(format!(
            "place template minecraft:parity_{} {} {} {}",
            w.name, origin[0], origin[1], origin[2]
        ));
    }
    if let Some([min, max]) = w.region {
        commands.extend(forceload(
            [min[0] >> 4, min[2] >> 4],
            [max[0] >> 4, max[2] >> 4],
        ));
    }
    std::fs::write(run_dir.join("eula.txt"), "eula=true\n").map_err(|e| e.to_string())?;
    std::fs::write(run_dir.join("server.properties"), properties(free_port()?))
        .map_err(|e| e.to_string())?;
    vanilla_session(
        work_dir,
        &run_dir,
        w.format == "world",
        &commands,
        &prepared.join("vanilla.log"),
    )?;

    let dimension = world.join("dimensions/minecraft/overworld");
    let snapshot = if dimension.join("region").is_dir() {
        dimension
    } else {
        world.clone()
    };
    if !snapshot.join("region").is_dir() {
        return Err(format!(
            "{}: no region folder after the upgrade",
            snapshot.display()
        ));
    }
    std::fs::create_dir_all(snapshot.join("poi")).map_err(|e| e.to_string())?;
    // What the scenario runs do not read.
    for leftover in ["libraries", "versions", "logs"] {
        remove_dir(&run_dir.join(leftover))?;
    }
    if w.format == "datapack" {
        unpack_pack(
            &file,
            w.pack_path.as_deref(),
            &world.join("datapacks").join(&w.name),
        )?;
    }
    let snapshot = std::fs::canonicalize(&snapshot).map_err(|e| e.to_string())?;
    let mut v = json!({
        "snapshot": snapshot.to_string_lossy(),
        "pasted": pasted,
        "levers": levers,
        "buttons": buttons_at,
        "focus": focus,
    });
    let (level, scan) = scan_commands(w, &prepared, &snapshot, &mut v, work_dir, classpath)?;
    std::fs::write(&marker, v.to_string()).map_err(|e| format!("{}: {e}", marker.display()))?;
    Ok(Prepared {
        snapshot,
        pasted,
        levers,
        buttons: buttons_at,
        focus,
        level,
        scan,
    })
}

/// The `button x y z` lines of WorldPrep's output, absolute for a paste at `origin`.
fn buttons(text: &str, origin: BlockPos3) -> Vec<BlockPos3> {
    positions(text, "button")
        .into_iter()
        .map(|(p, _)| [p[0] + origin[0], p[1] + origin[1], p[2] + origin[2]])
        .collect()
}

/// The world folder and the scan of a command world (`WorldPrep scan`, kept in the marker
/// `v`); nothing for other worlds.
fn scan_commands(
    w: &World,
    prepared: &Path,
    snapshot: &Path,
    v: &mut Value,
    work_dir: &Path,
    classpath: &str,
) -> Result<(Option<PathBuf>, Scan)> {
    if !w.commands {
        return Ok((None, Scan::default()));
    }
    let level = std::fs::canonicalize(prepared.join("run/world")).map_err(|e| e.to_string())?;
    if v.get("scan").and_then(Value::as_str).is_none() {
        v["scan"] = json!(world_prep(
            work_dir,
            classpath,
            &[Path::new("scan"), snapshot, &level]
        )?);
    }
    let mut scan = Scan::parse(v["scan"].as_str().unwrap_or_default());
    if w.format == "world" && v.get("refreshed").is_none() {
        // Vanilla's `--forceUpgrade` leaves some entity chunks of old worlds as they were (its
        // entity loads fix them at runtime, Vanillite's do not): the observed area is loaded
        // and saved once more, so every record there is of this version.
        let focus: Option<BlockPos3> = serde_json::from_value(v["focus"].clone()).ok();
        let [min, max] = region_of(w, None, focus, &scan);
        let mut commands = vec!["tick freeze".to_owned()];
        commands.extend(forceload(
            [min[0] >> 4, min[2] >> 4],
            [max[0] >> 4, max[2] >> 4],
        ));
        let run_dir = prepared.join("run");
        std::fs::write(run_dir.join("server.properties"), properties(free_port()?))
            .map_err(|e| e.to_string())?;
        vanilla_session(
            work_dir,
            &run_dir,
            false,
            &commands,
            &prepared.join("refresh.log"),
        )?;
        for leftover in ["libraries", "versions", "logs"] {
            remove_dir(&run_dir.join(leftover))?;
        }
        v["refreshed"] = json!(true);
    }
    // The trigger objectives the data packs' functions add (they may not exist yet).
    let mut files = Vec::new();
    list_files(&level.join("datapacks"), ".mcfunction", &mut files);
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        for line in text.lines() {
            let words: Vec<&str> = line.split_whitespace().collect();
            if let Some(i) = words
                .windows(3)
                .position(|w| w == ["scoreboard", "objectives", "add"])
                && words.get(i + 4) == Some(&"trigger")
                && let Some(name) = words.get(i + 3)
                && !name.contains('$')
                && !scan.triggers.iter().any(|t| t == name)
            {
                scan.triggers.push((*name).to_owned());
            }
        }
    }
    scan.triggers.sort();
    Ok((Some(level), scan))
}

/// The files below `dir` whose names end with `suffix`, sorted.
fn list_files(dir: &Path, suffix: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            list_files(&path, suffix, out);
        } else if path.to_string_lossy().ends_with(suffix) {
            out.push(path);
        }
    }
}

/// Unpacks the data pack (the folder with `pack.mcmeta`, or `pack_path`) of a zip into `to`.
fn unpack_pack(zip: &Path, pack_path: Option<&str>, to: &Path) -> Result<()> {
    let file = std::fs::File::open(zip).map_err(|e| format!("{}: {e}", zip.display()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("{}: {e}", zip.display()))?;
    let prefix = match pack_path {
        Some(p) => format!("{}/", p.trim_end_matches('/')),
        None => {
            let mut best: Option<String> = None;
            for i in 0..archive.len() {
                let name = archive
                    .by_index(i)
                    .map_err(|e| e.to_string())?
                    .name()
                    .map_err(|e| e.to_string())?
                    .into_owned();
                if let Some(dir) = name.strip_suffix("pack.mcmeta")
                    && (dir.is_empty() || dir.ends_with('/'))
                    && best.as_ref().is_none_or(|b| dir.len() < b.len())
                {
                    best = Some(dir.to_owned());
                }
            }
            best.ok_or(format!("{}: no pack.mcmeta", zip.display()))?
        }
    };
    let prefix = if prefix == "/" { String::new() } else { prefix };
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let Some(path) = entry.enclosed_name() else {
            continue;
        };
        let Ok(rel) = path.strip_prefix(&prefix) else {
            continue;
        };
        if rel.as_os_str().is_empty() || entry.is_dir() {
            continue;
        }
        let target = to.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut out =
            std::fs::File::create(&target).map_err(|e| format!("{}: {e}", target.display()))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| format!("{}: {e}", target.display()))?;
    }
    if !to.join("pack.mcmeta").is_file() {
        return Err(format!("{}: no pack.mcmeta under {prefix}", zip.display()));
    }
    Ok(())
}

/// The region of a command world: its command blocks and 2 blocks around them, cut to the
/// [`COMMAND_REGION`] square with the most of them when they spread further.
fn command_region(scan: &Scan) -> Option<[BlockPos3; 2]> {
    let all: Vec<BlockPos3> = scan.command_blocks.iter().map(|c| c.0).collect();
    let bounds = |ps: &[BlockPos3]| -> Option<[BlockPos3; 2]> {
        let mut min = *ps.first()?;
        let mut max = min;
        for p in ps {
            for i in 0..3 {
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
            }
        }
        Some([
            [min[0] - 2, (min[1] - 2).max(-64), min[2] - 2],
            [max[0] + 2, (max[1] + 2).min(319), max[2] + 2],
        ])
    };
    let [min, max] = bounds(&all)?;
    if max[0] - min[0] < COMMAND_REGION && max[2] - min[2] < COMMAND_REGION {
        return Some([min, max]);
    }
    // The densest square: around the command block with the most others near it.
    let half = COMMAND_REGION / 2 - 2;
    let near = |c: &BlockPos3| {
        all.iter()
            .filter(|p| (p[0] - c[0]).abs() <= half && (p[2] - c[2]).abs() <= half)
            .count()
    };
    let centre = all
        .iter()
        .max_by_key(|c| (near(c), std::cmp::Reverse(**c)))?;
    let kept: Vec<BlockPos3> = all
        .iter()
        .copied()
        .filter(|p| (p[0] - centre[0]).abs() <= half && (p[2] - centre[2]).abs() <= half)
        .collect();
    bounds(&kept)
}

/// SplitMix64: the fuzzer's random, the same sequence on every machine.
struct Mix(u64);

impl Mix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// The activation fuzzer (#352): `events` activations at random ticks of a command world, from
/// `seed`, of what a player could start its logic with near the region (within
/// [`FUZZ_REACH`]): a button, lever or click sign is used (the player is teleported onto it
/// the tick before, within reach), a pressure plate gets the player, an impulse or unpowered
/// repeating command block gets a redstone block on an air block next to it for a few ticks,
/// a trigger objective is triggered by every player, or the player walks into a spot near a
/// command block. Returns the actions and one readable line per activation.
fn fuzz_actions(
    scan: &Scan,
    region: [BlockPos3; 2],
    ticks: u32,
    seed: u64,
    events: u32,
    player: bool,
) -> (Vec<Value>, Vec<String>) {
    let near = |p: &BlockPos3| {
        (0..3).all(|i| {
            let reach = if i == 1 { 16 } else { FUZZ_REACH };
            p[i] >= region[0][i] - reach && p[i] <= region[1][i] + reach
        })
    };
    let pick = |v: &[BlockPos3]| -> Vec<BlockPos3> { v.iter().copied().filter(near).collect() };
    let buttons = pick(&scan.buttons);
    let levers = pick(&scan.levers);
    let plates = pick(&scan.plates);
    let signs = pick(&scan.signs);
    let powered: Vec<(BlockPos3, BlockPos3)> = scan
        .command_blocks
        .iter()
        .filter(|c| near(&c.0) && c.1 != "chain" && !c.2)
        .filter_map(|c| c.3.map(|air| (c.0, air)))
        .collect();
    let spots: Vec<BlockPos3> = scan
        .command_blocks
        .iter()
        .filter(|c| near(&c.0))
        .filter_map(|c| c.3)
        .collect();
    // The kinds there is something for: 0 use, 1 plate, 2 power, 3 trigger, 4 walk.
    let mut kinds = Vec::new();
    if player && !(buttons.is_empty() && levers.is_empty() && signs.is_empty()) {
        kinds.push(0);
    }
    if player && !plates.is_empty() {
        kinds.push(1);
    }
    if !powered.is_empty() {
        kinds.push(2);
    }
    if player && !scan.triggers.is_empty() {
        kinds.push(3);
    }
    if player && !spots.is_empty() {
        kinds.push(4);
    }
    let mut actions = Vec::new();
    let mut log = Vec::new();
    if kinds.is_empty() {
        return (actions, log);
    }
    let mut rng = Mix(seed ^ 0x5EED_0352);
    let (first, last) = (20, (ticks * 3 / 4).max(21));
    let mut at: Vec<u32> = (0..events)
        .map(|_| first + (rng.next() % u64::from(last - first)) as u32)
        .collect();
    at.sort_unstable();
    // At least two ticks apart: a use goes to the server as a packet in its tick, after the
    // teleport of the tick before (Vanilla's recorder uses at once), and nothing else may
    // move the player in between.
    let mut kept: Vec<u32> = Vec::new();
    for t in at {
        if kept.last().is_none_or(|l| t >= l + 2) {
            kept.push(t);
        }
    }
    let at = kept;
    let tp = |tick: u32, p: [f64; 3]| {
        json!({"tick": tick, "op": "command",
               "command": format!("tp @a {} {} {}", p[0], p[1], p[2])})
    };
    let centre = |p: &BlockPos3| {
        [
            f64::from(p[0]) + 0.5,
            f64::from(p[1]),
            f64::from(p[2]) + 0.5,
        ]
    };
    for tick in at {
        match kinds[rng.below(kinds.len())] {
            0 => {
                let usable: Vec<(&str, BlockPos3)> = buttons
                    .iter()
                    .map(|p| ("button", *p))
                    .chain(levers.iter().map(|p| ("lever", *p)))
                    .chain(signs.iter().map(|p| ("sign", *p)))
                    .collect();
                let (what, p) = usable[rng.below(usable.len())];
                actions.push(tp(tick - 1, centre(&p)));
                actions.push(json!({"tick": tick, "op": "use", "entity": "player", "pos": p}));
                log.push(format!("tick {tick}: use the {what} at {p:?}"));
            }
            1 => {
                let p = plates[rng.below(plates.len())];
                actions.push(tp(tick, centre(&p)));
                log.push(format!("tick {tick}: step on the pressure plate at {p:?}"));
            }
            2 => {
                let (block, air) = powered[rng.below(powered.len())];
                let hold = 2 + rng.below(19) as u32;
                actions.push(json!({"tick": tick, "op": "place", "pos": air,
                                    "block": "minecraft:redstone_block"}));
                actions.push(json!({"tick": tick + hold, "op": "place", "pos": air,
                                    "block": "minecraft:air"}));
                log.push(format!(
                    "tick {tick}: power the command block at {block:?} from {air:?} for {hold} ticks"
                ));
            }
            3 => {
                let objective = &scan.triggers[rng.below(scan.triggers.len())];
                actions.push(json!({"tick": tick, "op": "command",
                                    "command": format!("execute as @a run trigger {objective}")}));
                log.push(format!("tick {tick}: trigger {objective}"));
            }
            _ => {
                let p = spots[rng.below(spots.len())];
                actions.push(tp(tick, centre(&p)));
                log.push(format!("tick {tick}: walk to {p:?}"));
            }
        }
    }
    actions.sort_by_key(|a| a["tick"].as_u64().unwrap_or(0));
    (actions, log)
}

/// `/forceload add` commands for the chunks `min..=max` and [`PREPARE_MARGIN`] around them,
/// in squares of at most 256 chunks.
pub(crate) fn forceload(min: [i32; 2], max: [i32; 2]) -> Vec<String> {
    let (x0, z0) = (min[0] - PREPARE_MARGIN, min[1] - PREPARE_MARGIN);
    let (x1, z1) = (max[0] + PREPARE_MARGIN, max[1] + PREPARE_MARGIN);
    let mut out = Vec::new();
    for x in (x0..=x1).step_by(16) {
        for z in (z0..=z1).step_by(16) {
            out.push(format!(
                "forceload add {} {} {} {}",
                x * 16,
                z * 16,
                (x + 15).min(x1) * 16 + 15,
                (z + 15).min(z1) * 16 + 15
            ));
        }
    }
    out
}

/// A void flat world without structures; the server only listens on localhost.
fn properties(port: u16) -> String {
    format!(
        "level-name=world\nlevel-seed=0\nonline-mode=false\nserver-ip=127.0.0.1\n\
         server-port={port}\nenable-query=false\nenable-rcon=false\nenable-status=false\n\
         spawn-protection=0\nmax-tick-time=-1\nview-distance=2\nsimulation-distance=2\n\
         generate-structures=false\nsync-chunk-writes=true\nlevel-type=minecraft\\:flat\n\
         generator-settings={{\"layers\"\\:[{{\"block\"\\:\"minecraft\\:air\",\"height\"\\:1}}],\
         \"biome\"\\:\"minecraft\\:plains\"}}\n"
    )
}

pub(crate) fn free_port() -> Result<u16> {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("no free port: {e}"))
}

/// Unpacks the world folder (the one with `level.dat`, or `world_path`) of a zip into `to`.
fn unpack_world(zip: &Path, world_path: Option<&str>, to: &Path) -> Result<()> {
    let file = std::fs::File::open(zip).map_err(|e| format!("{}: {e}", zip.display()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("{}: {e}", zip.display()))?;
    let prefix = match world_path {
        Some(p) => format!("{}/", p.trim_end_matches('/')),
        None => {
            let mut best: Option<String> = None;
            for i in 0..archive.len() {
                let name = archive
                    .by_index(i)
                    .map_err(|e| e.to_string())?
                    .name()
                    .map_err(|e| e.to_string())?
                    .into_owned();
                if let Some(dir) = name.strip_suffix("level.dat")
                    && (dir.is_empty() || dir.ends_with('/'))
                    && best.as_ref().is_none_or(|b| dir.len() < b.len())
                {
                    best = Some(dir.to_owned());
                }
            }
            best.ok_or(format!("{}: no level.dat", zip.display()))?
        }
    };
    let prefix = if prefix == "/" { String::new() } else { prefix };
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let Some(path) = entry.enclosed_name() else {
            continue;
        };
        let Ok(rel) = path.strip_prefix(&prefix) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = to.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut out =
            std::fs::File::create(&target).map_err(|e| format!("{}: {e}", target.display()))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| format!("{}: {e}", target.display()))?;
    }
    if !to.join("level.dat").is_file() {
        return Err(format!("{}: no level.dat under {prefix}", zip.display()));
    }
    Ok(())
}

/// Runs the Vanilla dedicated server in `run_dir` (libraries from `work_dir`), sends
/// `commands` once it is up (`place template` again while its area is not loaded yet), saves
/// and stops it.
fn vanilla_session(
    work_dir: &Path,
    run_dir: &Path,
    upgrade: bool,
    commands: &[String],
    log: &Path,
) -> Result<()> {
    vanilla_server(work_dir, run_dir, upgrade, log, &mut |exchange| {
        for c in commands {
            if c.starts_with("place ") {
                let mut tries = 0;
                loop {
                    let answer = exchange(
                        Some(c),
                        &[
                            "Loaded template",
                            "not loaded",
                            "Unknown",
                            "Failed",
                            "no template",
                        ],
                        // The largest schematics (p16_cpu) take minutes to place.
                        Duration::from_secs(600),
                    )?;
                    if answer.contains("Loaded template") {
                        break;
                    }
                    tries += 1;
                    if !answer.contains("not loaded") || tries > 60 {
                        return Err(format!("`{c}`: {answer}; see {}", log.display()));
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            } else if c.starts_with("forceload") {
                exchange(
                    Some(c),
                    &["force loaded", "No chunks"],
                    Duration::from_secs(60),
                )?;
            } else {
                exchange(Some(c), &[], Duration::ZERO)?;
            }
        }
        Ok(())
    })
}

/// Sends a line to the server (if any) and waits up to the time for a line of its output that
/// holds one of the words (none: no wait); returns that line.
pub(crate) type Exchange<'a> = dyn FnMut(Option<&str>, &[&str], Duration) -> Result<String> + 'a;

/// Runs the Vanilla dedicated server in `run_dir` (libraries from `work_dir`), runs `script`
/// once it is up, then saves and stops it. Its output goes to `log`.
pub(crate) fn vanilla_server(
    work_dir: &Path,
    run_dir: &Path,
    upgrade: bool,
    log: &Path,
    script: &mut dyn FnMut(&mut Exchange<'_>) -> Result<()>,
) -> Result<()> {
    let mut cmd = Command::new(java_tool("java"));
    cmd.current_dir(run_dir)
        .arg(format!("-DbundlerRepoDir={}", work_dir.display()))
        .arg("-Xmx3G")
        .arg("-jar")
        .arg(work_dir.join("server.jar"))
        .arg("--nogui");
    if upgrade {
        cmd.arg("--forceUpgrade");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("java: {e}"))?;
    let (tx, rx) = mpsc::channel::<String>();
    for stream in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stream)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let mut stdin = child.stdin.take().ok_or("no server stdin")?;
    let mut log_file = std::fs::File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
    let deadline = Instant::now() + Duration::from_secs(30 * 60);
    let mut wait_for = |what: &[&str], limit: Duration| -> Result<String> {
        let until = (Instant::now() + limit).min(deadline);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(line) => {
                    let _ = writeln!(log_file, "{line}");
                    if what.iter().any(|w| line.contains(*w)) {
                        return Ok(line);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(format!("the Vanilla server did not say {what:?} in time"));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "the Vanilla server ended before {what:?}; see {}",
                        log.display()
                    ));
                }
            }
        }
    };
    let result = (|| -> Result<()> {
        wait_for(&["Done ("], Duration::from_secs(25 * 60))?;
        let send = |stdin: &mut std::process::ChildStdin, line: &str| -> Result<()> {
            writeln!(stdin, "{line}").map_err(|e| format!("server stdin: {e}"))
        };
        script(&mut |line, what, limit| {
            if let Some(line) = line {
                send(&mut stdin, line)?;
            }
            if what.is_empty() {
                return Ok(String::new());
            }
            wait_for(what, limit)
        })?;
        let mut send = |line: &str| send(&mut stdin, line);
        send("save-all flush")?;
        wait_for(&["Saved the game"], Duration::from_secs(600))?;
        send("stop")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| format!("java: {e}"))?;
    // The rest of the log.
    while let Ok(line) = rx.try_recv() {
        let _ = writeln!(log_file, "{line}");
    }
    result?;
    if !status.success() {
        return Err(format!(
            "the Vanilla server failed ({status}); see {}",
            log.display()
        ));
    }
    Ok(())
}

/// The observed region: the manifest's, a schematic's box and [`REGION_MARGIN`] around it, a
/// command world's command blocks ([`command_region`]), or the box around the focus.
fn region_of(
    w: &World,
    pasted: Option<[BlockPos3; 2]>,
    focus: Option<BlockPos3>,
    scan: &Scan,
) -> [BlockPos3; 2] {
    match (w.region, pasted) {
        (Some(r), _) => r,
        (None, Some([min, max])) => [
            [
                min[0] - REGION_MARGIN,
                (min[1] - REGION_MARGIN).max(-64),
                min[2] - REGION_MARGIN,
            ],
            [
                max[0] + REGION_MARGIN,
                (max[1] + REGION_MARGIN).min(319),
                max[2] + REGION_MARGIN,
            ],
        ],
        (None, None) => match command_region(scan) {
            Some(r) if w.commands => r,
            _ => {
                let f = focus.unwrap_or([0, 64, 0]);
                [
                    [f[0] - 24, (f[1] - 8).max(-64), f[2] - 24],
                    [f[0] + 24, (f[1] + 16).min(319), f[2] + 24],
                ]
            }
        },
    }
}

/// The fuzz run `seed` of a command world's scenario `base` (#352): its name
/// (`<world>_fuzz<seed>`), the scenario with the activations instead of the world's actions
/// (the player's effects stay), and the activation sequence for people (`fuzz/<name>.md`, with
/// how to replay it). `None` when there is nothing to activate.
fn fuzz_scenario(
    w: &World,
    p: &Prepared,
    base: &Value,
    seed: u64,
) -> Option<(String, Value, String)> {
    let region: [BlockPos3; 2] = serde_json::from_value(base["region"].clone()).ok()?;
    let ticks = u32::try_from(base["ticks"].as_u64()?).ok()?;
    let player = base["entities"]
        .as_array()
        .is_some_and(|e| e.iter().any(|e| e["name"] == "player"));
    let (actions, log) = fuzz_actions(&p.scan, region, ticks, seed, w.fuzz_events, player);
    if actions.is_empty() {
        return None;
    }
    let name = format!("{}_fuzz{seed}", w.name);
    let mut s = base.clone();
    // The world's own actions (the player's effects, start commands) stay.
    let mut all: Vec<Value> = base["actions"].as_array().cloned().unwrap_or_default();
    all.extend(actions);
    all.sort_by_key(|a| a["tick"].as_u64().unwrap_or(0));
    s["actions"] = Value::Array(all);
    s["description"] = json!(format!(
        "{} (activation fuzzer, seed {seed}: {} activations)",
        base["description"].as_str().unwrap_or_default(),
        log.len()
    ));
    let text = format!(
        "# {name}\n\nActivation fuzzer (#352) of `{}`, seed {seed}; replay with `cargo xtask \
         parity worlds {}` (the sequence is the same on every run).\n\n{}\n",
        w.name,
        w.name,
        log.iter().map(|l| format!("- {l}\n")).collect::<String>()
    );
    Some((name, s, text))
}

/// The soak scenario of a prepared world. Schematic positions in actions and entities are
/// relative to the pasted corner.
fn scenario(w: &World, p: &Prepared, ticks: Option<u32>) -> Value {
    let region = region_of(w, p.pasted, p.focus, &p.scan);
    let origin = p.pasted.map_or([0, 0, 0], |b| b[0]);
    let shift = |v: &Value| -> Value {
        let mut v = v.clone();
        if p.pasted.is_some() {
            for k in ["pos", "from", "to"] {
                if let Some(a) = v.get_mut(k).and_then(Value::as_array_mut) {
                    for (c, o) in a.iter_mut().zip(origin) {
                        if let Some(i) = c.as_i64() {
                            *c = json!(i + i64::from(o));
                        } else if let Some(f) = c.as_f64() {
                            *c = json!(f + f64::from(o));
                        }
                    }
                }
            }
        }
        v
    };
    // A real server's random ticks. Natural spawning stays off unless a world turns it on: the
    // scenario world without dimensions has no custom spawners (phantoms, cats, patrols).
    let mut rules: serde_json::Map<String, Value> = [("random_tick_speed", "3")]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), json!(v)))
        .collect();
    rules.extend(w.rules.iter().map(|(k, v)| {
        let text = match v {
            toml::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        (k.clone(), Value::String(text))
    }));
    let mut s = json!({
        "description": format!("{} ({}, parity world corpus #244: {})", w.contents, w.group, w.source),
        "tier": "bulk",
        "world": {
            "seed": w.seed,
            "snapshot": p.snapshot.to_string_lossy(),
            "entities": w.snapshot_entities,
        },
        "rules": rules,
        "region": region,
        "ticks": ticks.or(w.ticks).unwrap_or(TICKS),
        "block_entities": true,
    });
    if let Some(level) = &p.level {
        // A command or data pack world (#352): the server with all dimensions, the world's data
        // packs and command saved data, frames with the scoreboard and the command storage.
        s["dimensions"] = json!(true);
        s["scores"] = json!(true);
        s["world"]["level"] = json!(level.to_string_lossy());
    }
    // The scripted player (survival; the server moves it like Vanilla's mock player): by default
    // at a world's saved player position, or on a barrier block next to a schematic's minimum
    // corner, out of the observed region but in its forced chunks.
    let mut platform = None;
    let player = match w.player {
        Some(Some(at)) => Some(shift(&json!({"pos": at}))["pos"].clone()),
        Some(None) => None,
        None => Some(match (p.pasted, p.focus) {
            (Some([min, _]), _) => {
                let at = [
                    min[0] - REGION_MARGIN - 2,
                    min[1],
                    min[2] - REGION_MARGIN - 2,
                ];
                platform = Some(at);
                json!([
                    f64::from(at[0]) + 0.5,
                    f64::from(at[1] + 1),
                    f64::from(at[2]) + 0.5
                ])
            }
            (None, f) => {
                let f = f.unwrap_or([0, 64, 0]);
                json!([
                    f64::from(f[0]) + 0.5,
                    f64::from(f[1]),
                    f64::from(f[2]) + 0.5
                ])
            }
        }),
    };
    if let Some(at) = platform {
        s["setup"] = json!([{"op": "set", "pos": at, "block": "minecraft:barrier"}]);
    }
    if w.format == "datapack" && player.is_some() {
        // A data pack's void world: the player stands on stone at the origin.
        s["setup"] = json!([{"op": "fill", "from": [-2, 0, -2], "to": [2, 0, 2],
                             "block": "minecraft:stone"}]);
    }
    let mut entities: Vec<Value> = w.entities.iter().map(shift).collect();
    let has_player = entities.iter().any(|e| e["type"] == "minecraft:player");
    let player_name = entities
        .iter()
        .find(|e| e["type"] == "minecraft:player")
        .and_then(|e| e["name"].as_str())
        .map_or_else(|| "player".to_owned(), str::to_owned);
    let scripted = player.is_some() && !has_player;
    if let (Some(pos), false) = (player, has_player) {
        entities.insert(
            0,
            json!({"name": "player", "type": "minecraft:player", "pos": pos}),
        );
    }
    let has_player = entities.iter().any(|e| e["type"] == "minecraft:player");
    if !w.actions.is_empty() {
        s["actions"] = Value::Array(w.actions.iter().map(shift).collect());
    } else if w.trigger {
        // The default trigger: every lever flips (`place`, with updates), the player presses
        // every button.
        let mut actions: Vec<Value> = p
            .levers
            .iter()
            .map(|(pos, state)| {
                json!({"tick": w.trigger_tick, "op": "place", "pos": pos, "block": state})
            })
            .collect();
        if has_player {
            actions.extend(p.buttons.iter().map(|pos| {
                json!({"tick": w.trigger_tick, "op": "use", "entity": player_name, "pos": pos})
            }));
        }
        if !actions.is_empty() {
            s["actions"] = Value::Array(actions);
        }
    }
    if scripted {
        // The scripted player survives what the machine does to it (a dead player would leave
        // the recorder's mock connection): resistance V and fire resistance from the start.
        let duration = s["ticks"].as_u64().unwrap_or(u64::from(TICKS)) + 100;
        let mut actions: Vec<Value> = ["minecraft:resistance", "minecraft:fire_resistance"]
            .into_iter()
            .map(|effect| {
                if p.level.is_some() {
                    // The server harness of command worlds gives effects by command.
                    json!({"tick": 1, "op": "command",
                           "command": format!("effect give @a {effect} infinite 4 true")})
                } else {
                    json!({"tick": 1, "op": "effect", "entity": "player", "effect": effect,
                           "duration": duration, "amplifier": 4})
                }
            })
            .collect();
        if let Some(Value::Array(rest)) = s.get_mut("actions").map(Value::take) {
            actions.extend(rest);
        }
        s["actions"] = Value::Array(actions);
    }
    if !entities.is_empty() {
        s["entities"] = Value::Array(entities);
    }
    if let Some(d) = &w.difficulty {
        s["difficulty"] = json!(d);
    }
    s
}
