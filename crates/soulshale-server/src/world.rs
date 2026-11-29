//! Worlds as the server sees them, their tick context and cross-world hand-offs.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use soulshale_base::ChunkPos;
use soulshale_base::hash::FxHashMap;
use soulshale_config::{TrackingRules, WorldRules};
use soulshale_game::entities::Entities;
use soulshale_game::level::Level;
use soulshale_game::level::tiles::{Phases, TileRun};
use soulshale_world::chunks::{Chunks, FULL_LEVEL, MAX_FOCUS, MAX_TICKET_LEVEL, TicketId};
use soulshale_world::entity::EntityId;
use soulshale_world::tracking::{EntityTracker, TrackerInput, TrackerOutput, Viewer};

use crate::blocks::LevelEffects;
use crate::compute::Compute;
use crate::global::Global;
use crate::players::{FanOut, WorldBlocks, WorldPlayers};
use crate::world_setup::ChunkPackets;
use crate::world_updates::WorldUpdates;

/// `PrepareSpawnTask.PREPARE_CHUNK_RADIUS`: chunks around the spawn that are full before a
/// joining player is placed.
const PREPARE_CHUNK_RADIUS: u8 = 3;

/// Radius of the chunks [`ServerWorld::warm_spawn`] keeps loaded around the world spawn: the
/// prepared spawn area and the ring around it its light reads.
const WARM_SPAWN_RADIUS: i32 = PREPARE_CHUNK_RADIUS as i32 + 1;

/// `TicketType.PLAYER_SPAWN`'s timeout: a prepared spawn ticket goes this many ticks after
/// its connection ended.
const PREPARED_SPAWN_TIMEOUT: u64 = 20;

/// The spawn chunks of an admitted login, loading while the client configures
/// (`PrepareSpawnTask`): taken over by [`ServerWorld::join_player`].
struct PreparedSpawn {
    uuid: u128,
    ticket: TicketId,
    chunk: ChunkPos,
    /// Alive while the connection is.
    connection: std::sync::Weak<soulshale_net::ClientDetails>,
    /// The tick the connection was first seen closed.
    closed_at: Option<u64>,
}

pub(crate) mod overload;
/// How long before the next tick's deadline chunks stop going live between ticks
/// ([`ServerWorld::pump_chunks`]).
const BETWEEN_TICKS_MARGIN: Duration = Duration::from_millis(2);

mod travel;

/// A world (dimension) of this server: its index in Vanilla's tick order (overworld, nether,
/// end, then others).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorldId(pub u16);

/// `Level.getWorldBorderAdjustedRespawnData`: a world spawn outside the world border moves to
/// the top of the border's centre column (`MOTION_BLOCKING`).
pub(crate) fn effective_spawn(
    level: &soulshale_game::level::Level,
    spawn: (soulshale_base::Vec3, f32),
) -> (soulshale_base::Vec3, f32) {
    let (pos, yaw) = spawn;
    let block = soulshale_base::BlockPos::containing(pos.x, pos.y, pos.z);
    if level.border.is_block_within_bounds(block) {
        return spawn;
    }
    let center =
        soulshale_base::BlockPos::containing(level.border.center_x(), 0.0, level.border.center_z());
    let y = soulshale_game::portal::height_at(
        level,
        soulshale_chunk::HeightmapKind::MotionBlocking,
        center.x,
        center.z,
    );
    (
        soulshale_base::Vec3::new(
            f64::from(center.x) + 0.5,
            f64::from(y),
            f64::from(center.z) + 0.5,
        ),
        yaw,
    )
}

impl WorldId {
    /// The index into the server's world list.
    pub fn index(self) -> usize {
        usize::from(self.0)
    }
}

/// Work that runs on a world's owner with exclusive access to it.
pub type WorldTask = Box<dyn FnOnce(&mut ServerWorld) + Send + 'static>;

/// One loaded world, owned by exactly one thread at a time: its world thread in parallel mode,
/// the server thread in sequential mode.
///
/// The game state is the [`Level`] (chunks, entities, simulation); the world adds the
/// players' connections, entity tracking and what is sent to clients.
pub struct ServerWorld {
    id: WorldId,
    dimension: String,
    rules: Arc<WorldRules>,
    ticks: u64,
    level: Level,
    /// Where the level's command blocks find the other worlds' levels during the tick.
    lent: Arc<crate::commands::LentLevels>,
    tracker: Box<dyn EntityTracker>,
    /// The tracker's result of the last tick.
    entity_updates: TrackerOutput,
    /// Buffers of the batched sending of `entity_updates`.
    fan_out: FanOut,
    /// Overload protection of the tracker.
    overload: Overload,
    /// The overload regulator (`performance.overload`).
    regulator: overload::Regulator,
    /// The view distance under memory pressure (`performance.overload.memory-percent`).
    memory_relief: overload::MemoryRelief,
    /// The memory limit of the server in bytes (`performance.budget.memory`).
    memory_limit: Option<u64>,
    /// The view distance of the world's settings, before memory pressure lowers it.
    rule_view_distance: u8,
    /// The simulation distance of the world's rules, before the regulator's relief.
    rule_simulation_distance: u8,
    viewers: Vec<Viewer>,
    /// Players the server moved for their client this tick (`ChunkMap.move`), for the
    /// tracker.
    moved_viewers: Vec<EntityId>,
    /// Until when chunks may go live and be sent between ticks: shortly before the next
    /// tick's deadline ([`ServerWorld::pump_chunks`]).
    between_until: Option<Instant>,
    /// Chunks that became ready to go live between ticks, and the players waiting for them.
    due_between: Vec<ChunkPos>,
    waiting_players: Vec<EntityId>,
    pub(crate) players: WorldPlayers,
    packets: ChunkPackets,
    /// Sounds and crack progress of the player handlers.
    effects: LevelEffects,
    /// The counters of the world access rules at the last report ([`Self::report_rules`]).
    reported: RuleCounters,
    updates: WorldUpdates,
    /// The centre chunk of every player with tickets.
    player_tickets: FxHashMap<EntityId, ChunkPos>,
    /// Joins waiting for the chunks around their spawn (`PrepareSpawnTask`), with the ticket
    /// that loads them.
    spawn_waiting: Vec<(TicketId, ChunkPos, crate::players::Arrival)>,
    /// Spawn tickets of logins still configuring.
    spawn_prepared: Vec<PreparedSpawn>,
    /// `performance.chunks.warm-spawn`: whether the server asked to keep the spawn area warm
    /// ([`ServerWorld::warm_spawn`]), and the centre and tickets that hold it.
    warm_spawn: (bool, Option<(ChunkPos, Vec<TicketId>)>),
    /// The players' chunk ticket and simulation ticket at each centre chunk with the number
    /// of players there: equal tickets at one chunk give the same levels as one, so dense
    /// players crossing chunks do not recompute the levels of their whole view.
    center_tickets: FxHashMap<ChunkPos, (u32, TicketId, TicketId)>,
    /// Where the moving players' views head ([`Chunks::set_focus`]); reused per tick.
    focus: Vec<ChunkPos>,
    scratch: Vec<ChunkPos>,
    /// `performance.region-threading`: the busy tiles' measured costs (empty while it is off).
    tile_costs: soulshale_game::level::tiles::TileCosts,
    /// Weather, lightning and the players' survival.
    pub(crate) survival: crate::survival::WorldSurvival,
    /// Mobs: their tick, the players' attacks and spawning.
    pub(crate) mobs: crate::mobs::WorldMobs,
    /// Loading and saving the entities of chunks.
    /// Player ids of the tick (block effects).
    player_scratch: Vec<soulshale_world::entity::EntityId>,
    /// The players' walks for [`ServerWorld::players_inside_blocks`] worked out ahead on the
    /// tick phase threads (by position in `player_scratch`; empty with one thread).
    plates_ahead: Vec<soulshale_game::block::plate::PlatesAhead>,
    /// The dimension's saved data (`<dimension>/data/`: world border, chunk tickets, raids,
    /// ...); systems register here when they come.
    pub(crate) data: soulshale_storage::saved_data::SavedDataStore,
    /// The saved chunk tickets of types Soulshale does not know, written back unchanged.
    kept_tickets: Vec<soulshale_nbt::Tag>,
    /// The portal tickets changed since the last save.
    tickets_dirty: bool,
    /// [`ServerWorld::release_memory`] ran and no player has been here since.
    memory_released: bool,
    /// Players arriving from other worlds or respawning, waiting for their destination.
    arrivals: Vec<travel::Waiting>,
    /// Entities besides players arriving through portals, waiting for their destination.
    entity_arrivals: Vec<travel::EntityWaiting>,
    /// Players in End gateways waiting for the exit's chunks.
    gateway_waits: Vec<travel::GatewayWait>,
    /// Portal tickets with the tick they expire.
    portal_tickets: Vec<travel::PortalTicket>,
    /// Ender pearl tickets (load and simulation) by chunk with the tick they expire; placing
    /// one again only extends it.
    pearl_tickets: FxHashMap<ChunkPos, (u64, TicketId, TicketId)>,
    /// What the players' tick asked of portals.
    portal_requests: crate::survival::PortalRequests,
    /// The chunk tickets plugins hold (not saved).
    pub(crate) plugin_tickets: crate::plugins::PluginTickets,
    /// A `/soulshale profile` runs this tick.
    profiling: bool,
    /// What this world measured for the running or last profile, until the server takes it.
    profile: Option<Box<crate::profiler::WorldProfile>>,
}

/// The time since the last lap belongs to `$phase` (only while a profile runs).
macro_rules! lap {
    ($world:ident, $phase:ident) => {
        if $world.profiling
            && let Some(profile) = $world.profile.as_deref_mut()
        {
            profile.lap(crate::profiler::Phase::$phase);
        }
    };
}

