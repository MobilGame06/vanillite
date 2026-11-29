//! The world side of the plugin API: player properties, entities, effects, items, block
//! entities and advancements of the world a plugin call runs on. Each function works like the
//! Vanilla command that does the same (`/gamemode`, `/tp`, `/summon`, `/effect`, `/give`,
//! `/item`, `/data`, `/advancement`) without its feedback.

use super::ReadWorld;
use std::borrow::Cow;
use std::ops::RangeInclusive;

use vanillite_abi::{effect_flag, game_mode, player_prop, status};
use vanillite_base::{BlockPos, Vec3};
use vanillite_command::argument::ParseCtx;
use vanillite_command::reader::StringReader;
use vanillite_command::{ArgValue, ArgumentType, GameValue, Limits};
use vanillite_config::GameMode;
use vanillite_data::entity::EntityTypeId;
use vanillite_game::advancements::Grant;
use vanillite_game::effect::{EffectInstance, MobEffect};
use vanillite_game::entities::Entities;
use vanillite_game::item::ItemStack;
use vanillite_game::survival::player::MAX_AIR;
use vanillite_nbt::Compound;
use vanillite_plugin_host::Location;
use vanillite_world::entity::{EntityFlags, EntityId};

use super::PluginWorld;
use crate::commands::exec;
use crate::commands::items::{self, EntitySlot};
use crate::commands::{CommandSource, Env, SourceKind};

type Result<T> = std::result::Result<T, i32>;

/// `FoodData`'s exhaustion cap.
const MAX_EXHAUSTION: f32 = 40.0;

/// A player or another entity of this world by UUID.
pub(super) fn any_entity(entities: &Entities, uuid: u128) -> Result<EntityId> {
    entities.store.by_uuid(uuid).ok_or(status::NOT_FOUND)
}

/// A player of this world by UUID.
fn player_id(entities: &Entities, uuid: u128) -> Result<EntityId> {
    entities.player_by_uuid(uuid).ok_or(status::NOT_FOUND)
}

/// A namespaced id as Vanilla's `ResourceLocation` reads it: `zombie` is `minecraft:zombie`.
pub(super) fn qualified(id: &str) -> Cow<'_, str> {
    if id.contains(':') {
        Cow::Borrowed(id)
    } else {
        Cow::Owned(format!("minecraft:{id}"))
    }
}

/// A position with finite coordinates.
pub(super) fn position([x, y, z]: [f64; 3]) -> Result<Vec3> {
    if x.is_finite() && y.is_finite() && z.is_finite() {
        Ok(Vec3::new(x, y, z))
    } else {
        Err(status::INVALID_ARGUMENT)
    }
}

/// A whole number within `range`.
#[allow(clippy::as_conversions, clippy::cast_possible_truncation)]
pub(super) fn whole(value: f64, range: RangeInclusive<i32>) -> Result<i32> {
    let inside = value >= f64::from(*range.start()) && value <= f64::from(*range.end());
    if value.fract() == 0.0 && inside {
        Ok(value as i32)
    } else {
        Err(status::INVALID_ARGUMENT)
    }
}

/// A float within `range`.
#[allow(clippy::as_conversions, clippy::cast_possible_truncation)]
pub(super) fn float(value: f64, range: RangeInclusive<f32>) -> Result<f32> {
    let value = value as f32;
    if range.contains(&value) {
        Ok(value)
    } else {
        Err(status::INVALID_ARGUMENT)
    }
}

/// The command environment of the plugin's world.
fn env<'a>(w: &'a mut PluginWorld<'_>) -> Env<'a> {
    Env {
        world: w.0.id(),
        level: w.0.level_mut(),
        global: w.1,
        others: Vec::new(),
    }
}

/// A silent source of the server at `pos` in the plugin's world, for the command code that
/// needs one.
fn server_source(w: &PluginWorld<'_>, pos: Vec3) -> Result<CommandSource> {
    let global = w.1.arc().ok_or(status::ERROR)?;
    let mut source = CommandSource::new(
        global,
        SourceKind::Server,
        4,
        w.0.id(),
        pos,
        (0.0, 0.0),
        None,
    );
    source.silent = true;
    Ok(source)
}

