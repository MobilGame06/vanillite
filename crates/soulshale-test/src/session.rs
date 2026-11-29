//! Session recordings of a server (`debug.session-recording`, #152) as parity scenarios.
//!
//! A recording (format in `vanillite-server/src/session_recording.rs`) becomes a scenario on
//! its world snapshot (`world.snapshot`): every recorded player is a client player that joins
//! at its tick with its recorded state and sends its recorded packets; a player that left
//! stays where it was and sends nothing more; a recorded command runs as the server
//! (`execute as <player> at <player> run <command>`) before its tick. The observed region is the box around the
//! players' ways (their positions and moves) with the reach of a player around it. Ticks
//! count from 1 at the snapshot (recording tick + 1); the scenario ends
//! [`TAIL`] ticks after the last packet, or after `max_ticks`. A session whose players go so
//! far that the region would exceed [`LARGE_REGION`] blocks is cut before that tick (a replay
//! that observes more is too slow and too big for the recorder).
//!
//! Bedrock players (#434, [`bedrock_players`]) are left out like the other players of a
//! scenario with `only`: their inputs come from the Bedrock frontend, not from a Java client,
//! so Vanilla cannot judge them. The scenario lists them in `bedrock_players`; one without
//! Java players is no scenario ([`ONLY_BEDROCK`]).
//!
//! Segments (#392): a recording with checkpoints (`checkpoints/<tick>/`, written by the server
//! every few minutes) splits into segments, each from one checkpoint to the next, that replay
//! independently ([`Start`], [`segment`]): the segment's world is the session's snapshot with
//! the checkpoint's chunks over it, its players start in their checkpointed state. A resync
//! after a divergence starts the rest of a segment the same way from Vanilla's state at the
//! divergent tick (`"checkpoint"` of the Vanilla recorder).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// Ticks a replay runs on after the last packet.
pub const TAIL: u32 = 20;
/// Blocks around the players' ways that the region observes horizontally (reach and more).
const MARGIN_XZ: i32 = 6;
/// Blocks below and above the players' feet that the region observes.
const MARGIN_DOWN: i32 = 4;
const MARGIN_UP: i32 = 6;
/// Overworld build limits.
const MIN_Y: i32 = -64;
const MAX_Y: i32 = 319;
/// The largest region a replay observes (blocks per frame); a session is cut before its players
/// leave it.
pub const LARGE_REGION: i64 = 1_000_000;

/// Packets whose body starts with the position of the player or its vehicle (three doubles).
const MOVES: &[&str] = &["move_player_pos", "move_player_pos_rot", "move_vehicle"];

/// The start of the error of a recording whose players are all Bedrock players.
pub const ONLY_BEDROCK: &str = "only Bedrock players";

/// The anonymous ids of the Java players that joined in the recording in `dir` (not the
/// Bedrock players, #434).
pub fn players(dir: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join("packets.jsonl")).unwrap_or_default();
    let bedrock = vanillite_server::bedrock_players(&text);
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().filter(|l| l.contains("\"join\"")) {
        if let Ok(entry) = serde_json::from_str::<Value>(line)
            && let Some(name) = entry["join"].as_str()
            && !out.iter().any(|n| n == name)
            && !bedrock.iter().any(|n| n == name)
        {
            out.push(name.to_owned());
        }
    }
    out
}

/// The anonymous ids of the Bedrock players of the recording in `dir` (#434): marked so in
/// their join, or recognised by their moves in a recording from before the mark.
pub fn bedrock_players(dir: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join("packets.jsonl")).unwrap_or_default();
    vanillite_server::bedrock_players(&text)
}

/// Whether the scenario of a session was cut ([`LARGE_REGION`]).
pub fn is_cut(scenario: &Value) -> bool {
    scenario["description"]
        .as_str()
        .is_some_and(|d| d.contains(", cut before tick"))
}

/// The marks of the recording in `dir` (`/vanillite session mark`, #374): recording tick and
/// note.
pub fn marks(dir: &Path) -> Vec<(u64, String)> {
    let meta: Value = std::fs::read_to_string(dir.join("meta.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    meta["marks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let note = m["note"].as_str().unwrap_or("").to_owned();
            m["tick"].as_u64().map(|t| (t, note))
        })
        .collect()
}

/// Where a replay of a recording starts.
#[derive(Clone, Debug)]
pub struct Start {
    /// The recording tick whose packets come first (0: the session's start).
    pub tick: u64,
    /// The world snapshot it starts on (Anvil `region/`, `entities/`, `poi/`).
    pub world: PathBuf,
    /// The checkpoint's `state.json` (players, time, weather); `None` at the session's start.
    pub state: Option<Value>,
}

impl Start {
    /// The start of the session in `dir`.
    pub fn session(dir: &Path) -> Start {
        Start {
            tick: 0,
            world: dir.join("world"),
            state: None,
        }
    }

