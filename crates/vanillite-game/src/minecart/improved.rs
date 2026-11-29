//! `NewMinecartBehavior`: how minecarts move in worlds with the `minecart_improvements`
//! experiment. A minecart follows its track in steps within one tick (up to the
//! `max_minecart_speed` rule), records each step for the clients (`lerpSteps`, sent as
//! `move_minecart_along_track`) and lets the blocks it passed react after each step.

use vanillite_base::math::{floor, wrap_degrees_f};
use vanillite_base::{BlockPos, Vec3};
use vanillite_data::block::{BlockState, ids as block_ids};
use vanillite_world::entity::{EntityFlags, EntityId, Rotation};
use vanillite_worldgen::behaviour::StateExt;

use super::LerpStep;
use super::movement::{
    BlockPosExt, Cart, apply_effects_along, cart_max_speed, come_off_track, entity_push, exits,
    gravity, move_intent, natural_slowdown, pushable,
};
use crate::block::is_rail;
use crate::block::rail::RailShape;
use crate::entities::Entities;
use crate::level::Level;
use crate::level::signal::powered;
use crate::mob::MobContext;
use crate::survival::inside::Movement;
use crate::survival::player::Env;
use crate::survival::rules::Rule;

/// `1.0E-5F` widened, the threshold Vanilla compares lengths with.
fn epsilon() -> f64 {
    f64::from(1.0e-5_f32)
}

/// `Vec3.horizontal`.
fn horizontal(v: Vec3) -> Vec3 {
    Vec3::new(v.x, 0.0, v.z)
}

/// `Vec3.horizontalDistanceSqr`.
fn horizontal_sqr(v: Vec3) -> f64 {
    v.x * v.x + v.z * v.z
}

/// `Vec3.horizontalDistance`.
fn horizontal_distance(v: Vec3) -> f64 {
    horizontal_sqr(v).sqrt()
}

/// `Vec3.distanceTo`.
fn distance(a: Vec3, b: Vec3) -> f64 {
    a.distance_to_sqr(b).sqrt()
}

/// `Vec3.atBottomCenterOf`.
fn bottom_center(pos: BlockPos) -> Vec3 {
    Vec3::new(
        f64::from(pos.x) + 0.5,
        f64::from(pos.y),
        f64::from(pos.z) + 0.5,
    )
}

/// `new Vec3(Vec3i)`.
fn vec_of(v: [i32; 3]) -> Vec3 {
    Vec3::new(f64::from(v[0]), f64::from(v[1]), f64::from(v[2]))
}

/// `(float)(Math.atan2(y, x) * 180.0 / Math.PI)`.
#[allow(clippy::cast_possible_truncation)]
fn degrees(y: f64, x: f64) -> f32 {
    (y.atan2(x) * 180.0 / std::f64::consts::PI) as f32
}

/// `NewMinecartBehavior.getMaxSpeed`: the `max_minecart_speed` rule in blocks per second.
pub(super) fn max_speed(c: &Cart<'_, '_>) -> f64 {
    let water = if c.data().in_water { 0.5 } else { 1.0 };
    f64::from(c.env.rules.get(Rule::MAX_MINECART_SPEED)) * water / 20.0
}

/// `getCurrentBlockPosOrRailBelow` with the experiment: a rail just below the minecart's
/// position counts.
pub(super) fn rail_pos(level: &Level, pos: Vec3) -> BlockPos {
    let (x, mut y, z) = (floor(pos.x), floor(pos.y), floor(pos.z));
    let below = pos.y - 0.1 - epsilon();
    if is_rail(level.block(BlockPos::new(x, floor(below), z)).block()) {
        y = floor(below);
    }
    BlockPos::new(x, y, z)
}

