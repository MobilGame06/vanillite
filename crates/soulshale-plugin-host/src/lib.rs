//! Native plugin host: loading and validation, event bus, handle tables, lifecycle, crash attribution and slot provider adapters.
//!
//! The server owns one [`PluginHost`]. It
//!
//! 1. discovers and validates the packages in `plugins/` and calls their `load` before the
//!    worlds exist ([`PluginHost::load`]), so plugins can register commands, events and slot
//!    providers;
//! 2. adds the plugins' commands to the command tree ([`PluginHost::register_commands`]) and
//!    hands their providers to the slots ([`PluginHost::take_chunk_generator`]);
//! 3. enables them once the server runs ([`PluginHost::enable_all`]), fires events at the
//!    server's hook points, runs scheduled tasks on their owners, and disables them at
//!    shutdown.
//!
//! The server is reached through two narrow traits it implements: [`ServerAccess`]
//! (thread-safe, server-wide) and [`WorldAccess`] (one world, borrowed by its owner for a
//! call). Everything that crosses into plugin code goes through one guard: the plugin
//! is recorded for crash reports, serialized plugins are locked, re-entrant calls are refused unless
//! the handler allows nesting (to a limited depth),
//! and a contained panic disables the plugin.

mod api;
mod commands;
pub mod crash;
mod events;
mod generator;
mod goals;
pub mod loader;
mod packets;
mod scheduler;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};

use soulshale_abi::{self as abi, Status, status};

pub use commands::{Arg, ArgValue, SUGGEST_PREFIX, Sender};
pub use events::{GameEvent, InteractTarget, LoginOutcome, NewText, PlayerDeath, TextDecision};
pub use generator::PluginPopulator;
pub use generator::{NamedGenerator, PluginGeneratorProvider};
pub use goals::PluginGoal;
pub use loader::{Manifest, Threading};

/// A message for players.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Text<'a> {
    /// Plain text.
    Plain(&'a str),
    /// A JSON text component.
    Json(&'a str),
}

impl<'a> Text<'a> {
    /// The text as given (plain or JSON).
    pub fn as_str(&self) -> &'a str {
        match *self {
            Text::Plain(s) | Text::Json(s) => s,
        }
    }
}

/// A title for a player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Title<'a> {
    /// The title; `None` for none.
    pub title: Option<Text<'a>>,
    /// The subtitle; `None` for none.
    pub subtitle: Option<Text<'a>>,
    /// Ticks to fade in, stay and fade out.
    pub times: [i32; 3],
}

/// A sound for one player ([`soulshale_abi::SoundSpec`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sound<'a> {
    /// The sound event, e.g. `minecraft:entity.experience_orb.pickup`.
    pub sound: &'a str,
    /// The category, an index into `/playsound`'s sources ([`soulshale_abi::sound_source`]).
    pub source: u32,
    /// Where it plays.
    pub pos: [f64; 3],
    /// Volume.
    pub volume: f32,
    /// Pitch.
    pub pitch: f32,
    /// Seed of the variant choice.
    pub seed: i64,
}

/// Particles for one player ([`soulshale_abi::ParticleSpec`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Particles<'a> {
    /// The particle type, e.g. `minecraft:dust`.
    pub particle: &'a str,
    /// Its options (empty for types without).
    pub options: soulshale_nbt::Compound,
    /// Where they appear.
    pub pos: [f64; 3],
    /// Spread or direction.
    pub delta: [f64; 3],
    /// Speed.
    pub speed: f32,
    /// Count.
    pub count: i32,
    /// Visible up to 512 blocks away.
    pub force: bool,
}

/// What the server knows about an online player.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayerInfo {
    /// Its world.
    pub world: u32,
    /// Its game mode ([`soulshale_abi::game_mode`]).
    pub game_mode: u32,
    /// Its operator level, 0 for none.
    pub op_level: u32,
    /// Its latency in milliseconds.
    pub ping: i32,
    /// Its IP address.
    pub address: String,
}

/// What `client_info` reports about a player's client ([`soulshale_abi::ClientInfo`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientFacts {
    /// One of [`soulshale_abi::client_edition`].
    pub edition: u32,
    /// The Java protocol version it speaks.
    pub protocol: i32,
    /// [`soulshale_abi::client_flag`] bits.
    pub flags: u32,
    /// One of [`soulshale_abi::input_mode`].
    pub input_mode: u32,
    /// The Bedrock `DeviceOS` number, 0 for Java.
    pub device_os: i32,
    /// The game version's name, e.g. `1.20.4`.
    pub version: String,
    /// The brand it sent, empty for none.
    pub brand: String,
}

/// Tick statistics ([`soulshale_abi::ServerStats`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ServerStats {
    /// The tick count.
    pub tick: u64,
    /// Average milliseconds per tick.
    pub mspt: f64,
    /// Ticks per second.
    pub tps: f64,
    /// The tick rate.
    pub tick_rate: f64,
    /// Online players.
    pub online: u32,
    /// The player limit.
    pub max_players: u32,
}

/// A change or query of the Vanilla scoreboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScoreboardOp<'a> {
    /// Adds an objective.
    AddObjective {
        /// Its name.
        name: &'a str,
        /// Its criterion, e.g. `dummy`.
        criteria: &'a str,
        /// Its display name.
        display: Text<'a>,
    },
    /// Removes an objective.
    RemoveObjective {
        /// Its name.
        name: &'a str,
    },
    /// Shows an objective in a display slot, or clears the slot.
    Display {
        /// The slot ([`soulshale_abi::display_slot`]).
        slot: u32,
        /// The objective; `None` clears the slot.
        objective: Option<&'a str>,
    },
    /// Reads a score ([`ScoreReply::Score`]).
    GetScore {
        /// The objective.
        objective: &'a str,
        /// The holder.
        holder: &'a str,
    },
    /// Sets a score.
    SetScore {
        /// The objective.
        objective: &'a str,
        /// The holder.
        holder: &'a str,
        /// The value.
        value: i32,
    },
    /// Resets a score.
    ResetScore {
        /// The objective; `None` for all.
        objective: Option<&'a str>,
        /// The holder.
        holder: &'a str,
    },
    /// Adds a team.
    AddTeam {
        /// Its name.
        name: &'a str,
    },
    /// Removes a team.
    RemoveTeam {
        /// Its name.
        name: &'a str,
    },
    /// Puts a holder into a team.
    JoinTeam {
        /// The team.
        team: &'a str,
        /// The holder.
        holder: &'a str,
    },
    /// Takes a holder out of its team.
    LeaveTeam {
        /// The holder.
        holder: &'a str,
    },
    /// Changes a team option as `/team modify`.
    ModifyTeam {
        /// The team.
        team: &'a str,
        /// The option, e.g. `prefix`.
        option: &'a str,
        /// The value.
        value: &'a str,
    },
    /// The team of a holder ([`ScoreReply::Team`]).
    TeamOf {
        /// The holder.
        holder: &'a str,
    },
    /// The team names as a JSON array ([`ScoreReply::Json`]).
    Teams,
    /// A team's options and members as a JSON object ([`ScoreReply::Json`]).
    TeamInfo {
        /// The team.
        team: &'a str,
    },
}

/// The answer of a [`ScoreboardOp`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScoreReply {
    /// Changed.
    Done,
    /// A score.
    Score(i32),
    /// A team name.
    Team(String),
    /// A JSON document.
    Json(String),
}

/// A change of a boss bar; keys are full resource locations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BossBarOp<'a> {
    /// Creates a boss bar.
    Create {
        /// Its key.
        key: &'a str,
        /// Its name.
        name: Text<'a>,
    },
    /// Removes a boss bar.
    Remove {
        /// Its key.
        key: &'a str,
    },
    /// Changes a property ([`soulshale_abi::bossbar_prop`]).
    Set {
        /// Its key.
        key: &'a str,
        /// The property.
        prop: u32,
        /// The value.
        value: i64,
    },
    /// Renames it.
    SetName {
        /// Its key.
        key: &'a str,
        /// The name.
        name: Text<'a>,
    },
    /// Shows or hides it for a player.
    Player {
        /// Its key.
        key: &'a str,
        /// The player.
        player: u128,
        /// Show or hide.
        show: bool,
    },
}

/// A query or change of an access list ([`soulshale_abi::access_list`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessOp<'a> {
    /// The list.
    pub list: u32,
    /// The player.
    pub player: u128,
    /// The player's name, or the IP address for `IP_BAN`.
    pub name: &'a str,
    /// `None` to query; `Some((add, reason))` to change.
    pub change: Option<(bool, &'a str)>,
}

/// A new extra world (`world_create`, Bukkit's `WorldCreator`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldCreator<'a> {
    /// Name and folder.
    pub name: &'a str,
    /// One of [`soulshale_abi::environment`].
    pub environment: u32,
    /// The generator name or dimension key; empty for `normal`.
    pub generator: &'a str,
    /// `None`: random.
    pub seed: Option<i64>,
    /// Whether structures are generated.
    pub structures: bool,
}

/// What a world is (`world_info`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldDescription {
    /// One of [`soulshale_abi::environment`].
    pub environment: u32,
    /// Flags from [`soulshale_abi::world_flag`].
    pub flags: u32,
    /// Its seed.
    pub seed: i64,
    /// Its folder.
    pub folder: String,
}

/// Where an entity is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Location {
    /// The world.
    pub world: u32,
    /// The position.
    pub pos: [f64; 3],
    /// Yaw in degrees.
    pub yaw: f32,
    /// Pitch in degrees.
    pub pitch: f32,
}

/// An NPC a plugin spawns ([`WorldAccess::spawn_npc`], `npc_spawn`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NpcSpawn<'a> {
    /// The entity type (`minecraft:player` for a player NPC).
    pub kind: &'a str,
    /// Where.
    pub pos: [f64; 3],
    /// Yaw in degrees.
    pub yaw: f32,
    /// Pitch in degrees.
    pub pitch: f32,
    /// Its UUID; `None` for a random one.
    pub uuid: Option<u128>,
    /// A player NPC's profile name.
    pub name: &'a str,
    /// A player NPC's profile properties (a JSON array), empty for none.
    pub properties: &'a str,
    /// [`soulshale_abi::npc_flag`] bits.
    pub flags: u32,
}

