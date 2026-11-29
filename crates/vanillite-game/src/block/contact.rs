//! Entity–block contact that changes the world: `stepOn` of the blocks entities stand on and
//! `FarmlandBlock.fallOn` trampling.

use vanillite_base::{Aabb, BlockPos, Vec3};
use vanillite_data::block::{BlockId, ids};
use vanillite_world::entity::EntityId;
use vanillite_worldgen::behaviour::StateExt;

use crate::level::Level;
use crate::level::game_event::{GameEventContext, events};

/// Whether `stepOn` of the block changes the world (the mob tick queues a
/// [`crate::mob::WorldAction::StepOn`] for it): sculk sensors and shriekers, redstone ore.
pub fn has_step_on(block: BlockId) -> bool {
    super::sculk::has_step_on(block) || is_redstone_ore(block)
}

fn is_redstone_ore(block: BlockId) -> bool {
    block == ids::REDSTONE_ORE || block == ids::DEEPSLATE_REDSTONE_ORE
}

/// `LilyPadBlock.entityInside`: a boat breaks the pad.
pub(super) fn lily_pad_entity_inside(
    level: &mut Level,
    _state: vanillite_data::block::BlockState,
    pos: BlockPos,
    entity: EntityId,
) {
    if level.entities.boat(entity).is_some() {
        level.destroy_block(pos, true, Some(entity));
    }
}

/// `Block.stepOn` of the block at `pos` for an entity standing on it (`applyEffectsFromBlocks`;
/// the entity is not stepping carefully).
pub fn step_on(level: &mut Level, pos: BlockPos, entity: EntityId) {
    let state = level.block(pos);
    if is_redstone_ore(state.block()) {
        // `RedStoneOreBlock.stepOn`.
        super::weather::redstone_ore_interact(level, state, pos);
    } else {
        super::sculk::step_on_block(level, pos, entity);
    }
}

/// `SlimeBlock.stepOn`: an entity resting on slime (vertical speed below 0.1) slows down
/// horizontally.
pub fn slime_step_on(v: Vec3) -> Vec3 {
    let abs_y = v.y.abs();
    if abs_y < 0.1 {
        let scale = 0.4 + abs_y * 0.2;
        v.multiply(scale, 1.0, scale)
    } else {
        v
    }
}

/// `applyEffectsFromBlocks`' `stepOn` for a non-living entity standing on `on` (XP orbs,
/// primed TNT): slime slows it, sensors, shriekers and redstone ore react.
pub fn non_living_step_on(level: &mut Level, on: BlockPos, entity: EntityId) {
    let block = level.block(on).block();
    if block == ids::SLIME_BLOCK {
        let v = level.entities.store.get(entity).map(|e| e.velocity());
        if let Some(v) = v
            && let Some(mut e) = level.entities.store.get_mut(entity)
        {
            e.set_velocity(slime_step_on(v));
        }
    } else if has_step_on(block) {
        step_on(level, on, entity);
    }
}

/// `HoneyBlock.isSlidingDown` and `doSlideMovement` of an entity at `pos` (box `width`) next to
/// the honey block at `block`: a falling entity at the block's side slides down slowly.
/// Returns whether it slid (the caller resets the fall distance, `maybeDoSlideEffects`).
pub fn honey_slide(block: BlockPos, pos: Vec3, on_ground: bool, width: f32, v: &mut Vec3) -> bool {
    let old_dy = |dy: f64| dy / f64::from(0.98_f32) + 0.08;
    let new_dy = |dy: f64| (dy - 0.08) * f64::from(0.98_f32);
    if on_ground || pos.y > f64::from(block.y) + 0.9375 - 1.0e-7 || old_dy(v.y) >= -0.08 {
        return false;
    }
    let dx = (f64::from(block.x) + 0.5 - pos.x).abs();
    let dz = (f64::from(block.z) + 0.5 - pos.z).abs();
    let overlap = 0.4375 + f64::from(width / 2.0);
    if !(dx + 1.0e-7 > overlap || dz + 1.0e-7 > overlap) {
        return false;
    }
    let old = old_dy(v.y);
    *v = if old < -0.13 {
        let factor = -0.05 / old;
        Vec3::new(v.x * factor, new_dy(-0.05), v.z * factor)
    } else {
        Vec3::new(v.x, new_dy(-0.05), v.z)
    };
    true
}

/// `HoneyBlock.maybeDoSlideEffects` of a minecart, primed TNT or boat (living entities and
/// players have their own): the slide sound and the slide particles (entity event 53), each
/// at a chance of 1 in 5 from the level random.
pub fn honey_slide_effects(level: &mut Level, entity: EntityId) {
    use vanillite_base::random::RandomSource;
    let Some(p) = level.entities.store.get(entity).map(|e| e.pos()) else {
        return;
    };
    if level.random().next_int_bounded(5) == 0 {
        level.play_sound(
            None,
            p.x,
            p.y,
            p.z,
            super::sound_id("block.honey_block.slide"),
            crate::level::SOUND_NEUTRAL,
            1.0,
            1.0,
        );
    }
    if level.random().next_int_bounded(5) == 0 {
        level.broadcast_entity_event(entity, 53);
    }
}

