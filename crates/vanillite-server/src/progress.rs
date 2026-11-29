//! Statistics and advancements of the players of a world, once per tick after their own tick:
//! the triggers of `ServerPlayer.tick` (`tick`, `location`, `enter_block`, the inventory
//! listener's `inventory_changed`, crafted results), the scores of the stat criteria
//! (`Scoreboard.forAllObjectives`), then per player the rewards of its completed advancements
//! and `flushDirty`.

use std::cell::{OnceCell, RefCell};
use vanillite_base::BlockPos;
use vanillite_config::GameMode;
use vanillite_data::block::BlockState;

use vanillite_game::advancements::predicate::{EffectView, EntityView, IdSet, PlayerFacts, World};
use vanillite_game::advancements::trigger::{Event, Snapshot, TriggerContext, TriggerKind};
use vanillite_game::advancements::view;
use vanillite_game::inventory::PlayerInventory;
use vanillite_game::item::ItemStack;
use vanillite_game::level::Level;
use vanillite_game::mob::structures::StructureIndex;
use vanillite_game::player::PlayerData;
use vanillite_game::player::join::display_name;
use vanillite_game::scoreboard::CriteriaKind;
use vanillite_game::stats::{ScoreChange, Stat, StatType, StatsCounter};
use vanillite_game::survival::player::Survival;
use vanillite_game::survival::rules::Rule;
use vanillite_protocol::text::Component;
use vanillite_world::entity::{EntityFlags, EntityId, EntityRef, Pose};

use crate::commands::Env;
use crate::global::Global;
use crate::systems::RegistryTags;
use crate::world::WorldId;

/// The world as the advancement predicates of one player read it.
struct LevelWorld<'a> {
    level: &'a Level,
    dimension: &'a str,
    tags: &'a RegistryTags,
    biomes: &'a [String],
    /// The structure data of the chunks the predicates looked at.
    structures: &'a RefCell<StructureIndex>,
    /// The player whose triggers run (the entity data pack predicates test).
    player: Option<EntityId>,
    /// The players in spectator mode (the players are out of the entities meanwhile).
    spectators: &'a [EntityId],
    /// What the player looks at, found on first use.
    looking_at: OnceCell<Option<Snapshot>>,
    global: &'a Global,
    /// The random of the loot conditions (`random_chance`): the level random is not at hand
    /// here; one seeded by the game time and the player stands in.
    random: RefCell<vanillite_base::random::LegacyRandom>,
}

impl World for LevelWorld<'_> {
    fn dimension(&self) -> &str {
        self.dimension
    }

    fn block(&self, pos: BlockPos) -> Option<BlockState> {
        self.level.chunks.block(pos).map(BlockState)
    }

    fn biome(&self, pos: BlockPos) -> Option<String> {
        self.biomes.get(usize::from(self.level.biome(pos))).cloned()
    }

    fn in_tag(&self, registry: &str, tag: &str, id: &str) -> bool {
        self.tags
            .get(registry)
            .and_then(|t| t.get(tag))
            .is_some_and(|e| e.iter().any(|e| e == id))
    }

    fn structure_at(&self, pos: BlockPos, structures: &IdSet) -> bool {
        let mut found = false;
        self.structures.borrow_mut().structures_at_of(
            self.level,
            pos,
            |name| structures.contains("minecraft:worldgen/structure", name, self),
            |_, in_piece, _| found |= in_piece,
        );
        found
    }

    fn smokey(&self, pos: BlockPos) -> bool {
        vanillite_game::block::beehive::is_smokey_pos(self.level, pos)
    }

    fn block_entity_nbt(&self, pos: BlockPos) -> Option<vanillite_nbt::Compound> {
        self.level
            .chunks
            .block(pos)
            .and_then(|_| self.level.block_entity_nbt(pos))
    }

    fn light(&self, pos: BlockPos) -> i32 {
        self.level.max_local_raw_brightness(pos)
    }

    fn block_components(&self, pos: BlockPos) -> Option<Vec<(u16, Box<[u8]>)>> {
        self.level.chunks.block(pos)?;
        let entity = self.level.block_entities.get(pos)?;
        let kept = self.level.block_entities.kept_components(pos);
        let types =
            u16::try_from(vanillite_data::registry::DATA_COMPONENT_TYPE.len()).unwrap_or(u16::MAX);
        Some(
            (0..types)
                .filter_map(|t| {
                    vanillite_game::level::block_entity::collect_component_with(entity, kept, t)
                        .map(|v| (t, v))
                })
                .collect(),
        )
    }

    fn can_see_sky(&self, pos: BlockPos) -> bool {
        vanillite_game::mob::can_see_sky(self.level, pos)
    }

    fn loot_condition(
        &self,
        condition: &serde_json::Value,
        origin: Option<vanillite_base::Vec3>,
    ) -> bool {
        let at = origin
            .or_else(|| {
                self.player
                    .and_then(|p| self.level.entities.store.get(p))
                    .map(|e| e.pos())
            })
            .unwrap_or(vanillite_base::Vec3::ZERO);
        let weather = {
            let w = self.global.level.weather();
            (w.raining, w.thundering)
        };
        crate::commands::loot_cmd::test_predicate(
            &self.level.entities,
            Some(self.level),
            self.global,
            None,
            at,
            weather,
            &(None, Some(condition.clone())),
            &mut *self.random.borrow_mut(),
        )
        .unwrap_or(false)
    }

    fn looking_at(&self) -> Option<&EntityView<'static>> {
        self.looking_at
            .get_or_init(|| {
                let spectator = |id: EntityId| self.spectators.contains(&id);
                self.player
                    .and_then(|p| view::looked_at(self.level, p, &spectator))
                    .and_then(|id| view::snapshot(&self.level.entities, id))
            })
            .as_deref()
    }
}

