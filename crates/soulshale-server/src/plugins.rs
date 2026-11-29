//! The plugin host wired into the server (architecture 6): the services plugins call, world
//! access for calls on a world's owner, the game hooks, and the block state text form plugins
//! use instead of numeric ids.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use soulshale_abi::{Status, status};
use soulshale_base::BlockPos;
use soulshale_config::{Config, RuleSet};
use soulshale_data::block::{BlockId, BlockState};
use soulshale_game::entities::Entities;
use soulshale_game::hooks::{GameHooks, HookWorld};
use soulshale_game::level::Level;
use soulshale_plugin_host::{
    AccessOp, BlockBox, BossBarOp, InteractTarget, Location, NewText, Particles, PlayerInfo,
    PluginHost, ScoreReply, ScoreboardOp, ServerAccess, ServerStats, SetMode, Settings, Sound,
    Text, Title, WorldAccess,
};
use soulshale_protocol::packets::play::clientbound::SystemChat;
use soulshale_protocol::text::Component;

use crate::compute::Compute;
use crate::global::Global;
use crate::player_list::Uuid;
use crate::world::ServerWorld;

mod anticheat_api;
mod batch_api;
mod bukkit_setup;
mod entity_api;
mod npc_api;
mod populators;
mod server_api;
mod world16_api;

mod world_api;

pub(crate) use populators::with_populators;
pub(crate) use world16_api::PluginTickets;

/// Priority of plugin background jobs in the compute pool (after urgent world work).
const BACKGROUND_PRIORITY: u32 = 1 << 20;

/// Loads the plugins of `dir/plugins` with the `plugins.*` settings.
pub(crate) fn load(
    dir: &std::path::Path,
    config: &Config,
    pack: &crate::net::VanillaPack,
) -> PluginHost {
    let rules = &config.server.plugins;
    if rules.enabled {
        bukkit_setup::prepare(&dir.join("plugins"), &config.server.bukkit);
    }
    PluginHost::load(
        &dir.join("plugins"),
        Settings {
            enabled: rules.enabled,
            safe_mode_after_crash: rules.safe_mode_after_crash,
            development: rules.development,
            pins: rules.pins.clone(),
            data_version: soulshale_data::version::DATA_VERSION,
            server_jar: server_jar(dir, pack),
        },
    )
}

/// Provides Mojang's server jar to plugins (`vanilla_server_jar`): the local copy the server
/// was started with, or one kept in `<server dir>/cache`.
fn server_jar(
    dir: &std::path::Path,
    pack: &crate::net::VanillaPack,
) -> Option<soulshale_plugin_host::ServerJar> {
    let local = match pack {
        crate::net::VanillaPack::None => return None,
        crate::net::VanillaPack::Jar(jar) => Some(jar.clone()),
        crate::net::VanillaPack::Download => None,
    };
    let cache = dir.join("cache");
    Some(soulshale_plugin_host::ServerJar(Arc::new(move || {
        soulshale_datapack::vanilla::ensure_server_jar(&cache, local.as_deref())
            .map_err(|e| e.to_string())
    })))
}

/// A block state as text: `minecraft:oak_log[axis=y]`.
pub(crate) fn state_text(state: BlockState) -> String {
    let mut text = state.block().name().to_owned();
    let mut properties = state.properties().peekable();
    if properties.peek().is_some() {
        text.push('[');
        for (i, (name, value)) in properties.enumerate() {
            if i > 0 {
                text.push(',');
            }
            text.push_str(name);
            text.push('=');
            text.push_str(value);
        }
        text.push(']');
    }
    text
}

/// Parses a block state text (`stone`, `minecraft:oak_log[axis=x]`); unspecified properties
/// keep their defaults.
pub(crate) fn parse_state(text: &str) -> Option<BlockState> {
    let text = text.trim();
    let (name, properties) = match text.split_once('[') {
        Some((name, rest)) => (name, Some(rest.strip_suffix(']')?)),
        None => (text, None),
    };
    let block = if name.contains(':') {
        BlockId::by_name(name)?
    } else {
        BlockId::by_name(&format!("minecraft:{name}"))?
    };
    let mut state = block.default_state();
    for pair in properties
        .into_iter()
        .flat_map(|p| p.split(','))
        .filter(|p| !p.trim().is_empty())
    {
        let (key, value) = pair.split_once('=')?;
        state = state.with(key.trim(), value.trim())?;
    }
    Some(state)
}

/// The world index of a dimension key.
fn world_index(global: &Global, dimension: &str) -> u32 {
    global
        .dimensions
        .world(dimension)
        .map_or(0, |w| u32::from(w.0))
}

fn component(text: Text<'_>) -> Component {
    match text {
        Text::Plain(s) => Component::text(s),
        Text::Json(s) => match serde_json::from_str::<serde_json::Value>(s) {
            Ok(v) => Component::from_json(&v),
            Err(_) => Component::text(s),
        },
    }
}

/// The server-wide services plugins call from any thread.
/// Hands the answers to plugin forms of Bedrock players to the plugins, in the next global
/// pre-phase (on the global owner, not on the frontend's threads).
pub(crate) struct BedrockForms(pub(crate) Weak<Global>);

impl soulshale_bedrock::FormHandler for BedrockForms {
    fn response(&self, _player: u128, _id: u32, _response: soulshale_bedrock::forms::FormResponse) {
    }

    fn raw_response(&self, player: u128, id: u32, data: Option<&str>) {
        let Some(global) = self.0.upgrade() else {
            return;
        };
        if !global
            .plugins
            .wants(soulshale_abi::event::BEDROCK_FORM_RESPONSE)
        {
            return;
        }
        let Some(handle) = global.handle.get() else {
            return;
        };
        let data = data.map(str::to_owned);
        handle.run_global(move |server| {
            server
                .global()
                .plugins
                .bedrock_form_response(player, id, data.as_deref());
        });
    }
}

pub(crate) struct Services {
    pub(crate) global: Weak<Global>,
    pub(crate) compute: Compute,
    /// `soulshale.toml` rules as TOML text, by key (server rules and the overworld's).
    pub(crate) rules: HashMap<String, String>,
    /// The server folder (extra worlds are folders of it).
    pub(crate) dir: std::path::PathBuf,
    /// `level-name`.
    pub(crate) level_name: String,
    /// The player data files (`player_data_load`, `player_data_save`).
    pub(crate) player_store: soulshale_storage::player_data::PlayerDataStore,
    /// Batch block calls of plugin threads, per world (`chunk_read`, `chunk_write`).
    batches: batch_api::Queues,
}

impl Services {
    pub(crate) fn new(
        global: &Arc<Global>,
        compute: &Compute,
        config: &Config,
        dir: &std::path::Path,
        player_store: &soulshale_storage::player_data::PlayerDataStore,
    ) -> Services {
        let mut rules = HashMap::new();
        let server = &config.server;
        for info in soulshale_config::ServerRules::RULES {
            if let Some(v) = server.get(info.key) {
                rules.insert(info.key.to_owned(), v.to_string());
            }
        }
        let world = config.world_rules(crate::server::VANILLA_DIMENSIONS[0]);
        for info in soulshale_config::WorldRules::RULES {
            if let Some(v) = world.get(info.key) {
                rules.insert(info.key.to_owned(), v.to_string());
            }
        }
        Services {
            global: Arc::downgrade(global),
            compute: compute.clone(),
            rules,
            dir: dir.to_owned(),
            level_name: config.properties.level_name.clone(),
            player_store: player_store.clone(),
            batches: batch_api::Queues::default(),
        }
    }

    /// Reserves the world index of the extra world `spec` and opens it in the next global
    /// phase; a loaded world of that name is returned as it is.
    fn open_world(&self, spec: crate::worlds::WorldSpec, create: bool) -> Result<u32, Status> {
        let global = self.global.upgrade().ok_or(status::WRONG_PHASE)?;
        let key = crate::worlds::dimension_key(&spec.name).map_err(|_| status::INVALID_ARGUMENT)?;
        if let Some(world) = global.dimensions.world(&key) {
            return Ok(u32::from(world.0));
        }
        let folder = crate::worlds::world_folder(&self.dir, &self.level_name, &spec.name, &key);
        let saved = crate::worlds::saved_world(&folder.path, &key, spec.environment)
            .map_err(|_| status::INVALID_ARGUMENT)?;
        let kind = match &saved {
            Some(saved) => saved.kind.clone(),
            None if !create => return Err(status::NOT_FOUND),
            None => spec.environment.kind().to_owned(),
        };
        let seed = saved.as_ref().map_or(0, |s| s.world_gen.seed);
        let world = global
            .dimensions
            .register(
                &key,
                &kind,
                Some(spec.name.as_str()),
                global.packs.loaded().map(|p| &**p),
                seed,
            )
            .map_err(|e| {
                log::warn!("Cannot load world {}: {e}", spec.name);
                status::INVALID_ARGUMENT
            })?;
        let handle = global.handle.get().ok_or(status::WRONG_PHASE)?;
        handle.run_global(move |server| {
            if let Err(e) = server.open_world_in_background(&spec, create) {
                log::error!("Cannot load the world {}: {e}", spec.name);
            }
        });
        Ok(u32::from(world.0))
    }
}

impl ServerAccess for Services {
    fn create_world(&self, world: &soulshale_plugin_host::WorldCreator<'_>) -> Result<u32, Status> {
        self.open_world(crate::worlds::WorldSpec::from_creator(world)?, true)
    }