/// `MinecartCollisionContext`: the positions without collision for a minecart at `pos`, the
/// block under its rail and the block a slope climbs onto.
pub(super) fn collision_ignored(level: &Level, pos: Vec3) -> [Option<BlockPos>; 2] {
    let rail = rail_pos(level, pos);
    let state = level.block(rail);
    if !is_rail(state.block()) {
        return [None, None];
    }
    let slope = match RailShape::of(state) {
        RailShape::AscendingEast => Some(rail.east()),
        RailShape::AscendingWest => Some(rail.west()),
        RailShape::AscendingNorth => Some(rail.north()),
        RailShape::AscendingSouth => Some(rail.south()),
        _ => None,
    };
    [Some(BlockPos::new(rail.x, rail.y - 1, rail.z)), slope]
}

/// Keeps the tracker's step flags in line with the minecart's steps.
pub(super) fn sync_step_flags(ents: &mut Entities, id: EntityId) {
    let pending = ents.minecart(id).is_some_and(|m| !m.lerp_steps.is_empty());
    if let Some(mut e) = ents.store.get_mut(id) {
        e.set_flags(EntityFlags::MINECART_STEPS, true);
        e.set_flags(EntityFlags::PENDING_STEPS, pending);
    }
}

/// `NewMinecartBehavior.tick` on the server.
pub(super) fn tick(
    level: &Level,
    ents: &mut Entities,
    env: &mut Env<'_>,
    cx: &mut MobContext,
    id: EntityId,
) {
    let Some(e) = ents.store.get(id) else {
        return;
    };
    let no_gravity = e.flags().contains(EntityFlags::NO_GRAVITY);
    let mut c = Cart {
        level,
        ents,
        env,
        cx,
        id,
    };
    let rail = rail_pos(level, c.pos());
    if c.data().first_tick {
        c.data_mut().on_rails = is_rail(level.block(rail).block());
        adjust_to_rails(level, c.ents, id, rail, true);
    }
    // `applyGravity`.
    let g = gravity(no_gravity, c.data());
    if g != 0.0 {
        let v = c.velocity();
        c.set_velocity(v + Vec3::new(0.0, -g, 0.0));
    }
    move_along_track(&mut c);
    sync_step_flags(c.ents, id);
}

fn pos_of(ents: &Entities, id: EntityId) -> Vec3 {
    ents.store.get(id).map_or(Vec3::ZERO, |e| e.pos())
}

fn set_pos_of(ents: &mut Entities, id: EntityId, pos: Vec3) {
    if let Some(mut e) = ents.store.get_mut(id) {
        e.set_pos(pos);
    }
}

fn flipped(ents: &Entities, id: EntityId) -> bool {
    ents.minecart(id).is_some_and(|m| m.flipped)
}

/// `adjustToRails`: snaps the minecart onto the rail at `target` and turns it along it.
pub(super) fn adjust_to_rails(
    level: &Level,
    ents: &mut Entities,
    id: EntityId,
    target: BlockPos,
    instant: bool,
) {
    let state = level.block(target);
    if !is_rail(state.block()) {
        return;
    }
    let shape = RailShape::of(state);
    let (e0, e1) = exits(shape);
    let exit0 = vec_of(e0) * 0.5;
    let exit1 = vec_of(e1) * 0.5;
    let mut out_dir = horizontal(exit0);
    let mut in_dir = horizontal(exit1);
    let dm = ents.store.get(id).map_or(Vec3::ZERO, |e| e.velocity());
    if (dm.length() > epsilon() && dm.dot(out_dir) < dm.dot(in_dir)) || is_descending(in_dir, shape)
    {
        std::mem::swap(&mut out_dir, &mut in_dir);
    }
    let turn = if flipped(ents, id) { 180.0 } else { 0.0 };
    let mut y_rot = 180.0 - degrees(out_dir.z, out_dir.x) + turn;
    let previous = pos_of(ents, id);
    let in_corner = exit0.x != exit1.x && exit0.z != exit1.z;
    let target_pos = if in_corner {
        let from0to1 = exit1 - exit0;
        let from0to_pos = previous - bottom_center(target) - exit0;
        let travel = from0to1 * (from0to1.dot(from0to_pos) / from0to1.dot(from0to1));
        y_rot = 180.0 - degrees(travel.z, travel.x) + turn;
        bottom_center(target) + exit0 + travel
    } else {
        let d = exit0 - exit1;
        let (z_snap, x_snap) = (d.x != 0.0, d.z != 0.0);
        Vec3::new(
            if x_snap {
                f64::from(target.x) + 0.5
            } else {
                previous.x
            },
            f64::from(target.y),
            if z_snap {
                f64::from(target.z) + 0.5
            } else {
                previous.z
            },
        )
    };
    set_pos_of(ents, id, previous + (target_pos - previous));
    let mut x_rot = 0.0;
    let p = pos_of(ents, id);
    if exit0.y != exit1.y {
        let from_in = distance(bottom_center(target) + in_dir, p);
        set_pos_of(ents, id, p + Vec3::new(0.0, from_in + 0.1, 0.0));
        x_rot = if flipped(ents, id) { 45.0 } else { -45.0 };
    } else {
        set_pos_of(ents, id, p + Vec3::new(0.0, 0.1, 0.0));
    }
    set_rotation(ents, id, y_rot, x_rot);
    let adjusted = distance(previous, pos_of(ents, id));
    if adjusted > 0.0 {
        #[allow(clippy::cast_possible_truncation)]
        let weight = if instant { 0.0 } else { adjusted as f32 };
        push_step(ents, id, weight);
    }
}