    /// The start from the checkpoint folder `checkpoint` (`world/`, `state.json`) at recording
    /// tick `tick`.
    pub fn checkpoint(tick: u64, checkpoint: &Path) -> Result<Start, String> {
        let path = checkpoint.join("state.json");
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let state = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Start {
            tick,
            world: checkpoint.join("world"),
            state: Some(state),
        })
    }
}

/// The recording ticks of the complete checkpoints of the recording in `dir`, in order.
pub fn checkpoints(dir: &Path) -> Vec<u64> {
    let mut out: Vec<u64> = std::fs::read_dir(dir.join("checkpoints"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.path().join("state.json").is_file())
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    out.sort_unstable();
    out
}

/// The recording ticks of a recording: from `meta.json`, else the last entry's.
pub fn ticks(dir: &Path) -> u64 {
    let meta: Value = std::fs::read_to_string(dir.join("meta.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    if let Some(t) = meta["ticks"].as_u64() {
        return t;
    }
    let text = std::fs::read_to_string(dir.join("packets.jsonl")).unwrap_or_default();
    text.lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Value>(l).ok()?["tick"].as_u64())
        .map_or(0, |t| t + 1)
}

/// The start of the segment from the checkpoint at recording tick `tick` of the recording in
/// `dir`: its world (the session's snapshot with the checkpoint's chunks over it) is written to
/// `world`.
pub fn segment(dir: &Path, tick: u64, world: &Path) -> Result<Start, String> {
    let checkpoint = dir.join("checkpoints").join(tick.to_string());
    let mut start = Start::checkpoint(tick, &checkpoint)?;
    merge_world(&dir.join("world"), &start.world, world)?;
    start.world = world.to_path_buf();
    Ok(start)
}

/// Writes the Anvil world `base` with the chunks of `over` over it to `to` (on the same file
/// system, the unchanged files of `base` as hard links).
fn merge_world(base: &Path, over: &Path, to: &Path) -> Result<(), String> {
    use vanillite_storage::region::RegionFile;
    let err = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let _ = std::fs::remove_dir_all(to);
    for folder in ["region", "entities", "poi"] {
        let target = to.join(folder);
        std::fs::create_dir_all(&target).map_err(|e| err(&target, e))?;
        // Linked, as both sides only read a snapshot (a session's world is large); the files
        // the checkpoint changes are copies.
        for entry in std::fs::read_dir(base.join(folder))
            .into_iter()
            .flatten()
            .flatten()
        {
            if entry.file_type().is_ok_and(|t| t.is_file()) {
                let dest = target.join(entry.file_name());
                let changed = over.join(folder).join(entry.file_name()).is_file();
                if changed || std::fs::hard_link(entry.path(), &dest).is_err() {
                    std::fs::copy(entry.path(), &dest).map_err(|e| err(&dest, e))?;
                }
            }
        }
        for entry in std::fs::read_dir(over.join(folder))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((rx, rz)) = name
                .strip_prefix("r.")
                .and_then(|n| n.strip_suffix(".mca"))
                .and_then(|n| n.split_once('.'))
                .and_then(|(x, z)| Some((x.parse::<i32>().ok()?, z.parse::<i32>().ok()?)))
            else {
                continue;
            };
            let source = RegionFile::open(&entry.path(), false)
                .map_err(|e| err(&entry.path(), e))?
                .ok_or_else(|| format!("{}: no region file", entry.path().display()))?;
            let dest = target.join(&name);
            let mut file = RegionFile::open(&dest, true)
                .map_err(|e| err(&dest, e))?
                .ok_or_else(|| format!("{}: cannot create", dest.display()))?;
            for i in 0..32 * 32 {
                let pos = vanillite_base::ChunkPos::new(rx * 32 + i % 32, rz * 32 + i / 32);
                if let Some(record) = source.read_record(pos).map_err(|e| err(&entry.path(), e))? {
                    file.write_record(pos, &record).map_err(|e| err(&dest, e))?;
                }
            }
            file.sync().map_err(|e| err(&dest, e))?;
        }
    }
    Ok(())
}

/// The scenario of the recording in `dir`, at most `max_ticks` long (but at least to [`TAIL`]
/// ticks after its last mark); with `only`, of that
/// player alone (players far apart need regions of their own; what targets another player
/// targets `none`).
pub fn scenario(dir: &Path, max_ticks: Option<u32>, only: Option<&str>) -> Result<Value, String> {
    scenario_from(dir, &Start::session(dir), None, max_ticks, only)
}