    fn load_world(&self, name: &str) -> Result<u32, Status> {
        let spec = crate::worlds::WorldSpec {
            name: name.to_owned(),
            environment: crate::dimensions::Environment::Normal,
            generator: "normal".to_owned(),
            seed: None,
            generate_structures: true,
        };
        self.open_world(spec, false)
    }

    fn unload_world(&self, world: u32, save: bool) -> Result<(), Status> {
        let global = self.global.upgrade().ok_or(status::WRONG_PHASE)?;
        let id = crate::world::WorldId(u16::try_from(world).map_err(|_| status::NOT_FOUND)?);
        if global.dimensions.name(id).is_none() {
            return Err(status::NOT_FOUND);
        }
        if global.dimensions.folder(id).is_none() {
            return Err(status::WRONG_OWNER);
        }
        if global.players.snapshot().iter().any(|p| p.world == id) {
            return Err(status::INVALID_ARGUMENT);
        }
        let handle = global.handle.get().ok_or(status::WRONG_PHASE)?;
        handle.run_global(move |server| {
            if let Err(e) = server.unload_world(id, save) {
                log::warn!("Cannot unload a world: {e}");
            }
        });
        Ok(())
    }

    fn world_count(&self) -> u32 {
        self.global
            .upgrade()
            .map_or(0, |g| u32::try_from(g.dimensions.len()).unwrap_or(u32::MAX))
    }

    fn world_info(&self, world: u32) -> Option<soulshale_plugin_host::WorldDescription> {
        let global = self.global.upgrade()?;
        let id = crate::world::WorldId(u16::try_from(world).ok()?);
        let dims = &global.dimensions;
        let kind = dims.kind(id)?;
        let environment = match crate::dimensions::Environment::of_kind(kind) {
            Some(crate::dimensions::Environment::Normal) => soulshale_abi::environment::NORMAL,
            Some(crate::dimensions::Environment::Nether) => soulshale_abi::environment::NETHER,
            Some(crate::dimensions::Environment::TheEnd) => soulshale_abi::environment::THE_END,
            None => soulshale_abi::environment::CUSTOM,
        };
        let folder = dims.folder(id);
        let mut flags = 0;
        if dims.is_loaded(id) {
            flags |= soulshale_abi::world_flag::LOADED;
        }
        if folder.is_some() {
            flags |= soulshale_abi::world_flag::EXTRA;
        }
        Some(soulshale_plugin_host::WorldDescription {
            environment,
            flags,
            seed: dims.seed(id).unwrap_or(0),
            folder: folder.unwrap_or(&self.level_name).to_owned(),
        })
    }

    fn move_player(&self, player: u128, to: soulshale_plugin_host::Location) -> Result<(), Status> {
        let global = self.global.upgrade().ok_or(status::WRONG_PHASE)?;
        let from = global
            .players
            .snapshot()
            .iter()
            .find(|p| p.uuid.0 == player)
            .map(|p| p.world)
            .ok_or(status::NOT_FOUND)?;
        let dest = crate::commands::exec::plugin_world(&global, to.world)
            .ok_or(status::INVALID_ARGUMENT)?;
        let pos = soulshale_base::Vec3::new(to.pos[0], to.pos[1], to.pos[2]);
        if !crate::commands::exec::in_spawnable_bounds(pos) {
            return Err(status::INVALID_ARGUMENT);
        }
        let cause = soulshale_abi::teleport_cause::PLUGIN;
        let (g, rotation) = (Arc::clone(&global), (to.yaw, to.pitch));
        global.run_in_world(from, move |w| {
            if dest != w.id() {
                w.teleport_to_world(&g, player, dest, pos, Some(rotation), Some(cause));
                return;
            }
            let entities = w.entities();
            let target = crate::commands::find_uuid(entities, player)
                .and_then(|id| crate::commands::local_target(entities, dest, id));
            if let Some(target) = target {
                let _ = crate::commands::exec::teleport_local(
                    w.level_mut(),
                    &g,
                    &target,
                    pos,
                    0,
                    rotation.0,
                    rotation.1,
                    cause,
                );
            }
        });
        Ok(())
    }

    fn run_on_world(&self, world: u32, task: soulshale_plugin_host::WorldTask) -> bool {
        self.batches.run(&self.global, world, task)
    }

    fn online_players(&self) -> Vec<u128> {
        self.global
            .upgrade()
            .map(|g| g.players.snapshot().iter().map(|p| p.uuid.0).collect())
            .unwrap_or_default()
    }

    fn player_name(&self, player: u128) -> Option<String> {
        let global = self.global.upgrade()?;
        let players = global.players.snapshot();
        players
            .into_iter()
            .find(|p| p.uuid.0 == player)
            .map(|p| p.name)
    }

    fn player_world(&self, player: u128) -> Option<u32> {
        let global = self.global.upgrade()?;
        let players = global.players.snapshot();
        players
            .iter()
            .find(|p| p.uuid.0 == player)
            .map(|p| u32::from(p.world.0))
    }

    fn send_message(&self, player: u128, text: Text<'_>) -> bool {
        let Some(global) = self.global.upgrade() else {
            return false;
        };
        let Some((sink, _)) = global.players.connection(Uuid(player)) else {
            return false;
        };
        sink.send(&SystemChat {
            content: component(text),
            overlay: false,
        });
        true
    }

    fn kick(&self, player: u128, reason: Text<'_>) -> bool {
        let Some(global) = self.global.upgrade() else {
            return false;
        };
        let Some((sink, _)) = global.players.connection(Uuid(player)) else {
            return false;
        };
        let world = self.player_world(player).unwrap_or(0);
        if let Some(reason) = player_kick(&global.plugins, world, player, component(reason)) {
            sink.kick(reason);
        }
        true
    }

    fn set_tab_list(&self, player: u128, header: Text<'_>, footer: Text<'_>) -> bool {
        let Some(global) = self.global.upgrade() else {
            return false;
        };
        let Some((sink, _)) = global.players.connection(Uuid(player)) else {
            return false;
        };
        sink.send(&soulshale_protocol::packets::play::clientbound::TabList {
            header: component(header),
            footer: component(footer),
        });
        true
    }

    fn broadcast(&self, text: Text<'_>) {
        if let Some(global) = self.global.upgrade() {
            let content = component(text);
            log::info!("{}", global.console_text(&content));
            global.players.broadcast_system(content, false, None);
        }
    }

    fn reserve_entity_ids(&self, count: u32) -> Option<i32> {
        let global = self.global.upgrade()?;
        let count = i32::try_from(count).ok()?;
        Some(global.network_ids.next_block(count).0)
    }

    fn data_packs(&self) -> Option<(std::path::PathBuf, Vec<String>)> {
        let global = self.global.upgrade()?;
        let repo = global.packs.repository();
        Some((repo.folder().to_path_buf(), repo.selected().to_vec()))
    }

    fn update_commands(&self, player: u128) -> bool {
        let Some(global) = self.global.upgrade() else {
            return false;
        };
        if global.players.connection(Uuid(player)).is_none() {
            return false;
        }
        crate::commands::permissions_changed(&global, player);
        true
    }

    fn is_operator(&self, player: u128) -> bool {
        self.global
            .upgrade()
            .is_some_and(|g| g.access.op_level(player).is_some())
    }

    fn world_name(&self, world: u32) -> Option<String> {
        let global = self.global.upgrade()?;
        let world = crate::world::WorldId(u16::try_from(world).ok()?);
        global.dimensions.name(world).map(str::to_owned)
    }

    fn block_state_id(&self, state: &str) -> Option<u32> {
        parse_state(state).map(|s| u32::from(s.0))
    }

    fn block_state_name(&self, state: u32) -> Option<String> {
        let state = BlockState(u16::try_from(state).ok()?);
        state.is_valid().then(|| state_text(state))
    }

    fn block_burnable(&self, state: u32) -> bool {
        u16::try_from(state)
            .map(BlockState)
            .is_ok_and(|s| s.is_valid() && soulshale_game::block::fire::ignite_odds(s) > 0)
    }

    fn registry_entries(&self, registry: &str) -> Option<Vec<String>> {
        let global = self.global.upgrade()?;
        let packs = global.packs.loaded()?;
        let registry = packs.registry(registry)?;
        Some(registry.entries().iter().map(|e| e.id.clone()).collect())
    }

    fn registry_entry(&self, registry: &str, key: &str) -> Option<String> {
        let global = self.global.upgrade()?;
        let packs = global.packs.loaded()?;
        let entry = packs
            .registry(registry)?
            .entries()
            .iter()
            .find(|e| e.id == key)?;
        Some(entry.json.get().to_owned())
    }

    fn registry_tag(&self, registry: &str, tag: &str) -> Option<Vec<String>> {
        let global = self.global.upgrade()?;
        let packs = global.packs.loaded()?;
        let tags = packs.tags(registry)?;
        if tag.is_empty() {
            Some(tags.keys().cloned().collect())
        } else {
            tags.get(tag).cloned()
        }
    }

    fn rule(&self, key: &str) -> Option<String> {
        self.rules.get(key).cloned()
    }

    fn run_command(&self, line: &str) {
        if let Some(handle) = self.global.upgrade().and_then(|g| g.handle.get().cloned()) {
            handle.console(line.to_owned());
        }
    }