pub(super) fn player_get(w: &impl ReadWorld, player: u128, prop: u32) -> Result<f64> {
    let entities = w.entities()?;
    let p = entities
        .player(player_id(entities, player)?)
        .ok_or(status::NOT_FOUND)?;
    let s = &p.survival;
    let flag = |b: bool| if b { 1.0 } else { 0.0 };
    Ok(match prop {
        player_prop::HEALTH => f64::from(s.health),
        player_prop::MAX_HEALTH => f64::from(s.max_health()),
        player_prop::FOOD => f64::from(s.food.food_level),
        player_prop::SATURATION => f64::from(s.food.saturation),
        player_prop::EXHAUSTION => f64::from(s.food.exhaustion),
        player_prop::XP_LEVEL => f64::from(s.xp.level),
        player_prop::XP_PROGRESS => f64::from(s.xp.progress),
        player_prop::XP_TOTAL => f64::from(s.xp.total),
        player_prop::GAME_MODE => f64::from(super::plugin_game_mode(p.game_mode)),
        player_prop::FLYING => flag(s.flying),
        player_prop::MAY_FLY => flag(s.abilities.mayfly),
        player_prop::FLY_SPEED => f64::from(s.abilities.flying_speed),
        player_prop::WALK_SPEED => f64::from(s.abilities.walking_speed),
        player_prop::SELECTED_SLOT => f64::from(u32::try_from(p.inventory.selected).unwrap_or(0)),
        player_prop::AIR => f64::from(s.air),
        player_prop::FIRE_TICKS => f64::from(s.fire_ticks),
        player_prop::SLEEPING_IGNORED => flag(s.sleeping_ignored),
        #[allow(clippy::as_conversions, clippy::cast_precision_loss)]
        player_prop::PLAYER_TIME => s.own_time.map_or(0.0, |t| t.offset as f64),
        player_prop::PLAYER_TIME_FIXED => flag(s.own_time.is_some_and(|t| !t.relative)),
        player_prop::NO_DAMAGE_TICKS => f64::from(s.damage_cooldown),
        player_prop::PLAYER_WEATHER => match s.own_weather {
            None => 0.0,
            Some(false) => 1.0,
            Some(true) => 2.0,
        },
        _ => return Err(status::INVALID_ARGUMENT),
    })
}

/// A player's own time (`PLAYER_TIME`, `PLAYER_TIME_FIXED`): only it gets the changed clock.
fn set_player_time(
    w: &mut PluginWorld<'_>,
    id: EntityId,
    relative: bool,
    value: f64,
) -> Result<()> {
    if value.fract() != 0.0 || !value.is_finite() || value.abs() > 9.0e15 {
        return Err(status::INVALID_ARGUMENT);
    }
    #[allow(clippy::as_conversions, clippy::cast_possible_truncation)]
    let offset = value as i64;
    let time = (!relative || offset != 0)
        .then_some(vanillite_game::survival::player::PlayerTime { offset, relative });
    let uuid =
        w.0.entities()
            .store
            .get(id)
            .ok_or(status::NOT_FOUND)?
            .uuid();
    if let Some(p) = w.0.entities_mut().player_mut(id) {
        p.survival.own_time = time;
    }
    let global = w.1;
    if let Some((sink, world)) = global
        .players
        .set_own_time(crate::player_list::Uuid(uuid), time)
    {
        sink.send(&crate::survival::time_for(global, uuid, world));
    }
    Ok(())
}