/// A player as the entity predicates see it.
#[allow(clippy::too_many_arguments)]
fn player_view<'a>(
    level: &Level,
    id: EntityId,
    e: &EntityRef<'_>,
    inv: &'a PlayerInventory,
    survival: &Survival,
    stats: &'a StatsCounter,
    recipes: &'a vanillite_game::recipe::book::PlayerRecipeBook,
    input: vanillite_protocol::packets::play::serverbound::Input,
    game_mode: GameMode,
    team: Option<String>,
) -> EntityView<'a> {
    use std::borrow::Cow;
    let flags = e.flags();
    let [feet, legs, chest, head] = &inv.armor;
    let mut v = EntityView::new("minecraft:player", e.pos());
    v.on_ground = flags.contains(EntityFlags::ON_GROUND);
    v.on_fire = flags.contains(EntityFlags::ON_FIRE);
    v.crouching = e.pose() == Pose::Crouching;
    v.sprinting = flags.contains(EntityFlags::SPRINTING);
    v.swimming = flags.contains(EntityFlags::SWIMMING);
    v.living = true;
    v.flying = survival.flying;
    v.fall_flying = flags.contains(EntityFlags::FALL_FLYING);
    v.in_water = survival.fluids.in_water();
    v.fall_distance = survival.fall_distance;
    v.tick_count = survival.tick_count;
    v.movement = vanillite_game::spear::known_movement(&level.entities, id) * 20.0;
    v.inventory = Some(Cow::Borrowed(&inv.items[..]));
    v.equipment = [
        Cow::Borrowed(head),
        Cow::Borrowed(chest),
        Cow::Borrowed(legs),
        Cow::Borrowed(feet),
        Cow::Owned(ItemStack::EMPTY),
        Cow::Borrowed(inv.selected_item()),
        Cow::Borrowed(&inv.offhand),
    ];
    v.team = team;
    v.player = Some(PlayerFacts {
        game_mode,
        level: survival.xp.level,
        stats: Some(stats),
        food: (survival.food.food_level, survival.food.saturation),
        recipes: Some(recipes),
        input,
        own: true,
    });
    v.effects = survival
        .effects
        .iter()
        .map(|e| EffectView {
            effect: e.effect,
            amplifier: i32::from(e.amplifier),
            duration: e.duration,
            ambient: e.ambient,
            visible: e.visible,
        })
        .collect();
    if let Some(vehicle) = level.entities.riding.vehicle_of(id)
        && let Some(view) = vanillite_game::advancements::view::snapshot(&level.entities, vehicle)
    {
        v.vehicle = Some(view);
    }
    v
}