    fn spawn_background(&self, job: Box<dyn FnOnce() + Send>) {
        self.compute.spawn_background(BACKGROUND_PRIORITY, job);
    }

    fn shutdown(&self, reason: &str) {
        log::error!("Stopping the server: {reason}");
        if let Some(global) = self.global.upgrade() {
            global.stop();
        }
    }

    fn send_action_bar(&self, player: u128, text: Text<'_>) -> bool {
        let Some(global) = self.global.upgrade() else {
            return false;
        };
        let Some((sink, _)) = global.players.connection(Uuid(player)) else {
            return false;
        };
        sink.send(
            &soulshale_protocol::packets::play::clientbound::SetActionBarText {
                text: component(text),
            },
        );
        true
    }

    fn send_title(&self, player: u128, title: &Title<'_>) -> bool {
        use soulshale_protocol::packets::play::clientbound::{
            SetSubtitleText, SetTitleText, SetTitlesAnimation,
        };
        let Some(global) = self.global.upgrade() else {
            return false;
        };
        let Some((sink, _)) = global.players.connection(Uuid(player)) else {
            return false;
        };
        let [fade_in, stay, fade_out] = title.times;
        sink.send(&SetTitlesAnimation {
            fade_in,
            stay,
            fade_out,
        });
        if let Some(subtitle) = title.subtitle {
            sink.send(&SetSubtitleText {
                text: component(subtitle),
            });
        }
        // The title shows the subtitle too: it is sent even when empty.
        sink.send(&SetTitleText {
            text: title.title.map_or_else(Component::empty, component),
        });
        true
    }

    fn play_sound(&self, player: u128, sound: &Sound<'_>) -> bool {
        let Ok(id) = soulshale_protocol::types::Identifier::new(sound.sound) else {
            return false;
        };
        let Some((sink, _)) = self.connection(player) else {
            return false;
        };
        // `(int)(x * 8.0)`: Java's saturating cast.
        #[allow(clippy::cast_possible_truncation, clippy::as_conversions)]
        let eighths = |v: f64| (v * 8.0) as i32;
        let [x, y, z] = sound.pos;
        sink.send(
            &soulshale_protocol::packets::play::clientbound::SoundDirect {
                sound: id,
                fixed_range: None,
                source: crate::commands::sound_source(u8::try_from(sound.source).unwrap_or(0)),
                x: eighths(x),
                y: eighths(y),
                z: eighths(z),
                volume: sound.volume,
                pitch: sound.pitch,
                seed: sound.seed,
            },
        );
        true
    }

    fn stop_sound(&self, player: u128, sound: Option<&str>, source: Option<u32>) -> bool {
        let sound = match sound.map(soulshale_protocol::types::Identifier::new) {
            Some(Ok(id)) => Some(id),
            Some(Err(_)) => return false,
            None => None,
        };
        let Some((sink, _)) = self.connection(player) else {
            return false;
        };
        sink.send(&soulshale_protocol::packets::play::clientbound::StopSound {
            source: source
                .and_then(|s| u8::try_from(s).ok())
                .map(crate::commands::sound_source),
            sound,
        });
        true
    }

    fn spawn_particle(&self, player: u128, particles: &Particles<'_>) -> Result<(), i32> {
        use soulshale_abi::status;
        let particle = crate::commands::particle(particles.particle, Some(&particles.options))
            .map_err(|_| status::INVALID_ARGUMENT)?;
        let (sink, _) = self.connection(player).ok_or(status::NOT_FOUND)?;
        let [x, y, z] = particles.pos;
        #[allow(clippy::cast_possible_truncation, clippy::as_conversions)]
        let [dx, dy, dz] = particles.delta.map(|v| v as f32);
        sink.send(
            &soulshale_protocol::packets::play::clientbound::LevelParticles {
                particle,
                override_limiter: particles.force,
                always_show: false,
                x,
                y,
                z,
                x_dist: dx,
                y_dist: dy,
                z_dist: dz,
                x_max_speed: particles.speed,
                y_max_speed: particles.speed,
                z_max_speed: particles.speed,
                count: particles.count,
                randomization: 0,
            },
        );
        Ok(())
    }

    fn transfer(&self, player: u128, host: &str, port: u16) -> bool {
        let Some((sink, _)) = self.connection(player) else {
            return false;
        };
        sink.send(&soulshale_protocol::packets::play::clientbound::Transfer {
            host: host.to_owned(),
            port: i32::from(port),
        });
        true
    }

    fn send_packet(&self, player: u128, body: Vec<u8>, skip_listeners: bool) -> bool {
        let Some((sink, _)) = self.connection(player) else {
            return false;
        };
        if skip_listeners {
            sink.send_untapped(body)
        } else {
            sink.send_body(body)
        }
    }

    fn receive_packet(&self, player: u128, body: Vec<u8>, skip_listeners: bool) -> Result<(), i32> {
        use soulshale_abi::status;
        let (sink, _) = self.connection(player).ok_or(status::NOT_FOUND)?;
        if sink.is_closed() {
            return Err(status::NOT_FOUND);
        }
        if sink.inject(body, skip_listeners) {
            Ok(())
        } else {
            Err(status::ERROR)
        }
    }

    fn send_plugin_message(&self, player: u128, channel: &str, data: &[u8]) -> bool {
        let Ok(channel) = soulshale_protocol::types::Identifier::new(channel) else {
            return false;
        };
        let Some((sink, _)) = self.connection(player) else {
            return false;
        };
        sink.send(
            &soulshale_protocol::packets::play::clientbound::CustomPayload {
                channel,
                data: soulshale_protocol::types::RawBytes(data.to_vec()),
            },
        );
        true
    }

    fn player_info(&self, player: u128) -> Option<PlayerInfo> {
        let global = self.global.upgrade()?;
        let entry = global
            .players
            .snapshot()
            .into_iter()
            .find(|p| p.uuid.0 == player)?;
        Some(PlayerInfo {
            world: u32::from(entry.world.0),
            game_mode: plugin_game_mode(entry.info.game_mode),
            op_level: global.access.op_level(player).map_or(0, u32::from),
            ping: i32::try_from(entry.info.latency).unwrap_or(i32::MAX),
            address: entry.ip,
        })
    }

    fn bedrock_player(&self, player: u128) -> Option<String> {
        let global = self.global.upgrade()?;
        Some(global.bedrock.get()?.player(player)?.to_json())
    }

    fn client_info(&self, player: u128) -> Option<soulshale_plugin_host::ClientFacts> {
        use soulshale_abi::{client_edition, client_flag};
        let global = self.global.upgrade()?;
        let entry = global
            .players
            .snapshot()
            .into_iter()
            .find(|p| p.uuid.0 == player)?;
        let own = soulshale_protocol::PROTOCOL_VERSION;
        let protocol = entry.details.as_ref().map_or(own, |d| d.protocol());
        let mut facts = soulshale_plugin_host::ClientFacts {
            edition: client_edition::JAVA,
            protocol,
            flags: 0,
            input_mode: 0,
            device_os: 0,
            version: if protocol == own {
                soulshale_protocol::VERSION_ID.to_owned()
            } else {
                soulshale_multiversion::Accepted::all()
                    .version(protocol)
                    .and_then(|v| v.names.first().map(|n| (*n).to_owned()))
                    .unwrap_or_default()
            },
            brand: entry
                .details
                .as_ref()
                .and_then(|d| d.brand())
                .unwrap_or_default()
                .to_owned(),
        };
        if protocol != own {
            facts.flags |= client_flag::TRANSLATED;
        }
        if entry.details.is_none() || entry.bedrock {
            facts.flags |= client_flag::VIRTUAL;
        }
        if entry.bedrock {
            facts.edition = client_edition::BEDROCK;
            if let Some(b) = global.bedrock.get().and_then(|f| f.player(player)) {
                facts.input_mode = u32::try_from(b.input_mode).unwrap_or(0);
                facts.device_os = b.device_os;
                facts.version.clone_from(&b.version);
            }
        }
        Some(facts)
    }

    fn player_data_load(&self, player: u128) -> Result<Option<Vec<u8>>, Status> {
        let Some(root) = self.player_store.load_nbt(player).map_err(|e| {
            log::warn!("Cannot read the data of player {player:032x}: {e}");
            status::ERROR
        })?
        else {
            return Ok(None);
        };
        let mut out = Vec::new();
        soulshale_nbt::write::write_named("", &root, &mut out).map_err(|_| status::ERROR)?;
        Ok(Some(out))
    }

    fn player_data_save(&self, player: u128, mut nbt: &[u8]) -> Result<(), Status> {
        let root =
            soulshale_nbt::read::read_named(&mut nbt, &mut soulshale_nbt::read::Budget::file())
                .map_err(|_| status::INVALID_ARGUMENT)?;
        let global = self.global.upgrade().ok_or(status::WRONG_PHASE)?;
        if self
            .player_store
            .merge_offline(player, root, || global.players.contains(Uuid(player)))
        {
            Ok(())
        } else {
            Err(status::WRONG_PHASE)
        }
    }