/// A player's own weather (`PLAYER_WEATHER`): only it gets the weather; back to the world's,
/// it gets the world's weather again.
fn set_player_weather(w: &mut PluginWorld<'_>, id: EntityId, value: f64) -> Result<()> {
    let weather = match whole(value, 0..=2)? {
        0 => None,
        1 => Some(false),
        _ => Some(true),
    };
    let uuid =
        w.0.entities()
            .store
            .get(id)
            .ok_or(status::NOT_FOUND)?
            .uuid();
    if let Some(p) = w.0.entities_mut().player_mut(id) {
        p.survival.own_weather = weather;
    }
    let global = w.1;
    if let Some((sink, _)) = global
        .players
        .set_own_weather(crate::player_list::Uuid(uuid), weather)
    {
        let packets = match weather {
            Some(downfall) => crate::survival::own_weather_packets(downfall),
            None if w.0.survival.join_weather().is_empty() => {
                crate::survival::own_weather_packets(false)
            }
            None => w.0.survival.join_weather(),
        };
        for packet in &packets {
            sink.send(packet);
        }
    }
    Ok(())
}

/// A statistic of a player by its criteria name.
pub(super) fn player_statistic(w: &impl ReadWorld, player: u128, name: &str) -> Result<i32> {
    let stat = vanillite_game::stats::Stat::by_criteria_name(name).ok_or(status::NOT_FOUND)?;
    let entities = w.entities()?;
    let p = entities
        .player(player_id(entities, player)?)
        .ok_or(status::NOT_FOUND)?;
    Ok(p.stats.get(stat))
}

/// Sets a statistic of a player; its scores follow at the end of the player's tick.
pub(super) fn player_set_statistic(
    w: &mut PluginWorld<'_>,
    player: u128,
    name: &str,
    value: i32,
) -> Result<()> {
    let stat = vanillite_game::stats::Stat::by_criteria_name(name).ok_or(status::NOT_FOUND)?;
    let id = player_id(w.0.entities(), player)?;
    let p = w.0.entities_mut().player_mut(id).ok_or(status::NOT_FOUND)?;
    p.stats.set_by_plugin(stat, value);
    Ok(())
}

