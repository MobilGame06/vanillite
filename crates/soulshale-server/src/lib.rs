//! The server: startup, slot wiring, tick loop, world threads, compute pool, autosave, shutdown,
//! watchdog and metrics.
//!
//! Threads (architecture section 3): the server thread runs the tick loop and the global
//! phases; in parallel mode every world has its own tick thread; one compute pool does all
//! background and parallel-phase work; the watchdog watches the tick deadline.

mod access;
mod admin;
pub mod anti_xray;
mod blocks;
mod border;
mod bossbars;
pub mod budget;
mod chat;
mod chunk_tickets;
mod clock;
mod command_state;
mod commands;
pub mod compute;
mod diagnostics;
mod dimensions;
pub mod eula;
mod generator_choice;
mod global;
mod level;
mod mobs;
mod net;
mod packs;
mod player_list;
mod players;
mod plugins;
mod profiler;
mod progress;
mod replay_guard;
mod scoreboard;
mod server;
mod session_recording;
pub mod slot;
mod spectator;
mod startup;
mod survival;
mod systems;
mod test_bot;
mod tick_rate;
mod watchdog;
mod waypoints;
mod world;
mod world_format;
mod world_setup;
mod world_updates;
mod worlds;

pub use blocks::{ItemScratch, ItemSettings, LevelEffects, WorldLevel, game_data, tick_item};
pub use clock::Clock;
pub use commands::{install_command_runner, run_command_on_level};
pub use compute::{Compute, ComputePool, InlineScheduler, Job, Scheduler, Scope};
pub use dimensions::Dimensions;
pub use global::Global;
pub use level::{load_block_facts, load_damage_types};
pub use mobs::{player_entity_action, player_vehicle_input};
pub use net::VanillaPack;
pub use player_list::{PlayerEntry, PlayerList, Uuid};
pub use players::player_actor;
pub use scoreboard::{convert_team, entity_team, swap_scoreboard, team_push};
pub use server::{GlobalTask, Server, ServerBuilder, ServerHandle, StartError, VANILLA_DIMENSIONS};
pub use session_recording::bedrock_players;
pub use slot::{Origin, Slot, SlotError};
pub use tick_rate::TickRateManager;
pub use vanillite_net::{VirtualConnection, VirtualOpener};
pub use watchdog::{Heartbeat, WatchState, Watchdog};
pub use world::{ServerWorld, TickContext, WorldId, WorldTask};
pub use world_format::{convert_world, export_world, upgrade_world};
/// The world simulation rules of a configuration on a level's settings, for scenario worlds
/// that run another profile than `vanilla` (the fluid fuzzer, #372).
#[cfg(feature = "test-support")]
pub use world_setup::apply_simulation_rules;
pub use world_setup::spawn_table;