/// `createMinecart` with the experiment: a new minecart snaps onto its rail.
pub(super) fn place(level: &Level, ents: &mut Entities, id: EntityId) {
    let rail = rail_pos(level, pos_of(ents, id));
    adjust_to_rails(level, ents, id, rail, true);
    sync_step_flags(ents, id);
}

/// Records a step at the minecart's position, movement and rotation.
fn push_step(ents: &mut Entities, id: EntityId, weight: f32) {
    let Some(e) = ents.store.get(id) else {
        return;
    };
    let (pos, movement, rot) = (e.pos(), e.velocity(), e.rot());
    if let Some(m) = ents.minecart_mut(id) {
        m.lerp_steps.push(LerpStep {
            pos,
            movement,
            y_rot: rot.y_rot,
            x_rot: rot.x_rot,
            weight,
        });
    }
}

fn rotation(ents: &Entities, id: EntityId) -> Rotation {
    ents.store.get(id).map_or(Rotation::default(), |e| e.rot())
}

fn set_rot(ents: &mut Entities, id: EntityId, y_rot: f32, x_rot: f32) {
    if let Some(mut e) = ents.store.get_mut(id) {
        let r = e.as_ref().rot();
        e.set_rot(Rotation {
            y_rot,
            x_rot,
            y_head_rot: r.y_head_rot,
        });
    }
}

/// `NewMinecartBehavior.setRotation`: a turn by about 180° flips the minecart instead.
fn set_rotation(ents: &mut Entities, id: EntityId, mut y_rot: f32, mut x_rot: f32) {
    let diff = f64::from((y_rot - rotation(ents, id).y_rot).abs());
    if (175.0..=185.0).contains(&diff) {
        if let Some(m) = ents.minecart_mut(id) {
            m.flipped = !m.flipped;
        }
        y_rot -= 180.0;
        x_rot *= -1.0;
    }
    let x_rot = x_rot.clamp(-45.0, 45.0);
    set_rot(ents, id, y_rot % 360.0, x_rot % 360.0);
}

/// `TrackIteration`.
struct TrackIteration {
    movement_left: f64,
    first: bool,
    gained_slope_speed: bool,
    halted: bool,
    boosted: bool,
}

impl TrackIteration {
    fn should_iterate(&self) -> bool {
        self.first || self.movement_left > epsilon()
    }
}