/// Sets a player property. Health 0 kills as `/kill` does (Vanilla's `setHealth(0)` would
/// leave the player dying without `die`); the client learns health, food and experience
/// with the player's next tick as in Vanilla.
pub(super) fn player_set(
    w: &mut PluginWorld<'_>,
    player: u128,
    prop: u32,
    value: f64,
) -> Result<()> {
    let id = player_id(w.0.entities(), player)?;
    match prop {
        player_prop::GAME_MODE => return set_game_mode(w, id, value),
        player_prop::PLAYER_TIME => return set_player_time(w, id, true, value),
        player_prop::PLAYER_TIME_FIXED => return set_player_time(w, id, false, value),
        player_prop::PLAYER_WEATHER => return set_player_weather(w, id, value),
        player_prop::HEALTH if value == 0.0 => {
            let dimension = w.0.dimension().to_owned();
            crate::commands::kill_any(w.0.level_mut(), w.1, &dimension, id);
            return Ok(());
        }
        player_prop::MAX_HEALTH | player_prop::XP_TOTAL => return Err(status::INVALID_ARGUMENT),
        player_prop::WALK_SPEED => {
            // CraftBukkit's `setWalkSpeed`: the walking speed is the movement speed base too.
            let speed = float(value, -1.0..=1.0)?;
            let entities = w.0.entities_mut();
            let p = entities.player_mut(id).ok_or(status::NOT_FOUND)?;
            p.survival.abilities.walking_speed = speed;
            vanillite_game::player::join::send_abilities(p.connection.sink.as_ref(), &p.survival);
            return vanillite_game::effect::attribute_map::set_base(
                entities,
                id,
                vanillite_game::effect::attribute::Attribute::MOVEMENT_SPEED,
                f64::from(speed),
                false,
            )
            .map_err(|_| status::ERROR);
        }
        _ => {}
    }
    let entities = w.0.entities_mut();
    let p = entities.player_mut(id).ok_or(status::NOT_FOUND)?;
    let s = &mut p.survival;
    // Whether the synched entity data (health, air) changed.
    let mut data_changed = false;
    match prop {
        player_prop::HEALTH => {
            s.health = float(value, 0.0..=s.max_health())?;
            data_changed = true;
        }
        player_prop::FOOD => {
            s.food.food_level = whole(value, 0..=vanillite_game::survival::food::MAX_FOOD)?;
        }
        player_prop::SATURATION => {
            // `FoodData.setSaturation`'s cap is the food level.
            #[allow(clippy::as_conversions, clippy::cast_precision_loss)]
            let max = s.food.food_level as f32;
            s.food.saturation = float(value, 0.0..=max)?;
        }
        player_prop::EXHAUSTION => s.food.exhaustion = float(value, 0.0..=MAX_EXHAUSTION)?,
        player_prop::XP_LEVEL => {
            s.xp.level = whole(value, 0..=i32::MAX)?;
            s.resend_experience();
        }
        player_prop::XP_PROGRESS => {
            s.xp.progress = float(value, 0.0..=1.0)?;
            s.resend_experience();
        }
        player_prop::FLYING => {
            let flying = whole(value, 0..=1)? == 1;
            if flying && !s.abilities.mayfly {
                return Err(status::INVALID_ARGUMENT);
            }
            s.flying = flying;
            vanillite_game::player::join::send_abilities(p.connection.sink.as_ref(), s);
        }
        player_prop::MAY_FLY => {
            // CraftBukkit's `setAllowFlight`: taking flight away lands the player.
            let mayfly = whole(value, 0..=1)? == 1;
            s.abilities.mayfly = mayfly;
            s.flying &= mayfly;
            vanillite_game::player::join::send_abilities(p.connection.sink.as_ref(), s);
        }
        player_prop::FLY_SPEED => {
            s.abilities.flying_speed = float(value, -1.0..=1.0)?;
            vanillite_game::player::join::send_abilities(p.connection.sink.as_ref(), s);
        }
        player_prop::SELECTED_SLOT => {
            let slot = whole(value, 0..=8)?;
            p.inventory.selected = usize::try_from(slot).map_err(|_| status::INVALID_ARGUMENT)?;
            p.connection
                .sink
                .send(&vanillite_protocol::packets::play::clientbound::SetHeldSlot { slot });
        }
        player_prop::AIR => {
            s.air = whole(value, i32::MIN..=MAX_AIR)?;
            data_changed = true;
        }
        player_prop::FIRE_TICKS => s.fire_ticks = whole(value, i32::MIN..=i32::MAX)?,
        player_prop::SLEEPING_IGNORED => s.sleeping_ignored = whole(value, 0..=1)? == 1,
        player_prop::NO_DAMAGE_TICKS => s.damage_cooldown = whole(value, i32::MIN..=i32::MAX)?,
        _ => return Err(status::INVALID_ARGUMENT),
    }
    if data_changed && let Some(mut entity) = entities.store.get_mut(id) {
        entity.mark_data_dirty();
    }
    Ok(())
}

/// `/gamemode` on one player of this world, with the plugins' change event: `ERROR` when a
/// plugin refused the change.
fn set_game_mode(w: &mut PluginWorld<'_>, id: EntityId, value: f64) -> Result<()> {
    let mode = match u32::try_from(whole(value, 0..=3)?) {
        Ok(game_mode::SURVIVAL) => GameMode::Survival,
        Ok(game_mode::CREATIVE) => GameMode::Creative,
        Ok(game_mode::ADVENTURE) => GameMode::Adventure,
        Ok(game_mode::SPECTATOR) => GameMode::Spectator,
        _ => return Err(status::INVALID_ARGUMENT),
    };
    let target =
        crate::commands::local_target(w.0.entities(), w.0.id(), id).ok_or(status::NOT_FOUND)?;
    if target.game_mode == mode || exec::enforce_game_mode(w.0.entities_mut(), w.1, &target, mode) {
        Ok(())
    } else {
        Err(status::ERROR)
    }
}

pub(super) fn entity_location(w: &impl ReadWorld, entity: u128) -> Result<Location> {
    let entities = w.entities()?;
    let e = entities
        .store
        .get(any_entity(entities, entity)?)
        .ok_or(status::NOT_FOUND)?;
    let (pos, rot) = (e.pos(), e.rot());
    Ok(Location {
        world: w.world_id(),
        pos: [pos.x, pos.y, pos.z],
        yaw: rot.y_rot,
        pitch: rot.x_rot,
    })
}

