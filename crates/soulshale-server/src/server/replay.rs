//! The replay viewer (`debug.replay-library`, `/vanillite replay`): plays a session
//! recording (`session_recording.rs`) again in a world of its own, so people can watch it.
//!
//! `load` copies the recording's world snapshot into the extra world `replay` (with the
//! recorded seed, so chunks outside the snapshot generate as on the recorded server) and
//! freezes the server's ticks; `play` lets them run. Every server tick then plays one recorded
//! tick the way `cargo xtask parity replay` does (`vanillite-test/src/session.rs`): the recorded players
//! join as in-process players (`p0`, `p1`, ... with default skins) at their tick with their
//! recorded state, accept the server's teleports and send their recorded packets, and their
//! commands run as `execute as <player> at <player> run ...`. The server computes everything
//! else itself (the `vanilla` profile of the viewer server), and what viewers see is what it
//! computed. A player that left the recording leaves the server.
//!
//! `pause` and `speed` are the server's `tick freeze` and `tick rate`; `seek` forward sprints
//! (`tick sprint`), back it loads the recording again and sprints from its start, then pauses.
//! The library holds one folder per recording (`<port>-<start>/` with `world/`, `meta.json`,
//! `packets.jsonl` and, optionally (from a tool that checked the recording against Vanilla), `info.json`: `source`, `start`, `players`,
//! `ticks`, `packets`, `verdict`, `divergence_tick`, `marked`).
//!
//! Bedrock players (`bedrock_players` of `meta.json`, or recognised by
//! [`crate::session_recording::bedrock_players`]) replay their recorded packets like the
//! others, but are shown as Bedrock players: a comparison with Java Vanilla leaves them out.
//!
//! Viewers watch in creative mode and cannot change anything (`replay_guard.rs`).
//! Their hotbar holds the control items (play/pause, slower, faster, back, forward, the
//! divergence, follow a player, the recordings, info), which the viewer sets again every
//! second with the state in their names and lore; the recordings menu lists the library with
//! a filter by source server and for divergent recordings.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use vanillite_protocol::text::{ClickEvent, Color, Component, HoverEvent, NamedColor};

use super::Server;
use crate::player_list::PlayerEntry;
use crate::replay_guard::{Action, Screen};
use crate::world::WorldId;
use vanillite_game::item::ItemStack;

/// The folder (in the server folder) and name of the replay world.
const WORLD: &str = "replay";
const DIMENSION: &str = "minecraft:replay";
/// Recorded ticks the replay runs on after the last entry (`session::TAIL`).
const TAIL: u64 = 20;
/// The eye height of a standing player.
const EYE: f64 = 1.62;
/// Ticks `seek divergence` stops before the first divergence a check found (`info.json`).
const BEFORE_DIVERGENCE: u64 = 100;
/// Recordings `list` shows.
const LISTED: usize = 20;

/// The viewer of one server.
#[derive(Default)]
pub(crate) struct Viewer {
    state: State,
    /// What each viewer sees of the viewer, by UUID.
    viewers: HashMap<u128, ViewerUi>,
    /// The positions of the viewers in the replay world while it loads again (seek back).
    keep: Vec<(String, [f64; 3])>,
    /// A seek of the hotbar while playing: it plays on where it stops.
    resume: bool,
    /// The hotbars are set again next tick.
    dirty: bool,
}

/// One viewer's settings of the menus and the hotbar.
#[derive(Default)]
struct ViewerUi {
    /// The recordings page (from 1).
    page: usize,
    /// The source server the recordings menu shows (`None`: all).
    source: Option<String>,
    /// The recordings menu shows only recordings a check found divergent.
    divergent: bool,
    /// The recorded player the viewer follows.
    follow: Option<String>,
    /// The server tick of its last control click (one right click comes as two packets).
    last_use: u64,
    /// It may control the replay (the permission of `/vanillite replay`); others only watch,
    /// follow and read the info.
    control: bool,
}

// The control items of the hotbar, by slot.
const PLAY: &str = "minecraft:lime_dye";
const PAUSE: &str = "minecraft:orange_dye";
const SLOWER: &str = "minecraft:feather";
const FASTER: &str = "minecraft:sugar";
const BACK: &str = "minecraft:arrow";
const FORWARD: &str = "minecraft:spectral_arrow";
const DIVERGENCE: &str = "minecraft:nether_star";
const FOLLOW: &str = "minecraft:compass";
const LIBRARY_ITEM: &str = "minecraft:book";
const INFO: &str = "minecraft:clock";
const CONTROLS: [&str; 10] = [
    PLAY,
    PAUSE,
    SLOWER,
    FASTER,
    BACK,
    FORWARD,
    DIVERGENCE,
    FOLLOW,
    LIBRARY_ITEM,
    INFO,
];
/// The speeds of slower and faster.
const SPEEDS: [f32; 9] = [0.1, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0];
/// Ticks of a seek with the hotbar, and with sneaking.
const STEP: u64 = 200;
const SNEAK_STEP: u64 = 1200;
/// Recordings on a page of the recordings menu (five rows; the sixth holds the buttons).
const PAGE_SLOTS: usize = 45;
const PREV_SLOT: usize = 45;
const SOURCE_SLOT: usize = 47;
const DIVERGENT_SLOT: usize = 48;
const PAGE_SLOT: usize = 49;
const STOP_SLOT: usize = 51;
const NEXT_SLOT: usize = 53;
const LOAD_SLOT: usize = 11;
const LOAD_DIVERGENCE_SLOT: usize = 15;
const BACK_SLOT: usize = 22;
const UNFOLLOW_SLOT: usize = 26;

/// Whether `item` (an item id) is one of the viewer's control items.
pub(crate) fn is_control_item(item: &str) -> bool {
    let bare = |s: &str| s.strip_prefix("minecraft:").unwrap_or(s).to_owned();
    CONTROLS.iter().any(|c| bare(c) == bare(item))
}

/// An item of the viewer's hotbar or menus: `name` and `lore` as shown (not italic).
fn item(id: &str, count: i32, name: Component, lore: Vec<Component>, glint: bool) -> ItemStack {
    use vanillite_nbt::{Compound, List, Tag};
    let mut components = Compound::new();
    components.insert("minecraft:custom_name", name.italic(false).to_nbt());
    if !lore.is_empty() {
        let lines = lore.into_iter().map(|l| l.italic(false).to_nbt()).collect();
        components.insert("minecraft:lore", Tag::List(List(lines)));
    }
    if glint {
        components.insert("minecraft:enchantment_glint_override", Tag::Byte(1));
    }
    let mut c = Compound::new();
    c.insert("id", Tag::String(id.to_owned()));
    c.insert("count", Tag::Int(count.clamp(1, 64)));
    c.insert("components", Tag::Compound(components));
    vanillite_game::item_nbt::stack_from_nbt(&c)
}

fn gray(s: impl Into<String>) -> Component {
    text(s, NamedColor::Gray)
}

/// The recorded tick `seek divergence` stops at for the divergence `d` (a scenario tick).
fn before_divergence(d: u64) -> u64 {
    // Scenario ticks count from 1 at the snapshot.
    d.saturating_sub(1).saturating_sub(BEFORE_DIVERGENCE)
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    /// The last replay's players leave its world; then it is unloaded and `next` loads.
    Clearing {
        world: WorldId,
        next: Option<(Recording, Option<u64>)>,
        ticks: u32,
    },
    /// The replay world opens; then the replay starts, paused (or sprints to `seek`).
    Opening {
        recording: Recording,
        world: WorldId,
        seek: Option<u64>,
    },
    Running(Replay),
}

struct Replay {
    recording: Recording,
    world: WorldId,
    /// The next recorded tick to play.
    tick: u64,
    /// The next entry to play.
    next: usize,
    bots: Vec<Bot>,
    /// `seek`: pause when the replay reaches this tick.
    pause_at: Option<u64>,
    ended: bool,
}

struct Bot {
    name: String,
    uuid: u128,
    /// `None` once the player left.
    tx: Option<Arc<vanillite_protocol::InboundSender>>,
    loaded: bool,
}

/// A recording of the library.
#[derive(Clone)]
struct Recording {
    id: String,
    dir: PathBuf,
    info: Info,
    meta: serde_json::Value,
    entries: Vec<Entry>,
}

/// What the library knows of a recording (`info.json`, else read from its files).
#[derive(Clone, Default)]
struct Info {
    source: String,
    start: String,
    players: usize,
    ticks: u64,
    packets: u64,
    verdict: Option<String>,
    /// The scenario tick of the first divergence (recorded tick + 1).
    divergence: Option<u64>,
    marked: bool,
    /// The anonymous ids of the Bedrock players.
    bedrock: Vec<String>,
}

#[derive(Clone)]
enum Entry {
    Join {
        tick: u64,
        name: String,
        pos: [f64; 3],
        rot: [f32; 2],
        game_mode: String,
        food: Option<i32>,
        inventory: Vec<(usize, String, i32)>,
    },
    Packet {
        tick: u64,
        player: String,
        packet: String,
        data: Vec<u8>,
        target: Option<String>,
    },
    Command {
        tick: u64,
        player: String,
        command: String,
    },
    Leave {
        tick: u64,
        name: String,
    },
}

impl Entry {
    fn tick(&self) -> u64 {
        match self {
            Entry::Join { tick, .. }
            | Entry::Packet { tick, .. }
            | Entry::Command { tick, .. }
            | Entry::Leave { tick, .. } => *tick,
        }
    }
}