    fn bedrock_send_form(&self, player: u128, json: &str) -> Result<u32, i32> {
        use soulshale_abi::status;
        let global = self.global.upgrade().ok_or(status::WRONG_PHASE)?;
        let forms = global.bedrock.get().ok_or(status::NOT_FOUND)?;
        forms.send_json(player, json).map_err(|e| match e {
            soulshale_bedrock::SendError::NotFound => status::NOT_FOUND,
            soulshale_bedrock::SendError::Invalid => status::INVALID_ARGUMENT,
            soulshale_bedrock::SendError::Full => status::ERROR,
        })
    }

    fn scoreboard(&self, op: ScoreboardOp<'_>) -> Result<ScoreReply, i32> {
        let global = self
            .global
            .upgrade()
            .ok_or(soulshale_abi::status::WRONG_PHASE)?;
        server_api::scoreboard(&global, op)
    }

    fn boss_bar(&self, op: BossBarOp<'_>) -> Result<(), i32> {
        let global = self
            .global
            .upgrade()
            .ok_or(soulshale_abi::status::WRONG_PHASE)?;
        server_api::boss_bar(&global, op)
    }

    fn boss_bar_query(&self, key: Option<&str>) -> Result<String, i32> {
        let global = self
            .global
            .upgrade()
            .ok_or(soulshale_abi::status::WRONG_PHASE)?;
        server_api::boss_bar_query(&global, key)
    }

    fn stats(&self) -> Option<ServerStats> {
        let global = self.global.upgrade()?;
        let (tick, nanos) = {
            let times = global
                .tick_times
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (times.ticks(), times.average_nanos())
        };
        let tick_rate = f64::from(global.tick_rate().tick_rate());
        #[allow(clippy::cast_precision_loss)]
        let mspt = nanos as f64 / 1e6;
        let tps = if mspt > 0.0 {
            (1000.0 / mspt).min(tick_rate)
        } else {
            tick_rate
        };
        Some(ServerStats {
            tick,
            mspt,
            tps,
            tick_rate,
            online: u32::try_from(global.players.count()).unwrap_or(u32::MAX),
            max_players: u32::try_from(global.players.max_players()).unwrap_or(u32::MAX),
        })
    }

    fn set_motd(&self, motd: Text<'_>) -> bool {
        let Some(global) = self.global.upgrade() else {
            return false;
        };
        *global
            .motd
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(component(motd));
        true
    }

    fn access(&self, op: AccessOp<'_>) -> Result<bool, i32> {
        let global = self
            .global
            .upgrade()
            .ok_or(soulshale_abi::status::WRONG_PHASE)?;
        server_api::access(&global, op)
    }

    fn world_time(&self, world: u32) -> Option<i64> {
        server_api::world_time(&*self.global.upgrade()?, world)
    }

    fn set_world_time(&self, world: u32, time: i64) -> Result<(), i32> {
        let global = self
            .global
            .upgrade()
            .ok_or(soulshale_abi::status::WRONG_PHASE)?;
        server_api::set_world_time(&global, world, time)
    }

    fn weather(&self, world: u32) -> Option<soulshale_plugin_host::Weather> {
        let global = self.global.upgrade()?;
        let id = crate::world::WorldId(u16::try_from(world).ok()?);
        global.dimensions.name(id)?;
        let data = global.level.weather().clone();
        let weather = match (data.raining, data.thundering) {
            (true, true) => soulshale_abi::weather::THUNDER,
            (true, false) => soulshale_abi::weather::RAIN,
            _ => soulshale_abi::weather::CLEAR,
        };
        Some(soulshale_plugin_host::Weather {
            weather,
            rain_time: data.rain_time,
            thunder_time: data.thunder_time,
            clear_time: data.clear_weather_time,
        })
    }

    fn set_weather(&self, _world: u32, weather: u32, duration: i32) -> Result<(), i32> {
        let global = self
            .global
            .upgrade()
            .ok_or(soulshale_abi::status::WRONG_PHASE)?;
        server_api::set_weather(&global, weather, duration)
    }

    fn game_rule(&self, name: &str) -> Option<String> {
        server_api::game_rule(&*self.global.upgrade()?, name)
    }

    fn set_game_rule(&self, name: &str, value: &str) -> Result<(), i32> {
        let global = self
            .global
            .upgrade()
            .ok_or(soulshale_abi::status::WRONG_PHASE)?;
        server_api::set_game_rule(&global, name, value)
    }

    fn item_component(
        &self,
        item: &soulshale_nbt::Compound,
        component: &str,
    ) -> Result<Option<soulshale_nbt::Tag>, i32> {
        world16_api::item_component(item, component)
    }

    fn item_set_component(
        &self,
        item: &soulshale_nbt::Compound,
        component: &str,
        value: Option<&soulshale_nbt::Tag>,
    ) -> Result<soulshale_nbt::Compound, i32> {
        world16_api::item_set_component(item, component, value)
    }

    fn plugin_disabled(&self, plugin: &str) {
        if let Some(global) = self.global.upgrade() {
            world16_api::plugin_disabled(&global, plugin);
        }
    }
}

impl Services {
    /// The connection of an online player.
    fn connection(&self, player: u128) -> Option<crate::player_list::Receiver> {
        self.global.upgrade()?.players.connection(Uuid(player))
    }
}

/// A join or leave message after the plugins: `fire` gets it as JSON and returns a plugin's
/// replacement; an empty replacement shows none.
pub(crate) fn player_message(
    global: &Global,
    message: Component,
    fire: impl FnOnce(&str) -> Option<NewText>,
) -> Option<Component> {
    let wanted = global.plugins.wants(soulshale_abi::event::PLAYER_JOIN)
        || global.plugins.wants(soulshale_abi::event::PLAYER_LEAVE);
    if !wanted {
        return Some(message);
    }
    match fire(&message.to_json_string()) {
        None => Some(message),
        Some(text) if is_empty(&text) => None,
        Some(text) => Some(new_component(&text)),
    }
}

/// Whether a plugin's replacement text is empty (shows nothing).
fn is_empty(text: &NewText) -> bool {
    match text {
        NewText::Plain(s) => s.is_empty(),
        NewText::Json(s) => matches!(s.trim(), "" | "\"\""),
    }
}

/// A plugin's replacement text as a component.
pub(crate) fn new_component(text: &NewText) -> Component {
    match text {
        NewText::Plain(s) => component(Text::Plain(s)),
        NewText::Json(s) => component(Text::Json(s)),
    }
}

/// Bukkit's `PlayerKickEvent` for a kick the server decided (`/kick`, a plugin, idling,
/// spam; not protocol errors and shutdown) of `player` in `world`: `None` when a plugin
/// cancelled it, else the reason, maybe replaced.
pub(crate) fn player_kick(
    host: &PluginHost,
    world: u32,
    player: u128,
    reason: Component,
) -> Option<Component> {
    if !host.wants(soulshale_abi::event::PLAYER_KICK) {
        return Some(reason);
    }
    let text = reason.to_json_string();
    let mut event = soulshale_plugin_host::GameEvent {
        kind: soulshale_abi::event::PLAYER_KICK,
        world,
        entity: player,
        entity_type: "minecraft:player",
        text: &text,
        ..soulshale_plugin_host::GameEvent::default()
    };
    host.game_event(None, &mut event);
    if event.cancelled {
        return None;
    }
    Some(event.text_out.map_or(reason, |t| new_component(&t)))
}

/// The game mode as plugins number it.
pub(crate) fn plugin_game_mode(mode: soulshale_config::GameMode) -> u32 {
    use soulshale_abi::game_mode;
    match mode {
        soulshale_config::GameMode::Survival => game_mode::SURVIVAL,
        soulshale_config::GameMode::Creative => game_mode::CREATIVE,
        soulshale_config::GameMode::Adventure => game_mode::ADVENTURE,
        soulshale_config::GameMode::Spectator => game_mode::SPECTATOR,
    }
}

/// Asks the plugins whether a player's game mode may change; `true` when nobody objects.
pub(crate) fn game_mode_change(
    global: &Global,
    world: u32,
    player: u128,
    from: soulshale_config::GameMode,
    to: soulshale_config::GameMode,
) -> bool {
    !global
        .plugins
        .wants(soulshale_abi::event::PLAYER_GAME_MODE_CHANGE)
        || global.plugins.game_mode_change(
            world,
            player,
            plugin_game_mode(from),
            plugin_game_mode(to),
        )
}

/// The plugins' say on a login the server refused with `refusal` (or let in): the refusal
/// that stands, `None` to let the player in.
pub(crate) fn login(
    global: &Global,
    player: u128,
    name: &str,
    address: &str,
    reason: u32,
    refusal: Option<Component>,
) -> Option<Component> {
    let message = refusal
        .as_ref()
        .map(Component::to_json_string)
        .unwrap_or_default();
    let Some(outcome) = global
        .plugins
        .player_login(player, name, address, reason, &message)
    else {
        return refusal;
    };
    if !outcome.refused {
        return None;
    }
    match outcome.message {
        Some(text) => Some(new_component(&text)),
        None => {
            Some(refusal.unwrap_or_else(|| {
                Component::translatable("multiplayer.disconnect.generic", vec![])
            }))
        }
    }
}

/// The reads the plugin world functions need: a world's entities and level (blocks), and its
/// index. [`PluginWorld`] lends its world; [`LevelView`] what a hook site can lend.
pub(crate) trait ReadWorld {
    /// The world's index.
    fn world_id(&self) -> u32;
    /// Its entities; `WRONG_OWNER` when they are not readable here.
    fn entities(&self) -> Result<&Entities, i32>;
    /// Its level; `WRONG_OWNER` when it is not readable here.
    fn level(&self) -> Result<&Level, i32>;
}