/// The per-tick work of the players' statistics and advancements.
pub(crate) fn tick(
    level: &mut Level,
    global: &Global,
    world: WorldId,
    dimension: &str,
    compute: &crate::compute::Compute,
) {
    let tags = global.systems.tags();
    let no_biomes = Vec::new();
    let biomes = global
        .registries
        .get("minecraft:worldgen/biome")
        .unwrap_or(&no_biomes);
    // Statistics, triggers and recipes block code awarded during the tick.
    for (id, award) in level.take_player_awards() {
        if let Some(player) = level.entities.player_mut(id) {
            award.apply(player);
        }
    }
    // `ServerPlayer.tick`'s distance triggers, and the damage and deaths of the tick whose
    // triggers need the entities.
    let ids: Vec<EntityId> = level.entities.players.iter().map(|(id, _)| id).collect();
    for id in ids {
        vanillite_game::advancements::tracking::tick(&mut level.entities, id);
        vanillite_game::advancements::view::resolve_combat(
            &mut level.entities,
            &global.level.damage_types,
            id,
        );
    }
    let spectators: Vec<EntityId> = level
        .entities
        .players
        .iter()
        .filter(|(_, p)| p.game_mode == GameMode::Spectator)
        .map(|(id, _)| id)
        .collect();
    let mut players = std::mem::take(&mut level.entities.players);
    {
        // Each player's checks read the level and change only that player: in parallel parts
        // when reads have no side effects (no `unknown` chunk ticket), else on this thread.
        let shared = &*level;
        let ctx = Checks {
            level: shared,
            global,
            dimension,
            tags: &tags,
            biomes,
            spectators: &spectators,
        };
        let mut rows: Vec<(EntityId, &mut PlayerData)> = players.iter_mut().collect();
        let check = |_: usize, part: &mut [(EntityId, &mut PlayerData)]| {
            // The structure lookups' cache, one per part.
            let structures = RefCell::new(StructureIndex::default());
            for (id, player) in part.iter_mut() {
                check_player(&ctx, &structures, *id, player);
            }
        };
        if shared.chunks.reads_are_pure() {
            compute.parts(&mut rows, PLAYERS_PER_PART, check);
        } else {
            check(0, &mut rows);
        }
    }
    let mut scores = Vec::new();
    let mut order = Vec::new();
    for (id, player) in players.iter_mut() {
        let Some(entity) = level.entities.store.get(id) else {
            continue;
        };
        order.push(id);
        let mut changes = player.stats.take_score_changes();
        if !changes.is_empty() && global.plugins.wants(vanillite_abi::event::PLAYER_STATISTIC) {
            let hooks = crate::plugins::Hooks::of(global, dimension);
            player
                .stats
                .fire_increases(&mut changes, &hooks, entity.uuid());
        }
        if !changes.is_empty() {
            scores.push((player.profile.name.clone(), entity.uuid(), changes));
        }
    }
    level.entities.players = players;
    apply_scores(global, scores);
    let mut env = Env {
        level,
        global,
        world,
        others: Vec::new(),
    };
    // `PlayerAdvancements.award`: the rewards and the announcement of what completed, then
    // `flushDirty` at the end of `ServerPlayer.tick` (the progress and its toasts).
    for &id in &order {
        let completed = env
            .level
            .entities
            .player(id)
            .is_some_and(|p| p.advancements.has_completed());
        if completed {
            grant_rewards(&mut env, id);
        }
    }
    settle(&mut env, dimension);
    for id in order {
        if let Some(player) = env.level.entities.player_mut(id)
            && let Some(packet) = player.advancements.flush(true)
        {
            player.connection.sink.send(&packet);
        }
    }
}

/// Rounds of the triggers that rewards fire at most ([`settle`]).
const SETTLE_ROUNDS: usize = 16;