/// `NewMinecartBehavior.moveAlongTrack`.
fn move_along_track(c: &mut Cart<'_, '_>) {
    let mut path: Vec<Movement> = Vec::new();
    let mut it = TrackIteration {
        movement_left: 0.0,
        first: true,
        gained_slope_speed: false,
        halted: false,
        boosted: false,
    };
    while it.should_iterate() && c.exists() {
        let initial = c.velocity();
        let rail = rail_pos(c.level, c.pos());
        let state = c.level.block(rail);
        let on_rails = is_rail(state.block());
        if c.data().on_rails != on_rails {
            c.data_mut().on_rails = on_rails;
            adjust_to_rails(c.level, c.ents, c.id, rail, false);
        }
        if on_rails {
            c.data_mut().fall_distance = 0.0;
            // `setOldPosAndRot`.
            if let Some(mut e) = c.ents.store.get_mut(c.id) {
                e.set_old_pos();
            }
            if state.is(block_ids::ACTIVATOR_RAIL) {
                super::activate(c.ents, c.env, c.cx, c.id, powered(state));
            }
            let shape = RailShape::of(state);
            let speed = track_speed(c, horizontal(initial), &mut it, rail, state, shape);
            if it.first {
                it.movement_left = horizontal_distance(speed);
            } else {
                it.movement_left += horizontal_distance(speed) - horizontal_distance(initial);
            }
            c.set_velocity(speed);
            it.movement_left = step_along_track(c, &mut path, rail, shape, it.movement_left);
            // `MinecartHopper.makeStepAlongTrack`: `tryConsumeItems` after each step.
            if c.ents.minecart(c.id).is_some_and(|m| {
                m.kind == super::MinecartKind::Hopper && m.enabled && !m.consumed_item
            }) && c.ents.store.contains(c.id)
                && !c.cx.discarded.contains(&c.id)
            {
                let pos = c.pos();
                c.cx.actions
                    .push(crate::mob::WorldAction::HopperMinecart(c.id, pos));
            }
        } else {
            come_off_track(c, Some(&mut path));
            it.movement_left = 0.0;
        }
        if !c.ents.store.contains(c.id) {
            return;
        }
        let step_pos = c.pos();
        let old = c.ents.store.get(c.id).map_or(step_pos, |e| e.old_pos());
        let step_delta = step_pos - old;
        let step_length = step_delta.length();
        if step_length > epsilon() {
            let on_ground = c
                .ents
                .store
                .get(c.id)
                .is_some_and(|e| e.flags().contains(EntityFlags::ON_GROUND));
            let on_rails = c.data().on_rails;
            if horizontal_sqr(step_delta) > epsilon() {
                let flipped = c.data().flipped;
                let mut y_rot = 180.0 - degrees(step_delta.z, step_delta.x);
                let mut x_rot = if on_ground && !on_rails {
                    0.0
                } else {
                    90.0 - degrees(horizontal_distance(step_delta), step_delta.y)
                };
                if flipped {
                    y_rot += 180.0;
                    x_rot *= -1.0;
                }
                set_rotation(c.ents, c.id, y_rot, x_rot);
            } else if !on_rails {
                let r = rotation(c.ents, c.id);
                // `Mth.rotLerp(0.2F, xRot, 0)`.
                let x_rot = if on_ground {
                    0.0
                } else {
                    r.x_rot + 0.2 * wrap_degrees_f(0.0 - r.x_rot)
                };
                set_rot(c.ents, c.id, r.y_rot, x_rot);
            }
            #[allow(clippy::cast_possible_truncation)]
            let weight = step_length.min(max_speed(c)) as f32;
            push_step(c.ents, c.id, weight);
        } else if horizontal_sqr(initial) > 0.0 {
            push_step(c.ents, c.id, 1.0);
        }
        if step_length > epsilon() || it.first {
            apply_effects(c, &mut path);
            apply_effects(c, &mut path);
        }
        it.first = false;
    }
}

/// `Entity.applyEffectsFromBlocks()`: the moves recorded since the last call, finished at the
/// minecart's position (or the way since its old position).
fn apply_effects(c: &mut Cart<'_, '_>, path: &mut Vec<Movement>) {
    let Some(e) = c.ents.store.get(c.id) else {
        return;
    };
    let (old, pos) = (e.old_pos(), e.pos());
    let mut moves = std::mem::take(path);
    crate::survival::inside::finish(&mut moves, old, pos);
    apply_effects_along(c, &moves);
    moves.clear();
    *path = moves;
}