impl fmt::Debug for ServerWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerWorld")
            .field("id", &self.id)
            .field("dimension", &self.dimension)
            .field("ticks", &self.ticks)
            .field("entities", &self.level.entities.store.len())
            .finish_non_exhaustive()
    }
}

impl ServerWorld {
    /// Posts the game events of the players' moves (steps, swimming, landing) and those the
    /// survival logic produced.
    fn post_player_game_events(&mut self) {
        let mut pending = Vec::new();
        let mut actions = Vec::new();
        for (id, p) in self.level.entities.players.iter_mut() {
            pending.extend(
                p.survival
                    .game_events
                    .drain(..)
                    .map(|(event, pos, affected)| (id, event, pos, affected)),
            );
            actions.append(&mut p.survival.world_actions);
        }
        // The players' contact with blocks: trampled farmland, redstone ore stepped on.
        for action in actions {
            match action {
                // A sculk catalyst at a player's death.
                soulshale_game::mob::WorldAction::Level(action) => action.apply(&mut self.level),
                other => {
                    other.apply_to_level(&mut self.level);
                }
            }
        }
        for (id, event, pos, affected) in pending {
            let context = soulshale_game::level::game_event::GameEventContext {
                source: Some(id),
                affected,
                owner: None,
            };
            self.level.game_event(event, pos, context);
        }
        for (event, pos, context) in std::mem::take(&mut self.survival.game_events) {
            self.level.game_event(event, pos, context);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: WorldId,
        dimension: String,
        rules: Arc<WorldRules>,
        tracker: Box<dyn EntityTracker>,
        players: WorldPlayers,
        mut level: Level,
        survival: crate::survival::WorldSurvival,
        mut mobs: crate::mobs::WorldMobs,
        data: soulshale_storage::saved_data::SavedDataStore,
        dragon_fight: bool,
    ) -> ServerWorld {
        // `dimensionType().hasEnderDragonFight()`.
        if dragon_fight {
            mobs.init_dragon_fight(&data, &mut level);
        }
        mobs.init_raids(&data, &mut level);
        // `MinecraftServer.customSpawners`: the wandering trader spawner of the overworld.
        if dimension == "minecraft:overworld" {
            mobs.init_trader_spawner(&data);
        }
        if let Some(climate) = survival.climate() {
            level.set_climate(Arc::clone(climate));
        }
        let mut packets = ChunkPackets::default();
        packets.set_anti_xray(&rules.anti_xray, &dimension);
        packets.set_recompression(rules.chunks.packet_recompression);
        let rule_simulation_distance =
            u8::try_from(level.chunks.settings().simulation_distance).unwrap_or(10);
        let rule_view_distance = u8::try_from(level.chunks.settings().view_distance).unwrap_or(10);
        ServerWorld {
            id,
            dimension,
            rules,
            ticks: 0,
            level,
            lent: Arc::default(),
            tracker,
            entity_updates: TrackerOutput::default(),
            fan_out: FanOut::default(),
            overload: Overload::default(),
            regulator: overload::Regulator::default(),
            memory_relief: overload::MemoryRelief::default(),
            memory_limit: None,
            rule_view_distance,
            rule_simulation_distance,
            viewers: Vec::new(),
            moved_viewers: Vec::new(),
            between_until: None,
            due_between: Vec::new(),
            waiting_players: Vec::new(),
            players,
            packets,
            updates: WorldUpdates::default(),
            player_tickets: FxHashMap::default(),
            spawn_waiting: Vec::new(),
            spawn_prepared: Vec::new(),
            warm_spawn: (false, None),
            focus: Vec::new(),
            center_tickets: FxHashMap::default(),
            effects: LevelEffects::default(),
            reported: RuleCounters::default(),
            scratch: Vec::new(),
            tile_costs: Default::default(),
            survival,
            mobs,
            player_scratch: Vec::new(),
            plates_ahead: Vec::new(),
            data,
            kept_tickets: Vec::new(),
            tickets_dirty: false,
            memory_released: false,
            arrivals: Vec::new(),
            entity_arrivals: Vec::new(),
            gateway_waits: Vec::new(),
            portal_tickets: Vec::new(),
            pearl_tickets: FxHashMap::default(),
            portal_requests: crate::survival::PortalRequests::default(),
            plugin_tickets: crate::plugins::PluginTickets::default(),
            profiling: false,
            profile: None,
        }
    }

    /// The chunks of this world.
    pub fn chunks(&self) -> &Chunks {
        &self.level.chunks
    }

    /// The chunks of this world, mutably (tickets, blocks).
    pub fn chunks_mut(&mut self) -> &mut Chunks {
        &mut self.level.chunks
    }

    /// The game state of this world.
    pub fn level(&self) -> &Level {
        &self.level
    }

    /// Sets where this world lends the other worlds' levels to its command blocks.
    pub(crate) fn set_lent_levels(&mut self, lent: Arc<crate::commands::LentLevels>) {
        self.lent = lent;
    }

    /// The custom spawners (phantoms, patrols, cats, wandering traders) as before their first
    /// tick (parity scenarios after their warm-up ticks, #373).
    pub fn fresh_custom_spawners(&mut self) {
        self.mobs.fresh_custom_spawners();
    }

    /// The game state of this world, mutably (block changes go through
    /// [`Level::set_block`]).
    pub fn level_mut(&mut self) -> &mut Level {
        &mut self.level
    }

    /// The level with the survival and mob systems, for plugin calls that run game code
    /// between ticks (an explosion's damage).
    pub(crate) fn level_systems(
        &mut self,
    ) -> (
        &mut Level,
        &mut crate::survival::WorldSurvival,
        &mut crate::mobs::WorldMobs,
    ) {
        (&mut self.level, &mut self.survival, &mut self.mobs)
    }

    /// Keeps every player's view loaded and the chunks in its simulation distance ticking:
    /// one load ticket and one simulation ticket at each centre chunk, shared by the players
    /// there, moved with a player that was alone, removed when the last one is gone.
    /// `ChunkMap.skipPlayer`: without `spectators_generate_chunks`, spectators hold no tickets
    /// (they see what others keep loaded).
    fn update_player_tickets(&mut self, spectators_generate_chunks: bool) {
        let chunks = &mut self.level.chunks;
        for (id, player) in self.level.entities.players.iter() {
            // `ChunkMap.move`: the tickets stay where the player entered the world or the
            // server took its last client move (`updatePlayerStatus`, `move`).
            place_player_tickets(
                chunks,
                &mut self.center_tickets,
                &mut self.player_tickets,
                id,
                player,
                spectators_generate_chunks,
                player.connection.movement.chunk_move,
            );
        }
        // Moving views order the chunk work ahead of them first.
        let focus = &mut self.focus;
        focus.clear();
        focus.extend(
            self.level
                .entities
                .players
                .iter()
                .filter_map(|(_, player)| player.connection.chunks.focus())
                .take(soulshale_world::chunks::MAX_FOCUS),
        );
        chunks.set_focus(focus);
        let entities = &self.level.entities;
        let centers = &mut self.center_tickets;
        self.player_tickets.retain(|&id, &mut center| {
            let alive = entities.player(id).is_some();
            if !alive {
                chunks.remove_spawn_player(center);
                release_center(chunks, centers, center);
            }
            alive
        });
    }

    /// `ServerChunkCache.move` outside a client move (a player the server placed itself): the
    /// player's chunk view and its tickets follow its position at once, so the chunk work
    /// before the next tick already loads around it.
    pub fn move_player(&mut self, global: &Global, id: EntityId) {
        let Some(pos) = self.level.entities.store.get(id).map(|e| e.pos()) else {
            return;
        };
        let view_distance = self.players.view_distance();
        let Some(player) = self.level.entities.player_mut(id) else {
            return;
        };
        let view = soulshale_game::player::ChunkView {
            center: ChunkPos::new(
                soulshale_base::math::floor(pos.x) >> 4,
                soulshale_base::math::floor(pos.z) >> 4,
            ),
            view_distance: soulshale_game::player::effective_view_distance(
                &player.client,
                view_distance,
            ),
        };
        if view != player.chunk_view {
            player.chunk_view = view;
            player.connection.chunks.update_view(
                view.center,
                view.view_distance,
                player.connection.sink.as_ref(),
            );
        }
        let spectators_generate_chunks = global
            .level
            .rules()
            .bool(soulshale_game::survival::rules::Rule::SPECTATORS_GENERATE_CHUNKS);
        let Some(player) = self.level.entities.player(id) else {
            return;
        };
        place_player_tickets(
            &mut self.level.chunks,
            &mut self.center_tickets,
            &mut self.player_tickets,
            id,
            player,
            spectators_generate_chunks,
            true,
        );
    }

    /// The players `entity` was shown to at the last tracker update (`ServerEntity.seenBy`).
    pub(crate) fn seen_by(
        &self,
        entity: soulshale_world::entity::EntityId,
    ) -> &[soulshale_world::entity::EntityId] {
        self.tracker.seen_by(entity)
    }

    /// The entities of this world.
    pub fn entities(&self) -> &Entities {
        &self.level.entities
    }

    /// The entities of this world, mutably.
    pub fn entities_mut(&mut self) -> &mut Entities {
        &mut self.level.entities
    }

    /// What the entity tracker produced at the end of the last tick: encode each message
    /// once and send it to its viewers ([`TrackerOutput::fan_out`]).
    pub fn entity_updates(&self) -> &TrackerOutput {
        &self.entity_updates
    }

    /// Takes a player that joined the server into this world once the chunks within
    /// [`PREPARE_CHUNK_RADIUS`] of its spawn position are full (`PrepareSpawnTask`: a
    /// `player_spawn` ticket loads them and the player is placed when they are ready, so it
    /// never stands above chunks that are not there).
    pub(crate) fn join_player(&mut self, global: &Global, arrival: crate::players::Arrival) {
        let chunk = self.spawn_chunk(arrival.saved.as_ref().map(|saved| saved.pos));
        let prepared = self
            .spawn_prepared
            .iter()
            .position(|p| p.uuid == arrival.uuid)
            .map(|i| self.spawn_prepared.swap_remove(i));
        let ticket = match prepared {
            Some(p) if p.chunk == chunk => p.ticket,
            other => {
                let ticket = self
                    .level
                    .chunks
                    .add_ticket(chunk, FULL_LEVEL - PREPARE_CHUNK_RADIUS);
                if let Some(p) = other {
                    self.level.chunks.remove_ticket(p.ticket);
                }
                ticket
            }
        };
        self.spawn_waiting.push((ticket, chunk, arrival));
        self.update_urgent_spawns();
        self.place_ready_spawns(global);
    }

    /// The chunk a joining player appears in: its saved position, else the world spawn.
    fn spawn_chunk(&self, saved: Option<[f64; 3]>) -> ChunkPos {
        let pos = saved.map_or(self.players.level.spawn.0, |p| {
            soulshale_base::Vec3::new(p[0], p[1], p[2])
        });
        ChunkPos::new(
            soulshale_base::math::floor(pos.x) >> 4,
            soulshale_base::math::floor(pos.z) >> 4,
        )
    }

    /// `PrepareSpawnTask`: an admitted login's spawn chunks (around `saved`, else the world
    /// spawn) start loading while the client configures; [`ServerWorld::join_player`] takes
    /// the ticket over. It goes [`PREPARED_SPAWN_TIMEOUT`] ticks after the connection ended.
    pub(crate) fn prepare_spawn(
        &mut self,
        uuid: u128,
        saved: Option<[f64; 3]>,
        connection: std::sync::Weak<soulshale_net::ClientDetails>,
    ) {
        let chunk = self.spawn_chunk(saved);
        let ticket = self
            .level
            .chunks
            .add_ticket(chunk, FULL_LEVEL - PREPARE_CHUNK_RADIUS);
        if let Some(old) = self.spawn_prepared.iter().position(|p| p.uuid == uuid) {
            let old = self.spawn_prepared.swap_remove(old);
            self.level.chunks.remove_ticket(old.ticket);
        }
        self.spawn_prepared.push(PreparedSpawn {
            uuid,
            ticket,
            chunk,
            connection,
            closed_at: None,
        });
        self.update_urgent_spawns();
    }

    /// The spawn areas of the logins and joins still waiting for them go before all other
    /// chunk work ([`Chunks::set_urgent`]): a join into new terrain does not wait behind the
    /// views of the players already online. Only the order of the work changes.
    fn update_urgent_spawns(&mut self) {
        let mut areas: Vec<(ChunkPos, u8)> = Vec::new();
        let centers = self
            .spawn_waiting
            .iter()
            .map(|(_, center, _)| *center)
            .chain(self.spawn_prepared.iter().map(|p| p.chunk));
        for center in centers {
            if areas.len() >= MAX_FOCUS {
                break;
            }
            if !areas.iter().any(|(c, _)| *c == center) {
                areas.push((center, PREPARE_CHUNK_RADIUS));
            }
        }
        self.level.chunks.set_urgent(&areas);
    }

    /// `performance.chunks.warm-spawn`: from now on the chunks around the world spawn stay
    /// loaded below full (no ticks, no live entities; generated first in new terrain), so a
    /// joining player there only waits for them to become full. Called by the server after
    /// the start; the area follows the world spawn.
    pub(crate) fn warm_spawn(&mut self) {
        self.warm_spawn.0 = true;
        self.update_warm_spawn();
    }

    /// Places, moves or removes the tickets of [`ServerWorld::warm_spawn`].
    fn update_warm_spawn(&mut self) {
        let wanted =
            (self.warm_spawn.0 && self.rules.chunks.warm_spawn).then(|| self.spawn_chunk(None));
        let current = self.warm_spawn.1.as_ref().map(|(center, _)| *center);
        if wanted == current {
            return;
        }
        let chunks = &mut self.level.chunks;
        if let Some((_, tickets)) = self.warm_spawn.1.take() {
            for ticket in tickets {
                chunks.remove_ticket(ticket);
            }
        }
        self.warm_spawn.1 = wanted.map(|center| {
            let r = WARM_SPAWN_RADIUS;
            let tickets = (-r..=r)
                .flat_map(|dz| (-r..=r).map(move |dx| (dx, dz)))
                .map(|(dx, dz)| {
                    let pos = ChunkPos::new(center.x.wrapping_add(dx), center.z.wrapping_add(dz));
                    chunks.add_ticket_deferred(pos, MAX_TICKET_LEVEL)
                })
                .collect();
            (center, tickets)
        });
    }

    /// Drops the prepared spawn tickets whose connection ended [`PREPARED_SPAWN_TIMEOUT`]
    /// ticks ago.
    fn expire_prepared_spawns(&mut self, now: u64) {
        let before = self.spawn_prepared.len();
        let chunks = &mut self.level.chunks;
        self.spawn_prepared.retain_mut(|p| {
            if p.connection.strong_count() > 0 {
                return true;
            }
            let closed = *p.closed_at.get_or_insert(now);
            if now.saturating_sub(closed) < PREPARED_SPAWN_TIMEOUT {
                return true;
            }
            chunks.remove_ticket(p.ticket);
            false
        });
        if self.spawn_prepared.len() != before {
            self.update_urgent_spawns();
        }
    }

    /// Places the waiting joins whose spawn chunks are full.
    fn place_ready_spawns(&mut self, global: &Global) {
        if self.spawn_waiting.is_empty() {
            return;
        }
        let radius = i32::from(PREPARE_CHUNK_RADIUS);
        let chunks = &self.level.chunks;
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.spawn_waiting)
            .into_iter()
            .partition(|(_, center, _)| {
                (-radius..=radius).all(|dz| {
                    (-radius..=radius)
                        .all(|dx| chunks.is_full(ChunkPos::new(center.x + dx, center.z + dz)))
                })
            });
        self.spawn_waiting = waiting;
        if !ready.is_empty() {
            self.update_urgent_spawns();
        }
        for (ticket, _, arrival) in ready {
            self.place_player(global, arrival);
            // The player's own tickets hold the chunks now.
            self.level.chunks.remove_ticket(ticket);
        }
    }