/// `CriterionTrigger.trigger` runs at once in Vanilla: the triggers that rewards (unlocked
/// recipes) or commands queued fire now, before anything else changes the progress, and
/// what they complete is rewarded in turn.
pub(crate) fn settle(env: &mut Env<'_>, dimension: &str) {
    for _ in 0..SETTLE_ROUNDS {
        let pending: Vec<EntityId> = env
            .level
            .entities
            .players
            .iter()
            .filter(|(_, p)| p.advancements.has_events())
            .map(|(id, _)| id)
            .collect();
        if pending.is_empty() {
            return;
        }
        let global = env.global;
        let tags = global.systems.tags();
        let no_biomes = Vec::new();
        let biomes = global
            .registries
            .get("minecraft:worldgen/biome")
            .unwrap_or(&no_biomes);
        let spectators: Vec<EntityId> = env
            .level
            .entities
            .players
            .iter()
            .filter(|(_, p)| p.game_mode == GameMode::Spectator)
            .map(|(id, _)| id)
            .collect();
        let mut players = std::mem::take(&mut env.level.entities.players);
        {
            let ctx = Checks {
                level: &*env.level,
                global,
                dimension,
                tags: &tags,
                biomes,
                spectators: &spectators,
            };
            let structures = RefCell::new(StructureIndex::default());
            for (id, player) in players.iter_mut() {
                if pending.contains(&id) {
                    process_events(&ctx, &structures, id, player, Vec::new());
                }
            }
        }
        env.level.entities.players = players;
        drop(tags);
        for id in pending {
            let completed = env
                .level
                .entities
                .player(id)
                .is_some_and(|p| p.advancements.has_completed());
            if completed {
                grant_rewards(env, id);
            }
        }
    }
}

/// Players per part of the parallel advancement checks at least.
const PLAYERS_PER_PART: usize = 64;

/// The advancement checks of [`tick`] for one player: the awards and crafts of the tick, the
/// inventory, the tick, block and location triggers. Reads the level, changes only `player`.
/// What every player's checks read.
struct Checks<'a> {
    level: &'a Level,
    global: &'a Global,
    dimension: &'a str,
    tags: &'a RegistryTags,
    biomes: &'a [String],
    spectators: &'a [EntityId],
}

fn check_player(
    ctx: &Checks<'_>,
    structures: &RefCell<StructureIndex>,
    id: EntityId,
    player: &mut PlayerData,
) {
    if ctx.level.entities.store.get(id).is_none() {
        return;
    }
    for award in std::mem::take(&mut player.inventory.awards) {
        award.apply(player);
    }
    // `ResultSlot.checkTakeAchievements`.
    for crafted in std::mem::take(&mut player.inventory.crafted) {
        if !crafted.stack.is_empty() {
            let stat = Stat::of(StatType::Crafted, crafted.stack.item);
            player.stats.award(stat, crafted.stack.count);
        }
        if let Some(recipe) = crafted.recipe {
            let event = Event::RecipeCrafted(recipe, crafted.ingredients);
            player.advancements.trigger(event);
        }
    }
    player.advancements.check_inventory(&player.inventory);
    let a = &player.advancements;
    let mut extra = Vec::new();
    if a.listens(TriggerKind::TICK) {
        extra.push(Event::Tick);
    }
    if player.survival.tick_count % 20 == 0 && a.listens(TriggerKind::LOCATION) {
        extra.push(Event::Location);
    }
    process_events(ctx, structures, id, player, extra);
}

/// Fires the player's queued triggers and `extra`.
fn process_events(
    ctx: &Checks<'_>,
    structures: &RefCell<StructureIndex>,
    id: EntityId,
    player: &mut PlayerData,
    extra: Vec<Event>,
) {
    let Checks {
        level,
        global,
        dimension,
        tags,
        biomes,
        spectators,
    } = *ctx;
    let Some(entity) = level.entities.store.get(id) else {
        return;
    };
    let a = &player.advancements;
    if !extra.is_empty() || a.has_events() {
        let name = &player.profile.name;
        let team = global
            .systems
            .scoreboard()
            .team_of(name)
            .map(|t| t.name.clone());
        let PlayerData {
            advancements,
            inventory,
            survival,
            stats,
            recipe_book,
            connection,
            game_mode,
            ..
        } = player;
        let view = player_view(
            level,
            id,
            &entity,
            inventory,
            survival,
            stats,
            recipe_book,
            connection.vehicle.input,
            *game_mode,
            team,
        );
        let world = LevelWorld {
            level,
            dimension,
            tags,
            biomes,
            structures,
            player: Some(id),
            spectators,
            looking_at: OnceCell::new(),
            global,
            #[allow(clippy::cast_possible_truncation)]
            random: RefCell::new(vanillite_base::random::LegacyRandom::new(
                global.level.game_time() ^ (entity.uuid() as i64),
            )),
        };
        advancements.process(extra, &TriggerContext::new(&world, &view, inventory));
    }
}