/// `calculateTrackSpeed`.
fn track_speed(
    c: &mut Cart<'_, '_>,
    movement: Vec3,
    it: &mut TrackIteration,
    pos: BlockPos,
    state: BlockState,
    shape: RailShape,
) -> Vec3 {
    let mut v = movement;
    if !it.gained_slope_speed {
        let sloped = slope_speed(c, v, shape);
        if horizontal_sqr(sloped) != horizontal_sqr(v) {
            it.gained_slope_speed = true;
            v = sloped;
        }
    }
    if it.first {
        let input = player_input_speed(c, v);
        if horizontal_sqr(input) != horizontal_sqr(v) {
            it.halted = true;
            v = input;
        }
    }
    if !it.halted {
        let halted = halt_speed(v, state);
        if horizontal_sqr(halted) != horizontal_sqr(v) {
            it.halted = true;
            v = halted;
        }
    }
    if it.first {
        v = natural_slowdown(c, v);
        if v.length_sqr() > 0.0 {
            let speed = v.length().min(cart_max_speed(c));
            v = v.normalize() * speed;
        }
    }
    if !it.boosted {
        let boosted = boost_speed(c, v, pos, state);
        if horizontal_sqr(boosted) != horizontal_sqr(v) {
            it.boosted = true;
            v = boosted;
        }
    }
    v
}

/// `calculateSlopeSpeed`.
fn slope_speed(c: &Cart<'_, '_>, v: Vec3, shape: RailShape) -> Vec3 {
    let mut slide = 0.007_812_5_f64.max(horizontal_distance(v) * 0.02);
    if c.data().in_water {
        slide *= 0.2;
    }
    match shape {
        RailShape::AscendingEast => v + Vec3::new(-slide, 0.0, 0.0),
        RailShape::AscendingWest => v + Vec3::new(slide, 0.0, 0.0),
        RailShape::AscendingNorth => v + Vec3::new(0.0, 0.0, slide),
        RailShape::AscendingSouth => v + Vec3::new(0.0, 0.0, -slide),
        _ => v,
    }
}

/// `calculatePlayerInputSpeed`: a player riding a slow minecart starts it with its keys.
fn player_input_speed(c: &Cart<'_, '_>, v: Vec3) -> Vec3 {
    let Some(rider) = c.ents.riding.passengers_of(c.id).first().copied() else {
        return v;
    };
    if c.ents.player(rider).is_none() {
        return v;
    }
    let intent = move_intent(c.ents, rider);
    if intent.length_sqr() > 0.0 {
        let rider_movement = intent.normalize();
        if rider_movement.length_sqr() > 0.0 && horizontal_sqr(v) < 0.01 {
            return v + horizontal(rider_movement).normalize() * 0.001;
        }
    }
    v
}

/// `calculateHaltTrackSpeed`: an unpowered powered rail brakes.
fn halt_speed(v: Vec3, state: BlockState) -> Vec3 {
    if state.is(block_ids::POWERED_RAIL) && !powered(state) {
        if v.length() < 0.03 {
            Vec3::ZERO
        } else {
            v * 0.5
        }
    } else {
        v
    }
}

/// `calculateBoostTrackSpeed`: a powered rail speeds up, or starts away from a solid block.
fn boost_speed(c: &Cart<'_, '_>, v: Vec3, pos: BlockPos, state: BlockState) -> Vec3 {
    if !state.is(block_ids::POWERED_RAIL) || !powered(state) {
        return v;
    }
    if v.length() > 0.01 {
        return v.normalize() * (v.length() + 0.06);
    }
    let dir = redstone_direction(c, pos);
    if dir.length_sqr() <= 0.0 {
        v
    } else {
        dir * (v.length() + 0.2)
    }
}