impl ReadWorld for PluginWorld<'_> {
    fn world_id(&self) -> u32 {
        u32::from(self.0.id().0)
    }

    fn entities(&self) -> Result<&Entities, i32> {
        Ok(self.0.entities())
    }

    fn level(&self) -> Result<&Level, i32> {
        Ok(self.0.level())
    }
}

/// A world as plugins see it during a hook of its level (an event fired inside the tick):
/// read-only, and only what the hook site lends ([`HookWorld`]). Every write is `WRONG_OWNER`;
/// plugins write through their tasks as before.
pub(crate) struct LevelView<'a> {
    world: HookWorld<'a>,
    id: u32,
    /// A leaving player's persistent data, taken out of the level for its quit event: plugins
    /// change it there (as on Paper) and it is saved with the player.
    leaving: Option<(u128, &'a mut soulshale_nbt::Compound)>,
}

impl<'a> LevelView<'a> {
    pub(crate) fn new(world: HookWorld<'a>, id: u32) -> Self {
        LevelView {
            world,
            id,
            leaving: None,
        }
    }

    /// The view with a leaving player's persistent data writable.
    pub(crate) fn with_leaving(
        mut self,
        player: u128,
        data: &'a mut soulshale_nbt::Compound,
    ) -> Self {
        self.leaving = Some((player, data));
        self
    }
}

impl ReadWorld for LevelView<'_> {
    fn world_id(&self) -> u32 {
        self.id
    }

    fn entities(&self) -> Result<&Entities, i32> {
        self.world
            .entities
            .or(self.world.level.map(|l| &l.entities))
            .ok_or(soulshale_abi::status::WRONG_OWNER)
    }

    fn level(&self) -> Result<&Level, i32> {
        self.world.level.ok_or(soulshale_abi::status::WRONG_OWNER)
    }
}

impl WorldAccess for LevelView<'_> {
    fn id(&self) -> u32 {
        self.id
    }

    fn collision_boxes(
        &self,
        area: [f64; 6],
        border: bool,
        out: &mut Vec<[f64; 6]>,
    ) -> Result<(), i32> {
        anticheat_api::collision_boxes(self, area, border, out)
    }

    fn box_check(&self, area: [f64; 6], border: bool) -> Result<u32, i32> {
        anticheat_api::box_check(self, area, border)
    }

    fn collide_move(
        &self,
        bounds: [f64; 6],
        movement: [f64; 3],
        step_height: f32,
        on_ground: bool,
    ) -> Result<([f64; 3], u32), i32> {
        anticheat_api::collide_move(self, bounds, movement, step_height, on_ground)
    }

    fn player_state(&self, player: u128) -> Result<soulshale_abi::PlayerState, i32> {
        anticheat_api::player_state(self, player)
    }

    fn block(&self, [x, y, z]: [i32; 3]) -> Option<String> {
        let level = self.world.level?;
        level.loaded_block(BlockPos::new(x, y, z)).map(state_text)
    }

    fn set_block(&mut self, _pos: [i32; 3], _state: &str) -> Result<(), i32> {
        Err(soulshale_abi::status::WRONG_OWNER)
    }

    fn player_position(&self, player: u128) -> Option<[f64; 3]> {
        let entities = ReadWorld::entities(self).ok()?;
        let id = crate::commands::find_player(entities, player)?;
        let pos = entities.store.get(id)?.pos();
        Some([pos.x, pos.y, pos.z])
    }

    fn has_entity(&self, entity: u128) -> bool {
        ReadWorld::entities(self).is_ok_and(|e| crate::commands::find_player(e, entity).is_some())
    }

    fn entity_data(&self, entity: u128) -> Result<Option<&soulshale_nbt::Compound>, i32> {
        if let Some((player, data)) = &self.leaving
            && *player == entity
        {
            return Ok(Some(&**data).filter(|d| !d.is_empty()));
        }
        let entities = ReadWorld::entities(self)?;
        let id = any_entity(entities, entity).ok_or(soulshale_abi::status::NOT_FOUND)?;
        Ok(entities.persistent_data(id))
    }

    fn entity_data_mut(&mut self, entity: u128) -> Result<&mut soulshale_nbt::Compound, i32> {
        match &mut self.leaving {
            Some((player, data)) if *player == entity => Ok(&mut **data),
            _ => Err(soulshale_abi::status::WRONG_OWNER),
        }
    }

    fn block_id(&self, [x, y, z]: [i32; 3]) -> Option<u32> {
        let level = self.world.level?;
        level
            .loaded_block(BlockPos::new(x, y, z))
            .map(|state| u32::from(state.0))
    }

    fn set_block_id(&mut self, _pos: [i32; 3], _state: u32, _mode: SetMode) -> Result<bool, i32> {
        Err(soulshale_abi::status::WRONG_OWNER)
    }

    fn set_blocks(
        &mut self,
        _area: BlockBox,
        _states: &[u32],
        _mode: SetMode,
    ) -> Result<usize, i32> {
        Err(soulshale_abi::status::WRONG_OWNER)
    }

    fn player_get(&self, player: u128, prop: u32) -> Result<f64, i32> {
        world_api::player_get(self, player, prop)
    }

    fn player_statistic(&self, player: u128, name: &str) -> Result<i32, i32> {
        world_api::player_statistic(self, player, name)
    }

    fn entity_location(&self, entity: u128) -> Result<Location, i32> {
        world_api::entity_location(self, entity)
    }

    fn entity_type(&self, entity: u128) -> Result<String, i32> {
        world_api::entity_type(self, entity)
    }

    fn player_set(&mut self, _player: u128, _prop: u32, _value: f64) -> Result<(), i32> {
        Err(soulshale_abi::status::WRONG_OWNER)
    }

    fn set_velocity(&mut self, _entity: u128, _velocity: [f64; 3]) -> Result<(), i32> {
        Err(soulshale_abi::status::WRONG_OWNER)
    }

    fn spawn_entity(
        &mut self,
        _kind: &str,
        _pos: [f64; 3],
        _nbt: &soulshale_nbt::Compound,
    ) -> Result<u128, i32> {
        Err(soulshale_abi::status::WRONG_OWNER)
    }

    fn entities_near(&self, center: [f64; 3], radius: f64, kind: Option<&str>) -> Vec<u128> {
        world_api::entities_near(self, center, radius, kind)
    }

    fn entities_in_box(
        &self,
        min: [f64; 3],
        max: [f64; 3],
        kind: Option<&str>,
        found: &mut dyn FnMut(soulshale_plugin_host::EntityInfo),
    ) {
        world_api::entities_in_box(self, min, max, kind, found);
    }

    fn entity_nbt(&self, entity: u128) -> Result<soulshale_nbt::Compound, i32> {
        world_api::entity_nbt(self, entity)
    }

    fn item(&self, entity: u128, slot: &str) -> Result<soulshale_nbt::Compound, i32> {
        world_api::item(self, entity, slot)
    }

    fn block_entity_nbt(&self, pos: [i32; 3]) -> Result<soulshale_nbt::Compound, i32> {
        world_api::block_entity_nbt(self, pos)
    }

    fn merge_block_entity_nbt(
        &mut self,
        _pos: [i32; 3],
        _nbt: &soulshale_nbt::Compound,
    ) -> Result<(), i32> {
        Err(soulshale_abi::status::WRONG_OWNER)
    }

    fn entity_get(&self, entity: u128, prop: u32) -> Result<f64, i32> {
        entity_api::entity_get(self, entity, prop)
    }

    fn entity_name(&self, entity: u128) -> Result<Option<String>, i32> {
        entity_api::entity_name(self, entity)
    }

    fn passengers(&self, entity: u128) -> Result<Vec<u128>, i32> {
        entity_api::passengers(self, entity)
    }

    fn vehicle(&self, entity: u128) -> Result<Option<u128>, i32> {
        entity_api::vehicle(self, entity)
    }

    fn mob_target(&self, mob: u128) -> Result<Option<u128>, i32> {
        entity_api::mob_target(self, mob)
    }

    fn set_mob_target(&mut self, _mob: u128, _target: Option<u128>) -> Result<(), i32> {
        Err(soulshale_abi::status::WRONG_OWNER)
    }

    fn navigate(&mut self, _mob: u128, _to: [f64; 3], _speed: f64) -> Result<(), i32> {
        Err(soulshale_abi::status::WRONG_OWNER)
    }

    fn biome(&self, pos: [i32; 3]) -> Result<String, i32> {
        world16_api::biome(self, pos)
    }

    fn light(&self, pos: [i32; 3]) -> Result<(u32, u32), i32> {
        world16_api::light(self, pos)
    }
}

/// A world lent to a plugin call by its owner, with the server's shared state.
pub(crate) struct PluginWorld<'a>(pub(crate) &'a mut ServerWorld, pub(crate) &'a Global);