/// The honey slide sound at a vehicle simulated with an [`Env`] (`sound`) and an entity
/// event (`HoneyBlock.fallOn`: both with event 54; `maybeDoSlideEffects`: either, the
/// particles are event 53).
///
/// [`Env`]: crate::survival::player::Env
pub fn honey_effect(
    ents: &crate::entities::Entities,
    env: &mut crate::survival::player::Env<'_>,
    entity: EntityId,
    pos: Vec3,
    sound: bool,
    event: Option<i8>,
) {
    if sound {
        crate::survival::play_sound(
            env.out,
            None,
            pos,
            "minecraft:block.honey_block.slide",
            vanillite_protocol::packets::play::clientbound::SoundSource::Neutral,
            1.0,
            1.0,
            crate::survival::sound_seed(),
        );
    }
    let Some(event) = event else {
        return;
    };
    let Some(network_id) = ents.store.get(entity).map(|e| e.network_id().0) else {
        return;
    };
    env.out.push(crate::survival::Effect::Tracking {
        entity,
        with_self: false,
        packet: vanillite_protocol::SharedPacket::of(
            &vanillite_protocol::packets::play::clientbound::EntityEvent {
                entity_id: network_id,
                event,
            },
        ),
    });
}

/// `HoneyBlock.entityInside` of a vehicle simulated with an [`Env`] (minecart, boat) at the
/// honey block `block`: the slide, then `maybeDoSlideEffects` from the level random. Returns
/// whether it slid (the caller resets its fall distance).
///
/// [`Env`]: crate::survival::player::Env
pub fn vehicle_honey_inside(
    ents: &mut crate::entities::Entities,
    env: &mut crate::survival::player::Env<'_>,
    entity: EntityId,
    block: BlockPos,
) -> bool {
    use vanillite_base::random::RandomSource;
    use vanillite_world::entity::EntityFlags;
    let Some(e) = ents.store.get(entity) else {
        return false;
    };
    let (p, ground, width) = (
        e.pos(),
        e.flags().contains(EntityFlags::ON_GROUND),
        e.dims().width,
    );
    let mut v = e.velocity();
    if !honey_slide(block, p, ground, width, &mut v) {
        return false;
    }
    if let Some(mut e) = ents.store.get_mut(entity) {
        e.set_velocity(v);
    }
    if env.random.next_int_bounded(5) == 0 {
        honey_effect(ents, env, entity, p, true, None);
    }
    if env.random.next_int_bounded(5) == 0 {
        honey_effect(ents, env, entity, p, false, Some(53));
    }
    true
}

/// `HoneyBlock.fallOn` of a non-living entity: the slide sound at the entity (its sound
/// `source`) and the entity event 54; no fall damage.
pub fn honey_fall_on(level: &mut Level, entity: EntityId, source: u8) {
    let Some(p) = level.entities.store.get(entity).map(|e| e.pos()) else {
        return;
    };
    level.play_sound(
        None,
        p.x,
        p.y,
        p.z,
        super::sound_id("block.honey_block.slide"),
        source,
        1.0,
        1.0,
    );
    level.broadcast_entity_event(entity, 54);
}

/// `Entity.checkFallDamage` of a non-living entity that lands at `at` after a fall on the
/// block at `on`: `FarmlandBlock.fallOn` draws its trample chance before it tests for a living
/// entity (the other blocks' `fallOn` draw nothing for it; honey plays its slide), then
/// `HIT_GROUND`.
pub fn non_living_land(level: &mut Level, entity: EntityId, at: Vec3, on: BlockPos, source: u8) {
    let on_state = level.block(on);
    if on_state.block() == ids::FARMLAND {
        let _ = vanillite_base::random::RandomSource::next_float(level.random());
    } else if on_state.block() == ids::HONEY_BLOCK {
        honey_fall_on(level, entity, source);
    }
    level.game_event(
        events().hit_ground,
        at,
        GameEventContext::with_state(Some(entity), on_state),
    );
}

/// `FarmlandBlock.fallOn`'s trample test after the chance roll: living entities whose box is
/// larger than 0.512 cubic blocks (`getBbWidth² * getBbHeight`).
pub fn can_trample(width: f32, height: f32) -> bool {
    width * width * height > 0.512
}

/// Bukkit's `PlayerInteractEvent` `PHYSICAL`: whether a plugin cancelled the step of
/// `entity` on the block at `pos` (pressure plates, tripwire, farmland). Only players fire it.
pub fn physical_cancelled(level: &Level, pos: BlockPos, entity: EntityId) -> bool {
    let Some(hooks) = level.hooks_for(vanillite_abi::event::PLAYER_INTERACT) else {
        return false;
    };
    if level.entities.player(entity).is_none() {
        return false;
    }
    let Some(uuid) = level.entities.store.get(entity).map(|e| e.uuid()) else {
        return false;
    };
    let up = vanillite_base::Direction::ALL
        .iter()
        .position(|&d| d == vanillite_base::Direction::Up)
        .and_then(|i| u32::try_from(i).ok())
        .unwrap_or(1);
    !hooks.player_interact(
        crate::hooks::HookWorld::of(level),
        uuid,
        vanillite_abi::interact::PHYSICAL,
        vanillite_abi::hand::MAIN,
        "",
        Some((pos, up, level.block(pos))),
    )
}