/// An entity as a box query reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EntityInfo {
    /// Its UUID.
    pub uuid: u128,
    /// Its position.
    pub pos: [f64; 3],
    /// Yaw in degrees.
    pub yaw: f32,
    /// Pitch in degrees.
    pub pitch: f32,
    /// The numeric id of its type.
    pub kind: u32,
}

/// Server-wide services for plugins, callable from any thread.
pub trait ServerAccess: Send + Sync {
    /// UUIDs of the online players.
    fn online_players(&self) -> Vec<u128>;
    /// A player's name.
    fn player_name(&self, player: u128) -> Option<String>;
    /// A player's world index.
    fn player_world(&self, player: u128) -> Option<u32>;
    /// Sends a system message; `false` when the player is offline.
    fn send_message(&self, player: u128, text: Text<'_>) -> bool;
    /// Disconnects a player; `false` when offline.
    fn kick(&self, player: u128, reason: Text<'_>) -> bool;
    /// Sets the header and footer of a player's player list; `false` when offline.
    fn set_tab_list(&self, player: u128, header: Text<'_>, footer: Text<'_>) -> bool;
    /// Sends a system message to everyone and the log.
    fn broadcast(&self, text: Text<'_>);
    /// Whether a player is an operator.
    fn is_operator(&self, player: u128) -> bool;
    /// The dimension key of a world.
    fn world_name(&self, world: u32) -> Option<String>;
    /// The numeric id of a block state text.
    fn block_state_id(&self, state: &str) -> Option<u32>;
    /// The text of a numeric block state id.
    fn block_state_name(&self, state: u32) -> Option<String>;
    /// Whether fire can spread to a block state (`FireBlock.getIgniteOdds` above 0).
    fn block_burnable(&self, _state: u32) -> bool {
        false
    }
    /// The entry names of a data-driven registry in protocol id order, `None` for an unknown one.
    fn registry_entries(&self, _registry: &str) -> Option<Vec<String>> {
        None
    }
    /// The tag names of a registry (`tag` empty) or the entries of one tag, `None` for an
    /// unknown registry or tag.
    fn registry_tag(&self, _registry: &str, _tag: &str) -> Option<Vec<String>> {
        None
    }
    /// The JSON of an entry of a data-driven registry, `None` for an unknown registry or entry.
    fn registry_entry(&self, _registry: &str, _key: &str) -> Option<String> {
        None
    }
    /// Sends an online player its command tree again; `false` when offline.
    fn update_commands(&self, _player: u128) -> bool {
        false
    }
    /// Reserves `count` consecutive network entity ids; the first, `None` when unsupported.
    fn reserve_entity_ids(&self, _count: u32) -> Option<i32> {
        None
    }
    /// The world's `datapacks` folder and the selected data pack ids in load order.
    fn data_packs(&self) -> Option<(PathBuf, Vec<String>)> {
        None
    }
    /// A `soulshale.toml` rule as TOML text.
    fn rule(&self, key: &str) -> Option<String>;
    /// Queues a console command.
    fn run_command(&self, line: &str);
    /// Runs a job on a background thread.
    fn spawn_background(&self, job: Box<dyn FnOnce() + Send>);
    /// Saves and stops the server (a provider failed).
    fn shutdown(&self, reason: &str);
    /// Shows a text above a player's hotbar; `false` when offline.
    fn send_action_bar(&self, _player: u128, _text: Text<'_>) -> bool {
        false
    }
    /// Shows a title to a player; `false` when offline.
    fn send_title(&self, _player: u128, _title: &Title<'_>) -> bool {
        false
    }
    /// Plays a sound to a player; `false` when offline or the sound is no resource location.
    fn play_sound(&self, _player: u128, _sound: &Sound<'_>) -> bool {
        false
    }
    /// Stops sounds (`None`: any) of a category (`None`: all) for a player; `false` when
    /// offline.
    fn stop_sound(&self, _player: u128, _sound: Option<&str>, _source: Option<u32>) -> bool {
        false
    }
    /// Shows particles to a player: [`soulshale_abi::status::INVALID_ARGUMENT`] for an
    /// unknown particle or bad options, [`soulshale_abi::status::NOT_FOUND`] when offline.
    fn spawn_particle(&self, _player: u128, _particles: &Particles<'_>) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// Sends a player to another server; `false` when offline.
    fn transfer(&self, _player: u128, _host: &str, _port: u16) -> bool {
        false
    }
    /// Sends a plugin message to a player; `false` when offline.
    fn send_plugin_message(&self, _player: u128, _channel: &str, _data: &[u8]) -> bool {
        false
    }
    /// Queues a play packet body (`id` + fields) for a player, past the packet listeners with
    /// `skip_listeners`; `false` when offline.
    fn send_packet(&self, _player: u128, _body: Vec<u8>, _skip_listeners: bool) -> bool {
        false
    }
    /// Feeds a serverbound play packet body into a player's connection as if the client sent
    /// it, past the packet listeners with `skip_listeners`. Errors are ABI status codes.
    fn receive_packet(
        &self,
        _player: u128,
        _body: Vec<u8>,
        _skip_listeners: bool,
    ) -> Result<(), i32> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// What the server knows about an online player.
    fn player_info(&self, _player: u128) -> Option<PlayerInfo> {
        None
    }
    /// What the Bedrock frontend knows about a player who joined through it, as the JSON of
    /// `bedrock_player`; `None` for Java players.
    fn bedrock_player(&self, _player: u128) -> Option<String> {
        None
    }
    /// What the server knows about an online player's client (`client_info`).
    fn client_info(&self, _player: u128) -> Option<ClientFacts> {
        None
    }
    /// Sends a Bedrock form's JSON to a player of the Bedrock frontend: the form id, or
    /// `NOT_FOUND`, `INVALID_ARGUMENT` or `ERROR` (too many open forms).
    fn bedrock_send_form(&self, _player: u128, _json: &str) -> Result<u32, Status> {
        Err(soulshale_abi::status::NOT_FOUND)
    }
    /// `player_data_load`: a player's saved data in the current format as uncompressed NBT
    /// with a named root, `Ok(None)` when it has none.
    fn player_data_load(&self, _player: u128) -> Result<Option<Vec<u8>>, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// `player_data_save`: merges the top-level keys of uncompressed named-root NBT into an
    /// offline player's saved data; `WRONG_PHASE` while the player is online or joining.
    fn player_data_save(&self, _player: u128, _nbt: &[u8]) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// Changes or reads the Vanilla scoreboard; changes reach the players with the next
    /// scoreboard flush.
    fn scoreboard(&self, _op: ScoreboardOp<'_>) -> Result<ScoreReply, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// Changes a custom boss bar.
    fn boss_bar(&self, _op: BossBarOp<'_>) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// The custom boss bar keys as a JSON array (`None`), or one boss bar as a JSON object.
    fn boss_bar_query(&self, _key: Option<&str>) -> Result<String, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// Tick statistics.
    fn stats(&self) -> Option<ServerStats> {
        None
    }
    /// Replaces the message of the day of the server list.
    fn set_motd(&self, _motd: Text<'_>) -> bool {
        false
    }
    /// Reads or changes an access list; returns whether the player is (or was changed) on it.
    fn access(&self, _op: AccessOp<'_>) -> Result<bool, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// The time of day of a world.
    fn world_time(&self, _world: u32) -> Option<i64> {
        None
    }
    /// Sets the time of day of a world.
    fn set_world_time(&self, _world: u32, _time: i64) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// The weather of a world; `None` for an unknown world.
    fn weather(&self, _world: u32) -> Option<Weather> {
        None
    }
    /// Sets the weather ([`soulshale_abi::weather`]) for a duration (-1: random).
    fn set_weather(&self, _world: u32, _weather: u32, _duration: i32) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// A game rule's value by name.
    fn game_rule(&self, _name: &str) -> Option<String> {
        None
    }
    /// Sets a game rule.
    fn set_game_rule(&self, _name: &str, _value: &str) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// A component of an item (`{id,count,components}`), defaults of its type included;
    /// `None` when it has none. [`soulshale_abi::status::INVALID_ARGUMENT`] for an unknown
    /// item or component.
    fn item_component(
        &self,
        _item: &soulshale_nbt::Compound,
        _component: &str,
    ) -> Result<Option<soulshale_nbt::Tag>, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// The item with a component set (`None`: removed), the value checked as Vanilla's codec
    /// reads it.
    fn item_set_component(
        &self,
        _item: &soulshale_nbt::Compound,
        _component: &str,
        _value: Option<&soulshale_nbt::Tag>,
    ) -> Result<soulshale_nbt::Compound, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// A plugin was disabled: the server drops what it holds for it (chunk tickets).
    fn plugin_disabled(&self, _plugin: &str) {}
    /// Creates (or loads) an extra world in the next global phase; its world index.
    fn create_world(&self, _world: &WorldCreator<'_>) -> Result<u32, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// Loads the extra world of a folder in the next global phase; its world index.
    fn load_world(&self, _name: &str) -> Result<u32, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// Unloads an extra world in the next global phase.
    fn unload_world(&self, _world: u32, _save: bool) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// The number of world indices, loaded or not.
    fn world_count(&self) -> u32 {
        0
    }
    /// What a world is.
    fn world_info(&self, _world: u32) -> Option<WorldDescription> {
        None
    }
    /// Moves an online player to a place in any loaded world.
    fn move_player(&self, _player: u128, _to: Location) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
    /// Queues `task` for a world's owner, run between the world's ticks (the batch block
    /// functions from plugin threads); `false` for an unknown or unloaded world. A task that
    /// cannot run any more (the world unloads, the server stops) is dropped unrun.
    fn run_on_world(&self, _world: u32, _task: WorldTask) -> bool {
        false
    }
}

/// Work for a world's owner ([`ServerAccess::run_on_world`]).
pub type WorldTask = Box<dyn FnOnce(&mut dyn WorldAccess) + Send>;

/// One section of a batch read ([`WorldAccess::read_chunk`]), filled by the world.
#[derive(Debug)]
pub struct SectionRead<'a> {
    /// Section Y.
    pub y: i32,
    /// Room for 4096 block state ids; the first `palette_len` are written.
    pub palette: &'a mut [u32],
    /// Entries of `palette` written.
    pub palette_len: u32,
    /// 4096 indices into `palette`, at `(y * 16 + z) * 16 + x`.
    pub indices: &'a mut [u16],
    /// 64 biome ids at `(y * 4 + z) * 4 + x`, when wanted.
    pub biomes: Option<&'a mut [u32]>,
}

/// A batch read of one chunk ([`soulshale_abi::ChunkData`]).
#[derive(Debug)]
pub struct ChunkRead<'a> {
    /// Chunk X.
    pub x: i32,
    /// Chunk Z.
    pub z: i32,
    /// Load the chunk first when it is not loaded ([`soulshale_abi::batch_flag::LOAD`]).
    pub load: bool,
    /// The sections to read.
    pub sections: Vec<SectionRead<'a>>,
    /// The chunk's block entities (`/data get block`), when wanted (`Some`, filled by the world).
    pub block_entities: Option<Vec<soulshale_nbt::Compound>>,
}

/// One section of a batch write ([`WorldAccess::write_chunk`]); checked by the host: indices
/// are inside the palette.
#[derive(Clone, Copy, Debug)]
pub struct SectionWrite<'a> {
    /// Section Y.
    pub y: i32,
    /// Block state ids; [`soulshale_abi::limits::NO_BLOCK`] keeps the block.
    pub palette: &'a [u32],
    /// 4096 indices into `palette`, at `(y * 16 + z) * 16 + x`; `None` writes no blocks.
    pub indices: Option<&'a [u16]>,
    /// 64 biome ids at `(y * 4 + z) * 4 + x` ([`soulshale_abi::limits::NO_BLOCK`] keeps one).
    pub biomes: Option<&'a [u32]>,
}

/// A batch write of one chunk ([`soulshale_abi::ChunkData`]).
#[derive(Debug)]
pub struct ChunkWrite<'a> {
    /// Chunk X.
    pub x: i32,
    /// Chunk Z.
    pub z: i32,
    /// Load the chunk first when it is not loaded ([`soulshale_abi::batch_flag::LOAD`]).
    pub load: bool,
    /// Vanilla's updates for every changed block ([`soulshale_abi::batch_flag::UPDATE`]).
    pub update: bool,
    /// The sections to write.
    pub sections: Vec<SectionWrite<'a>>,
    /// Block entity data to merge after the blocks, with absolute `x`, `y`, `z`.
    pub block_entities: Vec<soulshale_nbt::Compound>,
}

/// A plugin menu to open (`menu_open`).
#[derive(Clone, Copy, Debug)]
pub struct Menu<'a> {
    /// The menu type, e.g. `minecraft:generic_9x3`.
    pub menu_type: &'a str,
    /// The title.
    pub title: Text<'a>,
    /// The items as an SNBT list of stacks with `Slot`; empty for none.
    pub items: &'a str,
}

/// Every loaded world, for callbacks of the global owner (`enable`, global tasks): the server
/// thread between ticks, while no world ticks. Such a callback may read and change any world,
/// as Bukkit's main thread can.
pub trait GlobalWorlds {
    /// Borrows every loaded world from its owner. The host calls it before the first callback
    /// that may use them and outside of every plugin call, so an owner that is in a plugin call
    /// finishes it first. The server gets the worlds back when it drops this value.
    fn lend(&mut self);

    /// Runs `f` with a loaded world (after [`GlobalWorlds::lend`]);
    /// [`soulshale_abi::status::NOT_FOUND`] when there is none with that index.
    fn with_world(
        &mut self,
        world: u32,
        f: &mut dyn FnMut(&mut dyn WorldAccess) -> Status,
    ) -> Status;

    /// Opens an extra world now, created from `creator` when its folder holds none and
    /// `create`, and lends it as well; its world index (`world_open`). Its
    /// [`soulshale_abi::event::WORLD_LOAD`] follows in the next global phase.
    fn open_world(&mut self, creator: &WorldCreator<'_>, create: bool) -> Result<u32, Status>;
}

/// No worlds: a host without a game (tests, tools).
#[derive(Debug, Default)]
pub struct NoWorlds;

impl GlobalWorlds for NoWorlds {
    fn lend(&mut self) {}

    fn with_world(
        &mut self,
        _world: u32,
        _f: &mut dyn FnMut(&mut dyn WorldAccess) -> Status,
    ) -> Status {
        soulshale_abi::status::NOT_FOUND
    }

    fn open_world(&mut self, _creator: &WorldCreator<'_>, _create: bool) -> Result<u32, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
}

/// One world, borrowed by its owner for the duration of a plugin call.
/// A chunk captured on its world's owner ([`WorldAccess::chunk_capture`]), completed on another
/// thread.
pub trait ChunkCaptured: Send {
    /// The chunk as Vanilla's chunk NBT (a named root with an empty name, uncompressed);
    /// `None` for a chunk that was never saved. May wait for storage.
    fn nbt(self: Box<Self>) -> Result<Option<Vec<u8>>, Status>;
}

pub trait WorldAccess {
    /// The world's index.
    fn id(&self) -> u32;
    /// The block state at a position as text; `None` outside loaded chunks.
    fn block(&self, pos: [i32; 3]) -> Option<String>;
    /// Sets a block state from text with Vanilla's updates.
    fn set_block(&mut self, pos: [i32; 3], state: &str) -> Result<(), Status>;
    /// A player's position in this world.
    fn player_position(&self, player: u128) -> Option<[f64; 3]>;
    /// Whether an entity is in this world.
    fn has_entity(&self, entity: u128) -> bool;
    /// The numeric block state id at a position; `None` outside loaded chunks.
    fn block_id(&self, pos: [i32; 3]) -> Option<u32>;
    /// Sets a block state by numeric id; returns whether the block changed.
    /// [`soulshale_abi::status::INVALID_ARGUMENT`] for an unknown id,
    /// [`soulshale_abi::status::NOT_FOUND`] outside loaded chunks.
    fn set_block_id(&mut self, pos: [i32; 3], state: u32, mode: SetMode) -> Result<bool, Status>;

    /// The block state ids of a box into `out` (its volume, in [`BlockBox`] order);
    /// [`soulshale_abi::limits::NO_BLOCK`] outside loaded chunks.
    fn blocks(&self, area: BlockBox, out: &mut [u32]) {
        for (pos, slot) in area.positions().zip(out) {
            *slot = self
                .block_id(pos)
                .unwrap_or(soulshale_abi::limits::NO_BLOCK);
        }
    }

    /// Sets the block states of a box from `states` (its volume, in [`BlockBox`] order),
    /// skipping [`soulshale_abi::limits::NO_BLOCK`] and positions outside loaded chunks;
    /// returns how many blocks changed. Every id is checked before the first block changes.
    fn set_blocks(
        &mut self,
        area: BlockBox,
        states: &[u32],
        mode: SetMode,
    ) -> Result<usize, Status>;

    /// The persistent data (`BukkitValues`) of an entity of this world (players too), for
    /// reading; [`soulshale_abi::status::NOT_FOUND`] when the entity is not here.
    fn entity_data(&self, _entity: u128) -> Result<Option<&soulshale_nbt::Compound>, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The persistent data of an entity of this world, for changing (created when missing,
    /// dropped by the server when left empty); [`soulshale_abi::status::NOT_FOUND`] when the
    /// entity is not here.
    fn entity_data_mut(&mut self, _entity: u128) -> Result<&mut soulshale_nbt::Compound, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// A property ([`soulshale_abi::player_prop`]) of a player of this world.
    fn player_get(&self, _player: u128, _prop: u32) -> Result<f64, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Changes a property of a player of this world.
    fn player_set(&mut self, _player: u128, _prop: u32, _value: f64) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// A statistic of a player of this world by its criteria name.
    fn player_statistic(&self, _player: u128, _name: &str) -> Result<i32, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Sets a statistic of a player of this world.
    fn player_set_statistic(
        &mut self,
        _player: u128,
        _name: &str,
        _value: i32,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Where an entity (or player) of this world is.
    fn entity_location(&self, _entity: u128) -> Result<Location, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The type of an entity of this world, e.g. `minecraft:zombie`.
    fn entity_type(&self, _entity: u128) -> Result<String, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Loads (or generates) a chunk now (`chunk_load`).
    fn load_chunk(&mut self, _x: i32, _z: i32) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The world's spawn (`world_spawn`).
    fn spawn(&self) -> Result<Location, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Sets the world's spawn (`world_set_spawn`).
    fn set_spawn(&mut self, _pos: [f64; 3], _yaw: f32, _pitch: f32) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Teleports an entity of this world (players also to another world).
    fn teleport(&mut self, _entity: u128, _to: Location) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Sets an entity's motion.
    fn set_velocity(&mut self, _entity: u128, _velocity: [f64; 3]) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Spawns an entity as `/summon` does; returns its UUID.
    fn spawn_entity(
        &mut self,
        _kind: &str,
        _pos: [f64; 3],
        _nbt: &soulshale_nbt::Compound,
    ) -> Result<u128, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Removes an entity (not a player).
    fn remove_entity(&mut self, _entity: u128) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The entities within `radius` of `center`, nearest first, optionally of one type.
    fn entities_near(&self, _center: [f64; 3], _radius: f64, _kind: Option<&str>) -> Vec<u128> {
        Vec::new()
    }

    /// Calls `found` for every entity whose bounding box intersects the box from `min` to
    /// `max`, in section order, optionally of one type (an unknown type finds nothing).
    fn entities_in_box(
        &self,
        _min: [f64; 3],
        _max: [f64; 3],
        _kind: Option<&str>,
        _found: &mut dyn FnMut(EntityInfo),
    ) {
    }

    /// An entity's data as `/data get entity` shows it.
    fn entity_nbt(&self, _entity: u128) -> Result<soulshale_nbt::Compound, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Merges data into an entity as `/data merge entity` (not players).
    fn merge_entity_nbt(
        &mut self,
        _entity: u128,
        _nbt: &soulshale_nbt::Compound,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Gives a living entity an effect ([`soulshale_abi::effect_flag`] flags).
    fn add_effect(
        &mut self,
        _entity: u128,
        _effect: &str,
        _duration: i32,
        _amplifier: i32,
        _flags: u32,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Removes an effect (`None`: all) from a living entity.
    fn remove_effect(&mut self, _entity: u128, _effect: Option<&str>) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Gives a player an item (its NBT form, `{id, count, components}`) as `/give` does.
    fn give_item(&mut self, _player: u128, _item: &soulshale_nbt::Compound) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The item in a slot (named as `/item` does) of an entity, in its NBT form; empty for
    /// an empty slot.
    fn item(&self, _entity: u128, _slot: &str) -> Result<soulshale_nbt::Compound, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Puts an item (its NBT form; empty for none) into a slot of an entity.
    fn set_item(
        &mut self,
        _entity: u128,
        _slot: &str,
        _item: &soulshale_nbt::Compound,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The block entity at a position as `/data get block` shows it.
    fn block_entity_nbt(&self, _pos: [i32; 3]) -> Result<soulshale_nbt::Compound, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Merges data into a block entity as `/data merge block`; Bukkit's persistent data
    /// (`PublicBukkitValues`) and other servers' keys replace the old value instead.
    fn merge_block_entity_nbt(
        &mut self,
        _pos: [i32; 3],
        _nbt: &soulshale_nbt::Compound,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Grants or revokes a player's advancement criterion (`None`: all criteria).
    fn set_advancement(
        &mut self,
        _player: u128,
        _advancement: &str,
        _criterion: Option<&str>,
        _grant: bool,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Whether a player has completed an advancement.
    fn advancement_done(&self, _player: u128, _advancement: &str) -> Result<bool, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// A property ([`soulshale_abi::entity_prop`]) of an entity of this world (players too).
    fn entity_get(&self, _entity: u128, _prop: u32) -> Result<f64, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Changes a property of an entity of this world.
    fn entity_set(&mut self, _entity: u128, _prop: u32, _value: f64) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// An entity's custom name as JSON; `None` without one.
    fn entity_name(&self, _entity: u128) -> Result<Option<String>, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Sets (`None`: removes) an entity's custom name.
    fn set_entity_name(&mut self, _entity: u128, _name: Option<Text<'_>>) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The passengers of an entity, the controlling one first.
    fn passengers(&self, _entity: u128) -> Result<Vec<u128>, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The vehicle of an entity; `None` when it rides nothing.
    fn vehicle(&self, _entity: u128) -> Result<Option<u128>, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The players an entity is shown to (after the last tracker update).
    fn viewers(&self, _entity: u128) -> Result<Vec<u128>, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The modifiers of an attribute of a living entity as the JSON of
    /// `entity_attribute_modifiers`.
    fn attribute_modifiers(&self, _entity: u128, _attribute: &str) -> Result<String, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Mounts `passenger` on `vehicle` as `/ride mount`.
    fn mount(&mut self, _passenger: u128, _vehicle: u128) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Dismounts an entity as `/ride dismount`.
    fn dismount(&mut self, _passenger: u128) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// An attribute of a living entity: its base and its value.
    fn attribute(&self, _entity: u128, _attribute: &str) -> Result<(f64, f64), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Sets an attribute's base value.
    fn set_attribute_base(
        &mut self,
        _entity: u128,
        _attribute: &str,
        _value: f64,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Adds (`Some((amount, operation))`, operation from [`soulshale_abi::attribute_op`]) or
    /// removes (`None`) the attribute modifier `id` (a full resource location).
    fn attribute_modifier(
        &mut self,
        _entity: u128,
        _attribute: &str,
        _id: &str,
        _change: Option<(f64, u32)>,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The target of a mob; `None` for none.
    fn mob_target(&self, _mob: u128) -> Result<Option<u128>, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Sets (`None`: forgets) the target of a mob, with the target event.
    fn set_mob_target(&mut self, _mob: u128, _target: Option<u128>) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Lets a mob walk to a position (speed modifier; 0 or less stops it).
    /// [`soulshale_abi::status::NOT_FOUND`] when no path is found.
    fn navigate(&mut self, _mob: u128, _to: [f64; 3], _speed: f64) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Spawns an NPC; returns its UUID.
    fn spawn_npc(&mut self, _npc: &NpcSpawn<'_>) -> Result<u128, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Changes a player NPC's profile (name, properties as JSON).
    fn set_npc_profile(
        &mut self,
        _npc: u128,
        _name: &str,
        _properties: &str,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Lets a mob walk straight towards a position for one AI tick (speed modifier).
    fn move_to(&mut self, _mob: u128, _to: [f64; 3], _speed: f64) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// A mob's melee attack on an entity; whether it hit.
    fn attack(&mut self, _mob: u128, _target: u128) -> Result<bool, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Adds a plugin goal to a mob; returns its id.
    fn add_goal(&mut self, _mob: u128, _goal: PluginGoal) -> Result<u64, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Removes a plugin goal of a mob.
    fn remove_goal(&mut self, _mob: u128, _goal: u64) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Removes a mob's Vanilla goals ([`soulshale_abi::goal_clear`] bits).
    fn clear_goals(&mut self, _mob: u128, _which: u32) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The biome at a position, e.g. `minecraft:plains`.
    fn biome(&self, _pos: [i32; 3]) -> Result<String, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Sets the biome of a box as `/fillbiome`.
    fn set_biome(&mut self, _area: BlockBox, _biome: &str) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The sky and block light at a position.
    fn light(&self, _pos: [i32; 3]) -> Result<(u32, u32), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// How far a chunk is loaded ([`soulshale_abi::chunk_state`]).
    fn chunk_state(&self, _x: i32, _z: i32) -> Result<u32, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Captures a chunk to be read on another thread (`chunk_capture`).
    fn chunk_capture(&self, _x: i32, _z: i32) -> Result<Box<dyn ChunkCaptured>, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Force-loads a chunk (`true`) or ends it, as `/forceload`.
    fn force_load(&mut self, _x: i32, _z: i32, _on: bool) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Adds (`true`) or removes a plugin's ticket on a chunk.
    fn chunk_ticket(&mut self, _plugin: &str, _x: i32, _z: i32, _add: bool) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The world border.
    fn border(&self) -> Result<soulshale_abi::BorderInfo, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Changes the world border as `/worldborder`.
    fn set_border(&mut self, _border: &soulshale_abi::BorderInfo) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// An explosion as TNT makes it ([`soulshale_abi::explode_flag`] bits).
    fn explode(
        &mut self,
        _center: [f64; 3],
        _power: f32,
        _flags: u32,
        _source: Option<u128>,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The nearest hit of a ray ([`soulshale_abi::raytrace_flag`] bits).
    fn raytrace(
        &self,
        _from: [f64; 3],
        _to: [f64; 3],
        _flags: u32,
        _ignore: Option<u128>,
    ) -> Result<soulshale_abi::RayHit, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The block collision boxes (and the border's with `border`) that intersect `area`
    /// (`collision_boxes`), each as `[min x, min y, min z, max x, max y, max z]`.
    fn collision_boxes(
        &self,
        _area: [f64; 6],
        _border: bool,
        _out: &mut Vec<[f64; 6]>,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// What `area` overlaps (`box_check`): [`soulshale_abi::box_hit`] bits.
    fn box_check(&self, _area: [f64; 6], _border: bool) -> Result<u32, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// `Entity.collide` of a box (`collide_move`): the movement left and
    /// [`soulshale_abi::move_flag`] bits.
    fn collide_move(
        &self,
        _bounds: [f64; 6],
        _movement: [f64; 3],
        _step_height: f32,
        _on_ground: bool,
    ) -> Result<([f64; 3], u32), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// A player's movement state (`player_state`); the host sets `size`.
    fn player_state(&self, _player: u128) -> Result<soulshale_abi::PlayerState, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Opens a plugin menu for a player; returns the container id.
    fn open_menu(&mut self, _player: u128, _menu: &Menu<'_>) -> Result<u32, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// The item in a slot of a player's open menu (`{}` for none).
    fn menu_item(&self, _player: u128, _slot: u32) -> Result<soulshale_nbt::Compound, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Puts an item (empty compound: none) into a slot of a player's open menu.
    fn set_menu_item(
        &mut self,
        _player: u128,
        _slot: u32,
        _item: &soulshale_nbt::Compound,
    ) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Closes a player's open menu.
    fn close_menu(&mut self, _player: u128) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Reads whole sections of a chunk (`chunk_read`).
    fn read_chunk(&mut self, _read: &mut ChunkRead<'_>) -> Result<(), Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }

    /// Writes whole sections of a chunk (`chunk_write`); the number of blocks that changed.
    fn write_chunk(&mut self, _write: &ChunkWrite<'_>) -> Result<u32, Status> {
        Err(soulshale_abi::status::UNSUPPORTED)
    }
}

/// How plugin block changes update the world ([`soulshale_abi::set_mode`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetMode {
    /// Vanilla's `setBlock` with neighbour and shape updates.
    Update,
    /// No neighbour and shape updates; clients still see the change.
    NoPhysics,
}

impl SetMode {
    /// From [`soulshale_abi::set_mode`]; `None` for unknown values.
    pub fn from_abi(mode: u32) -> Option<SetMode> {
        match mode {
            soulshale_abi::set_mode::UPDATE => Some(SetMode::Update),
            soulshale_abi::set_mode::NO_PHYSICS => Some(SetMode::NoPhysics),
            _ => None,
        }
    }
}

/// A box of block positions, both corners inclusive; its blocks are ordered by Y, then Z,
/// then X (X fastest), as [`soulshale_abi::BlockBox`] arrays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockBox {
    /// The lowest corner.
    pub min: [i32; 3],
    /// The highest corner.
    pub max: [i32; 3],
}

impl BlockBox {
    /// The positions in array order.
    pub fn positions(self) -> impl Iterator<Item = [i32; 3]> {
        let [x0, y0, z0] = self.min;
        let [x1, y1, z1] = self.max;
        (y0..=y1).flat_map(move |y| (z0..=z1).flat_map(move |z| (x0..=x1).map(move |x| [x, y, z])))
    }
}

/// A plugin as `/plugins`, `/version <plugin>` and Query show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginEntry {
    /// The section it is listed under: `None` for native Soulshale plugins, else the group the
    /// hosting plugin reported (`Bukkit`).
    pub group: Option<String>,
    /// Its name.
    pub name: String,
    /// Its version.
    pub version: String,
    /// Its description; may be empty.
    pub description: String,
    /// Its authors.
    pub authors: Vec<String>,
    /// Its website; may be empty.
    pub website: String,
    /// Whether it is enabled.
    pub enabled: bool,
}

/// Settings of the host (`plugins.*` in `soulshale.toml`).
#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// Load plugins at all.
    pub enabled: bool,
    /// Skip a plugin that crashed the server at the last run (same build).
    pub safe_mode_after_crash: bool,
    /// Development mode: `soulshale plugin reload <id>` loads a new build at runtime.
    pub development: bool,
    /// Pinned SHA-256 hashes: `id=hex,id=hex`.
    pub pins: String,
    /// The server's data version (providers and plugins built for another one are refused).
    pub data_version: i32,
    /// Provides Mojang's server jar (`vanilla_server_jar`); `None` when the server has none.
    pub server_jar: Option<ServerJar>,
}

/// A world's weather (`world_weather`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Weather {
    /// One of [`soulshale_abi::weather`].
    pub weather: u32,
    /// `rainTime`.
    pub rain_time: i32,
    /// `thunderTime`.
    pub thunder_time: i32,
    /// `clearWeatherTime`.
    pub clear_time: i32,
}

/// Returns the path of Mojang's server jar, downloading it first when needed.
#[derive(Clone)]
pub struct ServerJar(pub Arc<dyn Fn() -> Result<PathBuf, String> + Send + Sync>);

impl std::fmt::Debug for ServerJar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServerJar")
    }
}

/// A token of the current thread, never 0 and unique among threads (for [`SerialLock`]).
fn thread_token() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    thread_local! {
        static TOKEN: usize = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    TOKEN.with(|t| *t)
}

/// The lock of a serialized plugin, re-entrant for the thread holding it (nested calls).
///
/// Plugin A on one thread may call into B (an event, a command, a permission check) while B on
/// another thread calls into A. Blocking both would hang the server, so a thread that finds the
/// lock held registers in [`WAITS`] and refuses the call instead when the holder waits, directly
/// or through other threads, for a lock this thread holds. An uncontended lock never touches
/// [`WAITS`].
#[derive(Debug, Default)]
pub(crate) struct SerialLock {
    lock: Mutex<()>,
    /// [`thread_token`] of the holding thread, 0 when free.
    holder: std::sync::atomic::AtomicUsize,
}

/// A held [`SerialLock`]; `None` inside for a nested call of the holding thread.
pub(crate) struct SerialGuard<'a> {
    lock: &'a SerialLock,
    guard: Option<std::sync::MutexGuard<'a, ()>>,
}

/// Threads blocked on a held [`SerialLock`]: (thread token, the lock it waits for).
struct Waits(Vec<(usize, *const SerialLock)>);

// SAFETY: the pointers are only read under the mutex of [`WAITS`]; see [`closes_cycle`].
unsafe impl Send for Waits {}

static WAITS: Mutex<Waits> = Mutex::new(Waits(Vec::new()));

impl SerialLock {
    /// Locks it for this thread; `None` when waiting for the holder would deadlock.
    fn lock(&self) -> Option<SerialGuard<'_>> {
        let me = thread_token();
        // Only this thread stores its own token, so equality cannot race.
        if self.holder.load(Ordering::Acquire) == me {
            return Some(SerialGuard {
                lock: self,
                guard: None,
            });
        }
        let guard = match self.lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => self.wait(me)?,
        };
        self.holder.store(me, Ordering::Release);
        Some(SerialGuard {
            lock: self,
            guard: Some(guard),
        })
    }

    /// Blocks until the lock is free, unless that closes a wait cycle.
    fn wait(&self, me: usize) -> Option<std::sync::MutexGuard<'_, ()>> {
        {
            let mut waits = WAITS.lock().unwrap_or_else(PoisonError::into_inner);
            if closes_cycle(&waits.0, self, me) {
                return None;
            }
            waits.0.push((me, std::ptr::from_ref(self)));
        }
        let guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        WAITS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .retain(|&(thread, _)| thread != me);
        Some(guard)
    }
}

/// Whether thread `me` waiting for `lock` closes a cycle: its holder waits for a lock whose
/// holder waits ... for a lock `me` holds. Every thread of a cycle registered in [`WAITS`]
/// after storing its holder tokens, so the last one to join a cycle sees all of it.
fn closes_cycle(waits: &[(usize, *const SerialLock)], mut lock: &SerialLock, me: usize) -> bool {
    for _ in 0..=waits.len() {
        let holder = lock.holder.load(Ordering::Acquire);
        if holder == me {
            return true;
        }
        let Some(&(_, next)) = waits.iter().find(|&&(thread, _)| thread == holder) else {
            return false;
        };
        // SAFETY: a registered lock is borrowed by its waiting thread until that thread removes
        // the entry, which needs the mutex of `WAITS` the caller holds.
        lock = unsafe { &*next };
    }
    false
}

impl Drop for SerialGuard<'_> {
    fn drop(&mut self) {
        if let Some(guard) = self.guard.take() {
            // Cleared before the unlock, so the next holder's token is never overwritten.
            self.lock.holder.store(0, Ordering::Release);
            drop(guard);
        }
    }
}

const LOADING: u8 = 0;
const RUNNING: u8 = 1;

/// A pointer that may cross threads (plugin user data; the plugin guarantees its use).
#[derive(Clone, Copy, Debug)]
pub(crate) struct SendPtr(pub(crate) *mut std::ffi::c_void);

// SAFETY: user data belongs to the plugin, which declares how it may be used (threading mode).
unsafe impl Send for SendPtr {}
// SAFETY: as above.
unsafe impl Sync for SendPtr {}

/// A loaded plugin. Never unloaded: its library stays mapped until the process ends.
pub(crate) struct Plugin {
    pub(crate) manifest: Manifest,
    pub(crate) local: u32,
    pub(crate) abi_id: abi::PluginId,
    pub(crate) data_dir: PathBuf,
    pub(crate) sha256: String,
    pub(crate) info: abi::PluginInfo,
    pub(crate) tag: &'static crash::Tag,
    serialized: Option<SerialLock>,
    pub(crate) enabled: AtomicBool,
    pub(crate) config: Mutex<Option<toml::Table>>,
    /// Refused calls already logged: (why, event kind or `u32::MAX`).
    refused: Mutex<std::collections::HashSet<(crash::Refused, u32)>>,
}

// SAFETY: `info` points to static data and functions of the plugin's library, which is never
// unloaded.
unsafe impl Send for Plugin {}
// SAFETY: as above; mutable state is behind atomics and locks.
unsafe impl Sync for Plugin {}

impl std::fmt::Debug for Plugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugin")
            .field("id", &self.manifest.id)
            .field("version", &self.manifest.version)
            .finish_non_exhaustive()
    }
}

impl Plugin {
    /// The plugin's id.
    pub(crate) fn id(&self) -> &str {
        &self.manifest.id
    }

    /// Calls into the plugin: records it for crash reports, holds its lock in serialized mode,
    /// refuses re-entrant calls and disables it when it panicked. `what` names the call in logs.
    pub(crate) fn call(&self, what: &str, f: impl FnOnce() -> Status) -> Status {
        if !self.enabled.load(Ordering::Acquire) {
            return status::DISABLED;
        }
        self.enter(what, None, true, f)
    }

    /// [`Plugin::call`] without the lock of a serialized plugin (a listener it registered with
    /// [`abi::packet_listen::CONCURRENT`]). Holding no lock, the call adds no edge to the wait
    /// graph of the deadlock check; calls back into the plugin from it lock as usual.
    pub(crate) fn call_unlocked(&self, what: &str, f: impl FnOnce() -> Status) -> Status {
        if !self.enabled.load(Ordering::Acquire) {
            return status::DISABLED;
        }
        self.enter(what, None, false, f)
    }

    /// [`Plugin::call`] of an event handler of `kind`; it may nest into a call of the plugin
    /// running on this thread when subscribed with [`abi::subscribe_flag::NESTED`].
    pub(crate) fn call_event(&self, kind: u32, nested: bool, f: impl FnOnce() -> Status) -> Status {
        if !self.enabled.load(Ordering::Acquire) {
            return status::DISABLED;
        }
        self.enter("an event handler", Some((kind, nested)), true, f)
    }

    /// [`Plugin::call`] also for a disabled plugin (cleanup: `disable`, dropping user data).
    pub(crate) fn call_always(&self, what: &str, f: impl FnOnce() -> Status) -> Status {
        self.enter(what, None, true, f)
    }

    fn enter(
        &self,
        what: &str,
        event: Option<(u32, bool)>,
        locked: bool,
        f: impl FnOnce() -> Status,
    ) -> Status {
        let nested = event.is_some_and(|(_, n)| n);
        let _entered = match crash::enter(self.tag, nested) {
            Ok(entered) => entered,
            Err(refused) => return self.refuse(refused, what, event),
        };
        let serial = self.serialized.as_ref().filter(|_| locked);
        let _lock = match serial.map(SerialLock::lock) {
            Some(None) => return self.refuse(crash::Refused::Deadlock, what, event),
            lock => lock,
        };
        let result = f();
        if result == status::PANICKED && self.enabled.swap(false, Ordering::AcqRel) {
            log::error!(
                "Plugin {} panicked in {what} and is disabled; the server keeps running",
                self.id()
            );
        }
        result
    }

    /// Drops a refused call, logged once per reason and event kind.
    fn refuse(&self, why: crash::Refused, what: &str, event: Option<(u32, bool)>) -> Status {
        let kind = event.map_or(u32::MAX, |(k, _)| k);
        let first = self
            .refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((why, kind));
        if first {
            match why {
                crash::Refused::TooDeep => log::warn!(
                    "Plugin {} was called {} calls deep ({what}); the call is dropped \
                     (logged once)",
                    self.id(),
                    abi::limits::MAX_CALL_DEPTH
                ),
                crash::Refused::Reentered => log::warn!(
                    "Plugin {} was called again while in a call ({what}); the call is \
                     dropped (logged once)",
                    self.id()
                ),
                crash::Refused::Deadlock => log::error!(
                    "Plugin {} was called ({what}) while it runs on another thread that waits \
                     for a plugin this thread is in (this thread: {}); the call is dropped, \
                     waiting would deadlock (logged once)",
                    self.id(),
                    crash::current_chain().join(" -> ")
                ),
            }
        }
        status::WRONG_PHASE
    }

    /// Calls a provider of the plugin: attributed like any call, but without the plugin lock
    /// (providers are thread-safe by contract) and regardless of the enabled flag.
    pub(crate) fn call_provider(&self, f: impl FnOnce() -> Status) -> Status {
        let _entered = crash::enter(self.tag, true);
        f()
    }
}

/// An event subscription.
#[derive(Clone, Debug)]
pub(crate) struct Subscriber {
    pub(crate) plugin: u32,
    pub(crate) priority: i32,
    /// [`abi::subscribe_flag`] bits.
    pub(crate) flags: u32,
    pub(crate) callback: abi::EventFn,
    pub(crate) user: SendPtr,
}

/// A service a plugin offers to others.
#[derive(Debug)]
pub(crate) struct Service {
    pub(crate) plugin: u32,
    pub(crate) name: String,
    pub(crate) version: u32,
    pub(crate) table: SendPtr,
}

/// The permission provider.
#[derive(Debug)]
pub(crate) struct PermissionProvider {
    pub(crate) plugin: u32,
    pub(crate) check: abi::PermissionFn,
    pub(crate) user: SendPtr,
}

/// State of one host, shared with the C functions through [`HOSTS`].
pub(crate) struct Inner {
    pub(crate) index: u16,
    pub(crate) dir: PathBuf,
    pub(crate) settings: Settings,
    pub(crate) plugins: RwLock<Vec<Arc<Plugin>>>,
    phase: AtomicU8,
    /// Local index + 1 of the plugin being reloaded (its registrations replace the old ones).
    reloading: AtomicU32,
    pub(crate) events: events::Events,
    pub(crate) packets: packets::Packets,
    pub(crate) commands: commands::Commands,
    pub(crate) permission: RwLock<Option<PermissionProvider>>,
    /// Registered permission nodes with their [`abi::permission_default`].
    pub(crate) permission_defaults: RwLock<HashMap<String, u32>>,
    /// Services by registration order.
    pub(crate) services: RwLock<Vec<Service>>,
    /// Plugins that plugins host (`set_hosted_plugins`), by the hosting plugin.
    pub(crate) hosted: RwLock<Vec<(u32, Vec<PluginEntry>)>>,
    /// Plugin message channels: (plugin, channel).
    pub(crate) channels: RwLock<Vec<(u32, String)>>,
    pub(crate) generator: Mutex<Option<(u32, abi::ChunkGeneratorProvider)>>,
    /// Named generators (`register_generator`): name, plugin, provider.
    pub(crate) named_generators: Mutex<Vec<(String, u32, abi::ChunkGeneratorProvider)>>,
    /// Chunk populators in registration order.
    pub(crate) populators: Mutex<Vec<(u32, abi::ChunkPopulatorProvider)>>,
    pub(crate) tasks: scheduler::Tasks,
    pub(crate) server: OnceLock<Arc<dyn ServerAccess>>,
    pub(crate) tick: AtomicU64,
    /// Number of the next development copy of a library.
    dev_copies: AtomicU32,
}

// SAFETY: the provider table holds the plugin's function pointers and user data, which the
// plugin declares thread-safe (providers are called from many threads by contract).
unsafe impl Send for Inner {}
// SAFETY: as above.
unsafe impl Sync for Inner {}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHost")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

/// All hosts of the process (normally one; tests may run several servers). A plugin id holds
/// the host's index in its upper 16 bits.
static HOSTS: RwLock<Vec<Weak<Inner>>> = RwLock::new(Vec::new());

/// Libraries loaded in this process: a library's statics are shared, so it can only serve one
/// host.
static LOADED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

impl Inner {
    /// The host and plugin of a plugin id from a C call.
    pub(crate) fn resolve(id: abi::PluginId) -> Option<(Arc<Inner>, Arc<Plugin>)> {
        let host = usize::try_from(id >> 16).ok()?;
        let inner = HOSTS
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(host)?
            .upgrade()?;
        let plugin = inner.plugin(id & 0xffff)?;
        Some((inner, plugin))
    }

    pub(crate) fn plugin(&self, local: u32) -> Option<Arc<Plugin>> {
        self.plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(usize::try_from(local).ok()?)
            .cloned()
    }

    /// Whether `plugin` may register now: during `load`, or its own development reload.
    pub(crate) fn may_register(&self, plugin: &Plugin) -> bool {
        self.phase.load(Ordering::Acquire) == LOADING
            || self.reloading.load(Ordering::Acquire) == plugin.local + 1
    }

    /// Whether the plugins are enabled (after `load`).
    pub(crate) fn is_running(&self) -> bool {
        self.phase.load(Ordering::Acquire) == RUNNING
    }

    /// Whether `plugin` is being reloaded right now.
    pub(crate) fn is_reloading(&self, plugin: &Plugin) -> bool {
        self.reloading.load(Ordering::Acquire) == plugin.local + 1
    }

    pub(crate) fn server(&self) -> Option<&Arc<dyn ServerAccess>> {
        self.server.get()
    }
}

/// The plugin host of a server.
#[derive(Clone, Debug)]
pub struct PluginHost {
    inner: Arc<Inner>,
}

impl PluginHost {
    /// A host without plugins.
    pub fn empty() -> PluginHost {
        Self::new(PathBuf::new(), Settings::default())
    }

    fn new(dir: PathBuf, settings: Settings) -> PluginHost {
        let mut hosts = HOSTS.write().unwrap_or_else(PoisonError::into_inner);
        let index = hosts
            .iter()
            .position(|w| w.strong_count() == 0)
            .unwrap_or(hosts.len());
        let inner = Arc::new(Inner {
            index: u16::try_from(index).unwrap_or(u16::MAX),
            dir,
            settings,
            plugins: RwLock::new(Vec::new()),
            phase: AtomicU8::new(LOADING),
            reloading: AtomicU32::new(0),
            events: events::Events::default(),
            packets: packets::Packets::default(),
            commands: commands::Commands::default(),
            permission: RwLock::new(None),
            permission_defaults: RwLock::new(HashMap::new()),
            services: RwLock::new(Vec::new()),
            hosted: RwLock::new(Vec::new()),
            channels: RwLock::new(Vec::new()),
            generator: Mutex::new(None),
            named_generators: Mutex::new(Vec::new()),
            populators: Mutex::new(Vec::new()),
            tasks: scheduler::Tasks::default(),
            server: OnceLock::new(),
            tick: AtomicU64::new(0),
            dev_copies: AtomicU32::new(0),
        });
        inner
            .packets
            .tap
            .install(Arc::new(packets::Bridge(Arc::downgrade(&inner))));
        if index == hosts.len() {
            hosts.push(Arc::downgrade(&inner));
        } else if let Some(slot) = hosts.get_mut(index) {
            *slot = Arc::downgrade(&inner);
        }
        PluginHost { inner }
    }

    /// Discovers, validates and loads the plugins in `dir` (normally `plugins/`), in
    /// dependency order, and calls their `load`. Failures are logged; the plugin is skipped.
    pub fn load(dir: &Path, settings: Settings) -> PluginHost {
        let enabled = settings.enabled;
        let host = Self::new(dir.to_owned(), settings);
        if !enabled {
            return host;
        }
        if let Err(e) = std::fs::create_dir_all(dir) {
            log::error!("Cannot create {}: {e}", dir.display());
            return host;
        }
        let packages = loader::order(loader::discover(dir));
        if packages.is_empty() {
            return host;
        }
        crash::install(dir);
        let crashed = crash::read_crashed(dir);
        let mut still_crashed = Vec::new();
        let pins = parse_pins(&host.inner.settings.pins);
        for package in packages {
            let id = package.manifest.id.clone();
            if let Some((_, sha)) = crashed.iter().find(|(i, _)| *i == id) {
                if *sha == package.sha256 && host.inner.settings.safe_mode_after_crash {
                    log::warn!(
                        "Safe mode: plugin {id} crashed the server at the last run and is skipped \
                         until its library changes or plugins/{} is removed",
                        crash::CRASH_FILE
                    );
                    still_crashed.push((id, sha.clone()));
                    continue;
                }
                if *sha == package.sha256 {
                    log::warn!("Plugin {id} crashed the server at the last run");
                }
            }
            if let Some(pin) = pins.get(id.as_str())
                && !pin.eq_ignore_ascii_case(&package.sha256)
            {
                log::error!(
                    "Skipping plugin {id}: its SHA-256 {} does not match the pin {pin} \
                     (plugins.pins)",
                    package.sha256
                );
                continue;
            }
            if let Err(e) = host.load_package(&package) {
                log::error!("Skipping plugin {id}: {e}");
            }
        }
        crash::write_crashed(dir, &still_crashed);
        host
    }

    /// Loads one package and calls its `load`; the plugin's registrations are kept.
    fn load_package(&self, package: &loader::Package) -> Result<(), String> {
        let manifest = &package.manifest;
        for dependency in &manifest.depends {
            if !self.is_loaded(dependency) {
                return Err(format!("its dependency {dependency} did not load"));
            }
        }
        let library = canonical(&package.library);
        {
            let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
            if loaded.contains(&library) {
                return Err(format!(
                    "{} is already loaded by another server in this process",
                    library.display()
                ));
            }
            loaded.push(library.clone());
        }
        log::info!(
            "Loading plugin {} {} (SHA-256 {})",
            manifest.id,
            manifest.version,
            package.sha256
        );
        if !manifest.uses.is_empty() {
            log::info!(
                "Plugin {} declares that it uses: {}",
                manifest.id,
                manifest.uses.join(", ")
            );
        }
        let info = open(&library, manifest, self.inner.settings.data_version)?;
        let local = {
            let mut plugins = self
                .inner
                .plugins
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let local = u32::try_from(plugins.len()).map_err(|_| "too many plugins")?;
            let data_dir = self.inner.dir.join(&manifest.id);
            std::fs::create_dir_all(&data_dir)
                .map_err(|e| format!("{}: {e}", data_dir.display()))?;
            plugins.push(Arc::new(Plugin {
                manifest: manifest.clone(),
                local,
                abi_id: (u32::from(self.inner.index) << 16) | local,
                data_dir,
                sha256: package.sha256.clone(),
                info,
                tag: crash::Tag::new(&manifest.id, &package.sha256),
                serialized: (manifest.threading == Threading::Serialized).then(SerialLock::default),
                enabled: AtomicBool::new(true),
                refused: Mutex::default(),
                config: Mutex::new(None),
            }));
            local
        };
        let plugin = self.inner.plugin(local).ok_or("plugin vanished")?;
        let result = plugin.call("load", || {
            // SAFETY: the host table is static; `load` is the validated entry of the plugin.
            unsafe { (plugin.info.load)(&api::HOST_API, plugin.abi_id) }
        });
        if result != status::OK {
            plugin.enabled.store(false, Ordering::Release);
            self.inner.forget(local);
            return Err(format!("its load failed (status {result})"));
        }
        Ok(())
    }

    fn is_loaded(&self, id: &str) -> bool {
        self.inner
            .plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|p| p.id() == id && p.enabled.load(Ordering::Acquire))
    }

    /// Ids of the enabled plugins in load order.
    pub fn plugins(&self) -> Vec<String> {
        self.inner
            .plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|p| p.enabled.load(Ordering::Acquire))
            .map(|p| p.id().to_owned())
            .collect()
    }

    /// Every plugin for `/plugins`, `/version` and Query: the native plugins in load order
    /// (disabled ones too), then the plugins they host, as reported. A hosted plugin counts as
    /// disabled while its host is.
    pub fn list(&self) -> Vec<PluginEntry> {
        let plugins = self
            .inner
            .plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let enabled = |local: u32| {
            plugins
                .get(usize::try_from(local).unwrap_or(usize::MAX))
                .is_some_and(|p| p.enabled.load(Ordering::Acquire))
        };
        let mut list: Vec<PluginEntry> = plugins
            .iter()
            .map(|p| PluginEntry {
                group: None,
                name: p.manifest.name.clone(),
                version: p.manifest.version.clone(),
                description: p.manifest.description.clone(),
                authors: p.manifest.authors.clone(),
                website: p.manifest.website.clone(),
                enabled: p.enabled.load(Ordering::Acquire),
            })
            .collect();
        let hosted = self
            .inner
            .hosted
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        for (host, entries) in hosted.iter() {
            let on = enabled(*host);
            list.extend(entries.iter().map(|e| PluginEntry {
                enabled: e.enabled && on,
                ..e.clone()
            }));
        }
        list
    }

    /// Connects the host to the running server. Until then server functions fail with
    /// `WRONG_PHASE`.
    pub fn set_server(&self, server: Arc<dyn ServerAccess>) {
        let _ = self.inner.server.set(server);
    }

    /// Ends the registration phase and enables every plugin in load order.
    pub fn enable_all(&self, worlds: &mut dyn GlobalWorlds) {
        self.inner.phase.store(RUNNING, Ordering::Release);
        let plugins = self
            .inner
            .plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !plugins.is_empty() {
            worlds.lend();
        }
        for plugin in plugins {
            let mut ctx = api::CallCtx::global(worlds, &plugin);
            let result = plugin.call("enable", || {
                // SAFETY: validated entry; the context lives for the call.
                unsafe { (plugin.info.enable)(ctx.as_raw()) }
            });
            if result == status::OK {
                log::info!("Enabled plugin {} {}", plugin.id(), plugin.manifest.version);
            } else if result != status::DISABLED {
                log::error!(
                    "Enabling plugin {} failed (status {result}); it is disabled",
                    plugin.id()
                );
                plugin.enabled.store(false, Ordering::Release);
                self.inner.forget(plugin.local);
            }
        }
    }

    /// Disables every plugin in reverse load order (shutdown) and drops their tasks.
    pub fn disable_all(&self) {
        let plugins = self
            .inner
            .plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for plugin in plugins.iter().rev() {
            if !plugin.enabled.load(Ordering::Acquire) {
                continue;
            }
            let mut ctx = api::CallCtx::new(None, plugin);
            log::info!("Disabling plugin {}", plugin.id());
            plugin.call("disable", || {
                // SAFETY: validated entry; the context lives for the call.
                unsafe { (plugin.info.disable)(ctx.as_raw()) }
            });
            plugin.enabled.store(false, Ordering::Release);
        }
        self.inner.tasks.clear(&self.inner);
    }

    /// Development reload (`plugins.development`): loads the current build of a plugin under a
    /// fresh file name next to the old one, moves its state with `save_state`/`restore_state`
    /// and replaces its event handlers, command callbacks and tasks. The old library stays
    /// mapped (a deliberate leak). Command trees and providers are fixed at startup: a changed
    /// tree or a new provider needs a restart.
    pub fn reload(&self, id: &str) -> Result<(), String> {
        if !self.inner.settings.development {
            return Err(
                "reloading needs plugins.development = true; restart the server instead".into(),
            );
        }
        let old = self
            .inner
            .plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|p| p.id() == id)
            .cloned()
            .ok_or_else(|| format!("no plugin {id}"))?;
        let package = loader::discover(&self.inner.dir)
            .into_iter()
            .find(|p| p.manifest.id == id)
            .ok_or_else(|| format!("the package of {id} is gone"))?;
        let copies = self.inner.dir.join(".dev");
        std::fs::create_dir_all(&copies).map_err(|e| e.to_string())?;
        let n = self.inner.dev_copies.fetch_add(1, Ordering::Relaxed);
        let copy = copies.join(format!(
            "{id}-{}-{n}-{}",
            std::process::id(),
            loader::library_file(&package.manifest.library)
        ));
        std::fs::copy(&package.library, &copy).map_err(|e| format!("{}: {e}", copy.display()))?;
        let info = open(&copy, &package.manifest, self.inner.settings.data_version)?;

        // Save the state and stop the old build.
        let mut state = Vec::new();
        if let Some(save) = old.info.save_state {
            let sink = abi::ByteSink {
                size: abi::size_of::<abi::ByteSink>(),
                state: std::ptr::from_mut(&mut state).cast(),
                write: api::collect_bytes,
            };
            // SAFETY: validated entry; the sink lives for the call.
            old.call("save_state", || unsafe { save(&sink) });
        }
        if old.enabled.load(Ordering::Acquire) {
            let mut ctx = api::CallCtx::new(None, &old);
            // SAFETY: validated entry; the context lives for the call.
            old.call("disable", || unsafe { (old.info.disable)(ctx.as_raw()) });
        }
        old.enabled.store(false, Ordering::Release);
        self.inner.tasks.drop_plugin(&self.inner, old.local);

        // Start the new build in the old one's place.
        let new = Arc::new(Plugin {
            manifest: package.manifest.clone(),
            local: old.local,
            abi_id: old.abi_id,
            data_dir: old.data_dir.clone(),
            sha256: package.sha256.clone(),
            info,
            tag: crash::Tag::new(id, &package.sha256),
            serialized: (package.manifest.threading == Threading::Serialized)
                .then(SerialLock::default),
            enabled: AtomicBool::new(true),
            refused: Mutex::default(),
            config: Mutex::new(None),
        });
        if let Some(slot) = self
            .inner
            .plugins
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(usize::try_from(old.local).unwrap_or(usize::MAX))
        {
            *slot = Arc::clone(&new);
        }
        self.inner.events.remove_plugin(&self.inner, old.local);
        self.inner.packets.remove(old.local, None);
        self.inner.packets.remove_transactions(old.local, None);
        self.inner
            .services
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|s| s.plugin != old.local);
        self.inner
            .channels
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(p, _)| *p != old.local);
        self.inner.commands.begin_reload(old.local);
        self.inner.reloading.store(old.local + 1, Ordering::Release);
        // SAFETY: the host table is static; `load` is the validated entry of the new build.
        let loaded = new.call("load", || unsafe {
            (new.info.load)(&api::HOST_API, new.abi_id)
        });
        self.inner.reloading.store(0, Ordering::Release);
        if loaded != status::OK {
            new.enabled.store(false, Ordering::Release);
            self.inner.forget(new.local);
            return Err(format!(
                "the new build's load failed (status {loaded}); {id} is disabled"
            ));
        }
        if let Some(restore) = new.info.restore_state {
            // SAFETY: validated entry; the bytes live for the call.
            new.call("restore_state", || unsafe {
                restore(abi::Bytes::new(&state))
            });
        }
        let mut ctx = api::CallCtx::new(None, &new);
        // SAFETY: validated entry; the context lives for the call.
        let enabled = new.call("enable", || unsafe { (new.info.enable)(ctx.as_raw()) });
        if enabled != status::OK {
            new.enabled.store(false, Ordering::Release);
            self.inner.forget(new.local);
            return Err(format!(
                "the new build's enable failed (status {enabled}); {id} is disabled"
            ));
        }
        log::info!(
            "Reloaded plugin {id} {} (SHA-256 {})",
            new.manifest.version,
            new.sha256
        );
        Ok(())
    }

    /// Whether any plugin listens to an event kind ([`abi::event`]); hook points check this
    /// before they build an event.
    #[inline]
    pub fn wants(&self, kind: u32) -> bool {
        self.inner.events.wants(kind)
    }

    /// Runs the tasks due on the global owner (call once per tick in the global pre-phase).
    pub fn run_global_tasks(&self, tick: u64, worlds: &mut dyn GlobalWorlds) {
        self.inner.tick.store(tick, Ordering::Release);
        self.inner.tasks.run_global(&self.inner, tick, worlds);
    }

    /// Runs the tasks due on a world (call once per world tick, with the world borrowed).
    pub fn run_world_tasks(&self, world: &mut dyn WorldAccess, tick: u64) {
        self.inner.tasks.run_world(&self.inner, world, tick);
    }

    /// Whether a player has a permission node: the permission provider decides; without one
    /// or when it does not decide, operators have every node.
    pub fn has_permission(&self, player: u128, node: &str, operator: bool) -> bool {
        api::has_permission(&self.inner, player, node, operator)
    }

    /// The permission provider's explicit answer for a node, else the default a plugin
    /// registered for it; `None` when nobody decides it (the caller's own default applies).
    pub fn permission_answer(&self, player: u128, node: &str, operator: bool) -> Option<bool> {
        api::permission_answer(&self.inner, player, node, operator)
    }
}

impl Inner {
    /// Replaces the plugins `local` hosts.
    pub(crate) fn set_hosted(&self, local: u32, entries: Vec<PluginEntry>) {
        let mut hosted = self.hosted.write().unwrap_or_else(PoisonError::into_inner);
        hosted.retain(|(p, _)| *p != local);
        if !entries.is_empty() {
            hosted.push((local, entries));
        }
    }

    /// Removes everything a plugin registered (after a failed load or enable).
    pub(crate) fn forget(&self, local: u32) {
        if let (Some(server), Some(plugin)) = (self.server(), self.plugin(local)) {
            server.plugin_disabled(plugin.id());
        }
        self.populators
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(p, _)| *p != local);
        self.events.remove_plugin(self, local);
        self.packets.remove(local, None);
        self.packets.remove_transactions(local, None);
        self.tasks.drop_plugin(self, local);
        self.services
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|s| s.plugin != local);
        self.channels
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(p, _)| *p != local);
        self.set_hosted(local, Vec::new());
        let mut permission = self
            .permission
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if permission.as_ref().is_some_and(|p| p.plugin == local) {
            *permission = None;
        }
    }
}