/// A player's name, UUID and statistic changes.
pub(crate) type PlayerScores = (String, u128, Vec<(Stat, ScoreChange)>);

/// `forAllObjectives(stat, player, ...)` for the statistic changes of the tick.
pub(crate) fn apply_scores(global: &Global, scores: Vec<PlayerScores>) {
    if scores.is_empty() {
        return;
    }
    let mut board = global.systems.scoreboard();
    let objectives: Vec<(String, String)> = board
        .objectives()
        .filter_map(|o| match &o.criteria {
            CriteriaKind::Stat(name) => Some((name.clone(), o.name.clone())),
            _ => None,
        })
        .collect();
    if objectives.is_empty() {
        return;
    }
    for (holder, uuid, changes) in scores {
        let display = display_name(&holder, uuid);
        for (stat, change) in changes {
            let criteria = stat.name();
            for (_, objective) in objectives.iter().filter(|(c, _)| *c == criteria) {
                match change {
                    ScoreChange::Add(n) => {
                        let value = board.score(&holder, objective).map_or(0, |s| s.value);
                        board.set_score(&holder, objective, value.wrapping_add(n), Some(&display));
                    }
                    ScoreChange::Reset => {
                        board.reset_score(&holder, objective);
                    }
                    ScoreChange::Set(n) => {
                        board.set_score(&holder, objective, n, Some(&display));
                    }
                }
            }
        }
    }
}

/// The loot of `AdvancementRewards.grant`: the tables rolled with the player as `this`
/// (`ADVANCEMENT_REWARD`), each stack added to the inventory with a pickup sound or dropped
/// for the player alone.
fn give_loot(env: &mut Env<'_>, id: EntityId, tables: &[String]) {
    if tables.is_empty() {
        return;
    }
    let Some(pos) = env.level.entities.store.get(id).map(|e| e.pos()) else {
        return;
    };
    let params = crate::commands::loot_cmd::Params {
        origin: Some(pos),
        this_entity: Some(id),
        ..Default::default()
    };
    let mut stacks = Vec::new();
    crate::commands::loot_cmd::with_context(env, params, |data, ctx, rng| {
        for table in tables {
            data.loot.roll(table, ctx, rng, &mut stacks);
        }
    });
    let mut changed = false;
    for mut stack in stacks {
        let level = &mut *env.level;
        let Some(player) = level.entities.player_mut(id) else {
            return;
        };
        let infinite = player.game_mode == vanillite_config::GameMode::Creative;
        if player.inventory.add(None, &mut stack, infinite) && stack.is_empty() {
            use vanillite_base::random::RandomSource;
            // `player.getRandom()`.
            let r = &mut player.survival.random;
            let pitch = ((r.next_float() - r.next_float()) * 0.7 + 1.0) * 2.0;
            if let Some(sound) =
                vanillite_data::registry::SOUND_EVENT.id("minecraft:entity.item.pickup")
            {
                level.play_sound(
                    None,
                    pos.x,
                    pos.y,
                    pos.z,
                    sound,
                    vanillite_game::level::SOUND_PLAYERS,
                    0.2,
                    pitch,
                );
            }
            changed = true;
        } else {
            crate::commands::items::drop_for(level, id, stack);
        }
    }
    if changed {
        crate::commands::items::sync_inventory(&mut env.level.entities, id);
    }
}

/// `ServerPlayer.awardRecipesByKey`.
fn award_recipes(level: &mut Level, id: EntityId, recipes: &[String]) {
    if recipes.is_empty() {
        return;
    }
    if let Some(player) = level.entities.player_mut(id) {
        let ids: Vec<&str> = recipes.iter().map(String::as_str).collect();
        player.unlock_recipes(&ids);
    }
}