pub(super) fn entity_type(w: &impl ReadWorld, entity: u128) -> Result<String> {
    let entities = w.entities()?;
    let e = entities
        .store
        .get(any_entity(entities, entity)?)
        .ok_or(status::NOT_FOUND)?;
    Ok(e.kind().name().to_owned())
}

/// `/tp`: within this world at once; players to another world between ticks, as `/tp` moves
/// targets of another world (like through a portal).
pub(super) fn teleport(w: &mut PluginWorld<'_>, entity: u128, to: Location) -> Result<()> {
    let pos = position(to.pos)?;
    if !to.yaw.is_finite() || !to.pitch.is_finite() || !exec::in_spawnable_bounds(pos) {
        return Err(status::INVALID_ARGUMENT);
    }
    let world = w.0.id();
    let id = any_entity(w.0.entities(), entity)?;
    let target =
        crate::commands::local_target(w.0.entities(), world, id).ok_or(status::NOT_FOUND)?;
    if to.world == u32::from(world.0) {
        return exec::teleport_local(
            w.0.level_mut(),
            w.1,
            &target,
            pos,
            0,
            to.yaw,
            to.pitch,
            vanillite_abi::teleport_cause::PLUGIN,
        )
        .map_err(|_| status::INVALID_ARGUMENT);
    }
    let destination = exec::plugin_world(w.1, to.world).ok_or(status::INVALID_ARGUMENT)?;
    if !target.is_player() {
        return Err(status::UNSUPPORTED);
    }
    exec::move_to_world(
        w.1,
        &target,
        destination,
        pos,
        Some((to.yaw, to.pitch)),
        Some(vanillite_abi::teleport_cause::PLUGIN),
    );
    Ok(())
}

/// `setDeltaMovement` with `hurtMarked`: the tracker sends the motion to everyone, the entity
/// itself too.
pub(super) fn set_velocity(w: &mut PluginWorld<'_>, entity: u128, v: [f64; 3]) -> Result<()> {
    let velocity = position(v)?;
    let entities = w.0.entities_mut();
    let id = any_entity(entities, entity)?;
    let mut e = entities.store.get_mut(id).ok_or(status::NOT_FOUND)?;
    e.set_velocity(velocity);
    e.set_flags(EntityFlags::HURT_MARKED, true);
    Ok(())
}

pub(super) fn spawn_entity(
    w: &mut PluginWorld<'_>,
    kind: &str,
    pos: [f64; 3],
    nbt: &Compound,
) -> Result<u128> {
    let pos = position(pos)?;
    let source = server_source(w, pos)?;
    crate::commands::summon_for(
        &mut env(w),
        &source,
        &qualified(kind),
        pos,
        nbt,
        true,
        vanillite_abi::spawn_reason::PLUGIN,
    )
    .map(|target| target.uuid)
    .map_err(|_| status::INVALID_ARGUMENT)
}

/// `Entity.discard`; players cannot be removed.
pub(super) fn remove_entity(w: &mut PluginWorld<'_>, entity: u128) -> Result<()> {
    let entities = w.0.entities_mut();
    let id = any_entity(entities, entity)?;
    if entities.player(id).is_some() {
        return Err(status::INVALID_ARGUMENT);
    }
    entities.despawn(id);
    Ok(())
}

/// The entities whose bounding box intersects the box from `min` to `max`, in section order.
pub(super) fn entities_in_box(
    w: &impl ReadWorld,
    min: [f64; 3],
    max: [f64; 3],
    kind: Option<&str>,
    found: &mut dyn FnMut(vanillite_plugin_host::EntityInfo),
) {
    let kind = match kind {
        Some(name) => match EntityTypeId::by_name(&qualified(name)) {
            Some(kind) => Some(kind),
            None => return,
        },
        None => None,
    };
    let Ok(entities) = w.entities() else {
        return;
    };
    let store = &entities.store;
    let area = vanillite_base::Aabb::new(min[0], min[1], min[2], max[0], max[1], max[2]);
    store.for_each_in(&area, false, |id| {
        if let Some(e) = store.get(id)
            && kind.is_none_or(|k| e.kind() == k)
        {
            let (pos, rot) = (e.pos(), e.rot());
            found(vanillite_plugin_host::EntityInfo {
                uuid: e.uuid(),
                pos: [pos.x, pos.y, pos.z],
                yaw: rot.y_rot,
                pitch: rot.x_rot,
                kind: u32::from(e.kind().0),
            });
        }
    });
}