    /// `PrepareSpawnTask.Ready.spawn`: places a player whose spawn chunks are ready.
    fn place_player(&mut self, global: &Global, arrival: crate::players::Arrival) {
        let weather = self.survival.join_weather();
        let (uuid, name) = (arrival.uuid, arrival.profile.name.clone());
        let vehicle = arrival
            .saved
            .as_ref()
            .and_then(|saved| saved.other.get("RootVehicle"))
            .and_then(soulshale_nbt::Tag::as_compound)
            .cloned();
        let saved_pearls = arrival
            .saved
            .as_ref()
            .and_then(|saved| saved.other.get("ender_pearls"))
            .cloned();
        let state = crate::border::level_packets(&self.level.border, global);
        // `PrepareSpawnTask`: a new player lands around the world spawn
        // (`PlayerSpawnFinder.findSpawn`).
        let fresh = arrival.saved.is_none().then(|| {
            let (spawn, _) = effective_spawn(&self.level, self.players.level.spawn);
            let radius = global
                .level
                .rules()
                .get(soulshale_game::survival::rules::Rule::RESPAWN_RADIUS);
            soulshale_game::survival::respawn::find_spawn(
                &mut self.level,
                soulshale_base::BlockPos::containing(spawn.x, spawn.y, spawn.z),
                radius,
                crate::players::game_mode_by_id(global.level.default_game_type())
                    == Some(soulshale_config::GameMode::Adventure),
            )
        });
        self.players.join(
            &mut self.level.entities,
            global,
            self.id,
            arrival,
            fresh,
            &weather,
            &state,
        );
        // `PrepareSpawnTask`: the player rides back in.
        if let Some(vehicle) = vehicle
            && let Some(id) = self.level.entities.player_by_uuid(uuid)
        {
            self.level.spawn_root_vehicle(id, &vehicle);
        }
        let pearls = self.players.take_saved_pearls(uuid, saved_pearls.as_ref());
        self.load_pearls(global, pearls);
        let plugins = global.plugins.clone();
        if plugins.wants(soulshale_abi::event::PLAYER_JOIN) {
            let message = soulshale_game::player::join::joined_message(
                crate::scoreboard::display_name(global, &name, uuid),
            );
            let message = crate::plugins::player_message(global, message, |json| {
                plugins.player_join(
                    &mut crate::plugins::PluginWorld(self, global),
                    uuid,
                    &name,
                    json,
                )
            });
            if let Some(message) = message {
                global.players.broadcast_system(message, false, None);
            }
        }
        // After the join listeners (they may move the player).
        if let Some(id) = self.level.entities.player_by_uuid(uuid) {
            WorldPlayers::send_first_chunks(
                &mut self.level.entities,
                id,
                &self
                    .packets
                    .source(&self.level.chunks, &self.level.block_entities),
                self.rules.chunks.fast_view_fill,
            );
        }
    }

    /// The UUIDs and positions of this world's players.
    fn player_positions(&self) -> Vec<(u128, [f64; 3])> {
        let entities = &self.level.entities;
        entities
            .players
            .iter()
            .filter_map(|(id, _)| {
                let e = entities.store.get(id)?;
                let pos = e.pos();
                Some((e.uuid(), [pos.x, pos.y, pos.z]))
            })
            .collect()
    }