/// `AbstractMinecart.getRedstoneDirection`: away from the solid block beside a straight
/// powered rail.
fn redstone_direction(c: &Cart<'_, '_>, pos: BlockPos) -> Vec3 {
    let state = c.level.block(pos);
    if !state.is(block_ids::POWERED_RAIL) || !powered(state) {
        return Vec3::ZERO;
    }
    match RailShape::of(state) {
        RailShape::EastWest => {
            if c.conductor(pos.west()) {
                return Vec3::new(1.0, 0.0, 0.0);
            }
            if c.conductor(pos.east()) {
                return Vec3::new(-1.0, 0.0, 0.0);
            }
        }
        RailShape::NorthSouth => {
            if c.conductor(pos.north()) {
                return Vec3::new(0.0, 0.0, 1.0);
            }
            if c.conductor(pos.south()) {
                return Vec3::new(0.0, 0.0, -1.0);
            }
        }
        _ => {}
    }
    Vec3::ZERO
}

/// `NewMinecartBehavior.stepAlongTrack`: moves towards the rail's exit; returns the movement
/// left for the next rail.
fn step_along_track(
    c: &mut Cart<'_, '_>,
    path: &mut Vec<Movement>,
    pos: BlockPos,
    shape: RailShape,
    mut movement_left: f64,
) -> f64 {
    if movement_left < epsilon() {
        return 0.0;
    }
    let old = c.pos();
    let (e0, e1) = exits(shape);
    let mut movement = horizontal(c.velocity());
    if movement.length() < epsilon() {
        c.set_velocity(Vec3::ZERO);
        return 0.0;
    }
    let in_hill = e0[1] != e1[1];
    let in_dir = horizontal(vec_of(e1) * 0.5);
    let mut out_dir = horizontal(vec_of(e0) * 0.5);
    if movement.dot(out_dir) < movement.dot(in_dir) {
        out_dir = in_dir;
    }
    let mut out_pos =
        bottom_center(pos) + out_dir + Vec3::new(0.0, 0.1, 0.0) + out_dir.normalize() * epsilon();
    if in_hill && !is_descending(movement, shape) {
        out_pos = out_pos + Vec3::new(0.0, 1.0, 0.0);
    }
    let towards = (out_pos - c.pos()).normalize();
    movement = towards * (movement.length() / horizontal_distance(towards));
    let factor = if in_hill {
        f64::from(std::f32::consts::SQRT_2)
    } else {
        1.0
    };
    let mut new_pos = old + movement.normalize() * (movement_left * factor);
    if old.distance_to_sqr(out_pos) <= old.distance_to_sqr(new_pos) {
        movement_left = horizontal_distance(out_pos - new_pos);
        new_pos = out_pos;
    } else {
        movement_left = 0.0;
    }
    move_cart(c, new_pos - old, path);
    if !c.ents.store.contains(c.id) {
        return 0.0;
    }
    let new_state = c
        .level
        .block(BlockPos::containing(new_pos.x, new_pos.y, new_pos.z));
    if in_hill {
        if is_rail(new_state.block()) && rest_at_v_shape(c, shape, RailShape::of(new_state)) {
            return 0.0;
        }
        let p = c.pos();
        let from_out = distance(horizontal(out_pos), horizontal(p));
        let project_y = out_pos.y
            + if is_descending(movement, shape) {
                from_out
            } else {
                -from_out
            };
        if p.y < project_y {
            c.set_pos(Vec3::new(p.x, project_y, p.z));
        }
    }
    if distance(c.pos(), old) < epsilon() && distance(new_pos, old) > epsilon() {
        c.set_velocity(Vec3::ZERO);
        return 0.0;
    }
    c.set_velocity(movement);
    movement_left
}

/// `restAtVShape`: a slow minecart stops in the dip between two slopes.
fn rest_at_v_shape(c: &mut Cart<'_, '_>, current: RailShape, new: RailShape) -> bool {
    let v = c.velocity();
    if v.length_sqr() < 0.005
        && new.is_slope()
        && is_descending(v, current)
        && !is_descending(v, new)
    {
        c.set_velocity(Vec3::ZERO);
        true
    } else {
        false
    }
}

/// `isDecending`.
fn is_descending(movement: Vec3, shape: RailShape) -> bool {
    match shape {
        RailShape::AscendingEast => movement.x < 0.0,
        RailShape::AscendingWest => movement.x > 0.0,
        RailShape::AscendingNorth => movement.z > 0.0,
        RailShape::AscendingSouth => movement.z < 0.0,
        _ => false,
    }
}