/// The entities whose position lies within `radius` of `center`, nearest first, through the
/// section index; nothing for an unknown type or a radius that is no distance.
pub(super) fn entities_near(
    w: &impl ReadWorld,
    center: [f64; 3],
    radius: f64,
    kind: Option<&str>,
) -> Vec<u128> {
    let Ok(center) = position(center) else {
        return Vec::new();
    };
    if !radius.is_finite() || radius < 0.0 {
        return Vec::new();
    }
    let kind = match kind {
        Some(name) => match EntityTypeId::by_name(&qualified(name)) {
            Some(kind) => Some(kind),
            None => return Vec::new(),
        },
        None => None,
    };
    let Ok(entities) = w.entities() else {
        return Vec::new();
    };
    let store = &entities.store;
    let area = vanillite_base::Aabb::new(
        center.x - radius,
        center.y - radius,
        center.z - radius,
        center.x + radius,
        center.y + radius,
        center.z + radius,
    );
    let mut found = Vec::new();
    store.for_each_in(&area, false, |id| {
        if let Some(e) = store.get(id)
            && kind.is_none_or(|k| e.kind() == k)
        {
            let distance = e.pos().distance_to_sqr(center);
            if distance <= radius * radius {
                found.push((distance, e.uuid()));
            }
        }
    });
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found.into_iter().map(|(_, uuid)| uuid).collect()
}

pub(super) fn entity_nbt(w: &impl ReadWorld, entity: u128) -> Result<Compound> {
    let entities = w.entities()?;
    crate::commands::entity_nbt(entities, any_entity(entities, entity)?).ok_or(status::NOT_FOUND)
}

/// `/data merge entity`; players refuse it as in Vanilla.
pub(super) fn merge_entity_nbt(
    w: &mut PluginWorld<'_>,
    entity: u128,
    nbt: &Compound,
) -> Result<()> {
    let entities = w.0.entities_mut();
    let id = any_entity(entities, entity)?;
    if entities.player(id).is_some() {
        return Err(status::INVALID_ARGUMENT);
    }
    let old = crate::commands::entity_nbt(entities, id).ok_or(status::NOT_FOUND)?;
    let mut merged = old.clone();
    crate::commands::merge_compound(&mut merged, nbt);
    if merged == old {
        return Ok(());
    }
    crate::commands::apply_entity_nbt(entities, id, &merged).map_err(|_| status::INVALID_ARGUMENT)
}

/// A `minecraft:mob_effect` by id.
fn mob_effect(name: &str) -> Result<MobEffect> {
    vanillite_data::registry::MOB_EFFECT
        .id(&qualified(name))
        .and_then(|id| MobEffect::from_id(i32::from(id)))
        .ok_or(status::INVALID_ARGUMENT)
}

/// `/effect give`: `INVALID_ARGUMENT` for an entity that cannot have the effect. A weaker
/// effect than the one it has changes nothing, as in Vanilla.
pub(super) fn add_effect(
    w: &mut PluginWorld<'_>,
    entity: u128,
    effect: &str,
    duration: i32,
    amplifier: i32,
    flags: u32,
) -> Result<()> {
    use vanillite_game::effect::instance::INFINITE;
    let known = effect_flag::AMBIENT | effect_flag::HIDE_PARTICLES | effect_flag::HIDE_ICON;
    if (duration <= 0 && duration != INFINITE)
        || !(0..=255).contains(&amplifier)
        || flags & !known != 0
    {
        return Err(status::INVALID_ARGUMENT);
    }
    let effect = mob_effect(effect)?;
    let entities = w.0.entities_mut();
    let id = any_entity(entities, entity)?;
    let kind = entities.store.get(id).ok_or(status::NOT_FOUND)?.kind();
    if entities.effects(id).is_none()
        || !vanillite_game::effect::can_be_affected(kind, effect)
        || vanillite_game::effect::refuses_all_effects(kind)
    {
        return Err(status::INVALID_ARGUMENT);
    }
    let instance = EffectInstance::with_flags(
        effect,
        duration,
        amplifier,
        flags & effect_flag::AMBIENT != 0,
        flags & effect_flag::HIDE_PARTICLES == 0,
        flags & effect_flag::HIDE_ICON == 0,
    );
    vanillite_game::effect::living::add_queued(entities, id, instance);
    Ok(())
}