    /// This world's id.
    pub fn id(&self) -> WorldId {
        self.id
    }

    /// Lets finished chunk jobs wake this world between ticks: `wake` must queue a
    /// [`ServerWorld::pump_chunks`] task for the world's owner.
    pub(crate) fn set_chunk_waker(&mut self, wake: soulshale_world::chunks::Waker) {
        self.level.chunks.set_waker(wake);
    }

    /// Applies finished chunk jobs and starts the next generation steps between ticks
    /// ([`soulshale_world::chunks::Chunks::pump`]). Chunks a player waits for that are ready
    /// to go live then go live and are sent at once instead of with the next tick, while the
    /// time before the next tick allows.
    pub(crate) fn pump_chunks(&mut self) {
        self.level.chunks.pump();
        self.level.chunks.take_due(&mut self.due_between);
        if self.due_between.is_empty() {
            return;
        }
        if self
            .between_until
            .is_none_or(|until| Instant::now() >= until)
        {
            // The next tick takes them.
            self.due_between.clear();
            return;
        }
        let players = &self.level.entities.players;
        let waiting = &mut self.waiting_players;
        self.due_between.retain(|&pos| {
            let mut wanted = false;
            for (id, player) in players.iter() {
                if player.connection.chunks.is_pending(pos) {
                    wanted = true;
                    if !waiting.contains(&id) {
                        waiting.push(id);
                    }
                }
            }
            wanted
        });
        if !self.due_between.is_empty() && self.level.promote_between_ticks(&self.due_between) {
            let source = self
                .packets
                .source(&self.level.chunks, &self.level.block_entities);
            for &id in &self.waiting_players {
                if let Some(player) = self.level.entities.player_mut(id) {
                    let connection = &mut player.connection;
                    connection
                        .chunks
                        .send_ready_chunks(&source, connection.sink.as_ref());
                    connection.sink.flush();
                }
            }
        }
        self.due_between.clear();
        self.waiting_players.clear();
    }

    /// The dimension key, e.g. `minecraft:overworld`.
    pub fn dimension(&self) -> &str {
        &self.dimension
    }

    /// The rules of this world. Hot paths read plain fields.
    pub fn rules(&self) -> &WorldRules {
        &self.rules
    }

    /// Ticks this world has run.
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// Swaps the rules; called between ticks after a config reload.
    pub(crate) fn set_rules(&mut self, rules: Arc<WorldRules>, max_chained_property: i32) {
        let mut settings = self.level.settings.clone();
        crate::world_setup::apply_simulation_rules(&mut settings, &rules, max_chained_property);
        self.level.set_settings(settings);
        self.level.chunks.set_max_relights(
            usize::try_from(rules.simulation.max_relights_per_tick).unwrap_or(usize::MAX),
        );
        self.mobs.set_rules(&rules);
        self.packets
            .set_anti_xray(&rules.anti_xray, &self.dimension);
        self.packets
            .set_recompression(rules.chunks.packet_recompression);
        self.rules = rules;
    }