/// The scenario of the recording in `dir` from `start` up to the recording tick `end`
/// (exclusive; it then runs to that tick even without packets), else like [`scenario`].
/// Scenario tick `t` plays the packets of recording tick `start.tick + t - 1`.
pub fn scenario_from(
    dir: &Path,
    start: &Start,
    end: Option<u64>,
    max_ticks: Option<u32>,
    only: Option<&str>,
) -> Result<Value, String> {
    let read = |name: &str| {
        std::fs::read_to_string(dir.join(name)).map_err(|e| format!("{}: {e}", dir.display()))
    };
    let packets = read("packets.jsonl")?;
    let bedrock = vanillite_server::bedrock_players(&packets);
    let left_out =
        |player: &str| only.is_some_and(|o| o != player) || bedrock.iter().any(|b| b == player);
    let meta: Value = serde_json::from_str(&read("meta.json")?)
        .map_err(|e| format!("{}/meta.json: {e}", dir.display()))?;
    let state = start.state.as_ref().unwrap_or(&Value::Null);
    let last_mark = marks(dir)
        .iter()
        .map(|m| m.0)
        .filter(|&t| t >= start.tick && end.is_none_or(|e| t < e))
        .map(|t| t - start.tick)
        .max();
    let max_ticks = max_ticks.map(|m| {
        last_mark.map_or(m, |t| {
            m.max(
                u32::try_from(t)
                    .unwrap_or(u32::MAX)
                    .saturating_add(1 + TAIL),
            )
        })
    });
    let world = std::fs::canonicalize(&start.world)
        .map_err(|e| format!("{}: {e}", start.world.display()))?;
    let mut entities = Vec::new();
    let mut actions = Vec::new();
    let mut last = 0u32;
    let (mut min, mut max) = ([i32::MAX; 3], [i32::MIN; 3]);
    // Takes `p` into the region; false (and the region unchanged) when it would get too large.
    let mut include = |p: [f64; 3]| {
        if !p.iter().all(|c| c.is_finite() && c.abs() < 3.0e7) {
            return true;
        }
        let (mut lo, mut hi) = (min, max);
        for i in 0..3 {
            let c = p[i].floor() as i32;
            lo[i] = lo[i].min(c);
            hi[i] = hi[i].max(c);
        }
        if volume(lo, hi) > LARGE_REGION {
            return false;
        }
        (min, max) = (lo, hi);
        true
    };
    // The tick before which the session is cut.
    let mut cut = None;
    // The players of a checkpoint are there from the start.
    for player in state["players"].as_array().into_iter().flatten() {
        let Some(name) = player["name"].as_str() else {
            continue;
        };
        if left_out(name) {
            continue;
        }
        let pos = vec3(&player["pos"]).ok_or_else(|| format!("bad checkpoint player {player}"))?;
        include(pos);
        entities.push(json!({
            "name": name,
            "type": "minecraft:player",
            "client": true,
            "pos": player["pos"],
            "rot": player["rot"],
            "game_mode": player["game_mode"],
            "food": player["food"],
            "inventory": player["inventory"],
        }));
    }
    for (n, line) in packets.lines().enumerate() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            // The last line of a session that is still running may be incomplete.
            continue;
        };
        let bad = || format!("packets.jsonl line {}: {line}", n + 1);
        let recorded = entry["tick"].as_u64().ok_or_else(bad)?;
        if recorded < start.tick {
            continue;
        }
        if end.is_some_and(|e| recorded >= e) {
            break;
        }
        let tick = u32::try_from(recorded - start.tick + 1).map_err(|_| bad())?;
        if max_ticks.is_some_and(|m| tick > m) {
            break;
        }
        if let Some(name) = entry["join"].as_str() {
            if left_out(name) {
                continue;
            }
            let pos = vec3(&entry["pos"]).ok_or_else(bad)?;
            if !include(pos) {
                cut = Some(tick);
                break;
            }
            let mut spec = json!({
                "name": name,
                "type": "minecraft:player",
                "client": true,
                "pos": entry["pos"],
                "rot": entry["rot"],
                "game_mode": entry["game_mode"],
                "food": entry["food"],
                "inventory": entry["inventory"],
            });
            if tick > 1 {
                spec["join"] = json!(tick);
            }
            entities.push(spec);
        } else if entry["player"].as_str().is_some_and(left_out) {
            continue;
        } else if let (Some(player), Some(command)) =
            (entry["player"].as_str(), entry["command"].as_str())
        {
            actions.push(json!({
                "tick": tick,
                "op": "command",
                "command": format!("execute as {player} at {player} run {command}"),
            }));
            last = last.max(tick);
        } else if let Some(player) = entry["player"].as_str() {
            let packet = entry["packet"].as_str().ok_or_else(bad)?;
            let data = entry["data"].as_str().ok_or_else(bad)?;
            if MOVES.contains(&packet)
                && let Some(p) = leading_position(data)
                && !include(p)
            {
                cut = Some(tick);
                break;
            }
            let mut action = json!({
                "tick": tick,
                "op": "packet",
                "entity": player,
                "packet": packet,
                "data": data,
            });
            if let Some(t) = entry["target"].as_str() {
                let t = if t.starts_with('p') && left_out(t) {
                    "none"
                } else {
                    t
                };
                action["target"] = json!(t);
            }
            actions.push(action);
            last = last.max(tick);
        }
    }
    if entities.is_empty() {
        if !bedrock.is_empty() && only.is_none_or(|o| bedrock.iter().any(|b| b == o)) {
            return Err(format!(
                "{ONLY_BEDROCK} ({}): not compared with Java Vanilla",
                bedrock.join(", ")
            ));
        }
        return Err(format!("{}: no player joined", dir.display()));
    }
    let mut ticks = match end {
        Some(e) => u32::try_from(e.saturating_sub(start.tick)).unwrap_or(u32::MAX),
        None => last.saturating_add(TAIL),
    }
    .min(max_ticks.unwrap_or(u32::MAX))
    .max(1);
    if let Some(cut) = cut {
        actions.retain(|a| a["tick"].as_u64().is_some_and(|t| t < u64::from(cut)));
        ticks = ticks.min(cut.saturating_sub(1)).max(1);
    }
    let region = json!([
        [
            min[0] - MARGIN_XZ,
            (min[1] - MARGIN_DOWN).clamp(MIN_Y, MAX_Y),
            min[2] - MARGIN_XZ
        ],
        [
            max[0] + MARGIN_XZ,
            (max[1] + MARGIN_UP).clamp(MIN_Y, MAX_Y),
            max[2] + MARGIN_XZ
        ],
    ]);
    let file_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("session");
    let mut name = match only {
        Some(p) => format!("{file_name}, player {p} alone"),
        None => file_name.to_owned(),
    };
    if start.tick > 0 {
        let what = if state["scenario_tick"].is_u64() {
            "Vanilla's state (resync)"
        } else {
            "its checkpoint"
        };
        name = format!("{name} from recording tick {} on {what}", start.tick);
    }
    let mut description = match cut {
        Some(t) => format!(
            "Session replay of the recording {name} (#152), cut before tick {t}: the players \
             went farther than the region holds."
        ),
        None => format!("Session replay of the recording {name} (#152)."),
    };
    if !bedrock.is_empty() {
        let _ = write!(
            description,
            " Bedrock players left out (not Java clients, #434): {}.",
            bedrock.join(", ")
        );
    }
    Ok(json!({
        "description": description,
        "world": {
            "seed": meta["seed"].as_i64().unwrap_or(0),
            "snapshot": world.to_string_lossy(),
        },
        // The day count matters for the moon phase only (8 days).
        "time": state["day_time"]
            .as_i64()
            .or_else(|| meta["day_time"].as_i64())
            .unwrap_or(0)
            .rem_euclid(24_000 * 8),
        "weather": state["weather"]
            .as_str()
            .or_else(|| meta["weather"].as_str())
            .unwrap_or("clear"),
        "difficulty": state["difficulty"]
            .as_str()
            .or_else(|| meta["difficulty"].as_str())
            .unwrap_or("normal"),
        "region": region,
        "ticks": ticks,
        "client_tick_end": false,
        "entities": entities,
        "actions": actions,
        "bedrock_players": bedrock,
    }))
}