/// `AdvancementRewards.grant` and the chat announcement of the advancements a player of this
/// world completed.
pub(crate) fn grant_rewards(env: &mut Env<'_>, id: EntityId) {
    let global = env.global;
    let Some(uuid) = env.level.entities.store.get(id).map(|e| e.uuid()) else {
        return;
    };
    let Some(player) = env.level.entities.player_mut(id) else {
        return;
    };
    let completed = player.advancements.take_completed();
    let set = std::sync::Arc::clone(player.advancements.advancements());
    let name = player.profile.name.clone();
    for index in completed {
        let Some(a) = set.get(index) else {
            continue;
        };
        global
            .plugins
            .advancement_done(u32::from(env.world.0), uuid, &a.id);
        let rewards = &a.rewards;
        crate::commands::add_experience(env.level, id, rewards.experience, false);
        give_loot(env, id, &rewards.loot);
        award_recipes(env.level, id, &rewards.recipes);
        if let Some(function) = &rewards.function {
            let library = global.systems.functions();
            if let (Some(f), Some(mut source)) = (
                library.get(function),
                crate::commands::player_source(&env.level.entities, global, id, env.world),
            ) {
                // `withSuppressedOutput().withPermission(GAMEMASTER)`.
                source.silent = true;
                source.level = vanillite_game::commands::level::GAMEMASTERS;
                crate::commands::functions::run_function(f, &source, env);
            }
        }
        if let Some(display) = &a.display
            && display.announce_to_chat
            && global.level.rules().bool(Rule::SHOW_ADVANCEMENT_MESSAGES)
        {
            let message = Component::translatable(
                format!("chat.type.advancement.{}", display.frame.name()),
                vec![display_name(&name, uuid), a.name.clone()],
            );
            global.players.broadcast_system(message, false, None);
        }
    }
}

/// `PlayerAdvancements.reload` of every online player after `/reload`: the progress kept for
/// the advancements that still exist, sent again as a full update.
pub(crate) fn reload_advancements(global: &Global) {
    for index in global.dimensions.worlds().map(|w| w.0) {
        let Some(arc) = global.arc() else {
            return;
        };
        global.run_in_world(WorldId(index), move |w| {
            let set = arc.systems.advancements();
            let entities = w.entities_mut();
            let ids: Vec<EntityId> = entities.players.iter().map(|(id, _)| id).collect();
            for id in ids {
                if let Some(p) = entities.player_mut(id) {
                    let saved = p.advancements.to_json();
                    // `currentExplosionCause` is the player's, not the progress's.
                    let cause = p.advancements.explosion_cause.take();
                    p.advancements = vanillite_game::advancements::PlayerAdvancements::load(
                        std::sync::Arc::clone(&set),
                        Some(&saved),
                    );
                    p.advancements.explosion_cause = cause;
                }
            }
        });
    }
}

/// The level as the full predicates of data pack loot conditions read it
/// ([`vanillite_game::loot::LootWorld`]); `entities` are the level's (they may be taken out of
/// it meanwhile).
struct LootLevel<'a> {
    world: LevelWorld<'a>,
    entities: &'a vanillite_game::entities::Entities,
}

impl LootLevel<'_> {
    /// `EntityPredicate.createContext`: a player with its statistics, recipes and
    /// advancements, other entities as the triggers see them.
    fn matches(
        &self,
        id: EntityId,
        test: impl FnOnce(&EntityView<'_>, &dyn World) -> bool,
    ) -> bool {
        let level = self.world.level;
        if let (Some(p), Some(e)) = (self.entities.player(id), self.entities.store.get(id)) {
            let team = self
                .world
                .global
                .systems
                .scoreboard()
                .team_of(&p.profile.name)
                .map(|t| t.name.clone());
            let mut v = player_view(
                level,
                id,
                &e,
                &p.inventory,
                &p.survival,
                &p.stats,
                &p.recipe_book,
                p.connection.vehicle.input,
                p.game_mode,
                team,
            );
            v.tags = self.entities.tags_of(id).to_vec();
            if vanillite_game::advancements::predicate::entity_nbt_wanted() {
                v.nbt = vanillite_game::mob::entity_nbt::save_full(self.entities, id).map(Box::new);
            }
            if v.vehicle.is_none()
                && let Some(vehicle) = self.entities.riding.vehicle_of(id)
            {
                v.vehicle = view::snapshot(self.entities, vehicle);
            }
            let world = vanillite_game::advancements::trigger::WithProgress {
                world: &self.world,
                progress: &p.advancements,
            };
            return test(&v, &world);
        }
        view::snapshot(self.entities, id).is_some_and(|v| test(&v, &self.world))
    }
}