    /// One world tick in Vanilla's order (architecture 3.3, `ServerLevel.tick`): the players'
    /// packets (Vanilla handles them between ticks), game time, scheduled block and fluid
    /// ticks, the chunk source (player tickets, loading, generation, post-processing of new
    /// chunks, random ticks, unloading), block events, the entities in tick order, then what
    /// clients see: light and block changes, events, chunk sending, entity tracking and the
    /// connection tick.
    pub(crate) fn tick(&mut self, ctx: &mut TickContext<'_>) {
        debug_assert_eq!(ctx.world, self.id);
        if self.survival.compute.is_none() {
            self.survival.compute = Some(ctx.compute.clone());
        }
        self.level.entities.elsewhere.set_tick(ctx.tick);
        self.update_warm_spawn();
        self.place_ready_spawns(ctx.global);
        if self.memory_released && self.level.entities.players.iter().next().is_some() {
            // Players are back: the generator is built ahead, off the tick.
            self.prepare_generator();
        }
        let plugins = ctx.global.plugins.clone();
        let positions = plugins
            .wants(soulshale_abi::event::PLAYERS_MOVED)
            .then(|| self.player_positions());
        self.profiling = ctx.global.diagnostics.profiler.is_active();
        self.mobs.profiling = self.profiling;
        if self.profiling {
            let loads = self.level.chunks.sync_loads();
            self.profile
                .get_or_insert_with(|| {
                    Box::new(crate::profiler::WorldProfile::new((
                        loads.count,
                        loads.waited,
                    )))
                })
                .begin_tick();
        }
        let started = Instant::now();
        if self.players.recording.wants_start(&self.level.entities) {
            self.start_session_recording(ctx.global);
        } else if let Some(players) = self.players.recording.checkpoint_due() {
            self.checkpoint_session_recording(ctx.global, &players);
        }
        self.players.handle_packets(
            &mut self.level,
            &self.rules,
            ctx.runs_normally,
            ctx.global,
            self.id,
            &mut WorldBlocks {
                effects: &mut self.effects,
                tracker: &*self.tracker,
            },
            ctx.compute,
        );
        self.effects.flush(&self.level.entities);
        // `handleTestInstanceBlockAction` of the players' packets.
        crate::commands::gametest::handle_actions(&mut crate::commands::Env {
            level: &mut self.level,
            global: ctx.global,
            world: self.id,
            others: Vec::new(),
        });
        if let Some(before) = positions {
            let moves: Vec<(u128, [f64; 3], [f64; 3])> = self
                .player_positions()
                .into_iter()
                .filter_map(|(uuid, to)| {
                    let (_, from) = before.iter().find(|(u, _)| *u == uuid)?;
                    (*from != to).then_some((uuid, *from, to))
                })
                .collect();
            lap!(self, NetworkIn);
            plugins.players_moved(&mut crate::plugins::PluginWorld(self, ctx.global), &moves);
            lap!(self, Plugins);
        }
        lap!(self, NetworkIn);
        plugins.run_world_tasks(&mut crate::plugins::PluginWorld(self, ctx.global), ctx.tick);
        lap!(self, Plugins);
        self.survival
            .moves(&mut self.level, ctx.global, &self.dimension);
        self.post_player_game_events();
        self.mobs.player_actions(
            &mut self.level,
            &mut self.survival,
            ctx.global,
            &self.dimension,
        );
        for id in self.players.take_respawns() {
            self.respawn(ctx, id);
        }
        self.tick_travel(ctx.global);
        lap!(self, Players);
        if self.id.0 == 0 && ctx.runs_normally {
            // `ServerFunctionManager.tick`: the data pack functions run as the server in the
            // overworld before the clocks and the worlds tick.
            crate::commands::tick_functions(
                &mut self.level,
                ctx.global,
                self.id,
                ctx.other_levels().collect(),
            );
            lap!(self, Functions);
        }
        // The rules block behaviour reads (sculk shriekers).
        self.level.settings.peaceful =
            ctx.global.level.difficulty() == soulshale_game::survival::rules::Difficulty::Peaceful;
        self.level.settings.spawn_wardens = ctx
            .global
            .level
            .rules()
            .bool(soulshale_game::survival::rules::Rule::SPAWN_WARDENS);
        self.level.set_handling_tick(true);
        if ctx.runs_normally {
            // `advanceWeatherCycle`, then `tickTime`: the overworld advances the shared game
            // time, every world runs on it. The world border moves first.
            self.level.border.tick();
            self.survival.tick_level(&mut self.level, ctx.global);
            self.level.set_weather(self.survival.weather);
            self.level
                .settings
                .apply_game_rules(&ctx.global.level.rules());
            self.skip_night(ctx.global);
            self.mobs.update_environment(
                &mut self.level,
                &self.survival,
                ctx.global,
                &self.dimension,
            );
            self.level.settings.difficulty = ctx.global.level.difficulty();
            self.level.settings.overworld_clock_time =
                crate::mobs::overworld_clock_time(ctx.global);
            self.level.settings.moon_brightness =
                crate::mobs::moon_brightness(ctx.global, &self.dimension);
            let level = &mut self.level;
            level.set_game_time(ctx.global.level.game_time());
            if self.id.0 == 0 {
                crate::commands::tick_scheduled(
                    level,
                    ctx.global,
                    self.id,
                    ctx.other_levels().collect(),
                );
            }
            lap!(self, WorldState);
            // Command blocks run here: `execute in` continues in the other world at once.
            self.lent
                .with(ctx.other_levels(), || self.level.run_scheduled_ticks());
            lap!(self, BlockTicks);
            // `raids.tick`.
            self.mobs.tick_raids(
                &mut self.level,
                &mut self.survival,
                ctx.global,
                &self.dimension,
            );
            lap!(self, Raids);
        }
        let spectators_generate_chunks = ctx
            .global
            .level
            .rules()
            .bool(soulshale_game::survival::rules::Rule::SPECTATORS_GENERATE_CHUNKS);
        self.update_player_tickets(spectators_generate_chunks);
        let level = &mut self.level;
        // `/save-off` (`ServerLevel.noSave`): chunks without tickets stay loaded.
        level.chunks.set_no_save(
            !ctx.global
                .level
                .auto_save
                .load(std::sync::atomic::Ordering::Relaxed),
        );
        if ctx.runs_normally {
            // `ServerChunkCache.tick`: tickets that time out go first.
            level.chunks.purge_stale_tickets();
        }
        level.tick_chunk_runtime();
        level.post_process();
        lap!(self, Chunks);
        let level = &mut self.level;
        if ctx.runs_normally {
            let (spawn, _) = effective_spawn(level, self.players.level.spawn);
            let spawn_point = (self.dimension == "minecraft:overworld")
                .then(|| soulshale_base::BlockPos::containing(spawn.x, spawn.y, spawn.z));
            // `performance.region-threading`: spawning and random ticks run per tile on the
            // compute pool; off, both keep Vanilla's serial order.
            let compute = ctx.compute;
            let fork = move |n: usize, job: &(dyn Fn(usize) + Sync)| compute.for_each(n, job);
            let region = &self.rules.region_threading;
            let tiles = region.enabled.then(|| TileRun {
                size: i32::from(region.tile_size),
                min_chunks: soulshale_game::level::tiles::MIN_CHUNKS,
                fork: &fork,
                threads: compute.phase_threads(),
                costs: Some(&self.tile_costs),
            });
            // `performance.threads.tick-phases`: the read-only parts of both in parallel.
            let phases = Phases {
                threads: compute.phase_threads(),
                fork: &fork,
            };
            self.mobs
                .spawn(level, ctx.global, spawn_point, tiles.as_ref(), &phases);
            lap!(self, Spawning);
            match &tiles {
                Some(run) => level.tick_chunks_tiled(&mut self.scratch, run, &phases),
                None => level.tick_chunks(&mut self.scratch, &phases),
            }
            lap!(self, RandomTicks);
            self.mobs.custom_spawn(level, ctx.global, &self.dimension);
        }
        self.updates.chunk_source_tick(level);
        lap!(self, Chunks);
        if ctx.runs_normally {
            level.run_block_events();
            lap!(self, BlockEvents);
        }
        level.set_handling_tick(false);
        if ctx.runs_normally {
            self.ticks += 1;
            {
                // Command block minecarts.
                let global = ctx.global;
                let lent = Arc::clone(&self.lent);
                lent.with(ctx.other_levels(), || self.tick_entities(global));
            }
            self.entity_travel(ctx);
            lap!(self, Entities);
            self.level.tick_block_entities();
            crate::scoreboard::entities_destroyed(ctx.global, &mut self.level.entities);
            // Removed player NPCs leave the clients' player infos.
            if self.level.entities.has_npcs_gone() {
                for uuid in self.level.entities.take_npcs_gone() {
                    crate::border::broadcast_world(
                        self.level.entities.players.iter(),
                        &soulshale_game::player::join::player_info_remove(uuid),
                    );
                }
            }
            lap!(self, BlockEntities);
            // `GameTestTicker.tick` for this world's tests.
            crate::commands::gametest::tick(&mut crate::commands::Env {
                level: &mut self.level,
                global: ctx.global,
                world: self.id,
                others: Vec::new(),
            });
            self.mobs.apply_magic_hurts(
                &mut self.level,
                &mut self.survival,
                ctx.global,
                &self.dimension,
            );
        }
        self.players.tick_entities(&mut self.level.entities);
        if ctx.runs_normally {
            self.survival.tick_entities(&mut self.level.entities);
        }
        // `entityManager.tick()`: entities of chunks that became visible this tick load now.
        self.level.tick_entity_manager();
        lap!(self, Entities);
        self.level.chunks.end_tick();
        let (light, ready) = self.updates.light_and_ready();
        self.level.chunks.take_light_changes(light);
        // Masked blocks revealed by the tick's changes go out with this tick's broadcast.
        self.packets
            .invalidate(&mut self.level.chunks, light, ready);
        for pos in &self.level.output().block_entity_updates {
            self.packets.invalidate_chunk(pos.chunk());
        }
        self.packets.recompress(ctx.compute);
        self.updates.broadcast(&mut self.level, ctx.global, self.id);
        lap!(self, Chunks);
        self.track_entities(ctx.compute);
        WorldPlayers::send_entity_updates(
            &self.level.entities,
            &self.entity_updates,
            ctx.compute,
            &mut self.fan_out,
            ctx.global.plugins.packet_tap(),
        );
        soulshale_game::minecart::steps_sent(
            &mut self.level.entities,
            self.entity_updates.steps_sent(),
        );
        self.players
            .send_dirty_attributes(&self.level.entities, &*self.tracker);
        lap!(self, Tracking);
        // `sendNextChunks` runs after `ChunkMap.tick`: entities in the chunks sent now are
        // still pending for this tick's tracking and become visible from the next one.
        WorldPlayers::send_chunks(
            &mut self.level.entities,
            &self
                .packets
                .source(&self.level.chunks, &self.level.block_entities),
        );
        lap!(self, ChunkSending);
        let mut portals = std::mem::take(&mut self.portal_requests);
        // The omen effects see the village and raids at the players (they tick without the
        // level); raid omens that ran out start their raids right after the players' ticks.
        self.level.flush_poi_changes();
        soulshale_game::raid::update_omen_views(&mut self.level.entities);
        {
            // `Player.tick`'s sleep part; the sleeping player list follows joins, leaves and
            // game mode changes.
            let hooks = crate::plugins::Hooks::of(ctx.global, &self.dimension);
            soulshale_game::survival::sleep::update_sleeping_player_list(&mut self.level);
            soulshale_game::survival::sleep::tick_players(&mut self.level, &hooks);
        }
        // `applyEffectsFromBlocks` in the players' `aiStep`: Vanilla ticks the players in the
        // connection tick after the level tick, on the new game time.
        self.players_inside_blocks(ctx.compute);
        self.survival.do_tick(
            &mut self.level,
            self.mobs.cx_mut(),
            ctx.global,
            &self.dimension,
            &mut portals,
        );
        // `BrushItem.onUseTick` in the players' `updateUsingItem`, after this tick's use tick.
        soulshale_game::player::using::tick_brushes(&mut self.level);
        self.mobs.after_player_ticks(
            &mut self.level,
            &mut self.survival,
            ctx.global,
            &self.dimension,
        );
        // Where the players are, for the projectiles of the other worlds' next tick.
        soulshale_game::presence::publish(&self.level.entities, ctx.tick);
        self.mobs.tick_player_items(
            &mut self.level,
            &mut self.survival,
            ctx.global,
            &self.dimension,
        );
        soulshale_game::raid::start_pending_raids(
            &mut self.level.entities,
            ctx.global
                .level
                .rules()
                .bool(soulshale_game::survival::rules::Rule::RAIDS),
            crate::mobs::dimension_facts(ctx.global, &self.dimension).can_start_raid,
            ctx.global.level.difficulty(),
        );
        for pos in portals.gateways.drain(..) {
            let state = self.level.block(pos);
            soulshale_game::block::portal::trigger_gateway_cooldown(&mut self.level, pos, state);
        }
        for (id, kind, entry) in portals.travels.drain(..) {
            self.enter_portal(ctx, id, kind, entry);
        }
        self.portal_requests = portals;
        self.post_player_game_events();
        lap!(self, PlayerTicks);
        self.players
            .set_waypoint_interval(self.rules.crowd.waypoint_interval);
        self.players.tick_connections(
            &mut self.level,
            ctx.tick,
            ctx.global,
            self.id,
            &mut WorldBlocks {
                effects: &mut self.effects,
                tracker: &*self.tracker,
            },
            ctx.compute,
        );
        self.effects.flush(&self.level.entities);
        crate::scoreboard::flush(ctx.global);
        // Joins whose spawn chunks became full in this tick are placed now, not at the start of
        // the next one (Vanilla places them between ticks).
        self.expire_prepared_spawns(ctx.tick);
        self.place_ready_spawns(ctx.global);
        // One write per connection and tick.
        for (_, player) in self.level.entities.players.iter() {
            player.connection.sink.flush();
        }
        lap!(self, NetworkOut);
        self.overload
            .update(started.elapsed(), &self.rules.tracking, &self.dimension);
        if let Some(change) = self.regulator.update(
            self.overload.average_millis,
            &self.rules.overload,
            self.rule_simulation_distance,
            self.rules.mobs.path_nodes_per_tick > 0,
        ) {
            self.apply_relief(&change, ctx.global);
        }
        if let Some(distance) = self.memory_relief.update(
            ctx.tick,
            &self.rules.overload,
            self.memory_limit,
            self.rule_view_distance,
            || crate::diagnostics::process().rss,
        ) {
            self.apply_memory_relief(distance);
        }
        self.report_rules();
        // Save rounds take only the time left in the tick (#47).
        let left = ctx.deadline.saturating_sub(ctx.global.clock.now());
        self.level
            .chunks
            .autosave_step(std::time::Duration::from_nanos(left));
        lap!(self, Saving);
        let left = ctx.deadline.saturating_sub(ctx.global.clock.now());
        self.between_until = Duration::from_nanos(left)
            .checked_sub(BETWEEN_TICKS_MARGIN)
            .map(|rest| Instant::now() + rest);
    }

    /// Takes what this world measured for the last profile (`/soulshale profile`), with its
    /// dimension name.
    pub(crate) fn take_profile(&mut self) -> Option<(String, crate::profiler::WorldProfile)> {
        let mut profile = *self.profile.take()?;
        if let Some(entities) = self.mobs.take_entity_profile() {
            profile.entities = entities;
        }
        let loads = self.level.chunks.sync_loads();
        let (count, waited) = profile.sync_loads_at_start;
        profile.sync_loads = (
            loads.count.saturating_sub(count),
            loads.waited.saturating_sub(waited),
        );
        Some((self.dimension.clone(), profile))
    }