/// `/effect clear`: one effect or all of them; removing what the entity does not have is no
/// error.
pub(super) fn remove_effect(
    w: &mut PluginWorld<'_>,
    entity: u128,
    effect: Option<&str>,
) -> Result<()> {
    let only = effect.map(mob_effect).transpose()?;
    let entities = w.0.entities_mut();
    let id = any_entity(entities, entity)?;
    let effects = entities.effects_mut(id).ok_or(status::INVALID_ARGUMENT)?;
    match only {
        Some(effect) => effects.remove(effect),
        None => effects.clear(),
    };
    Ok(())
}

/// An item stack from its NBT form; `INVALID_ARGUMENT` for an unknown item.
fn stack(item: &Compound) -> Result<ItemStack> {
    let stack = vanillite_game::inventory::stack_from_nbt(item);
    if stack.is_empty() {
        Err(status::INVALID_ARGUMENT)
    } else {
        Ok(stack)
    }
}

/// `/give`: the count may go up to a hundred stacks; what does not fit drops for the player.
pub(super) fn give_item(w: &mut PluginWorld<'_>, player: u128, item: &Compound) -> Result<()> {
    let prototype = stack(item)?.with_count(1);
    let count = match item.get("count") {
        None => 1,
        Some(tag) => tag
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or(status::INVALID_ARGUMENT)?,
    };
    let max = vanillite_game::item::max_stack_size(&prototype);
    if count < 1 || count > max.saturating_mul(100) {
        return Err(status::INVALID_ARGUMENT);
    }
    let level = w.0.level_mut();
    let id = player_id(&level.entities, player)?;
    items::give_to(level, id, &prototype, count, max);
    Ok(())
}

/// The slot of an entity named as `/item` names it (`SlotArgument`: one slot only).
fn entity_slot(w: &PluginWorld<'_>, id: EntityId, name: &str) -> Result<EntitySlot> {
    let source = server_source(w, Vec3::new(0.0, 0.0, 0.0))?;
    let limits = Limits::default();
    let mut reader = StringReader::new(name);
    let parsed = ArgumentType::ItemSlot.parse(
        &mut reader,
        ParseCtx {
            source: &source,
            limits: &limits,
        },
    );
    match parsed {
        Ok(ArgValue::Game(GameValue::Slot(index))) if !reader.can_read() => {
            items::entity_slot(w.0.entities(), id, index).ok_or(status::INVALID_ARGUMENT)
        }
        _ => Err(status::INVALID_ARGUMENT),
    }
}

pub(super) fn item(w: &PluginWorld<'_>, entity: u128, slot: &str) -> Result<Compound> {
    let id = any_entity(w.0.entities(), entity)?;
    let slot = entity_slot(w, id, slot)?;
    let stack = items::slot_get(w.0.entities(), id, slot);
    Ok(if stack.is_empty() {
        Compound::new()
    } else {
        vanillite_game::inventory::stack_to_nbt(&stack)
    })
}