impl vanillite_game::loot::LootWorld for LootLevel<'_> {
    fn entity_matches(
        &self,
        entity: EntityId,
        predicate: &vanillite_game::advancements::predicate::EntityPredicate,
        origin: Option<vanillite_base::Vec3>,
    ) -> bool {
        self.matches(entity, |v, world| predicate.matches(v, world, origin))
    }

    fn location_matches(
        &self,
        predicate: &vanillite_game::advancements::predicate::LocationPredicate,
        at: vanillite_base::Vec3,
    ) -> bool {
        predicate.matches(&self.world, at)
    }

    fn item_matches(
        &self,
        predicate: &vanillite_game::advancements::predicate::ItemPredicate,
        stack: &ItemStack,
    ) -> bool {
        predicate.test(stack, &self.world)
    }

    fn clock_ticks(&self, clock: &str) -> Option<i64> {
        let clocks = self.world.global.level.clocks();
        let i = clocks.index(clock)?;
        clocks.clocks.get(i).map(|c| c.total_ticks)
    }

    fn profile(&self, entity: EntityId) -> Option<vanillite_nbt::Tag> {
        self.entities.player(entity)?;
        let uuid = self.entities.store.get(entity)?.uuid();
        crate::commands::system_cmd::profile_nbt(self.world.global, uuid)
    }

    fn entity_component(&self, entity: EntityId, component: u16) -> Option<Box<[u8]>> {
        vanillite_game::mob::item_components::entity_component(self.entities, entity, component)
    }

    fn entity_nbt(&self, entity: EntityId) -> Option<vanillite_nbt::Compound> {
        vanillite_game::mob::entity_nbt::save_full(self.entities, entity)
    }

    fn storage(&self, id: &str) -> Option<vanillite_nbt::Compound> {
        self.world.global.systems.storage().get(id).cloned()
    }

    fn score(&self, entity: EntityId, objective: &str) -> Option<i32> {
        crate::commands::loot_cmd::score_of(self.world.global, self.entities, entity, objective)
    }

    fn nbt_get(
        &self,
        path: &vanillite_command::nbt_path::NbtPath,
        root: &vanillite_nbt::Tag,
    ) -> Vec<vanillite_nbt::Tag> {
        crate::commands::nbt_ops::get(path, root).unwrap_or_default()
    }

    fn nbt_merge(
        &self,
        path: &vanillite_command::nbt_path::NbtPath,
        op: vanillite_game::loot::NbtMerge,
        sources: &[vanillite_nbt::Tag],
        target: &mut vanillite_nbt::Tag,
    ) {
        use crate::commands::nbt_ops;
        use vanillite_game::loot::NbtMerge;
        use vanillite_nbt::Tag;
        // A path that fails changes nothing (`CommandSyntaxException` is ignored).
        let _ = match op {
            NbtMerge::Replace => match sources.last() {
                Some(last) => nbt_ops::set(path, target, last),
                None => Ok(0),
            },
            NbtMerge::Append => nbt_ops::modify_or_create(
                path,
                target,
                &|| Tag::List(vanillite_nbt::List(Vec::new())),
                &mut |t| {
                    if matches!(t, Tag::List(_)) {
                        for s in sources {
                            nbt_ops::push_element(t, s);
                        }
                    }
                    Ok(0)
                },
            ),
            NbtMerge::Merge => nbt_ops::modify_or_create(
                path,
                target,
                &|| Tag::Compound(vanillite_nbt::Compound::new()),
                &mut |t| {
                    if let Tag::Compound(c) = t {
                        for s in sources {
                            if let Tag::Compound(from) = s {
                                merge_compound(c, from);
                            }
                        }
                    }
                    Ok(0)
                },
            ),
        };
    }

    fn block_matches(
        &self,
        predicate: &vanillite_game::advancements::predicate::BlockPredicate,
        state: BlockState,
        nbt: Option<&vanillite_nbt::Compound>,
        components: Option<&vanillite_game::loot::ComponentList>,
    ) -> bool {
        predicate.matches_block(state, nbt, components, &self.world)
    }

    fn environment(
        &self,
        attribute: u16,
        at: Option<vanillite_base::Vec3>,
    ) -> Option<vanillite_game::environment::Discrete> {
        let global = self.world.global;
        let level = self.world.level;
        let world = global.dimensions.world(self.world.dimension)?;
        let dimension_type = global.dimensions.kind(world).unwrap_or_default();
        let facts = global.dimensions.facts(world);
        // `EnvironmentAttributeSystem` of the level, as `loot_cmd::with_context` reads it.
        let can_have_weather = level.settings.has_sky_light
            && !facts.is_some_and(|f| f.has_ceiling)
            && global.dimensions.name(world) != Some("minecraft:the_end");
        let weather = can_have_weather.then(|| {
            let w = level.weather();
            (w.rain(), w.thunder())
        });
        let biome: Option<String> = at.and_then(|o| {
            let p = BlockPos::containing(o.x, o.y, o.z);
            level
                .climate()
                .map(|c| c.biomes.get(level.noise_biome(p)).name.clone())
        });
        let clocks = global.level.clocks();
        let clock_ticks = |clock: usize| clocks.clocks.get(clock).map_or(0, |c| c.total_ticks);
        Some(global.game().environment.discrete_value(
            attribute,
            &vanillite_game::environment::Sample {
                dimension_type,
                biome: biome.as_deref(),
                clock_ticks: &clock_ticks,
                weather,
            },
        ))
    }
}