    /// `MinecraftServer.setInitialSpawn`'s search on this (the overworld's) level: the
    /// generator's origin chunk, then the first chunk with a respawn column in a spiral of
    /// 11 × 11 chunks around it. `flat_height` is the flat layers' height.
    pub(crate) fn search_initial_spawn(
        &mut self,
        flat_height: Option<i32>,
    ) -> soulshale_base::BlockPos {
        let level = &mut self.level;
        let origin = level
            .generation
            .as_ref()
            .map_or(soulshale_base::ChunkPos::new(0, 0), |g| {
                g.terrain().origin()
            });
        let min_y = level.min_y();
        let mut height =
            flat_height.map_or(64, |layers| min_y + layers.min(level.max_y() - min_y + 1));
        let (x, z) = (origin.min_block_x() + 8, origin.min_block_z() + 8);
        if height < min_y {
            level.load_chunk(origin);
            height = soulshale_game::portal::height_at(
                level,
                soulshale_chunk::HeightmapKind::WorldSurface,
                x,
                z,
            );
        }
        let mut spawn = soulshale_base::BlockPos::new(x, height, z);
        let (mut dx, mut dz, mut step_x, mut step_z) = (0, 0, 0, -1);
        for _ in 0..121 {
            if (-5..=5).contains(&dx) && (-5..=5).contains(&dz) {
                let chunk = soulshale_base::ChunkPos::new(origin.x + dx, origin.z + dz);
                if let Some(pos) =
                    soulshale_game::survival::respawn::spawn_pos_in_chunk(level, chunk, height)
                {
                    spawn = pos;
                    break;
                }
            }
            if dx == dz || (dx < 0 && dx == -dz) || (dx > 0 && dx == 1 - dz) {
                let old = step_x;
                step_x = -step_z;
                step_z = old;
            }
            dx += step_x;
            dz += step_z;
        }
        spawn
    }

    /// The night skip of `ServerLevel.tick`: enough players slept long enough. They wake,
    /// the dimension's clock moves to its `wake_up_from_sleep` marker (with `advance_time`)
    /// and rain stops (with `advance_weather`).
    fn skip_night(&mut self, global: &Global) {
        use soulshale_game::survival::rules::Rule;
        let hooks = crate::plugins::Hooks::of(global, &self.dimension);
        if !soulshale_game::survival::sleep::skip_night(&mut self.level, &hooks) {
            return;
        }
        let (advance_time, advance_weather) = {
            let rules = global.level.rules();
            (
                rules.bool(Rule::ADVANCE_TIME),
                rules.bool(Rule::ADVANCE_WEATHER),
            )
        };
        let clock = global.dimensions.default_clock(self.id);
        if advance_time && let Some(clock) = clock {
            // `modifyClock` sends the clock whatever the marker did; a skip a plugin
            // cancelled changes nothing.
            let moved = if global.plugins.wants(soulshale_abi::event::TIME_SKIP) {
                self.time_skip(global, clock) == soulshale_game::survival::clock::MoveResult::Moved
            } else {
                global
                    .level
                    .clocks()
                    .move_to_marker(clock, "minecraft:wake_up_from_sleep");
                true
            };
            if moved {
                crate::survival::broadcast_time(
                    global,
                    &crate::survival::clock_update(&global.level, clock),
                );
            }
        }
        if advance_weather && self.survival.weather.is_raining() {
            // `resetWeatherCycle`.
            let mut weather = global.level.weather();
            weather.rain_time = 0;
            weather.raining = false;
            weather.thunder_time = 0;
            weather.thundering = false;
        }
    }

    /// `moveToTimeMarker(wake_up_from_sleep)` of the night skip as plugins allow it
    /// (`TIME_SKIP`, Bukkit's `TimeSkipEvent`): cancelled, the time stays; handlers may change
    /// the ticks skipped.
    fn time_skip(
        &mut self,
        global: &Global,
        clock: usize,
    ) -> soulshale_game::survival::clock::MoveResult {
        use soulshale_game::survival::clock::MoveResult;
        /// The most ticks a plugin may skip at once (a thousand days).
        const MAX_SKIP: i64 = 24_000_000;
        let skip = {
            let clocks = global.level.clocks();
            let Some(c) = clocks.clocks.get(clock) else {
                return MoveResult::NoTimeMarkerFound;
            };
            let Some(marker) = c.marker("minecraft:wake_up_from_sleep") else {
                return MoveResult::NoTimeMarkerFound;
            };
            if marker.occurs_at(c.total_ticks) {
                return MoveResult::NotMoved;
            }
            marker.resolve_time_to_move_to(c.total_ticks) - c.total_ticks
        };
        let mut ev = soulshale_game::hooks::Event {
            value: skip,
            ..soulshale_game::hooks::Event::new(soulshale_abi::event::TIME_SKIP)
        };
        crate::plugins::Hooks::of(global, &self.dimension).event_in(
            Some(&mut crate::plugins::PluginWorld(self, global)),
            &mut ev,
        );
        if ev.cancelled {
            return MoveResult::NotMoved;
        }
        let mut clocks = global.level.clocks();
        let Some(total) = clocks.clocks.get(clock).map(|c| c.total_ticks) else {
            return MoveResult::NoTimeMarkerFound;
        };
        let skip = ev.value.clamp(0, MAX_SKIP);
        clocks.set_total_ticks(clock, total.saturating_add(skip));
        MoveResult::Moved
    }

    /// `applyEffectsFromBlocks` after the players' moves: pressure plates, tripwire and other
    /// blocks they stand in react (`Entity.checkInsideBlocks`).
    /// With several threads and enough players their walks are worked out ahead in parallel
    /// first; each player takes its walk only while the blocks are unchanged and walks anew
    /// otherwise, so the outcome is the same as with one thread.
    fn players_inside_blocks(&mut self, compute: &Compute) {
        use soulshale_game::block::plate;
        self.player_scratch.clear();
        self.player_scratch
            .extend(self.level.entities.players.iter().map(|(id, _)| id));
        let ahead = crate::players::works_ahead(compute, self.player_scratch.len());
        if ahead {
            self.plates_ahead
                .resize_with(self.player_scratch.len(), Default::default);
            let (level, ids) = (&self.level, &self.player_scratch);
            compute.parts(
                &mut self.plates_ahead[..ids.len()],
                crate::players::AHEAD_PART,
                |offset, part| {
                    for (out, &id) in part.iter_mut().zip(&ids[offset..]) {
                        plate::plates_ahead(level, id, out);
                    }
                },
            );
        } else if !self.plates_ahead.is_empty() {
            self.plates_ahead = Vec::new();
        }
        for (i, &id) in self.player_scratch.iter().enumerate() {
            let ahead = self.plates_ahead.get(i).filter(|_| ahead);
            plate::check_inside_blocks(&mut self.level, id, ahead);
        }
    }

    /// `entityTickList.forEach(tickNonPassenger)`: every entity in tick order; players move
    /// through their packets.
    fn tick_entities(&mut self, global: &Global) {
        self.mobs
            .tick_dragon_fight(&mut self.level, &mut self.survival, global, &self.dimension);
        let items = crate::mobs::ItemTick {
            settings: crate::blocks::ItemSettings {
                lifetime: i16::try_from(self.rules.items.despawn_ticks).unwrap_or(i16::MAX),
                merge_radius: self.rules.items.merge_radius,
                idle_interval: self.rules.items.idle_interval,
            },
        };
        self.mobs.tick_entities(
            &mut self.level,
            &mut self.survival,
            global,
            &self.dimension,
            items,
        );
    }

    /// Starts the once-a-minute report of the world access rules ([`ServerWorld::report_rules`])
    /// when the world starts ticking: the loads before it (the spawn search, `prepareLevels`)
    /// waited for no tick, like Vanilla's spawn preparation before "Done".
    pub(crate) fn start_reports(&mut self) {
        let before = self.level.chunks.sync_loads();
        if before.count > 0 {
            log::debug!(
                "{}: prepared with {} chunk loads in {} ms before ticking",
                self.dimension,
                before.count,
                before.waited.as_millis()
            );
        }
        self.reported.sync_loads = before;
    }

    /// The synchronous loads so far and how many of them the next report counts.
    #[cfg(test)]
    pub(crate) fn sync_loads_to_report(&self) -> (u64, u64) {
        let count = self.level.chunks.sync_loads().count;
        (count, count - self.reported.sync_loads.count)
    }

    /// Whether this world is prepared on its own thread while the others tick
    /// ([`soulshale_world::chunks::Chunks::set_off_tick`]).
    pub(crate) fn set_off_tick(&mut self, off_tick: bool) {
        self.level.chunks.set_off_tick(off_tick);
    }

    /// Once a minute: how often the two world access rules applied
    /// (`docs/architecture/world-access.md`). Synchronous chunk loads block the tick and are
    /// logged; deferred entity world changes only at debug level.
    fn report_rules(&mut self) {
        const EVERY: u64 = 20 * 60;
        if self.ticks == self.reported.at || !self.ticks.is_multiple_of(EVERY) {
            return;
        }
        let now = RuleCounters {
            at: self.ticks,
            sync_loads: self.level.chunks.sync_loads(),
            deferred_actions: self.mobs.deferred_actions(),
        };
        let loads = now.sync_loads.count - self.reported.sync_loads.count;
        if loads > 0 {
            let waited = now.sync_loads.waited - self.reported.sync_loads.waited;
            log::info!(
                "{}: {loads} synchronous chunk loads blocked the tick for {} ms in the last minute",
                self.dimension,
                waited.as_millis()
            );
        }
        log::debug!(
            "{}: {} entity world changes applied after their tick in the last minute",
            self.dimension,
            now.deferred_actions - self.reported.deferred_actions
        );
        self.reported = now;
    }