impl WorldAccess for PluginWorld<'_> {
    fn id(&self) -> u32 {
        u32::from(self.0.id().0)
    }

    fn block(&self, [x, y, z]: [i32; 3]) -> Option<String> {
        let pos = BlockPos::new(x, y, z);
        self.0.level().loaded_block(pos).map(state_text)
    }

    fn set_block(&mut self, [x, y, z]: [i32; 3], state: &str) -> Result<(), i32> {
        use soulshale_abi::status;
        let Some(state) = parse_state(state) else {
            return Err(status::INVALID_ARGUMENT);
        };
        let pos = BlockPos::new(x, y, z);
        let level = self.0.level_mut();
        if !level.is_loaded(pos) {
            return Err(status::NOT_FOUND);
        }
        level.set_block(pos, state, soulshale_game::level::update::ALL);
        Ok(())
    }

    fn player_position(&self, player: u128) -> Option<[f64; 3]> {
        let entities = self.0.entities();
        let id = crate::commands::find_player(entities, player)?;
        let pos = entities.store.get(id)?.pos();
        Some([pos.x, pos.y, pos.z])
    }

    fn has_entity(&self, entity: u128) -> bool {
        let entities = self.0.entities();
        crate::commands::find_player(entities, entity).is_some()
    }

    fn entity_data(&self, entity: u128) -> Result<Option<&soulshale_nbt::Compound>, i32> {
        let entities = self.0.entities();
        let id = any_entity(entities, entity).ok_or(soulshale_abi::status::NOT_FOUND)?;
        Ok(entities.persistent_data(id))
    }

    fn entity_data_mut(&mut self, entity: u128) -> Result<&mut soulshale_nbt::Compound, i32> {
        let entities = self.0.entities_mut();
        let id = any_entity(entities, entity).ok_or(soulshale_abi::status::NOT_FOUND)?;
        entities
            .persistent_data_mut(id)
            .ok_or(soulshale_abi::status::NOT_FOUND)
    }

    fn block_id(&self, [x, y, z]: [i32; 3]) -> Option<u32> {
        let pos = BlockPos::new(x, y, z);
        self.0
            .level()
            .loaded_block(pos)
            .map(|state| u32::from(state.0))
    }

    fn set_block_id(
        &mut self,
        [x, y, z]: [i32; 3],
        state: u32,
        mode: SetMode,
    ) -> Result<bool, i32> {
        use soulshale_abi::status;
        let state = plugin_state(state).ok_or(status::INVALID_ARGUMENT)?;
        let pos = BlockPos::new(x, y, z);
        let level = self.0.level_mut();
        if !level.is_loaded(pos) {
            return Err(status::NOT_FOUND);
        }
        Ok(level.set_block(pos, state, set_flags(mode)))
    }

    fn set_blocks(&mut self, area: BlockBox, states: &[u32], mode: SetMode) -> Result<usize, i32> {
        use soulshale_abi::{limits, status};
        if states
            .iter()
            .any(|&s| s != limits::NO_BLOCK && plugin_state(s).is_none())
        {
            return Err(status::INVALID_ARGUMENT);
        }
        let flags = set_flags(mode);
        let level = self.0.level_mut();
        let mut changed = 0;
        for ([x, y, z], &state) in area.positions().zip(states) {
            let pos = BlockPos::new(x, y, z);
            if let Some(state) = plugin_state(state)
                && level.is_loaded(pos)
                && level.set_block(pos, state, flags)
            {
                changed += 1;
            }
        }
        Ok(changed)
    }

    fn player_get(&self, player: u128, prop: u32) -> Result<f64, i32> {
        world_api::player_get(self, player, prop)
    }

    fn player_set(&mut self, player: u128, prop: u32, value: f64) -> Result<(), i32> {
        world_api::player_set(self, player, prop, value)
    }

    fn player_statistic(&self, player: u128, name: &str) -> Result<i32, i32> {
        world_api::player_statistic(self, player, name)
    }

    fn player_set_statistic(&mut self, player: u128, name: &str, value: i32) -> Result<(), i32> {
        world_api::player_set_statistic(self, player, name, value)
    }

    fn entity_location(&self, entity: u128) -> Result<Location, i32> {
        world_api::entity_location(self, entity)
    }

    fn entity_type(&self, entity: u128) -> Result<String, i32> {
        world_api::entity_type(self, entity)
    }

    fn teleport(&mut self, entity: u128, to: Location) -> Result<(), i32> {
        world_api::teleport(self, entity, to)
    }

    fn load_chunk(&mut self, x: i32, z: i32) -> Result<(), i32> {
        let limit = 30_000_000 >> 4;
        if x.abs() > limit || z.abs() > limit {
            return Err(status::INVALID_ARGUMENT);
        }
        self.0
            .level_mut()
            .load_chunk(soulshale_base::ChunkPos::new(x, z));
        Ok(())
    }

    fn spawn(&self) -> Result<Location, i32> {
        Ok(world_api::spawn(self))
    }

    fn set_spawn(&mut self, pos: [f64; 3], yaw: f32, pitch: f32) -> Result<(), i32> {
        world_api::set_spawn(self, pos, yaw, pitch);
        Ok(())
    }

    fn set_velocity(&mut self, entity: u128, velocity: [f64; 3]) -> Result<(), i32> {
        world_api::set_velocity(self, entity, velocity)
    }

    fn spawn_entity(
        &mut self,
        kind: &str,
        pos: [f64; 3],
        nbt: &soulshale_nbt::Compound,
    ) -> Result<u128, i32> {
        world_api::spawn_entity(self, kind, pos, nbt)
    }

    fn remove_entity(&mut self, entity: u128) -> Result<(), i32> {
        world_api::remove_entity(self, entity)
    }

    fn entities_near(&self, center: [f64; 3], radius: f64, kind: Option<&str>) -> Vec<u128> {
        world_api::entities_near(self, center, radius, kind)
    }

    fn entities_in_box(
        &self,
        min: [f64; 3],
        max: [f64; 3],
        kind: Option<&str>,
        found: &mut dyn FnMut(soulshale_plugin_host::EntityInfo),
    ) {
        world_api::entities_in_box(self, min, max, kind, found);
    }

    fn entity_nbt(&self, entity: u128) -> Result<soulshale_nbt::Compound, i32> {
        world_api::entity_nbt(self, entity)
    }

    fn merge_entity_nbt(&mut self, entity: u128, nbt: &soulshale_nbt::Compound) -> Result<(), i32> {
        world_api::merge_entity_nbt(self, entity, nbt)
    }

    fn add_effect(
        &mut self,
        entity: u128,
        effect: &str,
        duration: i32,
        amplifier: i32,
        flags: u32,
    ) -> Result<(), i32> {
        world_api::add_effect(self, entity, effect, duration, amplifier, flags)
    }

    fn remove_effect(&mut self, entity: u128, effect: Option<&str>) -> Result<(), i32> {
        world_api::remove_effect(self, entity, effect)
    }

    fn give_item(&mut self, player: u128, item: &soulshale_nbt::Compound) -> Result<(), i32> {
        world_api::give_item(self, player, item)
    }

    fn item(&self, entity: u128, slot: &str) -> Result<soulshale_nbt::Compound, i32> {
        world_api::item(self, entity, slot)
    }

    fn set_item(
        &mut self,
        entity: u128,
        slot: &str,
        item: &soulshale_nbt::Compound,
    ) -> Result<(), i32> {
        world_api::set_item(self, entity, slot, item)
    }

    fn block_entity_nbt(&self, pos: [i32; 3]) -> Result<soulshale_nbt::Compound, i32> {
        world_api::block_entity_nbt(self, pos)
    }

    fn merge_block_entity_nbt(
        &mut self,
        pos: [i32; 3],
        nbt: &soulshale_nbt::Compound,
    ) -> Result<(), i32> {
        world_api::merge_block_entity_nbt(self, pos, nbt)
    }

    fn set_advancement(
        &mut self,
        player: u128,
        advancement: &str,
        criterion: Option<&str>,
        grant: bool,
    ) -> Result<(), i32> {
        world_api::set_advancement(self, player, advancement, criterion, grant)
    }

    fn advancement_done(&self, player: u128, advancement: &str) -> Result<bool, i32> {
        world_api::advancement_done(self, player, advancement)
    }

    fn entity_get(&self, entity: u128, prop: u32) -> Result<f64, i32> {
        entity_api::entity_get(self, entity, prop)
    }

    fn entity_set(&mut self, entity: u128, prop: u32, value: f64) -> Result<(), i32> {
        entity_api::entity_set(self, entity, prop, value)
    }

    fn entity_name(&self, entity: u128) -> Result<Option<String>, i32> {
        entity_api::entity_name(self, entity)
    }

    fn set_entity_name(&mut self, entity: u128, name: Option<Text<'_>>) -> Result<(), i32> {
        entity_api::set_entity_name(self, entity, name)
    }

    fn passengers(&self, entity: u128) -> Result<Vec<u128>, i32> {
        entity_api::passengers(self, entity)
    }

    fn vehicle(&self, entity: u128) -> Result<Option<u128>, i32> {
        entity_api::vehicle(self, entity)
    }

    fn viewers(&self, entity: u128) -> Result<Vec<u128>, i32> {
        entity_api::viewers(self, entity)
    }

    fn attribute_modifiers(&self, entity: u128, attribute: &str) -> Result<String, i32> {
        entity_api::attribute_modifiers(self, entity, attribute)
    }

    fn mount(&mut self, passenger: u128, vehicle: u128) -> Result<(), i32> {
        entity_api::mount(self, passenger, vehicle)
    }

    fn dismount(&mut self, passenger: u128) -> Result<(), i32> {
        entity_api::dismount(self, passenger)
    }

    fn attribute(&self, entity: u128, attribute: &str) -> Result<(f64, f64), i32> {
        entity_api::attribute(self, entity, attribute)
    }

    fn set_attribute_base(&mut self, entity: u128, attribute: &str, value: f64) -> Result<(), i32> {
        entity_api::set_attribute_base(self, entity, attribute, value)
    }

    fn attribute_modifier(
        &mut self,
        entity: u128,
        attribute: &str,
        id: &str,
        change: Option<(f64, u32)>,
    ) -> Result<(), i32> {
        entity_api::attribute_modifier(self, entity, attribute, id, change)
    }

    fn mob_target(&self, mob: u128) -> Result<Option<u128>, i32> {
        entity_api::mob_target(self, mob)
    }

    fn set_mob_target(&mut self, mob: u128, target: Option<u128>) -> Result<(), i32> {
        entity_api::set_mob_target(self, mob, target)
    }

    fn navigate(&mut self, mob: u128, to: [f64; 3], speed: f64) -> Result<(), i32> {
        entity_api::navigate(self, mob, to, speed)
    }

    fn spawn_npc(&mut self, npc: &soulshale_plugin_host::NpcSpawn<'_>) -> Result<u128, i32> {
        npc_api::spawn_npc(self, npc)
    }

    fn set_npc_profile(&mut self, npc: u128, name: &str, properties: &str) -> Result<(), i32> {
        npc_api::set_profile(self, npc, name, properties)
    }

    fn move_to(&mut self, mob: u128, to: [f64; 3], speed: f64) -> Result<(), i32> {
        npc_api::move_to(self, mob, to, speed)
    }

    fn attack(&mut self, mob: u128, target: u128) -> Result<bool, i32> {
        npc_api::attack(self, mob, target)
    }

    fn add_goal(&mut self, mob: u128, goal: soulshale_plugin_host::PluginGoal) -> Result<u64, i32> {
        entity_api::add_goal(self, mob, goal)
    }

    fn remove_goal(&mut self, mob: u128, goal: u64) -> Result<(), i32> {
        entity_api::remove_goal(self, mob, goal)
    }

    fn clear_goals(&mut self, mob: u128, which: u32) -> Result<(), i32> {
        entity_api::clear_goals(self, mob, which)
    }

    fn biome(&self, pos: [i32; 3]) -> Result<String, i32> {
        world16_api::biome(self, pos)
    }

    fn set_biome(&mut self, area: BlockBox, biome: &str) -> Result<(), i32> {
        world16_api::set_biome(self, area, biome)
    }

    fn light(&self, pos: [i32; 3]) -> Result<(u32, u32), i32> {
        world16_api::light(self, pos)
    }

    fn chunk_state(&self, x: i32, z: i32) -> Result<u32, i32> {
        world16_api::chunk_state(self, x, z)
    }

    fn chunk_capture(
        &self,
        x: i32,
        z: i32,
    ) -> Result<Box<dyn soulshale_plugin_host::ChunkCaptured>, i32> {
        world16_api::chunk_capture(self, x, z)
    }

    fn read_chunk(&mut self, read: &mut soulshale_plugin_host::ChunkRead<'_>) -> Result<(), i32> {
        batch_api::read_chunk(self, read)
    }

    fn write_chunk(&mut self, write: &soulshale_plugin_host::ChunkWrite<'_>) -> Result<u32, i32> {
        batch_api::write_chunk(self, write)
    }

    fn force_load(&mut self, x: i32, z: i32, on: bool) -> Result<(), i32> {
        world16_api::force_load(self, x, z, on)
    }

    fn chunk_ticket(&mut self, plugin: &str, x: i32, z: i32, add: bool) -> Result<(), i32> {
        world16_api::chunk_ticket(self, plugin, x, z, add)
    }

    fn border(&self) -> Result<soulshale_abi::BorderInfo, i32> {
        world16_api::border(self)
    }

    fn set_border(&mut self, border: &soulshale_abi::BorderInfo) -> Result<(), i32> {
        world16_api::set_border(self, border)
    }

    fn explode(
        &mut self,
        center: [f64; 3],
        power: f32,
        flags: u32,
        source: Option<u128>,
    ) -> Result<(), i32> {
        world16_api::explode(self, center, power, flags, source)
    }

    fn raytrace(
        &self,
        from: [f64; 3],
        to: [f64; 3],
        flags: u32,
        ignore: Option<u128>,
    ) -> Result<soulshale_abi::RayHit, i32> {
        world16_api::raytrace(self, from, to, flags, ignore)
    }

    fn collision_boxes(
        &self,
        area: [f64; 6],
        border: bool,
        out: &mut Vec<[f64; 6]>,
    ) -> Result<(), i32> {
        anticheat_api::collision_boxes(self, area, border, out)
    }

    fn box_check(&self, area: [f64; 6], border: bool) -> Result<u32, i32> {
        anticheat_api::box_check(self, area, border)
    }

    fn collide_move(
        &self,
        bounds: [f64; 6],
        movement: [f64; 3],
        step_height: f32,
        on_ground: bool,
    ) -> Result<([f64; 3], u32), i32> {
        anticheat_api::collide_move(self, bounds, movement, step_height, on_ground)
    }

    fn player_state(&self, player: u128) -> Result<soulshale_abi::PlayerState, i32> {
        anticheat_api::player_state(self, player)
    }

    fn open_menu(
        &mut self,
        player: u128,
        menu: &soulshale_plugin_host::Menu<'_>,
    ) -> Result<u32, i32> {
        world16_api::open_menu(self, player, menu)
    }

    fn menu_item(&self, player: u128, slot: u32) -> Result<soulshale_nbt::Compound, i32> {
        world16_api::menu_item(self, player, slot)
    }

    fn set_menu_item(
        &mut self,
        player: u128,
        slot: u32,
        item: &soulshale_nbt::Compound,
    ) -> Result<(), i32> {
        world16_api::set_menu_item(self, player, slot, item)
    }

    fn close_menu(&mut self, player: u128) -> Result<(), i32> {
        world16_api::close_menu(self, player)
    }
}