/// `AbstractMinecart.move(SELF, delta)` with the experiment: the move, then the entities it
/// meets; if it picked one up without pushing, the rest of the way.
pub(super) fn move_cart(c: &mut Cart<'_, '_>, delta: Vec3, path: &mut Vec<Movement>) {
    let to = c.pos() + delta;
    super::movement::move_cart(c, delta, Some(path));
    if !c.exists() {
        return;
    }
    if push_and_pickup_entities(c) && c.exists() {
        let rest = to - c.pos();
        super::movement::move_cart(c, rest, Some(path));
    }
}

/// `NewMinecartBehavior.pushAndPickupEntities`.
fn push_and_pickup_entities(c: &mut Cart<'_, '_>) -> bool {
    let Some(e) = c.ents.store.get(c.id) else {
        return false;
    };
    let aabb = e.aabb();
    let picked_up = pickup_entities(c, aabb.inflate(0.2, 0.0, 0.2));
    let m = c.data();
    if !m.horizontal_collision && !m.vertical_collision {
        return false;
    }
    let pushed = push_entities(c, aabb.inflate(1.0e-7, 1.0e-7, 1.0e-7));
    picked_up && !pushed
}

/// The entities other than the minecart whose box meets `hitbox`.
fn entities_in(c: &mut Cart<'_, '_>, hitbox: &vanillite_base::Aabb) -> Vec<EntityId> {
    let mut near = std::mem::take(&mut c.cx.ids);
    near.clear();
    let id = c.id;
    c.ents.store.for_each_in(hitbox, false, |o| {
        if o != id {
            near.push(o);
        }
    });
    near
}

/// `pickupEntities`: a rideable minecart takes in a mob it meets.
fn pickup_entities(c: &mut Cart<'_, '_>, hitbox: vanillite_base::Aabb) -> bool {
    if !c.data().rideable() || c.is_vehicle() {
        return false;
    }
    let near = entities_in(c, &hitbox);
    let mut picked = false;
    for &o in &near {
        if !pushable(&c.level.chunks, c.ents, o) {
            continue;
        }
        let pick_up = c.ents.player(o).is_none()
            && c.ents.minecart(o).is_none()
            && c.ents
                .store
                .get(o)
                .is_some_and(|e| e.kind() != vanillite_data::entity::ids::IRON_GOLEM)
            && c.ents.mob(o).is_some()
            && !c.is_vehicle()
            && c.ents.vehicle_of(o).is_none();
        if pick_up {
            crate::riding::start_riding(c.ents, c.env, o, c.id, false);
            if c.ents.vehicle_of(o) == Some(c.id) {
                picked = true;
                break;
            }
        }
    }
    c.cx.ids = near;
    picked
}

/// `pushEntities`: what the minecart bumps into is pushed away.
fn push_entities(c: &mut Cart<'_, '_>, hitbox: vanillite_base::Aabb) -> bool {
    let id = c.id;
    let near = entities_in(c, &hitbox);
    let mut pushed = false;
    if c.data().rideable() {
        for &o in &near {
            if !pushable(&c.level.chunks, c.ents, o) {
                continue;
            }
            let pushes = c.ents.player(o).is_some()
                || c.ents
                    .store
                    .get(o)
                    .is_some_and(|e| e.kind() == vanillite_data::entity::ids::IRON_GOLEM)
                || c.ents.minecart(o).is_some()
                || c.is_vehicle()
                || c.ents.vehicle_of(o).is_some();
            if pushes {
                if c.ents.minecart(o).is_some() {
                    super::push_by(c.ents, o, id);
                } else {
                    entity_push(&c.level.chunks, c.ents, o, id);
                }
                pushed = true;
            }
        }
    } else {
        for &o in &near {
            let rides = c.ents.vehicle_of(o) == Some(id);
            if !rides && c.ents.minecart(o).is_some() && pushable(&c.level.chunks, c.ents, o) {
                super::push_by(c.ents, o, id);
                pushed = true;
            }
        }
    }
    c.cx.ids = near;
    pushed
}