    /// Applies a level change of the overload regulator: logs it, hands the relief to the
    /// mobs, sets the simulation distance and tells the plugins (`WORLD_OVERLOAD`).
    fn apply_relief(&mut self, change: &overload::LevelChange, global: &Global) {
        let what = overload::Regulator::describe(&change.relief);
        if change.to > change.from {
            log::warn!(
                "{} is overloaded ({:.1} ms per tick): overload level {}, {what} \
                 (performance.overload)",
                self.dimension,
                change.millis,
                change.to
            );
        } else {
            log::info!(
                "{}: overload level {} ({:.1} ms per tick), {what}",
                self.dimension,
                change.to,
                change.millis
            );
        }
        self.mobs.set_relief(change.relief);
        self.set_simulation_distance(
            change
                .relief
                .simulation_distance
                .unwrap_or(self.rule_simulation_distance),
        );
        let mut ev = soulshale_game::hooks::Event {
            key: self.dimension.clone(),
            value: i64::try_from(change.to).unwrap_or(i64::MAX),
            extra: i64::try_from(change.from).unwrap_or(i64::MAX),
            amount: change.millis,
            text: what,
            ..soulshale_game::hooks::Event::new(soulshale_abi::event::WORLD_OVERLOAD)
        };
        crate::plugins::Hooks::of_world(global, self.id).event(&mut ev);
    }

    /// The memory limit the view distance follows (`performance.overload.memory-percent`).
    pub(crate) fn set_memory_limit(&mut self, limit: Option<u64>) {
        self.memory_limit = limit;
    }

    /// Applies a view distance memory pressure chose: logs it and sets it.
    fn apply_memory_relief(&mut self, distance: u8) {
        if i32::from(distance) < self.level.chunks.settings().view_distance {
            log::warn!(
                "{}: memory is short, view distance {distance} (performance.overload.memory-percent)",
                self.dimension
            );
        } else {
            log::info!("{}: view distance {distance} again", self.dimension);
        }
        self.set_view_distance(distance);
    }

    /// Changes the view distance at runtime (`PlayerList.setViewDistance`): the players' load
    /// tickets move to the new level, their views follow in the next tick and the clients
    /// learn it.
    fn set_view_distance(&mut self, distance: u8) {
        let chunks = &mut self.level.chunks;
        if chunks.settings().view_distance == i32::from(distance) {
            return;
        }
        chunks.set_view_distance(i32::from(distance));
        let level = chunks.player_ticket_level();
        for (center, entry) in &mut self.center_tickets {
            // The new ticket first: chunks in both distances stay loaded.
            let ticket = chunks.add_ticket(*center, level);
            chunks.remove_ticket(entry.1);
            entry.1 = ticket;
        }
        self.players.set_view_distance(i32::from(distance));
        let packet = soulshale_protocol::packets::play::clientbound::SetChunkCacheRadius {
            radius: i32::from(distance),
        };
        for (_, player) in self.level.entities.players.iter() {
            player.connection.sink.send(&packet);
        }
    }

    /// Changes the simulation distance at runtime (`PlayerList.setSimulationDistance`): the
    /// players' simulation tickets move to the new level and the clients learn it.
    fn set_simulation_distance(&mut self, distance: u8) {
        let chunks = &mut self.level.chunks;
        if chunks.settings().simulation_distance == i32::from(distance) {
            return;
        }
        chunks.set_simulation_distance(i32::from(distance));
        let level = chunks.player_simulation_level();
        for (center, entry) in &mut self.center_tickets {
            // The new ticket first: chunks in both distances keep ticking.
            let ticket = chunks.add_simulation_ticket(*center, level);
            chunks.remove_simulation_ticket(entry.2);
            entry.2 = ticket;
        }
        self.players.level.simulation_distance = i32::from(distance);
        let packet = soulshale_protocol::packets::play::clientbound::SetSimulationDistance {
            distance: i32::from(distance),
        };
        for (_, player) in self.level.entities.players.iter() {
            player.connection.sink.send(&packet);
        }
    }

    /// Runs the entity tracker over this tick's state and resets the per-tick sync state.
    fn track_entities(&mut self, compute: &Compute) {
        self.viewers.clear();
        self.entity_updates.clear();
        self.moved_viewers.clear();
        for (entity, player) in self.level.entities.players.iter_mut() {
            let view_center = player.chunk_view.center;
            self.viewers.push(Viewer {
                entity,
                view_center,
                view_distance: player.chunk_view.view_distance,
                sent_radius: player.connection.chunks.sent_radius(view_center),
            });
            if std::mem::take(&mut player.connection.movement.chunk_move) {
                self.moved_viewers.push(entity);
            }
        }
        let entities = &self.level.entities;
        let input = TrackerInput {
            entities: &entities.store,
            viewers: &self.viewers,
            chunk_pending: &|player, chunk| WorldPlayers::chunk_pending(entities, player, chunk),
            moved_viewers: &self.moved_viewers,
            update_scale: self.overload.scale,
            threads: compute.phase_threads(),
            fork: &|n, job| compute.for_each(n, job),
        };
        self.tracker.update(&input, &mut self.entity_updates);
        self.level.entities.store.clear_removed();
        self.level.entities.store.clear_sync_flags();
    }

    /// Builds the generator [`Self::release_memory`] freed again ahead, off the tick.
    pub(crate) fn prepare_generator(&mut self) {
        if std::mem::take(&mut self.memory_released) {
            self.level.chunks.prepare_generator();
        }
    }

    /// Frees what this world can build again (`performance.memory.release-when-empty`).
    pub(crate) fn release_memory(&mut self) {
        self.level.chunks.release_memory();
        self.packets.release_memory();
        let entities = &mut self.level.entities;
        entities.store.shrink_to_fit();
        entities.mobs.shrink_to_fit();
        entities.items.shrink_to_fit();
        entities.players.shrink_to_fit();
        entities.falling_blocks.shrink_to_fit();
        entities.arrows.shrink_to_fit();
        entities.primed_tnts.shrink_to_fit();
        entities.by_network_id.shrink_to_fit();
        entities.stuck_arrows.shrink_to_fit();
        self.tracker.release_memory();
        self.entity_updates.release_memory();
        self.memory_released = true;
    }

    /// Runs `then` once the running save round of this world is committed.
    pub(crate) fn when_saved(&mut self, then: soulshale_world::chunks::SavedCallback) {
        self.level.chunks.when_saved(then);
    }

    /// Whether the world has saved tickets to load before the first tick.
    pub(crate) fn has_saved_tickets(&self) -> bool {
        !self.level.forced.is_empty() || !self.portal_tickets.is_empty()
    }

    /// One step of `prepareLevels` for the saved tickets: runs the chunk system without a game
    /// tick and returns how many ticketed chunks are not full yet.
    pub(crate) fn prepare_step(&mut self) -> usize {
        self.level.chunks.tick();
        self.level.chunks.pending_full()
    }

    /// Starts a session recording (`debug.session-recording`): saves the world and waits until
    /// it is written, then the recording copies it.
    fn start_session_recording(&mut self, global: &Global) {
        self.save(true, false);
        let start = self.session_start(global);
        self.players
            .recording
            .start(self.level.chunks.info(), &start);
    }

    /// A checkpoint of the running session recording (#392): the chunks within the view
    /// distance of the recorded `players`, taken now and written in the background.
    fn checkpoint_session_recording(&mut self, global: &Global, players: &[EntityId]) {
        let started = Instant::now();
        let radius = self.players.view_distance();
        let mut chunks = Vec::new();
        for &id in players {
            let Some(entity) = self.level.entities.store.get(id) else {
                continue;
            };
            let pos = entity.pos();
            let (cx, cz) = ((pos.x.floor() as i32) >> 4, (pos.z.floor() as i32) >> 4);
            for x in cx - radius..=cx + radius {
                for z in cz - radius..=cz + radius {
                    chunks.push(ChunkPos::new(x, z));
                }
            }
        }
        chunks.sort_unstable_by_key(|c| (c.x, c.z));
        chunks.dedup();
        let chunks = self.level.checkpoint(&chunks);
        let start = self.session_start(global);
        let capture = started.elapsed();
        self.players.recording.checkpoint(
            self.level.chunks.info(),
            &start,
            chunks,
            &self.level.entities,
            capture,
        );
    }

    /// The state of the world a session recording keeps besides its chunks.
    fn session_start(&self, global: &Global) -> crate::session_recording::SessionStart {
        let day_time = global
            .level
            .clocks()
            .clocks
            .iter()
            .find(|c| c.id == "minecraft:overworld")
            .map_or(0, |c| c.total_ticks);
        let weather = &self.survival.weather;
        crate::session_recording::SessionStart {
            seed: self.level.chunks.info().seed,
            day_time,
            game_time: self.level.game_time(),
            weather: if weather.thunder_level > 0.0 {
                "thunder"
            } else if weather.rain_level > 0.0 {
                "rain"
            } else {
                "clear"
            },
            difficulty: match global.level.difficulty() {
                soulshale_game::survival::rules::Difficulty::Peaceful => "peaceful",
                soulshale_game::survival::rules::Difficulty::Easy => "easy",
                soulshale_game::survival::rules::Difficulty::Normal => "normal",
                soulshale_game::survival::rules::Difficulty::Hard => "hard",
            },
        }
    }