/// `CompoundTag.merge`: compounds merge, other values replace.
fn merge_compound(into: &mut vanillite_nbt::Compound, from: &vanillite_nbt::Compound) {
    for (k, v) in from.iter() {
        match (into.get_mut(k), v) {
            (Some(vanillite_nbt::Tag::Compound(a)), vanillite_nbt::Tag::Compound(b)) => {
                merge_compound(a, b);
            }
            _ => into.insert(k, v.clone()),
        }
    }
}

/// The server's [`vanillite_game::loot::LootAccess`] of a level: the level as data pack
/// loot conditions read it ([`with_loot_world`]).
pub(crate) struct ServerLootAccess(std::sync::Weak<Global>);

impl ServerLootAccess {
    pub(crate) fn new(global: &std::sync::Arc<Global>) -> ServerLootAccess {
        ServerLootAccess(std::sync::Arc::downgrade(global))
    }
}

impl vanillite_game::loot::LootAccess for ServerLootAccess {
    fn with_world(
        &self,
        level: &Level,
        entities: &vanillite_game::entities::Entities,
        this: Option<EntityId>,
        f: &mut dyn FnMut(&dyn vanillite_game::loot::LootWorld),
    ) {
        if let Some(global) = self.0.upgrade() {
            with_loot_world(level, entities, &global, this, |w| f(w));
        }
    }
}

/// Runs `f` with the level as data pack loot conditions read it; `this` is the entity the
/// predicates are tested for (what it looks at), `entities` the level's.
pub(crate) fn with_loot_world<R>(
    level: &Level,
    entities: &vanillite_game::entities::Entities,
    global: &Global,
    this: Option<EntityId>,
    f: impl FnOnce(&dyn vanillite_game::loot::LootWorld) -> R,
) -> R {
    let tags = global.systems.tags();
    let no_biomes = Vec::new();
    let biomes = global
        .registries
        .get("minecraft:worldgen/biome")
        .unwrap_or(&no_biomes);
    let structures = RefCell::new(StructureIndex::default());
    #[allow(clippy::cast_possible_truncation)]
    let seed = global.level.game_time()
        ^ this
            .and_then(|id| entities.store.get(id))
            .map_or(0, |e| e.uuid() as i64);
    let world = LootLevel {
        world: LevelWorld {
            level,
            dimension: &level.settings.dimension,
            tags: &tags,
            biomes,
            structures: &structures,
            player: this,
            spectators: &[],
            looking_at: OnceCell::new(),
            global,
            random: RefCell::new(vanillite_base::random::LegacyRandom::new(seed)),
        },
        entities,
    };
    f(&world)
}