/// A connection nobody reads: the replayed players' clients.
struct Discard;

impl vanillite_game::player::sink::PacketSink for Discard {
    fn send_body(&self, _: Vec<u8>) -> bool {
        true
    }
    fn send_shared(&self, _: &Arc<vanillite_protocol::SharedPacket>) -> bool {
        true
    }
    fn close(&self) {}
    fn is_closed(&self) -> bool {
        false
    }
    fn latency_ms(&self) -> u32 {
        0
    }
}

fn text(s: impl Into<String>, color: NamedColor) -> Component {
    Component::text(s).color(Color::Named(color))
}

fn line(parts: Vec<Component>) -> Component {
    let mut out = Component::text("");
    for p in parts {
        out = out.append(p);
    }
    out
}

/// `mm:ss` (or `h:mm:ss`) of a tick count.
fn clock(ticks: u64) -> String {
    let s = ticks / 20;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// A tick of `seek`: ticks, `mm:ss` or `h:mm:ss`.
fn parse_time(s: &str) -> Option<u64> {
    if !s.contains(':') {
        return s.parse().ok();
    }
    let mut secs = 0u64;
    for part in s.split(':') {
        secs = secs.checked_mul(60)?.checked_add(part.parse().ok()?)?;
    }
    secs.checked_mul(20)
}

/// The short English help of `/vanillite replay`.
pub(crate) fn help() -> Vec<Component> {
    let rows = [
        ("list", "recordings, newest first (click one to load it)"),
        ("load <n|id>", "load a recording, paused at its start"),
        ("play", "play"),
        ("pause", "pause (freezes the server's ticks)"),
        ("speed <x>", "play at x times the normal speed (0.05 to 50)"),
        ("seek <tick|mm:ss|divergence>", "jump to a time, then pause"),
        (
            "follow <p0|p1|...>",
            "teleport to a recorded player (/spectate p0: their view)",
        ),
        ("info", "the loaded recording and where it stands"),
        ("stop", "end the replay"),
    ];
    let mut out = vec![text(
        "Replay viewer: watch recorded sessions. You watch in creative mode; the hotbar \
         and its menus control the replay.",
        NamedColor::Gold,
    )];
    for (usage, what) in rows {
        let command = format!(
            "/vanillite replay {}",
            usage.split(' ').next().unwrap_or("")
        );
        out.push(line(vec![
            text(format!(" /vanillite replay {usage}"), NamedColor::Yellow)
                .click(ClickEvent::SuggestCommand(command)),
            text(format!(" - {what}"), NamedColor::Gray),
        ]));
    }
    out
}

impl Info {
    fn read(dir: &Path) -> Info {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (source, start) = match name.split_once('-') {
            Some((port, start)) if port.chars().all(|c| c.is_ascii_digit()) => {
                (port.to_owned(), start.to_owned())
            }
            _ => (String::new(), name.clone()),
        };
        let mut info = Info {
            source,
            start,
            ..Info::default()
        };
        let json: Option<serde_json::Value> = std::fs::read_to_string(dir.join("info.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        match json {
            Some(j) => {
                match &j["source"] {
                    serde_json::Value::String(s) => info.source.clone_from(s),
                    serde_json::Value::Number(n) => info.source = n.to_string(),
                    _ => {}
                }
                info.players = j["players"].as_u64().unwrap_or(0) as usize;
                info.ticks = j["ticks"].as_u64().unwrap_or(0);
                info.packets = j["packets"].as_u64().unwrap_or(0);
                info.verdict = j["verdict"].as_str().map(str::to_owned);
                info.divergence = j["divergence_tick"].as_u64();
                info.marked = j["marked"].as_bool().unwrap_or(false);
            }
            None => {
                // Not indexed yet: counted from the packets.
                let text = std::fs::read_to_string(dir.join("packets.jsonl")).unwrap_or_default();
                for l in text.lines() {
                    if l.contains("\"join\"") {
                        info.players += 1;
                    } else {
                        info.packets += 1;
                    }
                    if let Some(t) = l
                        .strip_prefix("{\"tick\":")
                        .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
                        .and_then(|t| t.parse::<u64>().ok())
                    {
                        info.ticks = info.ticks.max(t);
                    }
                }
            }
        }
        if dir.join("marked").exists() || dir.join("keep").exists() {
            info.marked = true;
        }
        let meta: Option<serde_json::Value> = std::fs::read_to_string(dir.join("meta.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        info.bedrock = meta
            .as_ref()
            .and_then(|m| m["bedrock_players"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|p| p.as_str().map(str::to_owned))
            .collect();
        info
    }
}

/// The recordings of the library, newest first.
fn library(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.path().join("packets.jsonl").is_file() && e.path().join("world").is_dir())
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    // `<port>-<start>`: newest start first.
    out.sort_by(|a, b| {
        let start = |s: &str| s.split_once('-').map_or(s, |(_, r)| r).to_owned();
        start(&b.0).cmp(&start(&a.0)).then(b.0.cmp(&a.0))
    });
    out
}

impl Recording {
    fn load(id: String, dir: PathBuf) -> Result<Recording, String> {
        let read = |name: &str| {
            std::fs::read_to_string(dir.join(name)).map_err(|e| format!("{name}: {e}"))
        };
        let meta: serde_json::Value =
            serde_json::from_str(&read("meta.json")?).map_err(|e| format!("meta.json: {e}"))?;
        let mut entries = Vec::new();
        let packets = read("packets.jsonl")?;
        for l in packets.lines() {
            // The last line of a recording that was cut may be incomplete.
            let Ok(e) = serde_json::from_str::<serde_json::Value>(l) else {
                continue;
            };
            let Some(tick) = e["tick"].as_u64() else {
                continue;
            };
            let s = |k: &str| e[k].as_str().map(str::to_owned);
            let entry = if let Some(name) = s("join") {
                let f = |v: &serde_json::Value, i: usize| v[i].as_f64().unwrap_or(0.0);
                Entry::Join {
                    tick,
                    name,
                    pos: [f(&e["pos"], 0), f(&e["pos"], 1), f(&e["pos"], 2)],
                    rot: [f(&e["rot"], 0) as f32, f(&e["rot"], 1) as f32],
                    game_mode: s("game_mode").unwrap_or_else(|| "survival".to_owned()),
                    food: e["food"].as_i64().and_then(|f| i32::try_from(f).ok()),
                    inventory: e["inventory"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|i| {
                            Some((
                                usize::try_from(i[0].as_u64()?).ok()?,
                                i[1].as_str()?.to_owned(),
                                i32::try_from(i[2].as_i64()?).ok()?,
                            ))
                        })
                        .collect(),
                }
            } else if let Some(name) = s("leave") {
                Entry::Leave { tick, name }
            } else if let (Some(player), Some(command)) = (s("player"), s("command")) {
                Entry::Command {
                    tick,
                    player,
                    command,
                }
            } else if let (Some(player), Some(packet), Some(data)) =
                (s("player"), s("packet"), s("data"))
            {
                let Some(data) = from_hex(&data) else {
                    continue;
                };
                Entry::Packet {
                    tick,
                    player,
                    packet,
                    data,
                    target: s("target"),
                }
            } else {
                continue;
            };
            entries.push(entry);
        }
        if !entries.iter().any(|e| matches!(e, Entry::Join { .. })) {
            return Err("no player joined in it".to_owned());
        }
        let mut info = Info::read(&dir);
        // Also the Bedrock players of a recording from before `bedrock_players`.
        info.bedrock = crate::session_recording::bedrock_players(&packets);
        Ok(Recording {
            id,
            dir,
            info,
            meta,
            entries,
        })
    }

    /// The last recorded tick the replay plays.
    fn end(&self) -> u64 {
        self.entries.last().map_or(0, Entry::tick) + TAIL
    }

    /// The recorded tick just before the first divergence, if a check found one.
    fn before_divergence(&self) -> Option<u64> {
        // Scenario ticks count from 1 at the snapshot.
        self.info.divergence.map(before_divergence)
    }
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// The world of the replay: its folder holds the snapshot of `recording`, a fresh copy.
fn prepare_folder(
    server: &Server,
    recording: &Recording,
) -> Result<crate::worlds::WorldSpec, String> {
    let folder = server.dir.join(WORLD);
    if folder.exists() {
        std::fs::remove_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    }
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let spec = crate::worlds::WorldSpec {
        name: WORLD.to_owned(),
        environment: crate::dimensions::Environment::Normal,
        generator: "normal".to_owned(),
        seed: recording.meta["seed"].as_i64(),
        generate_structures: true,
    };
    let generator = spec.generator_json(server.factory.packs.as_deref(), &server.world_gen)?;
    crate::world_setup::WorldGen::create_single(
        &folder,
        (DIMENSION, spec.environment.kind()),
        generator,
        spec.seed.unwrap_or(0),
        true,
    )
    .map_err(|e| e.to_string())?;
    let target = vanillite_storage::dimension_dir(&folder, DIMENSION);
    for part in ["region", "entities", "poi"] {
        copy_dir(&recording.dir.join("world").join(part), &target.join(part))
            .map_err(|e| format!("copying the snapshot: {e}"))?;
    }
    Ok(spec)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    let entries = match std::fs::read_dir(from) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            std::fs::copy(entry.path(), to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

impl Server {
    fn replay_library(&self) -> Option<PathBuf> {
        let dir = &self.config.server.debug.replay_library;
        (!dir.is_empty()).then(|| self.dir.join(dir))
    }

    /// Everyone online except the replayed players.
    fn replay_viewers(&self) -> Vec<crate::player_list::PlayerEntry> {
        let bots: Vec<u128> = match &self.replay.state {
            State::Running(r) => r.bots.iter().map(|b| b.uuid).collect(),
            _ => Vec::new(),
        };
        self.global
            .players
            .snapshot()
            .into_iter()
            .filter(|p| !bots.contains(&p.uuid.0))
            .collect()
    }

    fn replay_say(&self, message: Component) {
        let viewers = self.replay_viewers();
        let names: Vec<String> = viewers.into_iter().map(|p| p.name).collect();
        let prefixed = line(vec![text("[Replay] ", NamedColor::Gold), message]);
        log::info!("{}", prefixed.plain());
        self.global
            .players
            .broadcast_system_to(prefixed, |n| names.iter().any(|v| v == n));
    }

    /// `/vanillite replay <args>` of `source` (a player's name, or `None` for the console).
    pub(crate) fn replay_command(&mut self, args: &str, who: Option<&str>) -> Vec<Component> {
        let Some(root) = self.replay_library() else {
            return vec![text(
                "The replay viewer is off on this server (debug.replay-library).",
                NamedColor::Red,
            )];
        };
        let words: Vec<&str> = args.split_whitespace().collect();
        let err = |s: String| vec![text(s, NamedColor::Red)];
        match words.as_slice() {
            [] | ["help"] => help(),
            ["list", rest @ ..] => {
                let page: usize = rest
                    .first()
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(1)
                    .max(1);
                self.replay_list(&root, page)
            }
            ["load", what] => match self.replay_find(&root, what) {
                Some((id, dir)) => match Recording::load(id.clone(), dir) {
                    Ok(recording) => {
                        let summary = format!(
                            "Loading {id}: {} player(s), {}{}",
                            recording.info.players.max(1),
                            clock(recording.end()),
                            recording
                                .info
                                .divergence
                                .map(|d| format!(", diverges at tick {d}"))
                                .unwrap_or_default()
                        );
                        self.replay_start(recording, None);
                        vec![text(summary, NamedColor::Yellow)]
                    }
                    Err(e) => err(format!("Cannot load {id}: {e}")),
                },
                None => err(format!("No recording {what} (see /vanillite replay list)")),
            },
            ["play"] => self.replay_control(|server, r| {
                r.pause_at = None;
                server.run_quiet_command("tick unfreeze");
                format!("Playing from {}", clock(r.tick))
            }),
            ["pause"] => self.replay_control(|server, r| {
                server.run_quiet_command("tick freeze");
                format!("Paused at {} (tick {})", clock(r.tick), r.tick)
            }),
            ["speed", x] => match x.trim_end_matches('x').parse::<f32>() {
                Ok(x) if (0.05..=50.0).contains(&x) => self.replay_control(|server, _| {
                    server.run_quiet_command(&format!("tick rate {}", 20.0 * x));
                    format!("Speed {x}x")
                }),
                _ => err("The speed is a number from 0.05 to 50".to_owned()),
            },
            ["seek", to] => {
                let target = match *to {
                    "divergence" | "div" => match &self.replay.state {
                        State::Running(r) => match r.recording.before_divergence() {
                            Some(t) => t,
                            None => return err("No divergence is known for it".to_owned()),
                        },
                        _ => return err("No replay is loaded".to_owned()),
                    },
                    other => match parse_time(other) {
                        Some(t) => t,
                        None => {
                            return err("seek <tick>, seek <mm:ss> or seek divergence".to_owned());
                        }
                    },
                };
                self.replay_seek(target)
            }
            ["follow", name] => {
                let Some(who) = who else {
                    return err("Only players can follow".to_owned());
                };
                let known = matches!(&self.replay.state, State::Running(r)
                    if r.bots.iter().any(|b| b.name == *name && b.tx.is_some()));
                if !known {
                    return err(format!("{name} is not in the replay now"));
                }
                self.run_quiet_command(&format!("gamemode spectator {who}"));
                self.run_quiet_command(&format!("tp {who} {name}"));
                vec![text(format!("Following {name}"), NamedColor::Yellow)]
            }
            ["info"] => self.replay_info(),
            ["stop"] => {
                if matches!(self.replay.state, State::Idle) {
                    return err("No replay is loaded".to_owned());
                }
                self.replay_clear(None);
                self.run_quiet_command("tick rate 20");
                self.run_quiet_command("tick unfreeze");
                vec![text("Replay stopped", NamedColor::Yellow)]
            }
            _ => {
                let mut out = err(format!("Unknown: /vanillite replay {args}"));
                out.extend(help());
                out
            }
        }
    }

    fn replay_find(&self, root: &Path, what: &str) -> Option<(String, PathBuf)> {
        let all = library(root);
        if let Ok(n) = what.parse::<usize>()
            && n >= 1
        {
            return all.into_iter().nth(n - 1);
        }
        all.into_iter()
            .find(|(id, _)| id == what || id.ends_with(&format!("-{what}")))
    }

    fn replay_list(&self, root: &Path, page: usize) -> Vec<Component> {
        let all = library(root);
        if all.is_empty() {
            return vec![text(
                "The library holds no recordings yet",
                NamedColor::Gray,
            )];
        }
        let pages = all.len().div_ceil(LISTED);
        let mut out = vec![text(
            format!(
                "Recordings (page {page} of {pages}; source server, start UTC, players, length, \
                 packets, replay result):"
            ),
            NamedColor::Gold,
        )];
        for (i, (id, dir)) in all
            .iter()
            .enumerate()
            .skip((page - 1) * LISTED)
            .take(LISTED)
        {
            let info = Info::read(dir);
            let verdict = match (&info.verdict, info.divergence) {
                (_, Some(d)) => text(format!(" diverges at tick {d}"), NamedColor::Red),
                (Some(v), None) => text(format!(" {v}"), NamedColor::Green),
                (None, None) => text(" not replayed yet", NamedColor::DarkGray),
            };
            let mut parts = vec![
                text(format!(" {}. ", i + 1), NamedColor::Gray),
                text(
                    format!("{} {}", info.source, info.start.replace('_', " ")),
                    NamedColor::Yellow,
                ),
                text(
                    format!(
                        "  {} pl{}, {}, {} pk",
                        info.players,
                        if info.bedrock.is_empty() {
                            String::new()
                        } else {
                            format!(" ({} Bedrock)", info.bedrock.len())
                        },
                        clock(info.ticks),
                        info.packets
                    ),
                    NamedColor::White,
                ),
                verdict,
            ];
            if info.marked {
                parts.push(text(" [marked]", NamedColor::LightPurple));
            }
            let command = format!("/vanillite replay load {}", i + 1);
            out.push(
                line(parts)
                    .click(ClickEvent::RunCommand(command.clone()))
                    .hover(HoverEvent::ShowText(Component::text(format!(
                        "{command}\n{id}"
                    )))),
            );
        }
        if page < pages {
            out.push(text(
                format!(" More: /vanillite replay list {}", page + 1),
                NamedColor::Gray,
            ));
        }
        out
    }

    fn replay_info(&self) -> Vec<Component> {
        let (recording, state) = match &self.replay.state {
            State::Idle => return vec![text("No replay is loaded", NamedColor::Gray)],
            State::Clearing { .. } => return vec![text("The last replay ends", NamedColor::Gray)],
            State::Opening { recording, .. } => (recording, "loading".to_owned()),
            State::Running(r) => {
                let rate = self.global.tick_rate();
                let state = if r.ended {
                    "finished".to_owned()
                } else if rate.is_sprinting() {
                    "seeking".to_owned()
                } else if rate.is_frozen() {
                    "paused".to_owned()
                } else {
                    format!("playing at {}x", rate.tick_rate() / 20.0)
                };
                let players: Vec<String> = r
                    .bots
                    .iter()
                    .filter(|b| b.tx.is_some())
                    .map(|b| {
                        if r.recording.info.bedrock.contains(&b.name) {
                            format!("{} (Bedrock)", b.name)
                        } else {
                            b.name.clone()
                        }
                    })
                    .collect();
                (
                    &r.recording,
                    format!(
                        "{state}, at {} (tick {}), in it now: {}",
                        clock(r.tick),
                        r.tick,
                        if players.is_empty() {
                            "nobody".to_owned()
                        } else {
                            players.join(", ")
                        }
                    ),
                )
            }
        };
        let info = &recording.info;
        let mut out = vec![
            text(format!("Recording {}", recording.id), NamedColor::Gold),
            text(
                format!(
                    " From {} at {} UTC: {} player(s), {} long, {} packets",
                    info.source,
                    info.start.replace('_', " "),
                    info.players,
                    clock(recording.end()),
                    info.packets
                ),
                NamedColor::White,
            ),
            text(format!(" Now: {state}"), NamedColor::Yellow),
        ];
        if !info.bedrock.is_empty() {
            out.push(text(
                format!(
                    " Bedrock players (through the Bedrock frontend, not compared with Java \
                     Vanilla): {}",
                    info.bedrock.join(", ")
                ),
                NamedColor::Aqua,
            ));
        }
        match (info.divergence, &info.verdict) {
            (Some(d), v) => out.push(
                text(
                    format!(
                        " Check: diverges at tick {d}{} (seek divergence: {})",
                        v.as_deref().map(|v| format!(" - {v}")).unwrap_or_default(),
                        clock(recording.before_divergence().unwrap_or(0))
                    ),
                    NamedColor::Red,
                )
                .click(ClickEvent::RunCommand(
                    "/vanillite replay seek divergence".to_owned(),
                )),
            ),
            (None, Some(v)) => out.push(text(format!(" Check: {v}"), NamedColor::Green)),
            (None, None) => {}
        }
        if info.marked {
            out.push(text(" Marked for review", NamedColor::LightPurple));
        }
        out
    }

    /// Runs `f` on the running replay.
    fn replay_control(
        &mut self,
        f: impl FnOnce(&mut Server, &mut Replay) -> String,
    ) -> Vec<Component> {
        let State::Running(mut replay) = std::mem::take(&mut self.replay.state) else {
            let state = std::mem::take(&mut self.replay.state);
            let loading = !matches!(state, State::Idle);
            self.replay.state = state;
            return vec![text(
                if loading {
                    "The replay is still loading"
                } else {
                    "No replay is loaded (/vanillite replay list)"
                },
                NamedColor::Red,
            )];
        };
        let message = f(self, &mut replay);
        self.replay.state = State::Running(replay);
        vec![text(message, NamedColor::Yellow)]
    }

    fn replay_seek(&mut self, target: u64) -> Vec<Component> {
        let State::Running(replay) = &mut self.replay.state else {
            return vec![text("No replay is loaded", NamedColor::Red)];
        };
        let target = target.min(replay.recording.end());
        if target >= replay.tick {
            let ticks = target - replay.tick;
            replay.pause_at = Some(target);
            if ticks > 0 {
                self.run_quiet_command("tick unfreeze");
                self.run_quiet_command(&format!("tick sprint {ticks}"));
            } else {
                self.run_quiet_command("tick freeze");
            }
        } else {
            let recording = replay.recording.clone();
            self.replay_start(recording, Some(target));
        }
        vec![text(
            format!("Seeking to {} (tick {target})", clock(target)),
            NamedColor::Yellow,
        )]
    }

    /// Loads `recording` (after the replay that runs has ended), then sprints to `seek`.
    fn replay_start(&mut self, recording: Recording, seek: Option<u64>) {
        if seek.is_none() {
            self.replay.resume = false;
        }
        // Nothing ticks in the replay world before its tick 0.
        self.run_quiet_command("tick freeze");
        self.replay_clear(Some((recording, seek)));
    }

    /// Ends the replay that runs: its players leave, viewers go back to the overworld; then
    /// `next` loads.
    fn replay_clear(&mut self, next: Option<(Recording, Option<u64>)>) {
        let viewers = self.replay_viewers();
        self.replay.dirty = true;
        // Loading the same recording again (seek back): the viewers come back where they were.
        self.replay.keep.clear();
        let same = match (&self.replay.state, &next) {
            (State::Running(r), Some((n, _))) => r.recording.id == n.id,
            _ => false,
        };
        if let (true, State::Running(r)) = (same, &self.replay.state) {
            for v in viewers.iter().filter(|v| v.world == r.world) {
                if let Some(at) = v.presence.read(u64::MAX) {
                    let at = [at.eye.x, at.eye.y - EYE, at.eye.z];
                    self.replay.keep.push((v.name.clone(), at));
                }
            }
        }
        let world = match std::mem::take(&mut self.replay.state) {
            State::Running(r) => Some(r.world),
            State::Opening { world, .. } => Some(world),
            State::Clearing { world, .. } => Some(world),
            State::Idle => self.global.dimensions.world(DIMENSION),
        };
        match world.filter(|&w| self.global.dimensions.is_loaded(w)) {
            Some(world) => {
                for viewer in viewers {
                    if viewer.world == world {
                        self.run_quiet_command(&format!(
                            "execute in minecraft:overworld run tp {} ~ ~ ~",
                            viewer.name
                        ));
                    }
                }
                self.replay.state = State::Clearing {
                    world,
                    next,
                    ticks: 0,
                };
            }
            None => {
                if let Some((recording, seek)) = next {
                    self.replay_open(recording, seek);
                }
            }
        }
    }

    fn replay_open(&mut self, recording: Recording, seek: Option<u64>) {
        let opened = prepare_folder(self, &recording).and_then(|spec| {
            self.open_world_in_background(&spec, false)
                .map_err(|e| e.to_string())
        });
        match opened {
            Ok(world) => {
                self.replay.state = State::Opening {
                    recording,
                    world,
                    seek,
                }
            }
            Err(e) => {
                log::error!("Cannot open the replay of {}: {e}", recording.id);
                self.replay_say(text(
                    format!("Cannot load {}: {e}", recording.id),
                    NamedColor::Red,
                ));
            }
        }
    }

    /// One server tick of the viewer (after the global phase, before the worlds tick).
    pub(super) fn tick_replay(&mut self) {
        if self.global.replay_guard.is_some() {
            self.tick_viewers();
        }
        match std::mem::take(&mut self.replay.state) {
            State::Idle => {}
            State::Clearing { world, next, ticks } => {
                let occupied = self
                    .global
                    .players
                    .snapshot()
                    .iter()
                    .any(|p| p.world == world);
                if occupied && ticks < 200 {
                    self.replay.state = State::Clearing {
                        world,
                        next,
                        ticks: ticks + 1,
                    };
                    return;
                }
                if let Err(e) = self.unload_world(world, false) {
                    log::warn!("The replay world stays loaded: {e}");
                }
                if let Some((recording, seek)) = next {
                    self.replay_open(recording, seek);
                }
            }
            State::Opening {
                recording,
                world,
                seek,
            } => {
                if !self.global.dimensions.is_loaded(world) {
                    self.replay.state = State::Opening {
                        recording,
                        world,
                        seek,
                    };
                    return;
                }
                self.replay_begin(recording, world, seek);
            }
            State::Running(mut replay) => {
                if self.global.tick_rate().runs_normally() && !replay.ended {
                    self.replay_step(&mut replay);
                }
                self.replay.state = State::Running(replay);
            }
        }
    }

    /// The replay world is open: the recorded weather and time, the viewers into it.
    fn replay_begin(&mut self, recording: Recording, world: WorldId, seek: Option<u64>) {
        let meta = &recording.meta;
        let weather = meta["weather"]
            .as_str()
            .filter(|w| matches!(*w, "rain" | "thunder"))
            .unwrap_or("clear");
        let difficulty = meta["difficulty"].as_str().unwrap_or("normal").to_owned();
        let time = meta["day_time"].as_i64().unwrap_or(0);
        let start = recording.entries.iter().find_map(|e| match e {
            Entry::Join { pos, .. } => Some(*pos),
            _ => None,
        });
        for command in [
            format!("execute in {DIMENSION} run weather {weather}"),
            format!(
                "execute in {DIMENSION} run time set {}",
                time.rem_euclid(24_000 * 8)
            ),
            format!("difficulty {difficulty}"),
        ] {
            self.run_quiet_command(&command);
        }
        let keep = std::mem::take(&mut self.replay.keep);
        if let Some([x, y, z]) = start {
            for viewer in self.ui_viewers() {
                self.run_quiet_command(&format!("gamemode creative {}", viewer.name));
                let [x, y, z] = keep
                    .iter()
                    .find(|(n, _)| *n == viewer.name)
                    .map_or([x, y + 3.0, z], |(_, at)| *at);
                self.run_quiet_command(&format!(
                    "execute in {DIMENSION} run tp {} {x} {y} {z}",
                    viewer.name
                ));
            }
        }
        self.replay.dirty = true;
        let id = recording.id.clone();
        let mut replay = Replay {
            recording,
            world,
            tick: 0,
            next: 0,
            bots: Vec::new(),
            pause_at: None,
            ended: false,
        };
        match seek {
            Some(target) if target > 0 => {
                replay.pause_at = Some(target);
                self.run_quiet_command("tick unfreeze");
                self.run_quiet_command(&format!("tick sprint {target}"));
                self.replay_say(text(
                    format!("{id} loaded, seeking to {}", clock(target)),
                    NamedColor::Yellow,
                ));
            }
            _ => self.replay_say(
                text(
                    format!("{id} loaded, paused at the start. /vanillite replay play"),
                    NamedColor::Yellow,
                )
                .click(ClickEvent::RunCommand("/vanillite replay play".to_owned())),
            ),
        }
        self.replay.state = State::Running(replay);
    }

    /// Plays the recorded tick `replay.tick` (the order of `cargo xtask parity replay`: joins, the clients'
    /// teleport answers and loaded reports, then the tick's commands and packets).
    fn replay_step(&mut self, replay: &mut Replay) {
        let tick = replay.tick;
        let first = replay.next;
        let mut last = first;
        while replay
            .recording
            .entries
            .get(last)
            .is_some_and(|e| e.tick() == tick)
        {
            last += 1;
        }
        replay.next = last;
        let entries = &replay.recording.entries[first..last];
        for entry in entries {
            if let Entry::Join {
                name,
                pos,
                rot,
                game_mode,
                food,
                inventory,
                ..
            } = entry
            {
                let bot =
                    self.replay_join(replay.world, name, *pos, *rot, game_mode, *food, inventory);
                replay.bots.retain(|b| b.name != *name);
                replay.bots.push(bot);
            }
        }
        // The clients' side, in the world: teleport answers, loaded reports, packets.
        let bots: Vec<(String, u128, Arc<vanillite_protocol::InboundSender>, bool)> = replay
            .bots
            .iter_mut()
            .filter_map(|b| {
                let tx = b.tx.clone()?;
                let first = !std::mem::replace(&mut b.loaded, true);
                Some((b.name.clone(), b.uuid, tx, first))
            })
            .collect();
        let packets: Vec<(String, String, Vec<u8>, Option<String>)> = entries
            .iter()
            .filter_map(|e| match e {
                Entry::Packet {
                    player,
                    packet,
                    data,
                    target,
                    ..
                } => Some((player.clone(), packet.clone(), data.clone(), target.clone())),
                _ => None,
            })
            .collect();
        if !bots.is_empty() {
            self.run_in_world(
                replay.world,
                Box::new(move |w: &mut crate::world::ServerWorld| client_side(w, &bots, &packets)),
            );
        }
        for entry in entries {
            match entry {
                Entry::Command {
                    player, command, ..
                } => {
                    if replay
                        .bots
                        .iter()
                        .any(|b| b.name == *player && b.tx.is_some())
                    {
                        self.run_quiet_command(&format!(
                            "execute as {player} at {player} run {command}"
                        ));
                    }
                }
                Entry::Leave { name, .. } => {
                    // The player's queue closes: the server removes it like a disconnect.
                    if let Some(b) = replay.bots.iter_mut().find(|b| b.name == *name) {
                        b.tx = None;
                    }
                }
                _ => {}
            }
        }
        replay.tick += 1;
        if replay.pause_at == Some(replay.tick) {
            replay.pause_at = None;
            if std::mem::take(&mut self.replay.resume) {
                self.replay_say(text(
                    format!("Playing from {}", clock(replay.tick)),
                    NamedColor::Yellow,
                ));
            } else {
                self.run_quiet_command("tick freeze");
                self.replay_say(text(
                    format!("Paused at {} (tick {})", clock(replay.tick), replay.tick),
                    NamedColor::Yellow,
                ));
            }
            self.replay.dirty = true;
        }
        if replay.tick > replay.recording.end() {
            replay.ended = true;
            self.replay.dirty = true;
            self.run_quiet_command("tick freeze");
            self.replay_say(text(
                "The recording is over. /vanillite replay seek 0 to watch it again",
                NamedColor::Yellow,
            ));
        }
    }

    /// A recorded player joins the replay world like a player with saved data.
    #[allow(clippy::too_many_arguments)]
    fn replay_join(
        &mut self,
        world: WorldId,
        name: &str,
        pos: [f64; 3],
        rot: [f32; 2],
        game_mode: &str,
        food: Option<i32>,
        inventory: &[(usize, String, i32)],
    ) -> Bot {
        let uuid = vanillite_protocol::types::Uuid::offline(&format!("replay-{name}")).0;
        if let Some(guard) = &self.global.replay_guard {
            guard.add_bot(uuid);
        }
        let (tx, inbound) = vanillite_protocol::inbound_queue(4096);
        let mode = match game_mode {
            "creative" => 1,
            "adventure" => 2,
            "spectator" => 3,
            _ => 0,
        };
        let arrival = crate::players::Arrival {
            uuid,
            profile: vanillite_game::player::GameProfile {
                name: name.to_owned(),
                properties: Vec::new(),
            },
            client: vanillite_game::player::ClientInformation {
                // Every skin layer shown.
                model_customisation: 0x7F,
                ..vanillite_game::player::ClientInformation::default()
            },
            game_mode: vanillite_config::GameMode::Survival,
            sink: Arc::new(Discard),
            inbound,
            memory_connection: true,
            virtual_connection: true,
            saved: Some(vanillite_storage::player_data::PlayerData {
                pos,
                rotation: rot,
                on_ground: false,
                dimension: DIMENSION.to_owned(),
                game_mode: mode,
                other: vanillite_nbt::Compound::new(),
            }),
            stats: None,
            advancements: None,
            address: "replay".to_owned(),
            inbox: Arc::new(std::sync::Mutex::new(
                vanillite_game::player::chat::ChatInbox::default(),
            )),
            transferred: false,
            details: None,
        };
        self.place_new_player(arrival, "127.0.0.1".to_owned());
        let inventory = inventory.to_vec();
        self.run_in_world(
            world,
            Box::new(move |w: &mut crate::world::ServerWorld| {
                let level = w.level_mut();
                let Some(id) = level.entities.player_by_uuid(uuid) else {
                    return;
                };
                if let Some(p) = level.entities.player_mut(id) {
                    for (slot, item, count) in &inventory {
                        if let (Some(item), Some(s)) = (
                            vanillite_data::item::ItemId::by_name(item),
                            p.inventory.get_mut(*slot),
                        ) {
                            *s = vanillite_game::item::ItemStack::new(item.0, *count);
                        }
                    }
                    if let Some(food) = food {
                        p.survival.food.food_level = food;
                    }
                }
            }),
        );
        Bot {
            name: name.to_owned(),
            uuid,
            tx: Some(Arc::new(tx)),
            loaded: false,
        }
    }
}

/// The replayed clients of one tick in the replay world: each answers the teleport the server
/// waits for, reports the world loaded in its first tick, then sends its recorded packets.
#[allow(clippy::type_complexity)]
fn client_side(
    w: &mut crate::world::ServerWorld,
    bots: &[(String, u128, Arc<vanillite_protocol::InboundSender>, bool)],
    packets: &[(String, String, Vec<u8>, Option<String>)],
) {
    use vanillite_protocol::packets::play::serverbound::{AcceptTeleportation, PlayerLoaded};
    use vanillite_protocol::sets::ServerboundPlay;
    let level = w.level_mut();
    let send = |tx: &vanillite_protocol::InboundSender, packet| {
        tx.try_send(vanillite_protocol::Inbound { seq: 0, packet });
    };
    for (_, uuid, tx, first) in bots {
        let Some(id) = level.entities.player_by_uuid(*uuid) else {
            continue;
        };
        let pending = level
            .entities
            .player(id)
            .and_then(|p| p.connection.movement.pending_teleport());
        let rot = level.entities.store.get(id).map(|e| e.rot());
        if let (Some((teleport, to)), Some(rot)) = (pending, rot) {
            send(
                tx,
                ServerboundPlay::AcceptTeleportation(AcceptTeleportation {
                    id: teleport,
                    x: to.x,
                    y: to.y,
                    z: to.z,
                    y_rot: rot.y_rot,
                    x_rot: rot.x_rot,
                }),
            );
        }
        if *first {
            send(tx, ServerboundPlay::PlayerLoaded(PlayerLoaded));
        }
    }
    for (player, name, data, target) in packets {
        let Some((_, _, tx, _)) = bots.iter().find(|b| b.0 == *player) else {
            continue;
        };
        if let Some(id) = bots
            .iter()
            .find(|b| b.0 == *player)
            .and_then(|b| level.entities.player_by_uuid(b.1))
            && let Some(p) = level.entities.player_mut(id)
        {
            p.connection.movement.mark_client_loaded();
        }
        let Some(packet_id) = vanillite_protocol::ids::play::serverbound::NAMES
            .iter()
            .position(|n| n.strip_prefix("minecraft:").unwrap_or(n) == name)
            .and_then(|i| i32::try_from(i).ok())
        else {
            continue;
        };
        let target = target.as_deref().map(|t| {
            let uuid = match t.strip_prefix("uuid:") {
                Some(hex) => u128::from_str_radix(hex, 16).unwrap_or(0),
                None => bots.iter().find(|b| b.0 == t).map_or(0, |b| b.1),
            };
            let network_id = level
                .entities
                .store
                .by_uuid(uuid)
                .and_then(|id| level.entities.store.get(id).map(|e| e.network_id().0))
                .unwrap_or(-1);
            (network_id, uuid)
        });
        let mut bytes = Vec::with_capacity(data.len() + 5);
        vanillite_protocol::codec::write_varint(&mut bytes, packet_id);
        match target {
            None => bytes.extend_from_slice(data),
            Some((_, uuid)) if name == "spectator_action" => {
                bytes.extend_from_slice(&uuid.to_be_bytes());
            }
            Some((network_id, _)) => {
                // The recorded body starts with the zeroed VarInt of the target.
                let skip = data.iter().position(|b| b & 0x80 == 0).unwrap_or(0);
                vanillite_protocol::codec::write_varint(&mut bytes, network_id);
                bytes.extend_from_slice(data.get(skip + 1..).unwrap_or(&[]));
            }
        }
        if let Ok(packet) = ServerboundPlay::decode(&bytes) {
            send(tx, packet);
        }
    }
}

/// The viewers' controls: the hotbar, the menus, following a player.
impl Server {
    /// The viewers online (everyone but the recorded players).
    fn ui_viewers(&self) -> Vec<PlayerEntry> {
        let Some(guard) = &self.global.replay_guard else {
            return Vec::new();
        };
        self.global
            .players
            .snapshot()
            .into_iter()
            .filter(|p| guard.is_viewer(p.uuid.0))
            .collect()
    }

    fn tell(&self, name: &str, lines: Vec<Component>) {
        for l in lines {
            self.global.players.broadcast_system_to(l, |n| n == name);
        }
    }

    /// The viewers' part of a tick: their clicks, new viewers, following, the hotbars.
    fn tick_viewers(&mut self) {
        let Some(guard) = self.global.replay_guard.clone() else {
            return;
        };
        let actions = guard.take_actions();
        let tick = self.tick_count;
        if actions.is_empty() && !self.replay.dirty && !tick.is_multiple_of(10) {
            return;
        }
        let viewers = self.ui_viewers();
        // A viewer is new once its world has it (the game mode command finds it).
        for v in viewers
            .iter()
            .filter(|v| v.presence.read(u64::MAX).is_some())
        {
            let control = self.may_control(v.uuid.0);
            if let std::collections::hash_map::Entry::Vacant(e) =
                self.replay.viewers.entry(v.uuid.0)
            {
                e.insert(ViewerUi {
                    control,
                    ..ViewerUi::default()
                });
                self.run_quiet_command(&format!("gamemode creative {}", v.name));
                // Into the replay that runs, at its first player.
                if let State::Running(r) = &self.replay.state
                    && v.world != r.world
                    && let Some(b) = r.bots.iter().find(|b| b.tx.is_some())
                {
                    let command = format!("execute in {DIMENSION} run tp {} {}", v.name, b.name);
                    self.run_quiet_command(&command);
                }
                self.replay.dirty = true;
            }
        }
        self.replay.viewers.retain(|uuid, _| {
            let online = viewers.iter().any(|v| v.uuid.0 == *uuid);
            if !online {
                guard.forget(*uuid);
            }
            online
        });
        if tick.is_multiple_of(20) || !actions.is_empty() {
            for v in &viewers {
                let control = self.may_control(v.uuid.0);
                if let Some(ui) = self.replay.viewers.get_mut(&v.uuid.0)
                    && ui.control != control
                {
                    ui.control = control;
                    self.replay.dirty = true;
                }
            }
        }
        for action in actions {
            self.viewer_action(action, &viewers);
        }
        if tick.is_multiple_of(10) {
            self.follow_step(&viewers);
        }
        if self.replay.dirty || tick.is_multiple_of(20) {
            self.replay.dirty = false;
            for v in &viewers {
                let items = self.hotbar(v.uuid.0);
                let uuid = v.uuid.0;
                self.run_in_world(
                    v.world,
                    Box::new(move |w: &mut crate::world::ServerWorld| {
                        let level = w.level_mut();
                        let Some(id) = level.entities.player_by_uuid(uuid) else {
                            return;
                        };
                        let Some(p) = level.entities.player_mut(id) else {
                            return;
                        };
                        // Not under an open menu: its own slots show the inventory.
                        if p.inventory.container.is_some() {
                            return;
                        }
                        // The control items, nothing else (also after the creative inventory).
                        for i in 0..=vanillite_game::inventory::OFFHAND {
                            let want = items.get(i).unwrap_or(&ItemStack::EMPTY);
                            if !vanillite_game::item::matches(p.inventory.get(i), want) {
                                p.inventory.set(i, want.clone());
                            }
                        }
                        let sink = Arc::clone(&p.connection.sink);
                        p.inventory.broadcast_changes(sink.as_ref());
                    }),
                );
            }
        }
    }

    fn viewer_action(&mut self, action: Action, viewers: &[PlayerEntry]) {
        self.replay.dirty = true;
        let uuid = match &action {
            Action::Use { player, .. } | Action::Menu { player, .. } => *player,
        };
        let Some(viewer) = viewers.iter().find(|v| v.uuid.0 == uuid).cloned() else {
            return;
        };
        let control = self.replay.viewers.get(&uuid).is_some_and(|u| u.control);
        let watching = match &action {
            Action::Use { item, .. } => {
                let bare = item.strip_prefix("minecraft:").unwrap_or(item);
                [FOLLOW, INFO]
                    .iter()
                    .any(|c| c.strip_prefix("minecraft:") == Some(bare))
            }
            Action::Menu { screen, .. } => matches!(screen, Screen::Players { .. }),
        };
        if !control && !watching {
            return self.tell(
                &viewer.name,
                vec![text(
                    "You may watch only: controlling the replay needs the permission \
                     vanillite.command.replay",
                    NamedColor::Red,
                )],
            );
        }
        match action {
            Action::Use { item, sneaking, .. } => {
                let tick = self.tick_count;
                let ui = self.replay.viewers.entry(uuid).or_default();
                // A right click on a block also uses the item in the air.
                if ui.last_use != 0 && tick.saturating_sub(ui.last_use) < 4 {
                    return;
                }
                ui.last_use = tick;
                self.control(&viewer, &item, sneaking);
            }
            Action::Menu {
                screen,
                slot,
                right,
                ..
            } => self.menu_click(&viewer, screen, slot, right),
        }
    }

    /// Whether a viewer may control the replay: the node of `/vanillite replay`, else its
    /// default operator level.
    fn may_control(&self, uuid: u128) -> bool {
        use vanillite_game::commands::VanilliteOp;
        let Some((_, _, node, level)) = VanilliteOp::SUBCOMMANDS
            .into_iter()
            .find(|(o, ..)| *o == VanilliteOp::Replay)
        else {
            return false;
        };
        let op = self.global.access.op_level(uuid);
        self.global
            .plugins
            .permission_answer(uuid, node, op.is_some())
            .unwrap_or(op.unwrap_or(0) >= level)
    }

    /// `/vanillite replay <args>` for a viewer.
    fn viewer_command(&mut self, viewer: &PlayerEntry, args: &str) {
        let lines = self.replay_command(args, Some(&viewer.name));
        self.tell(&viewer.name, lines);
    }

    /// The speed now (playing or paused).
    fn speed(&self) -> f32 {
        self.global.tick_rate().tick_rate() / 20.0
    }

    /// A click with the control item `item`.
    fn control(&mut self, viewer: &PlayerEntry, item: &str, sneaking: bool) {
        let item = format!(
            "minecraft:{}",
            item.strip_prefix("minecraft:").unwrap_or(item)
        );
        let running = match &self.replay.state {
            State::Running(r) => Some((r.tick, r.ended)),
            _ => None,
        };
        let frozen = self.global.tick_rate().is_frozen();
        match item.as_str() {
            PLAY | PAUSE => match running {
                Some((_, true)) => self.viewer_command(viewer, "seek 0"),
                Some(_) if frozen => self.viewer_command(viewer, "play"),
                Some(_) => self.viewer_command(viewer, "pause"),
                None => self.open_library(viewer),
            },
            SLOWER | FASTER => {
                let now = self.speed();
                let next = if item == SLOWER {
                    SPEEDS.iter().rev().find(|s| **s < now - 0.001)
                } else {
                    SPEEDS.iter().find(|s| **s > now + 0.001)
                };
                match next {
                    Some(x) => self.viewer_command(viewer, &format!("speed {x}")),
                    None => self.tell(&viewer.name, vec![gray(format!("Speed {now}x"))]),
                }
            }
            BACK | FORWARD => {
                let Some((tick, _)) = running else {
                    return self.viewer_command(viewer, "info");
                };
                let step = if sneaking { SNEAK_STEP } else { STEP };
                let target = if item == BACK {
                    tick.saturating_sub(step)
                } else {
                    tick + step
                };
                self.viewer_command(viewer, &format!("seek {target}"));
                // Seeking while it plays goes on playing.
                self.replay.resume = !frozen;
            }
            DIVERGENCE => {
                self.viewer_command(viewer, "seek divergence");
                self.replay.resume = false;
            }
            FOLLOW => self.open_players(viewer),
            LIBRARY_ITEM => self.open_library(viewer),
            _ => self.viewer_command(viewer, "info"),
        }
    }

    /// The hotbar of a viewer: the control items with the state in their names and lore.
    fn hotbar(&self, uuid: u128) -> Vec<ItemStack> {
        let rate = {
            let r = self.global.tick_rate();
            (r.is_frozen(), r.is_sprinting(), r.tick_rate() / 20.0)
        };
        let (frozen, sprinting, speed) = rate;
        let follow = self
            .replay
            .viewers
            .get(&uuid)
            .and_then(|u| u.follow.clone());
        let running = match &self.replay.state {
            State::Running(r) => Some(r),
            _ => None,
        };
        let loading = matches!(
            self.replay.state,
            State::Opening { .. } | State::Clearing { next: Some(_), .. }
        );
        let at = running.map(|r| {
            gray(format!(
                "At {} of {}",
                clock(r.tick),
                clock(r.recording.end())
            ))
        });
        let none = || {
            gray(if loading {
                "The recording is loading"
            } else {
                "No replay is loaded"
            })
        };
        let at_or_none = || at.clone().unwrap_or_else(none);
        let speed_line = gray(format!("Speed now: {speed}x"));
        let toggle = match running {
            Some(r) if r.ended => item(
                PLAY,
                1,
                text("Watch again", NamedColor::Green),
                vec![gray("The recording is over"), at_or_none()],
                false,
            ),
            Some(_) if sprinting => item(
                PAUSE,
                1,
                text("Pause", NamedColor::Gold),
                vec![gray("Seeking"), at_or_none()],
                false,
            ),
            Some(_) if frozen => item(
                PLAY,
                1,
                text("Play", NamedColor::Green),
                vec![gray(format!("Paused, plays at {speed}x")), at_or_none()],
                false,
            ),
            Some(_) => item(
                PAUSE,
                1,
                text("Pause", NamedColor::Gold),
                vec![gray(format!("Playing at {speed}x")), at_or_none()],
                false,
            ),
            None => item(
                PLAY,
                1,
                text("Choose a recording", NamedColor::Green),
                vec![none()],
                false,
            ),
        };
        let next_speed = |slower: bool| {
            let s = if slower {
                SPEEDS.iter().rev().find(|s| **s < speed - 0.001)
            } else {
                SPEEDS.iter().find(|s| **s > speed + 0.001)
            };
            gray(match s {
                Some(s) => format!("Click: {s}x"),
                None => "Click: no further".to_owned(),
            })
        };
        let seek = |id: &str, name: &str, sneak: &str| {
            item(
                id,
                1,
                text(name, NamedColor::Yellow),
                vec![gray(sneak), at_or_none()],
                false,
            )
        };
        let divergence = match running.and_then(|r| r.recording.info.divergence) {
            Some(d) => item(
                DIVERGENCE,
                1,
                text("Jump to the divergence", NamedColor::Red),
                vec![
                    gray(format!("A check found a divergence at tick {d}")),
                    gray(format!(
                        "Click: pause at {}, 5 s before it",
                        clock(before_divergence(d))
                    )),
                ],
                true,
            ),
            None => item(
                DIVERGENCE,
                1,
                text("Jump to the divergence", NamedColor::DarkGray),
                vec![match running {
                    Some(_) => gray("No divergence is known for it"),
                    None => none(),
                }],
                false,
            ),
        };
        let follow = item(
            FOLLOW,
            1,
            text("Follow a player", NamedColor::Aqua),
            vec![
                gray(match &follow {
                    Some(name) => format!("Following {name}"),
                    None => "Following nobody".to_owned(),
                }),
                gray("Click: choose a recorded player"),
            ],
            follow.is_some(),
        );
        let library = item(
            LIBRARY_ITEM,
            1,
            text("Recordings", NamedColor::Gold),
            vec![gray("Choose, filter and load a recording")],
            false,
        );
        let mut info_lore = match running {
            Some(r) => {
                let i = &r.recording.info;
                vec![
                    gray(r.recording.id.clone()),
                    gray(format!(
                        "From {} at {} UTC",
                        i.source,
                        i.start.replace('_', " ")
                    )),
                    gray(format!(
                        "{} player(s){}",
                        i.players.max(1),
                        if i.bedrock.is_empty() {
                            String::new()
                        } else {
                            format!(", {} Bedrock", i.bedrock.len())
                        }
                    )),
                ]
            }
            None => vec![none()],
        };
        info_lore.push(gray("Click: details in the chat"));
        let info = item(INFO, 1, text("Info", NamedColor::White), info_lore, false);
        if !self.replay.viewers.get(&uuid).is_some_and(|u| u.control) {
            // Watching only.
            let mut out = vec![ItemStack::EMPTY; 9];
            out[6] = follow;
            out[8] = info;
            return out;
        }
        vec![
            toggle,
            item(
                SLOWER,
                1,
                text("Slower", NamedColor::Yellow),
                vec![speed_line.clone(), next_speed(true)],
                false,
            ),
            item(
                FASTER,
                1,
                text("Faster", NamedColor::Yellow),
                vec![speed_line, next_speed(false)],
                false,
            ),
            seek(BACK, "Back 10 s", "Sneak + click: back 1 min"),
            seek(FORWARD, "Forward 10 s", "Sneak + click: forward 1 min"),
            divergence,
            follow,
            library,
            info,
        ]
    }

    /// Opens a viewer menu of `rows` rows for `viewer`.
    fn open_menu(
        &mut self,
        viewer: &PlayerEntry,
        rows: u8,
        title: String,
        items: Vec<ItemStack>,
        screen: Screen,
    ) {
        let uuid = viewer.uuid.0;
        let guard = self.global.replay_guard.clone();
        self.run_in_world(
            viewer.world,
            Box::new(move |w: &mut crate::world::ServerWorld| {
                use vanillite_game::menu::container;
                let level = w.level_mut();
                let Some(id) = level.entities.player_by_uuid(uuid) else {
                    return;
                };
                let kind = container::MenuKind::Generic { rows };
                if container::open_plugin(level, id, kind, Component::text(title), items).is_some()
                    && let Some(guard) = guard
                {
                    guard.opened(uuid, screen);
                }
            }),
        );
    }

    fn close_menu(&mut self, viewer: &PlayerEntry) {
        let uuid = viewer.uuid.0;
        self.run_in_world(
            viewer.world,
            Box::new(move |w: &mut crate::world::ServerWorld| {
                let level = w.level_mut();
                if let Some(id) = level.entities.player_by_uuid(uuid) {
                    vanillite_game::menu::container::close_for(level, id);
                }
            }),
        );
    }

    /// The id of the recording that is loaded or loading.
    fn loaded_id(&self) -> Option<&str> {
        match &self.replay.state {
            State::Running(r) => Some(&r.recording.id),
            State::Opening { recording, .. } => Some(&recording.id),
            State::Clearing {
                next: Some((recording, _)),
                ..
            } => Some(&recording.id),
            _ => None,
        }
    }

    /// The menu item of a recording.
    fn recording_item(&self, id: &str, info: &Info, hint: &str) -> ItemStack {
        let loaded = self.loaded_id() == Some(id);
        let (block, verdict) = match (&info.verdict, info.divergence) {
            (v, Some(d)) => (
                "minecraft:red_concrete",
                text(
                    format!(
                        "Check: diverges at tick {d}{}",
                        v.as_deref().map(|v| format!(" ({v})")).unwrap_or_default()
                    ),
                    NamedColor::Red,
                ),
            ),
            (Some(v), None) => (
                "minecraft:lime_concrete",
                text(format!("Check: {v}"), NamedColor::Green),
            ),
            (None, None) => ("minecraft:light_gray_concrete", Component::text("")),
        };
        let mut lore = vec![
            gray(format!("Server: {}", info.source)),
            gray(format!("Start: {} UTC", info.start.replace('_', " "))),
            gray(format!("Length: {}", clock(info.ticks))),
            line(vec![
                gray(format!("Players: {}", info.players)),
                if info.bedrock.is_empty() {
                    Component::text("")
                } else {
                    text(
                        format!(" ({} Bedrock)", info.bedrock.len()),
                        NamedColor::Aqua,
                    )
                },
            ]),
            gray(format!("Packets: {}", info.packets)),
        ];
        if info.verdict.is_some() || info.divergence.is_some() {
            lore.push(verdict);
        }
        if info.marked {
            lore.push(text("Marked for review", NamedColor::LightPurple));
        }
        if loaded {
            lore.push(text("Loaded now", NamedColor::Gold));
        }
        lore.push(text(id.to_owned(), NamedColor::DarkGray));
        if !hint.is_empty() {
            lore.push(text(hint.to_owned(), NamedColor::Yellow));
        }
        item(
            block,
            i32::try_from(info.players).unwrap_or(64),
            text(
                format!("{} · {}", info.source, info.start.replace('_', " ")),
                NamedColor::Yellow,
            ),
            lore,
            loaded,
        )
    }

    /// The recordings menu of a viewer (its page and filters).
    fn open_library(&mut self, viewer: &PlayerEntry) {
        let Some(root) = self.replay_library() else {
            return;
        };
        let all: Vec<(String, Info)> = library(&root)
            .into_iter()
            .map(|(id, dir)| {
                let info = Info::read(&dir);
                (id, info)
            })
            .collect();
        let mut sources: Vec<String> = all.iter().map(|(_, i)| i.source.clone()).collect();
        sources.sort();
        sources.dedup();
        let ui = self.replay.viewers.entry(viewer.uuid.0).or_default();
        if ui.source.as_ref().is_some_and(|s| !sources.contains(s)) {
            ui.source = None;
        }
        let (source, divergent) = (ui.source.clone(), ui.divergent);
        let shown: Vec<&(String, Info)> = all
            .iter()
            .filter(|(_, i)| source.as_ref().is_none_or(|s| *s == i.source))
            .filter(|(_, i)| !divergent || i.divergence.is_some())
            .collect();
        let pages = shown.len().div_ceil(PAGE_SLOTS).max(1);
        ui.page = ui.page.clamp(1, pages);
        let page = ui.page;
        let mut items = vec![ItemStack::EMPTY; 54];
        let mut slots = vec![None; 54];
        for (slot, (id, info)) in shown
            .iter()
            .skip((page - 1) * PAGE_SLOTS)
            .take(PAGE_SLOTS)
            .enumerate()
        {
            items[slot] = self.recording_item(id, info, "Click: details and load");
            slots[slot] = Some(id.clone());
        }
        let button = |id: &str, name: &str, lore: Vec<Component>| {
            item(id, 1, text(name, NamedColor::Yellow), lore, false)
        };
        if page > 1 {
            items[PREV_SLOT] = button("minecraft:arrow", "Previous page", vec![]);
        }
        if page < pages {
            items[NEXT_SLOT] = button("minecraft:arrow", "Next page", vec![]);
        }
        let mut source_lore: Vec<Component> = std::iter::once(None)
            .chain(sources.iter().map(Some))
            .map(|s| {
                let name = s.map_or("all servers".to_owned(), |s| format!("server {s}"));
                if s == source.as_ref() {
                    text(format!("» {name}"), NamedColor::Gold)
                } else {
                    gray(format!("  {name}"))
                }
            })
            .collect();
        source_lore.push(gray("Click: next, right click: previous"));
        items[SOURCE_SLOT] = button(
            "minecraft:hopper",
            &format!("Server: {}", source.as_deref().unwrap_or("all")),
            source_lore,
        );
        items[DIVERGENT_SLOT] = item(
            if divergent {
                "minecraft:red_dye"
            } else {
                "minecraft:gray_dye"
            },
            1,
            text(
                format!("Only divergent: {}", if divergent { "on" } else { "off" }),
                NamedColor::Yellow,
            ),
            vec![gray("Only recordings a check found divergent (info.json)")],
            divergent,
        );
        items[PAGE_SLOT] = button(
            "minecraft:paper",
            &format!("Page {page} of {pages}"),
            vec![gray(format!("{} of {} recordings", shown.len(), all.len()))],
        );
        if self.loaded_id().is_some() {
            items[STOP_SLOT] = button(
                "minecraft:barrier",
                "Stop the replay",
                vec![gray("Back to the overworld")],
            );
        }
        let title = format!(
            "Recordings{}",
            source.map(|s| format!(" of {s}")).unwrap_or_default()
        );
        self.open_menu(viewer, 6, title, items, Screen::Library { slots });
    }

    /// The menu of one recording.
    fn open_details(&mut self, viewer: &PlayerEntry, id: String) {
        let Some(root) = self.replay_library() else {
            return;
        };
        let Some((id, dir)) = self.replay_find(&root, &id) else {
            return self.open_library(viewer);
        };
        let info = Info::read(&dir);
        let mut items = vec![ItemStack::EMPTY; 27];
        items[4] = self.recording_item(&id, &info, "");
        items[LOAD_SLOT] = item(
            "minecraft:lime_wool",
            1,
            text("Load it", NamedColor::Green),
            vec![gray("Paused at the start; play with the hotbar")],
            false,
        );
        items[LOAD_DIVERGENCE_SLOT] = match info.divergence {
            Some(d) => item(
                "minecraft:red_wool",
                1,
                text("Load it at the divergence", NamedColor::Red),
                vec![gray(format!(
                    "Paused at {}, 5 s before tick {d}",
                    clock(before_divergence(d))
                ))],
                true,
            ),
            None => item(
                "minecraft:gray_wool",
                1,
                text("No divergence known", NamedColor::DarkGray),
                vec![],
                false,
            ),
        };
        items[BACK_SLOT] = item(
            "minecraft:arrow",
            1,
            text("Back to the recordings", NamedColor::Yellow),
            vec![],
            false,
        );
        let title = format!("{} · {}", info.source, info.start.replace('_', " "));
        self.open_menu(viewer, 3, title, items, Screen::Details { id });
    }

    /// The menu of the recorded players to follow.
    fn open_players(&mut self, viewer: &PlayerEntry) {
        let State::Running(r) = &self.replay.state else {
            return self.tell(
                &viewer.name,
                vec![text("No replay is loaded", NamedColor::Red)],
            );
        };
        let following = self
            .replay
            .viewers
            .get(&viewer.uuid.0)
            .and_then(|u| u.follow.clone());
        let mut items = vec![ItemStack::EMPTY; 27];
        let mut slots = vec![None; 27];
        for (slot, b) in r
            .bots
            .iter()
            .filter(|b| b.tx.is_some())
            .take(UNFOLLOW_SLOT)
            .enumerate()
        {
            let bedrock = r.recording.info.bedrock.contains(&b.name);
            let mut lore = Vec::new();
            if bedrock {
                lore.push(text(
                    "Bedrock player (not compared with Java Vanilla)",
                    NamedColor::Aqua,
                ));
            }
            let me = following.as_deref() == Some(b.name.as_str());
            lore.push(gray(if me {
                "Following now"
            } else {
                "Click: follow (stays near it)"
            }));
            items[slot] = item(
                "minecraft:player_head",
                1,
                text(
                    if bedrock {
                        format!("{} [Bedrock]", b.name)
                    } else {
                        b.name.clone()
                    },
                    if bedrock {
                        NamedColor::Aqua
                    } else {
                        NamedColor::Yellow
                    },
                ),
                lore,
                me,
            );
            slots[slot] = Some(b.name.clone());
        }
        if following.is_some() {
            items[UNFOLLOW_SLOT] = item(
                "minecraft:barrier",
                1,
                text("Stop following", NamedColor::Yellow),
                vec![],
                false,
            );
        }
        self.open_menu(
            viewer,
            3,
            "Follow a player".to_owned(),
            items,
            Screen::Players { slots },
        );
    }

    fn menu_click(&mut self, viewer: &PlayerEntry, screen: Screen, slot: usize, right: bool) {
        let uuid = viewer.uuid.0;
        match screen {
            Screen::Library { slots } => {
                if let Some(Some(id)) = slots.get(slot) {
                    return self.open_details(viewer, id.clone());
                }
                let sources: Vec<String> = match self.replay_library() {
                    Some(root) => {
                        let mut s: Vec<String> = library(&root)
                            .iter()
                            .map(|(_, dir)| Info::read(dir).source)
                            .collect();
                        s.sort();
                        s.dedup();
                        s
                    }
                    None => Vec::new(),
                };
                let ui = self.replay.viewers.entry(uuid).or_default();
                match slot {
                    PREV_SLOT => ui.page = ui.page.saturating_sub(1),
                    NEXT_SLOT => ui.page += 1,
                    SOURCE_SLOT => {
                        // None, then each source in turn.
                        let at = ui
                            .source
                            .as_ref()
                            .and_then(|s| sources.iter().position(|x| x == s))
                            .map_or(0, |i| i + 1);
                        let n = sources.len() + 1;
                        let next = if right {
                            (at + n - 1) % n
                        } else {
                            (at + 1) % n
                        };
                        ui.source = next.checked_sub(1).map(|i| sources[i].clone());
                        ui.page = 1;
                    }
                    DIVERGENT_SLOT => {
                        ui.divergent = !ui.divergent;
                        ui.page = 1;
                    }
                    STOP_SLOT if self.loaded_id().is_some() => {
                        self.close_menu(viewer);
                        return self.viewer_command(viewer, "stop");
                    }
                    _ => return,
                }
                self.open_library(viewer);
            }
            Screen::Details { id } => match slot {
                LOAD_SLOT => {
                    self.close_menu(viewer);
                    self.viewer_command(viewer, &format!("load {id}"));
                }
                LOAD_DIVERGENCE_SLOT => {
                    let Some(root) = self.replay_library() else {
                        return;
                    };
                    let Some((id, dir)) = self.replay_find(&root, &id) else {
                        return;
                    };
                    match Recording::load(id.clone(), dir) {
                        Ok(recording) => {
                            let Some(target) = recording.before_divergence() else {
                                return;
                            };
                            self.close_menu(viewer);
                            self.tell(
                                &viewer.name,
                                vec![text(
                                    format!("Loading {id} at {}", clock(target)),
                                    NamedColor::Yellow,
                                )],
                            );
                            self.replay_start(recording, Some(target));
                        }
                        Err(e) => self.tell(
                            &viewer.name,
                            vec![text(format!("Cannot load {id}: {e}"), NamedColor::Red)],
                        ),
                    }
                }
                BACK_SLOT => self.open_library(viewer),
                _ => {}
            },
            Screen::Players { slots } => {
                let target = match slots.get(slot) {
                    Some(Some(name)) => Some(name.clone()),
                    _ if slot == UNFOLLOW_SLOT => None,
                    _ => return,
                };
                self.close_menu(viewer);
                let message = match &target {
                    Some(name) => format!("Following {name}"),
                    None => "Following nobody".to_owned(),
                };
                self.replay.viewers.entry(uuid).or_default().follow = target;
                self.tell(&viewer.name, vec![text(message, NamedColor::Yellow)]);
                self.follow_step(std::slice::from_ref(viewer));
            }
        }
    }

    /// Viewers that follow a recorded player and are far from it move near it, facing it.
    fn follow_step(&mut self, viewers: &[PlayerEntry]) {
        let State::Running(r) = &self.replay.state else {
            return;
        };
        let world = r.world;
        let players = self.global.players.snapshot();
        let mut commands = Vec::new();
        let mut gone = Vec::new();
        for v in viewers {
            let Some(name) = self
                .replay
                .viewers
                .get(&v.uuid.0)
                .and_then(|u| u.follow.clone())
            else {
                continue;
            };
            let bot = r.bots.iter().find(|b| b.name == name && b.tx.is_some());
            let at = bot
                .and_then(|b| players.iter().find(|p| p.uuid.0 == b.uuid))
                .and_then(|p| p.presence.read(u64::MAX));
            let Some(at) = at else {
                if bot.is_none() {
                    gone.push((v.uuid.0, v.name.clone(), name));
                }
                continue;
            };
            let here = (v.world == world)
                .then(|| v.presence.read(u64::MAX))
                .flatten()
                .map(|p| p.eye);
            let (dx, dy, dz) = match here {
                Some(h) => (h.x - at.eye.x, h.y - at.eye.y, h.z - at.eye.z),
                None => (0.0, 100.0, 0.0),
            };
            let distance = (dx * dx + dy * dy + dz * dz).sqrt();
            if distance <= 10.0 {
                continue;
            }
            // Four blocks from it on the line to where the viewer was.
            let (ux, uy, uz) = if here.is_some() && distance > 0.01 {
                (dx / distance, dy / distance, dz / distance)
            } else {
                (0.0, 0.6, -0.8)
            };
            let (x, y, z) = (
                at.eye.x + ux * 4.0,
                at.eye.y + uy * 4.0 - EYE,
                at.eye.z + uz * 4.0,
            );
            commands.push(format!(
                "execute in {DIMENSION} run tp {} {x:.2} {y:.2} {z:.2} facing entity {name} eyes",
                v.name
            ));
        }
        for c in commands {
            self.run_quiet_command(&c);
        }
        for (uuid, viewer, name) in gone {
            if let Some(u) = self.replay.viewers.get_mut(&uuid) {
                u.follow = None;
            }
            self.tell(
                &viewer,
                vec![gray(format!("{name} left the recording: following nobody"))],
            );
            self.replay.dirty = true;
        }
    }
}