/// Opens a library and reads and validates its plugin info.
fn open(library: &Path, manifest: &Manifest, data_version: i32) -> Result<abi::PluginInfo, String> {
    // SAFETY: loading a library runs its initialisers: plugins are trusted code (architecture
    // 6.5). The library is never unloaded, so everything it hands out stays valid.
    let lib = unsafe { libloading::Library::new(library) }
        .map_err(|e| format!("cannot load {}: {e}", library.display()))?;
    // SAFETY: the symbol has the ABI's entry type by contract; checked by its results below.
    let entry: abi::EntryFn = unsafe {
        *lib.get::<abi::EntryFn>(abi::ENTRY_SYMBOL.as_bytes())
            .or_else(|_| lib.get::<abi::EntryFn>(abi::LEGACY_ENTRY_SYMBOL.as_bytes()))
            .map_err(|_| format!("{} exports no {}", library.display(), abi::ENTRY_SYMBOL))?
    };
    // SAFETY: the entry returns a pointer to static plugin info, or null.
    let info = unsafe { entry() };
    if info.is_null() {
        return Err("the plugin returned no plugin info".into());
    }
    // SAFETY: non-null and static; every version of the record starts with its size.
    let size = unsafe { (*info).size } as usize;
    if size < size_of::<abi::PluginInfo>() {
        return Err(format!(
            "the plugin info has {size} bytes, expected {}",
            size_of::<abi::PluginInfo>()
        ));
    }
    // SAFETY: non-null, static and at least as large as this version's record.
    let info = unsafe { *info };
    loader::validate(&info, manifest, data_version)?;
    std::mem::forget(lib);
    Ok(info)
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

fn parse_pins(pins: &str) -> HashMap<&str, &str> {
    pins.split(',')
        .filter_map(|p| p.split_once('='))
        .map(|(id, sha)| (id.trim(), sha.trim()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &'static str, authors: &'static str) -> abi::HostedPlugin {
        abi::HostedPlugin {
            size: abi::size_of::<abi::HostedPlugin>(),
            enabled: 1,
            group: abi::Str::new("Bukkit"),
            name: abi::Str::new(name),
            version: abi::Str::new("1.2"),
            description: abi::Str::new("Does things"),
            authors: abi::Str::new(authors),
            website: abi::Str::EMPTY,
        }
    }

    fn copy(records: &[abi::HostedPlugin]) -> Option<Vec<PluginEntry>> {
        // SAFETY: the records and their strings live for the call.
        unsafe {
            api::copy_hosted(
                records.as_ptr(),
                records.len(),
                size_of::<abi::HostedPlugin>(),
            )
        }
    }

    fn names(host: &PluginHost) -> Vec<String> {
        host.list().into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn hosted_plugins_are_copied_and_checked() {
        let entries = copy(&[record("Essentials", "kenzie, snowleo")]).unwrap_or_default();
        assert_eq!(
            entries,
            vec![PluginEntry {
                group: Some("Bukkit".into()),
                name: "Essentials".into(),
                version: "1.2".into(),
                description: "Does things".into(),
                authors: vec!["kenzie".into(), "snowleo".into()],
                website: String::new(),
                enabled: true,
            }]
        );
        assert_eq!(copy(&[]), Some(Vec::new()));
        assert_eq!(copy(&[record("", "")]), None);
        let long = "x".repeat(257);
        let mut too_long = record("A", "");
        too_long.name = abi::Str::new(&long);
        assert_eq!(copy(&[too_long]), None);
        let bad = [0xff_u8, 0xfe];
        let mut not_utf8 = record("A", "");
        not_utf8.version = abi::Str {
            ptr: bad.as_ptr(),
            len: bad.len(),
        };
        assert_eq!(copy(&[not_utf8]), None);
        let mut small = record("A", "");
        small.size = 8;
        assert_eq!(copy(&[small]), None);
    }

    #[test]
    fn hosted_plugins_are_replaced_cleared_and_forgotten() {
        let host = PluginHost::empty();
        let inner = &host.inner;
        inner.set_hosted(
            0,
            copy(&[record("A", ""), record("B", "")]).unwrap_or_default(),
        );
        inner.set_hosted(1, copy(&[record("C", "")]).unwrap_or_default());
        assert_eq!(names(&host), ["A", "B", "C"]);
        // Without an enabled host plugin they count as disabled.
        assert!(host.list().iter().all(|e| !e.enabled));
        inner.set_hosted(0, copy(&[record("D", "")]).unwrap_or_default());
        assert_eq!(names(&host), ["C", "D"]);
        inner.set_hosted(0, Vec::new());
        assert_eq!(names(&host), ["C"]);
        inner.forget(1);
        assert!(host.list().is_empty());
    }

    #[test]
    fn nested_calls_need_the_flag_and_stop_at_the_depth_limit() {
        let a = crash::Tag::new("a", "0");
        let b = crash::Tag::new("b", "0");
        let outer = crash::enter(a, false).ok();
        assert!(outer.is_some());
        // Directly inside `a`: only a nesting handler may run.
        assert_eq!(
            crash::enter(a, false).err(),
            Some(crash::Refused::Reentered)
        );
        let mut held = vec![crash::enter(b, false).ok()];
        // Inside `a` through `b`: still a re-entry of `a`.
        assert_eq!(
            crash::enter(a, false).err(),
            Some(crash::Refused::Reentered)
        );
        held.push(crash::enter(a, true).ok());
        assert_eq!(crash::current_plugin().as_deref(), Some("a"));
        assert!(held.iter().all(Option::is_some));
        while held.len() + 2 < usize::try_from(abi::limits::MAX_CALL_DEPTH).unwrap_or(0) {
            held.push(crash::enter(a, true).ok());
        }
        held.push(crash::enter(b, true).ok());
        assert!(held.iter().all(Option::is_some));
        assert_eq!(crash::enter(b, true).err(), Some(crash::Refused::TooDeep));
        held.clear();
        assert_eq!(crash::current_plugin().as_deref(), Some("a"));
        drop(outer);
        assert_eq!(crash::current_plugin(), None);
        assert!(crash::enter(a, false).is_ok());
    }

    #[test]
    fn the_serial_lock_reenters_only_on_its_thread() {
        let lock = Arc::new(SerialLock::default());
        let outer = lock.lock();
        // A nested call of the holding thread does not deadlock.
        assert!(lock.lock().is_some());
        let other = Arc::clone(&lock);
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let held = other.lock();
            let _ = tx.send(held.is_some());
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(100))
                .is_err()
        );
        drop(outer);
        // Contention without a cycle waits; it is never refused.
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(10)).ok(),
            Some(true)
        );
        assert!(thread.join().is_ok());
    }

    /// #413: serialized plugin A on the overworld thread calls into B while B on the nether
    /// thread calls into A. One of the two calls is refused instead of both threads hanging.
    #[test]
    fn two_serialized_plugins_calling_each_other_on_two_threads_do_not_deadlock() {
        use std::sync::Barrier;
        use std::sync::mpsc::RecvTimeoutError;

        let (a, b) = (
            Arc::new(SerialLock::default()),
            Arc::new(SerialLock::default()),
        );
        let both_in = Arc::new(Barrier::new(2));
        let (tx, rx) = std::sync::mpsc::channel();
        let world = |name: &str, own: &Arc<SerialLock>, other: &Arc<SerialLock>| {
            let (own, other) = (Arc::clone(own), Arc::clone(other));
            let (both_in, tx) = (Arc::clone(&both_in), tx.clone());
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    let outer = own.lock();
                    both_in.wait();
                    let inner = other.lock().is_some();
                    let _ = tx.send((outer.is_some(), inner));
                })
                .ok()
        };
        let threads = [world("overworld", &a, &b), world("nether", &b, &a)];
        let mut results = Vec::new();
        for _ in 0..2 {
            match rx.recv_timeout(std::time::Duration::from_secs(10)) {
                Ok(result) => results.push(result),
                Err(RecvTimeoutError::Timeout) => panic!("the two plugins deadlocked"),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(
            threads
                .into_iter()
                .all(|t| t.is_some_and(|t| t.join().is_ok()))
        );
        // Both outer calls ran; at least one inner call was refused (both only if both threads
        // closed the cycle at once, which the shared registry rules out), the other ran.
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|&(outer, _)| outer));
        assert_eq!(results.iter().filter(|&&(_, inner)| inner).count(), 1);
    }

    #[test]
    fn bukkit_command_permissions_default_to_everyone() {
        let host = PluginHost::empty();
        assert!(host.has_permission(1, "bukkit.command.plugins", false));
        assert!(host.has_permission(1, "bukkit.command.version", false));
        assert!(!host.has_permission(1, "bukkit.command.reload", false));
        assert!(host.has_permission(1, "bukkit.command.reload", true));
    }
}