/// An entity of a world by UUID: players by their index, other entities by a scan.
fn any_entity(
    entities: &soulshale_game::entities::Entities,
    uuid: u128,
) -> Option<soulshale_world::entity::EntityId> {
    entities.store.by_uuid(uuid)
}

/// A block state id from a plugin, if it is one.
fn plugin_state(state: u32) -> Option<BlockState> {
    let state = BlockState(u16::try_from(state).ok()?);
    state.is_valid().then_some(state)
}

/// The `setBlock` flags of a plugin's block change.
fn set_flags(mode: SetMode) -> u32 {
    use soulshale_game::level::update;
    match mode {
        SetMode::Update => update::ALL,
        SetMode::NoPhysics => update::CLIENTS | update::KNOWN_SHAPE,
    }
}

/// The game hooks of one world, forwarding to the plugins.
pub(crate) struct Hooks<'a> {
    pub(crate) host: &'a PluginHost,
    pub(crate) world: u32,
    /// The replay viewer's guard, first (#444).
    pub(crate) guard: Option<&'a crate::replay_guard::Guard>,
}

impl<'a> Hooks<'a> {
    /// The hooks of a world by its id.
    pub(crate) fn of_world(global: &'a Global, world: crate::world::WorldId) -> Self {
        Hooks {
            host: &global.plugins,
            world: u32::from(world.0),
            guard: global.replay_guard.as_deref(),
        }
    }

    /// The hooks of the world with this dimension key.
    pub(crate) fn of(global: &'a Global, dimension: &str) -> Self {
        Hooks {
            host: &global.plugins,
            world: world_index(global, dimension),
            guard: global.replay_guard.as_deref(),
        }
    }

    /// Whether the replay viewer's guard takes `player`'s event (a viewer's).
    fn guarded(&self, player: u128) -> bool {
        self.guard.is_some_and(|g| g.is_viewer(player))
    }
}

impl Hooks<'_> {
    /// A player event about a block; `false` when a plugin cancelled it.
    fn player_block(&self, kind: u32, player: u128, pos: BlockPos, state: BlockState) -> bool {
        !self.host.wants(kind)
            || self.host.player_block(
                kind,
                self.world,
                player,
                [pos.x, pos.y, pos.z],
                &state_text(state),
            )
    }
}

/// The game hooks a level keeps ([`soulshale_game::level::Level::set_hooks`]): the hooks of
/// one world, owning a handle of the plugin host.
#[derive(Debug)]
pub(crate) struct WorldHooks {
    host: PluginHost,
    world: u32,
    guard: Option<Arc<crate::replay_guard::Guard>>,
}

impl WorldHooks {
    pub(crate) fn new(global: &Global, world: crate::world::WorldId) -> Self {
        WorldHooks {
            host: global.plugins.clone(),
            world: u32::from(world.0),
            guard: global.replay_guard.clone(),
        }
    }

    fn hooks(&self) -> Hooks<'_> {
        Hooks {
            host: &self.host,
            world: self.world,
            guard: self.guard.as_deref(),
        }
    }
}

impl GameHooks for WorldHooks {
    fn wants(&self, kind: u32) -> bool {
        self.hooks().wants(kind)
    }

    fn event(&self, world: HookWorld<'_>, event: &mut soulshale_game::hooks::Event) {
        GameHooks::event(&self.hooks(), world, event);
    }