/// `/item replace entity`: `INVALID_ARGUMENT` when the slot does not take the item (armour of
/// another kind).
pub(super) fn set_item(
    w: &mut PluginWorld<'_>,
    entity: u128,
    slot: &str,
    item: &Compound,
) -> Result<()> {
    let id = any_entity(w.0.entities(), entity)?;
    let slot = entity_slot(w, id, slot)?;
    let stack = if item.is_empty() {
        ItemStack::EMPTY
    } else {
        stack(item)?
    };
    let entities = w.0.entities_mut();
    if !items::slot_set(entities, id, slot, stack) {
        return Err(status::INVALID_ARGUMENT);
    }
    items::sync_inventory(entities, id);
    Ok(())
}

pub(super) fn block_entity_nbt(w: &impl ReadWorld, [x, y, z]: [i32; 3]) -> Result<Compound> {
    w.level()?
        .block_entity_nbt(BlockPos::new(x, y, z))
        .ok_or(status::NOT_FOUND)
}

/// `/data merge block`.
pub(super) fn merge_block_entity_nbt(
    w: &mut PluginWorld<'_>,
    [x, y, z]: [i32; 3],
    nbt: &Compound,
) -> Result<()> {
    let pos = BlockPos::new(x, y, z);
    let level = w.0.level_mut();
    let old = level.block_entity_nbt(pos).ok_or(status::NOT_FOUND)?;
    let mut merged = old.clone();
    crate::commands::merge_compound(&mut merged, nbt);
    if merged == old || level.load_block_entity_nbt(pos, &merged) {
        Ok(())
    } else {
        Err(status::INVALID_ARGUMENT)
    }
}

/// `/advancement (grant|revoke) <player> only <advancement> [<criterion>]`, with the rewards
/// of what it completes.
pub(super) fn set_advancement(
    w: &mut PluginWorld<'_>,
    player: u128,
    advancement: &str,
    criterion: Option<&str>,
    grant: bool,
) -> Result<()> {
    let set = w.1.systems.advancements();
    let index = set
        .index(&qualified(advancement))
        .ok_or(status::INVALID_ARGUMENT)?;
    let criterion = match criterion {
        Some(name) => Some(
            set.get(index)
                .and_then(|a| a.criterion(name))
                .ok_or(status::INVALID_ARGUMENT)?,
        ),
        None => None,
    };
    let action = if grant { Grant::Grant } else { Grant::Revoke };
    let mut env = env(w);
    let id = player_id(&env.level.entities, player)?;
    crate::commands::perform_advancement(env.level, id, action, &[index], criterion, true);
    crate::progress::grant_rewards(&mut env, id);
    Ok(())
}

pub(super) fn advancement_done(
    w: &PluginWorld<'_>,
    player: u128,
    advancement: &str,
) -> Result<bool> {
    let entities = w.0.entities();
    let p = entities
        .player(player_id(entities, player)?)
        .ok_or(status::NOT_FOUND)?;
    let index = p
        .advancements
        .advancements()
        .index(&qualified(advancement))
        .ok_or(status::INVALID_ARGUMENT)?;
    Ok(p.advancements.is_done(index))
}

/// The world's spawn, where players without a respawn point appear in it.
pub(crate) fn spawn(w: &PluginWorld<'_>) -> Location {
    let (pos, yaw) = w.0.players.level.spawn;
    Location {
        world: u32::from(w.0.id().0),
        pos: [pos.x, pos.y, pos.z],
        yaw,
        pitch: 0.0,
    }
}

/// Sets the world's spawn: an extra world's own, else the server's (`/setworldspawn`).
pub(crate) fn set_spawn(w: &mut PluginWorld<'_>, pos: [f64; 3], yaw: f32, pitch: f32) {
    let id = w.0.id();
    let block = BlockPos::new(
        pos[0].floor() as i32,
        pos[1].floor() as i32,
        pos[2].floor() as i32,
    );
    if w.1.dimensions.folder(id).is_some() {
        w.0.players.level.spawn = (
            Vec3::new(
                f64::from(block.x) + 0.5,
                f64::from(block.y),
                f64::from(block.z) + 0.5,
            ),
            yaw,
        );
        return;
    }
    let dimension = w.1.dimensions.name_or_overworld(id).to_owned();
    crate::commands::world_cmd::set_respawn(w.1, &dimension, block, yaw, pitch);
}
