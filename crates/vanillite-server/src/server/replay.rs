//! The replay viewer (`debug.replay-library`, `/vanillite replay`, #386): plays a session
//! recording (`session_recording.rs`) again in a world of its own, so people can watch it.
//!
//! `load` copies the recording's world snapshot into the extra world `replay` (with the
//! recorded seed, so chunks outside the snapshot generate as on the recorded server) and
//! freezes the server's ticks; `play` lets them run. Every server tick then plays one recorded
//! tick the way the parity replay does (`vanillite-test/src/session.rs`): the recorded players
//! join as in-process players (`p0`, `p1`, ... with default skins) at their tick with their
//! recorded state, accept the server's teleports and send their recorded packets, and their
//! commands run as `execute as <player> at <player> run ...`. The server computes everything
//! else itself (the `vanilla` profile of the viewer server), and what viewers see is what it
//! computed. A player that left the recording leaves the server.
//!
//! `pause` and `speed` are the server's `tick freeze` and `tick rate`; `seek` forward sprints
//! (`tick sprint`), back it loads the recording again and sprints from its start, then pauses.
//! The library holds one folder per recording (`<port>-<start>/` with `world/`, `meta.json`,
//! `packets.jsonl` and, written by the copy script, `info.json`: `source`, `start`, `players`,
//! `ticks`, `packets`, `verdict`, `divergence_tick`, `marked`).
//!
//! Bedrock players (#434: `bedrock_players` of `meta.json`, or recognised by
//! [`crate::session_recording::bedrock_players`]) replay their recorded packets like the
//! others, but are shown as Bedrock players: the parity replay does not compare them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use vanillite_protocol::text::{ClickEvent, Color, Component, HoverEvent, NamedColor};

use super::Server;
use crate::world::WorldId;

/// The folder (in the server folder) and name of the replay world.
const WORLD: &str = "replay";
const DIMENSION: &str = "minecraft:replay";
/// Recorded ticks the replay runs on after the last entry (`session::TAIL`).
const TAIL: u64 = 20;
/// Ticks `seek divergence` stops before the first divergence the parity replay found.
const BEFORE_DIVERGENCE: u64 = 100;
/// Recordings `list` shows.
const LISTED: usize = 20;

/// The viewer of one server.
#[derive(Default)]
pub(crate) struct Viewer {
    state: State,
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
        "Replay viewer: watch recorded sessions. You watch as a spectator.",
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

    /// The recorded tick just before the first divergence, if the parity replay found one.
    fn before_divergence(&self) -> Option<u64> {
        // Scenario ticks count from 1 at the snapshot.
        self.info
            .divergence
            .map(|d| d.saturating_sub(1).saturating_sub(BEFORE_DIVERGENCE))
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
                server.run_console_command("tick unfreeze");
                format!("Playing from {}", clock(r.tick))
            }),
            ["pause"] => self.replay_control(|server, r| {
                server.run_console_command("tick freeze");
                format!("Paused at {} (tick {})", clock(r.tick), r.tick)
            }),
            ["speed", x] => match x.trim_end_matches('x').parse::<f32>() {
                Ok(x) if (0.05..=50.0).contains(&x) => self.replay_control(|server, _| {
                    server.run_console_command(&format!("tick rate {}", 20.0 * x));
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
                self.run_console_command(&format!("gamemode spectator {who}"));
                self.run_console_command(&format!("tp {who} {name}"));
                vec![text(format!("Following {name}"), NamedColor::Yellow)]
            }
            ["info"] => self.replay_info(),
            ["stop"] => {
                if matches!(self.replay.state, State::Idle) {
                    return err("No replay is loaded".to_owned());
                }
                self.replay_clear(None);
                self.run_console_command("tick rate 20");
                self.run_console_command("tick unfreeze");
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
                        " Parity replay: diverges at tick {d}{} (seek divergence: {})",
                        v.as_deref().map(|v| format!(" - {v}")).unwrap_or_default(),
                        clock(recording.before_divergence().unwrap_or(0))
                    ),
                    NamedColor::Red,
                )
                .click(ClickEvent::RunCommand(
                    "/vanillite replay seek divergence".to_owned(),
                )),
            ),
            (None, Some(v)) => out.push(text(format!(" Parity replay: {v}"), NamedColor::Green)),
            (None, None) => out.push(text(" Parity replay: not yet", NamedColor::Gray)),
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
                self.run_console_command("tick unfreeze");
                self.run_console_command(&format!("tick sprint {ticks}"));
            } else {
                self.run_console_command("tick freeze");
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
        // Nothing ticks in the replay world before its tick 0.
        self.run_console_command("tick freeze");
        self.replay_clear(Some((recording, seek)));
    }

    /// Ends the replay that runs: its players leave, viewers go back to the overworld; then
    /// `next` loads.
    fn replay_clear(&mut self, next: Option<(Recording, Option<u64>)>) {
        let viewers = self.replay_viewers();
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
                        self.run_console_command(&format!(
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
            self.run_console_command(&command);
        }
        if let Some([x, y, z]) = start {
            for viewer in self.global.players.snapshot() {
                self.run_console_command(&format!("gamemode spectator {}", viewer.name));
                self.run_console_command(&format!(
                    "execute in {DIMENSION} run tp {} {x} {} {z}",
                    viewer.name,
                    y + 3.0
                ));
            }
        }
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
                self.run_console_command("tick unfreeze");
                self.run_console_command(&format!("tick sprint {target}"));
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

    /// Plays the recorded tick `replay.tick` (the parity replay's order: joins, the clients'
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
                        self.run_console_command(&format!(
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
            self.run_console_command("tick freeze");
            self.replay_say(text(
                format!("Paused at {} (tick {})", clock(replay.tick), replay.tick),
                NamedColor::Yellow,
            ));
        }
        if replay.tick > replay.recording.end() {
            replay.ended = true;
            self.run_console_command("tick freeze");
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