    fn entity_damage(
        &self,
        world: HookWorld<'_>,
        entity: u128,
        entity_type: &str,
        damage_type: &str,
        amount: f32,
        attacker: Option<u128>,
        direct: Option<u128>,
    ) -> Option<f32> {
        self.hooks().entity_damage(
            world,
            entity,
            entity_type,
            damage_type,
            amount,
            attacker,
            direct,
        )
    }

    fn block_break(
        &self,
        world: HookWorld<'_>,
        player: u128,
        pos: BlockPos,
        state: BlockState,
    ) -> bool {
        self.hooks().block_break(world, player, pos, state)
    }

    fn block_place(
        &self,
        world: HookWorld<'_>,
        player: u128,
        pos: BlockPos,
        state: BlockState,
    ) -> bool {
        self.hooks().block_place(world, player, pos, state)
    }

    fn bed_enter(&self, player: u128, pos: BlockPos, state: BlockState) -> bool {
        self.hooks().bed_enter(player, pos, state)
    }

    fn bed_leave(&self, player: u128, pos: BlockPos, state: BlockState) {
        self.hooks().bed_leave(player, pos, state);
    }

    fn spawn_change(&self, player: u128, pos: BlockPos, state: BlockState) -> bool {
        self.hooks().spawn_change(player, pos, state)
    }

    fn player_death(
        &self,
        world: HookWorld<'_>,
        player: u128,
        damage_type: &str,
        killer: Option<u128>,
        death: &mut soulshale_game::hooks::Death,
    ) {
        self.hooks()
            .player_death(world, player, damage_type, killer, death);
    }

    fn entity_death(
        &self,
        world: HookWorld<'_>,
        entity: u128,
        entity_type: &str,
        damage_type: &str,
        killer: Option<u128>,
    ) {
        self.hooks()
            .entity_death(world, entity, entity_type, damage_type, killer);
    }

    fn player_interact(
        &self,
        world: HookWorld<'_>,
        player: u128,
        action: u32,
        hand: u32,
        item: &str,
        block: Option<(BlockPos, u32, BlockState)>,
    ) -> bool {
        self.hooks()
            .player_interact(world, player, action, hand, item, block)
    }
}

fn place(world: u32, p: soulshale_game::hooks::Place) -> Location {
    Location {
        world: p.world.unwrap_or(world),
        pos: p.pos,
        yaw: p.yaw,
        pitch: p.pitch,
    }
}

impl Hooks<'_> {
    /// Fires an event of the kinds since ABI 1.6 without world access; see
    /// [`Hooks::event_in`].
    pub(crate) fn event(&self, event: &mut soulshale_game::hooks::Event) {
        self.event_in(None, event);
    }

    /// Fires an event of the kinds since ABI 1.6; `world` is the event's world when the
    /// caller owns it whole (handlers may then touch it).
    pub(crate) fn event_in(
        &self,
        world: Option<&mut dyn WorldAccess>,
        event: &mut soulshale_game::hooks::Event,
    ) {
        if self.guard.is_some_and(|g| g.event(event)) || !self.host.wants(event.kind) {
            return;
        }
        let state = event.state.map(state_text).unwrap_or_default();
        let mut e = soulshale_plugin_host::GameEvent {
            kind: event.kind,
            cancelled: event.cancelled,
            world: self.world,
            entity: event.entity,
            entity_type: &event.entity_type,
            other: event.other,
            other_type: &event.other_type,
            source: event.source,
            player: event.player,
            cause: event.cause,
            key: &event.key,
            pos: [event.pos.x, event.pos.y, event.pos.z],
            state: &state,
            from: place(self.world, event.from),
            to: place(self.world, event.to),
            item: &event.item,
            other_item: &event.other_item,
            text: &event.text,
            amount: event.amount,
            value: event.value,
            extra: event.extra,
            flags: event.flags,
            item_out: None,
            text_out: None,
        };
        self.host.game_event(world, &mut e);
        event.cancelled = e.cancelled;
        event.to = soulshale_game::hooks::Place {
            world: (e.to.world != self.world).then_some(e.to.world),
            pos: e.to.pos,
            yaw: e.to.yaw,
            pitch: e.to.pitch,
        };
        event.amount = e.amount;
        event.value = e.value;
        event.extra = e.extra;
        event.flags = e.flags;
        event.item_out = e.item_out;
        event.text_out = e.text_out.map(|t| match t {
            NewText::Plain(s) => soulshale_game::hooks::NewText::Plain(s),
            NewText::Json(s) => soulshale_game::hooks::NewText::Json(s),
        });
    }
}

impl GameHooks for Hooks<'_> {
    fn wants(&self, kind: u32) -> bool {
        self.host.wants(kind) || self.guard.is_some_and(|g| g.wants(kind))
    }

    fn event(&self, world: HookWorld<'_>, event: &mut soulshale_game::hooks::Event) {
        if self.guard.is_some_and(|g| g.event(event)) || !self.host.wants(event.kind) {
            return;
        }
        let mut view = LevelView::new(world, self.world);
        self.event_in(Some(&mut view), event);
    }

    fn entity_damage(
        &self,
        world: HookWorld<'_>,
        entity: u128,
        entity_type: &str,
        damage_type: &str,
        amount: f32,
        attacker: Option<u128>,
        direct: Option<u128>,
    ) -> Option<f32> {
        if !self.host.wants(soulshale_abi::event::ENTITY_DAMAGE) {
            return Some(amount);
        }
        self.host.entity_damage(
            Some(&mut LevelView::new(world, self.world)),
            self.world,
            entity,
            entity_type,
            damage_type,
            amount,
            attacker,
            direct,
        )
    }

    fn block_break(
        &self,
        world: HookWorld<'_>,
        player: u128,
        pos: BlockPos,
        state: BlockState,
    ) -> bool {
        use soulshale_abi::event;
        if self.guarded(player) {
            return false;
        }
        !self.host.wants(event::BLOCK_BREAK)
            || self.host.block_change(
                Some(&mut LevelView::new(world, self.world)),
                false,
                self.world,
                player,
                [pos.x, pos.y, pos.z],
                &state_text(state),
            )
    }

    fn block_place(
        &self,
        world: HookWorld<'_>,
        player: u128,
        pos: BlockPos,
        state: BlockState,
    ) -> bool {
        use soulshale_abi::event;
        if self.guarded(player) {
            return false;
        }
        !self.host.wants(event::BLOCK_PLACE)
            || self.host.block_change(
                Some(&mut LevelView::new(world, self.world)),
                true,
                self.world,
                player,
                [pos.x, pos.y, pos.z],
                &state_text(state),
            )
    }

    fn bed_enter(&self, player: u128, pos: BlockPos, state: BlockState) -> bool {
        self.player_block(soulshale_abi::event::PLAYER_BED_ENTER, player, pos, state)
    }

    fn bed_leave(&self, player: u128, pos: BlockPos, state: BlockState) {
        self.player_block(soulshale_abi::event::PLAYER_BED_LEAVE, player, pos, state);
    }

    fn spawn_change(&self, player: u128, pos: BlockPos, state: BlockState) -> bool {
        self.player_block(
            soulshale_abi::event::PLAYER_SPAWN_CHANGE,
            player,
            pos,
            state,
        )
    }

    fn player_death(
        &self,
        world: HookWorld<'_>,
        player: u128,
        damage_type: &str,
        killer: Option<u128>,
        death: &mut soulshale_game::hooks::Death,
    ) {
        if !self.host.wants(soulshale_abi::event::PLAYER_DEATH) {
            return;
        }
        let message = death
            .message
            .as_ref()
            .map(Component::to_json_string)
            .unwrap_or_default();
        let Some(outcome) = self.host.player_death(
            Some(&mut LevelView::new(world, self.world)),
            self.world,
            player,
            damage_type,
            killer,
            &message,
            death.keep_inventory,
        ) else {
            return;
        };
        death.keep_inventory = outcome.keep_inventory;
        if let Some(text) = outcome.message {
            death.message = (!is_empty(&text)).then(|| new_component(&text));
        }
    }

    fn entity_death(
        &self,
        world: HookWorld<'_>,
        entity: u128,
        entity_type: &str,
        damage_type: &str,
        killer: Option<u128>,
    ) {
        if !self.host.wants(soulshale_abi::event::ENTITY_DEATH) {
            return;
        }
        self.host.entity_death(
            Some(&mut LevelView::new(world, self.world)),
            self.world,
            entity,
            entity_type,
            damage_type,
            killer,
        );
    }

    fn player_interact(
        &self,
        world: HookWorld<'_>,
        player: u128,
        action: u32,
        hand: u32,
        item: &str,
        block: Option<(BlockPos, u32, BlockState)>,
    ) -> bool {
        if self
            .guard
            .is_some_and(|g| g.interact(player, action, hand, item))
        {
            return false;
        }
        if !self.host.wants(soulshale_abi::event::PLAYER_INTERACT) {
            return true;
        }
        let state = block.map(|(_, _, state)| state_text(state));
        let target = block.map(|(pos, face, _)| InteractTarget {
            pos: [pos.x, pos.y, pos.z],
            face,
            state: state.as_deref().unwrap_or(""),
        });
        self.host.player_interact(
            Some(&mut LevelView::new(world, self.world)),
            self.world,
            player,
            action,
            hand,
            item,
            target,
        )
    }
}