/// `FarmlandBlock.turnToBaseBlock(source, state, level, pos)`: dirt, entities on it pushed up
/// by the 1/16 block the farmland lacked, and a `block_change` game event. A player's trample
/// fires [`physical_cancelled`] first.
pub fn trample_farmland(level: &mut Level, pos: BlockPos, source: Option<EntityId>) {
    if !level.block(pos).is(ids::FARMLAND) {
        return;
    }
    if source.is_some_and(|s| physical_cancelled(level, pos, s)) {
        return;
    }
    let dirt = ids::DIRT.default_state();
    push_entities_up(level, pos, 15.0 / 16.0);
    level.set_block_and_update(pos, dirt);
    level.game_event_block(
        events().block_change,
        pos,
        GameEventContext {
            source,
            affected: Some(dirt),
            owner: None,
        },
    );
}

/// `Block.pushEntitiesUp` from a block whose top was at `top` (fraction of the block) to a full
/// block: entities in the gap move up onto the new top. Players are left to their client.
pub fn push_entities_up(level: &mut Level, pos: BlockPos, top: f64) {
    push_entities_up_between(level, pos, top, 1.0);
}

/// `Block.pushEntitiesUp(state, newState, level, pos)` for blocks whose collision shapes are
/// full-width slabs: entities in the gap between the old and the new top move up onto it.
pub fn push_entities_up_states(
    level: &mut Level,
    pos: BlockPos,
    old: vanillite_data::block::BlockState,
    new: vanillite_data::block::BlockState,
) {
    let top = |s: vanillite_data::block::BlockState| {
        s.collision_shape().iter().fold(0.0_f64, |m, b| m.max(b[4]))
    };
    let (from, to) = (top(old), top(new));
    if to > from {
        push_entities_up_between(level, pos, from, to);
    }
}

/// [`push_entities_up`] for the gap between `bottom` and `top` (fractions of the block).
fn push_entities_up_between(level: &mut Level, pos: BlockPos, bottom: f64, top: f64) {
    let (x, y, z) = (f64::from(pos.x), f64::from(pos.y), f64::from(pos.z));
    push_entities_up_from(
        level,
        Aabb::new(x, y + bottom, z, x + 1.0, y + top, z + 1.0),
    );
}

/// `Block.pushEntitiesUp` for the box `gap` the new state adds: the entities in it move up
/// onto its top (`teleportRelative`; a player's client follows a fully relative teleport).
pub fn push_entities_up_from(level: &mut Level, gap: Aabb) {
    let mut found = Vec::new();
    level
        .entities
        .store
        .for_each_in(&gap, false, |id| found.push(id));
    for id in found {
        let Some(mut e) = level.entities.store.get_mut(id) else {
            continue;
        };
        // `Shapes.collide(Y, box.move(0, 1, 0), [gap], -1)`: back down onto the new top.
        let min_y = e.as_ref().aabb().min_y + 1.0;
        let offset = if min_y >= gap.max_y - 1.0e-7 {
            (gap.max_y - min_y).max(-1.0)
        } else {
            -1.0
        };
        if e.as_ref().kind() == vanillite_data::entity::ids::PLAYER {
            drop(e);
            // `ServerPlayer.teleportRelative`: `connection.teleport(..., Relative.ALL)`; later
            // when the player's data is out of the level (its packets are being handled).
            if level.entities.player(id).is_some() {
                teleport_up(level, id, 1.0 + offset);
            } else if level.pushed_up_players.len() < 256 {
                level.pushed_up_players.push((id, 1.0 + offset));
            }
            continue;
        }
        let p = e.as_ref().pos();
        e.set_pos(vanillite_base::Vec3::new(p.x, p.y + 1.0 + offset, p.z));
    }
}

/// `ServerPlayer.teleportRelative(0, dy, 0)`.
fn teleport_up(level: &mut Level, id: vanillite_world::entity::EntityId, dy: f64) {
    crate::player::movement::teleport_within_world(
        &mut level.entities,
        id,
        vanillite_base::Vec3::new(0.0, dy, 0.0),
        0.0,
        0.0,
        0x1ff,
    );
}

/// The players [`push_entities_up_from`] moved while their data was out of the level, once it
/// is back.
pub fn push_up_deferred(level: &mut Level) {
    if level.pushed_up_players.is_empty() {
        return;
    }
    for (id, dy) in std::mem::take(&mut level.pushed_up_players) {
        teleport_up(level, id, dy);
    }
}