/// The number of blocks of the region around the players' ways `min`..`max`.
fn volume(min: [i32; 3], max: [i32; 3]) -> i64 {
    let y0 = (min[1] - MARGIN_DOWN).clamp(MIN_Y, MAX_Y);
    let y1 = (max[1] + MARGIN_UP).clamp(MIN_Y, MAX_Y);
    let xz = |i: usize| i64::from(max[i] - min[i]) + 1 + 2 * i64::from(MARGIN_XZ);
    xz(0) * (i64::from(y1 - y0) + 1) * xz(2)
}

/// The number of blocks of a scenario's region.
pub fn region_volume(scenario: &Value) -> i64 {
    let c = |i: usize, j: usize| scenario["region"][i][j].as_i64().unwrap_or(0);
    (0..3).map(|j| c(1, j) - c(0, j) + 1).product()
}

fn vec3(v: &Value) -> Option<[f64; 3]> {
    Some([v[0].as_f64()?, v[1].as_f64()?, v[2].as_f64()?])
}

/// The three big-endian doubles a move packet's body starts with.
fn leading_position(hex: &str) -> Option<[f64; 3]> {
    let byte = |i: usize| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok();
    let mut out = [0.0; 3];
    for (k, c) in out.iter_mut().enumerate() {
        let mut bytes = [0u8; 8];
        for (j, b) in bytes.iter_mut().enumerate() {
            *b = byte(k * 8 + j)?;
        }
        *c = f64::from_be_bytes(bytes);
    }
    Some(out)
}