    /// Saves the world like Vanilla (`saveEverything`): the players always, the chunks and the
    /// dimension's saved data unless `skip_chunks` (`/save-off`). `flush` waits until the
    /// chunks are written and committed (shutdown, `/save-all flush`); otherwise a save round
    /// starts that captures them from the remaining time of the next ticks.
    pub(crate) fn save(&mut self, flush: bool, skip_chunks: bool) {
        log::debug!("Saving {} (flush: {flush})", self.dimension);
        self.players.save_all(&self.level);
        if !skip_chunks {
            if let Some(hooks) = self.level.hooks_for(soulshale_abi::event::WORLD_SAVE) {
                hooks.event(
                    soulshale_game::hooks::HookWorld::NONE,
                    &mut soulshale_game::hooks::Event::new(soulshale_abi::event::WORLD_SAVE),
                );
            }
            if let Some(border) = self.level.border.take_dirty() {
                self.data.write(crate::border::SAVED_DATA, border.to_nbt());
            }
            if self.level.structure_refs().take_dirty() {
                self.data.write(
                    soulshale_game::level::structure_refs::SAVED_DATA,
                    self.level.structure_refs().to_nbt(),
                );
            }
            if self.level.forced.take_dirty() | std::mem::take(&mut self.tickets_dirty) {
                crate::chunk_tickets::save(&self.data, &self.level, &self.saved_tickets());
            }
            self.data.save();
            self.level.save(flush);
        }
    }
}

/// Overload protection of the entity tracker (`performance.entity-tracking.overload-*`):
/// scales the movement update intervals with the smoothed world tick time.
#[derive(Debug)]
struct Overload {
    /// Smoothed world tick time in milliseconds.
    average_millis: f64,
    /// The factor on the update intervals (1 = Vanilla).
    scale: i32,
    /// Ticks since the scale last changed.
    since_change: u32,
}

impl Default for Overload {
    fn default() -> Overload {
        Overload {
            average_millis: 0.0,
            scale: 1,
            since_change: 0,
        }
    }
}

impl Overload {
    /// Ticks between two steps of the scale.
    const STEP_TICKS: u32 = 20;

    fn update(&mut self, elapsed: Duration, rules: &TrackingRules, world: &str) {
        let millis = elapsed.as_secs_f64() * 1000.0;
        self.average_millis = self.average_millis * 0.9 + millis * 0.1;
        self.since_change = self.since_change.saturating_add(1);
        let Some(target) = rules.overload_tick_millis.get() else {
            self.scale = 1;
            return;
        };
        let max = i32::try_from(rules.overload_max_interval_scale)
            .unwrap_or(1)
            .max(1);
        let target = f64::from(target);
        let scale = if self.average_millis > target && self.scale < max {
            self.scale + 1
        } else if self.average_millis < target * 0.6 && self.scale > 1 {
            self.scale - 1
        } else {
            self.scale.min(max)
        };
        if scale != self.scale && self.since_change >= Self::STEP_TICKS {
            if scale > self.scale {
                log::warn!(
                    "{world} is overloaded ({:.1} ms per tick): entity movement updates are sent \
                     every {scale}x their interval",
                    self.average_millis
                );
            } else {
                log::info!("{world}: entity movement updates every {scale}x their interval");
            }
            self.scale = scale;
            self.since_change = 0;
        }
    }
}

/// What a world tick gets besides its world.
pub struct TickContext<'a> {
    /// The world being ticked.
    pub world: WorldId,
    /// The server tick count.
    pub tick: u64,
    /// Whether game elements run this tick (`false` while frozen).
    pub runs_normally: bool,
    /// When the tick should end (clock nanoseconds); autosave uses the time left.
    pub deadline: u64,
    /// The compute pool for parallel phases.
    pub compute: &'a Compute,
    /// Server-wide state.
    pub global: &'a Global,
    /// The other worlds, when they are accessible right now (sequential mode).
    others: Option<OtherWorlds<'a>>,
    /// Cross-world work that runs after the world phase.
    outbox: &'a mut Vec<(WorldId, WorldTask)>,
}

struct OtherWorlds<'a> {
    before: &'a mut [Option<ServerWorld>],
    after: &'a mut [Option<ServerWorld>],
}

impl fmt::Debug for TickContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TickContext")
            .field("world", &self.world)
            .field("tick", &self.tick)
            .field("immediate", &self.others.is_some())
            .finish_non_exhaustive()
    }
}

impl<'a> TickContext<'a> {
    pub(crate) fn new(
        world: WorldId,
        tick: u64,
        runs_normally: bool,
        deadline: u64,
        compute: &'a Compute,
        global: &'a Global,
        outbox: &'a mut Vec<(WorldId, WorldTask)>,
    ) -> Self {
        TickContext {
            world,
            tick,
            runs_normally,
            deadline,
            compute,
            global,
            others: None,
            outbox,
        }
    }

    /// Gives the context direct access to the other worlds (sequential mode). `before` holds
    /// the worlds with lower ids, `after` those with higher ids (`None` where unloaded).
    pub(crate) fn with_others(
        mut self,
        before: &'a mut [Option<ServerWorld>],
        after: &'a mut [Option<ServerWorld>],
    ) -> Self {
        self.others = Some(OtherWorlds { before, after });
        self
    }

    /// The levels of the other worlds by world index, with `None` at this world's index, when
    /// they are at hand (sequential mode); nothing otherwise.
    pub(crate) fn other_levels(&mut self) -> impl Iterator<Item = Option<&mut Level>> {
        self.others.iter_mut().flat_map(|others| {
            let before = others
                .before
                .iter_mut()
                .map(|w| w.as_mut().map(|w| &mut w.level));
            let after = others
                .after
                .iter_mut()
                .map(|w| w.as_mut().map(|w| &mut w.level));
            before.chain(std::iter::once(None)).chain(after)
        })
    }

    /// Runs `op` on another world after the world phase of this tick, in both modes: for what
    /// Vanilla does after every level ticked (the players' connection tick).
    pub fn after_world_phase(
        &mut self,
        target: WorldId,
        op: impl FnOnce(&mut ServerWorld) + Send + 'static,
    ) {
        self.outbox.push((target, Box::new(op)));
    }

    /// Runs `op` on another world: immediately when that world is accessible (sequential
    /// mode, exact Vanilla order), otherwise after the world phase of this tick, before the
    /// target's next tick (parallel mode). This is the one hand-off primitive: entities and
    /// players changing worlds are moved by such an operation into the target's inbox.
    pub fn in_world(
        &mut self,
        target: WorldId,
        op: impl FnOnce(&mut ServerWorld) + Send + 'static,
    ) {
        let current = self.world.index();
        let index = target.index();
        let world = self.others.as_mut().and_then(|others| {
            if index < current {
                others.before.get_mut(index)
            } else {
                index
                    .checked_sub(current + 1)
                    .and_then(|i| others.after.get_mut(i))
            }
            .and_then(Option::as_mut)
        });
        match world {
            Some(world) => op(world),
            None => self.outbox.push((target, Box::new(op))),
        }
    }
}

/// Drops one player from the tickets at `pos`; the last one removes them.
/// One player's step of [`ServerWorld::update_player_tickets`]: its load and simulation
/// tickets at its view centre, moved there only when `moved` (`ChunkMap.move`) or when it has
/// none yet.
fn place_player_tickets(
    chunks: &mut Chunks,
    centers: &mut FxHashMap<ChunkPos, (u32, TicketId, TicketId)>,
    player_tickets: &mut FxHashMap<EntityId, ChunkPos>,
    id: EntityId,
    player: &soulshale_game::player::PlayerData,
    spectators_generate_chunks: bool,
    moved: bool,
) {
    // `ChunkMap.removeEntity` → `updatePlayerStatus(false)`: a dead player removed at the end
    // of `tickDeath` holds no tickets until it respawns.
    if player.survival.removed
        || !spectators_generate_chunks && player.game_mode == soulshale_config::GameMode::Spectator
    {
        if let Some(old) = player_tickets.remove(&id) {
            chunks.remove_spawn_player(old);
            release_center(chunks, centers, old);
        }
        return;
    }
    let center = player.chunk_view.center;
    let old = player_tickets.get(&id).copied();
    if old == Some(center) || old.is_some() && !moved {
        return;
    }
    player_tickets.insert(id, center);
    // `ChunkMap.move`: `removePlayer` at the old chunk, then `addPlayer` at the new one.
    if let Some(old) = old {
        chunks.remove_spawn_player(old);
    }
    chunks.add_spawn_player(center);
    let alone = old.and_then(|old| {
        centers
            .get(&old)
            .is_some_and(|entry| entry.0 == 1)
            .then_some(old)
    });
    if let Some(entry) = centers.get_mut(&center) {
        entry.0 += 1;
    } else if let Some(old) = alone {
        // The only player at its old centre: move those tickets, touching only the chunks
        // whose level changes.
        if let Some(entry) = centers.remove(&old) {
            chunks.move_ticket(entry.1, center);
            chunks.move_simulation_ticket(entry.2, center);
            centers.insert(center, entry);
        }
        return;
    } else {
        let ticket = chunks.add_ticket(center, chunks.player_ticket_level());
        let sim = chunks.add_simulation_ticket(center, chunks.player_simulation_level());
        centers.insert(center, (1, ticket, sim));
    }
    // The new tickets first, then the old ones: chunks in both views stay loaded.
    if let Some(old) = old {
        release_center(chunks, centers, old);
    }
}

fn release_center(
    chunks: &mut Chunks,
    centers: &mut FxHashMap<ChunkPos, (u32, TicketId, TicketId)>,
    pos: ChunkPos,
) {
    if let Some(entry) = centers.get_mut(&pos) {
        entry.0 = entry.0.saturating_sub(1);
        if entry.0 == 0 {
            let (_, ticket, sim) = *entry;
            centers.remove(&pos);
            chunks.remove_ticket(ticket);
            chunks.remove_simulation_ticket(sim);
        }
    }
}

/// The counters of the world access rules (`docs/architecture/world-access.md`).
#[derive(Clone, Copy, Debug, Default)]
struct RuleCounters {
    /// The world tick of the counters.
    at: u64,
    sync_loads: soulshale_world::chunks::SyncLoads,
    deferred_actions: u64,
}
