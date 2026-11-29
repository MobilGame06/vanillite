//! Dolphins (`Dolphin`): they breathe air, dry out on land, swim with swimming players, jump
//! out of the water, play with items and are fed raw fish.
//!
//! `DolphinSwimToTreasureGoal`: a fed dolphin looks for the nearest ocean ruin or shipwreck
//! (`findNearestMapStructure(#dolphin_located)`) and swims there; without one in range it
//! gets stuck and forgets the fish.

use soulshale_base::math::floor;
use soulshale_base::random::RandomSource;
use soulshale_base::{BlockPos, Vec3};
use soulshale_world::entity::{EntityFlags, EntityId, Rotation};

use super::{Goal, block_tags, item_in_tag, st, st_mut};
use crate::item::EquipmentSlot;
use crate::mob::animal::{Interaction, use_item};
use crate::mob::common::CommonGoal;
use crate::mob::equipment;
use crate::mob::fam::{FamGoal, Interact};
use crate::mob::goals::{Goal as MobGoal, MeleeKind};
use crate::mob::kinds::{self, Kind};
use crate::mob::{MobData, Tick, is_water, living, nav, path, randompos};

fn fam(g: Goal) -> MobGoal {
    MobGoal::Fam(FamGoal::Wildlife(g))
}

fn is_guardian(t: &Tick<'_, '_>, id: EntityId) -> bool {
    t.ents
        .mob(id)
        .is_some_and(|m| matches!(m.kind, Kind::Guardian | Kind::ElderGuardian))
}

/// `Dolphin.registerGoals`.
pub(super) fn register_goals(m: &mut MobData) {
    let g = &mut m.goals;
    g.add(0, fam(Goal::BreathAir));
    g.add(0, fam(Goal::TryFindWater));
    g.add(1, fam(Goal::DolphinSwimToTreasure { stuck: false }));
    g.add(
        2,
        fam(Goal::DolphinSwimWithPlayer {
            speed: 4.0,
            player: None,
        }),
    );
    g.add(
        4,
        fam(Goal::Swim {
            speed: 1.0,
            interval: 10,
            fish: false,
            wanted: Vec3::ZERO,
        }),
    );
    g.add(4, MobGoal::random_look());
    g.add(5, MobGoal::look_at_player(6.0));
    g.add(
        5,
        // `DolphinJumpGoal(this, 10)` keeps `reducedTickDelay(10)`.
        fam(Goal::DolphinJump {
            interval: crate::mob::goals::reduced(10),
            breached: false,
        }),
    );
    g.add(6, MobGoal::melee(MeleeKind::Plain, 1.2, true));
    g.add(7, fam(Goal::DolphinMoveToItem { cooldown: 0 }));
    g.add(8, fam(Goal::DolphinPlayWithItems { cooldown: 0 }));
    for nautilus in [false, true] {
        g.add(
            8,
            fam(Goal::FollowRidden {
                nautilus,
                following: None,
                recalc: 0,
                in_direction: false,
            }),
        );
    }
    g.add(
        9,
        MobGoal::Common(CommonGoal::avoid(is_guardian, 8.0, 1.0, 1.0)),
    );
    m.targets.add(1, MobGoal::hurt_by(true));
}

/// `Dolphin.tick` after `super.tick()`: moistness, drying out and flopping on land.
pub(super) fn after_tick(t: &mut Tick<'_, '_>) {
    if t.mob_ref().no_ai {
        t.mob().air = 4800;
        return;
    }
    let p = t.pos();
    let raining = (t.env.raining_at)(BlockPos::containing(p.x, p.y, p.z));
    if t.mob_ref().fluids.in_water() || raining {
        if st(t.mob_ref()).moistness != 2400 {
            st_mut(t.mob()).moistness = 2400;
            t.core_mut().mark_data_dirty();
        }
        return;
    }
    st_mut(t.mob()).moistness -= 1;
    t.core_mut().mark_data_dirty();
    if st(t.mob_ref()).moistness <= 0 {
        let kind = t.env.types.named("minecraft:dry_out");
        let source = crate::survival::damage::DamageSource::of(kind);
        living::hurt_self(t, source, 1.0);
        if !t.exists() {
            return;
        }
    }
    if t.on_ground() {
        let r = &mut t.mob().random;
        let x = f64::from((r.next_float() * 2.0 - 1.0) * 0.2);
        let z = f64::from((r.next_float() * 2.0 - 1.0) * 0.2);
        let y_rot = r.next_float() * 360.0;
        let v = t.velocity();
        t.set_velocity(Vec3::new(v.x + x, v.y + 0.5, v.z + z));
        let rot = t.core().rot();
        let mut core = t.core_mut();
        core.set_rot(Rotation { y_rot, ..rot });
        core.set_flags(EntityFlags::ON_GROUND, false);
        core.set_flags(EntityFlags::HAS_IMPULSE, true);
    }
}

/// `Dolphin.mobInteract`: raw fish grow babies or make it look for treasure.
pub(super) fn interact(ix: &mut Interact<'_, '_>) -> Interaction {
    if ix.stack.is_empty() || !item_in_tag(ix.stack.item, "minecraft:fishes") {
        return crate::mob::age_lock::interact_pub(ix).unwrap_or(Interaction::Pass);
    }
    let Some(m) = ix.ents.mob(ix.target) else {
        return Interaction::Pass;
    };
    // `playSound(DOLPHIN_EAT, 1.0F, 1.0F)`: a fixed pitch, nothing drawn.
    if !m.silent {
        crate::mob::animal::sound_at(
            ix.ents,
            ix.env,
            ix.target,
            "minecraft:entity.dolphin.eat",
            soulshale_protocol::packets::play::clientbound::SoundSource::Neutral,
            1.0,
        );
    }
    let Some(m) = ix.ents.mob(ix.target) else {
        return Interaction::Pass;
    };
    if m.baby && !m.age_locked {
        // `canAgeUp`: `ageUp(getSpeedUpSecondsWhenFeeding(-age), true)`.
        use_item(ix.ents, ix.player, ix.hand);
        if let Some(m) = ix.ents.mob_mut(ix.target) {
            #[allow(clippy::cast_possible_truncation)]
            let seconds = ((-m.age / 20) as f32 * 0.1) as i32;
            let new_age = (m.age + seconds * 20).min(0);
            m.forced_age += new_age - m.age;
            m.age = new_age;
            if m.forced_age_timer == 0 {
                m.forced_age_timer = 40;
            }
        }
    } else {
        if let Some(m) = ix.ents.mob_mut(ix.target) {
            st_mut(m).got_fish = true;
        }
        if let Some(mut e) = ix.ents.store.get_mut(ix.target) {
            e.mark_data_dirty();
        }
        use_item(ix.ents, ix.player, ix.hand);
    }
    Interaction::Success
}

/// `Dolphin.pickUpItem` in `Mob.aiStep`'s looting: an empty mouth takes the whole stack.
pub(super) fn pick_up_items(t: &mut Tick<'_, '_>) {
    if !t
        .mob_ref()
        .equipment
        .get(EquipmentSlot::MainHand)
        .is_empty()
    {
        return;
    }
    let rules = equipment::PickupRules::default();
    equipment::pick_up_items(t, &rules, Some(take_item), (1.0, 0.0, 1.0));
}

fn take_item(t: &mut Tick<'_, '_>, item: EntityId) -> bool {
    if !t
        .mob_ref()
        .equipment
        .get(EquipmentSlot::MainHand)
        .is_empty()
    {
        return false;
    }
    let Some(stack) = t.ents.item(item).map(|d| d.stack.clone()) else {
        return false;
    };
    let count = stack.count;
    let m = t.mob();
    m.equipment.set(EquipmentSlot::MainHand, stack);
    m.equipment.set_guaranteed_drop(EquipmentSlot::MainHand);
    equipment::broadcast(t);
    equipment::take(t, item, count);
    true
}

/// The dolphin's `ALLOWED_ITEMS` in its 8 block box, nearest first in store order.
fn first_item(t: &mut Tick<'_, '_>) -> Option<(EntityId, Vec3)> {
    let area = t.aabb().inflate(8.0, 8.0, 8.0);
    let mut found = None;
    let ents = &*t.ents;
    let level = t.level;
    ents.store.for_each_in(&area, false, |id| {
        if found.is_some() {
            return;
        }
        let (Some(d), Some(e)) = (ents.item(id), ents.store.get(id)) else {
            return;
        };
        let p = e.pos();
        if d.pickup_delay <= 0
            && !d.stack.is_empty()
            && is_water(level.block(BlockPos::containing(p.x, p.y, p.z)))
        {
            found = Some((id, p));
        }
    });
    found
}

/// `ItemGoal.dropItem`: throws the held item forward.
fn drop_item(t: &mut Tick<'_, '_>) -> bool {
    let stack = t.mob_ref().equipment.get(EquipmentSlot::MainHand).clone();
    if stack.is_empty() {
        return false;
    }
    let p = t.pos();
    let rot = t.core().rot();
    let r = &mut t.mob().random;
    let dir = r.next_float() * (std::f32::consts::PI * 2.0);
    let pow2 = 0.02 * r.next_float();
    let rad = |deg: f32| f64::from(deg * (std::f32::consts::PI / 180.0));
    let (sy, cy) = (
        soulshale_base::math::sin(rad(rot.y_rot)),
        soulshale_base::math::cos(rad(rot.y_rot)),
    );
    let (sx, cx) = (
        soulshale_base::math::sin(rad(rot.x_rot)),
        soulshale_base::math::cos(rad(rot.x_rot)),
    );
    let velocity = Vec3::new(
        f64::from(0.3 * -sy * cx + soulshale_base::math::cos(f64::from(dir)) * pow2),
        f64::from(0.3 * sx * 1.5),
        f64::from(0.3 * cy * cx + soulshale_base::math::sin(f64::from(dir)) * pow2),
    );
    // `new ItemEntity(level, x, y, z, stack)`: UUID and yaw from the item's own random.
    let (uuid, y_rot, _, item_random) = crate::mob::new_item_entity();
    let pos = Vec3::new(p.x, t.eye_y() - f64::from(0.3_f32), p.z);
    t.env.out.push(crate::survival::Effect::DropItem {
        uuid,
        random: item_random,
        pos,
        velocity,
        y_rot,
        pickup_delay: 40,
        stack,
    });
    t.mob()
        .equipment
        .set(EquipmentSlot::MainHand, crate::item::ItemStack::default());
    equipment::broadcast(t);
    true
}

/// `Entity.getMotionDirection`: the horizontal direction of the yaw as (x, z) steps.
fn motion_steps(y_rot: f32) -> (i32, i32) {
    match floor(f64::from(y_rot) / 90.0 + 0.5) & 3 {
        0 => (0, 1),
        1 => (-1, 0),
        2 => (0, -1),
        _ => (1, 0),
    }
}

/// `BreathAirGoal.givesAir`.
fn gives_air(t: &Tick<'_, '_>, pos: BlockPos) -> bool {
    let state = t.level.block(pos);
    (state.fluid_state().is_empty() || state.block() == soulshale_data::block::ids::BUBBLE_COLUMN)
        && crate::mob::path::is_pathfindable_land(state)
}

/// `BreathAirGoal.findAirPosition`.
fn find_air(t: &mut Tick<'_, '_>) {
    let b = t.block_pos();
    let mut dest = None;
    for y in b.y..=b.y + 8 {
        let pos = BlockPos::new(b.x, y, b.z);
        if gives_air(t, pos) {
            dest = Some(pos);
            break;
        }
    }
    let p = t.pos();
    let dest = dest.unwrap_or_else(|| BlockPos::containing(p.x, p.y + 8.0, p.z));
    let at = Vec3::new(f64::from(dest.x), f64::from(dest.y + 1), f64::from(dest.z));
    nav::move_to_pos(t, at, 1.0);
}

/// The nearest player within 10 blocks, scaled by its visibility (sneaking, invisibility,
/// mob heads; at least 2), through walls (`SWIM_WITH_PLAYER_TARGETING`).
fn swimming_player(t: &Tick<'_, '_>) -> Option<EntityId> {
    let p = t.pos();
    let area = t.aabb().inflate(10.0, 10.0, 10.0);
    let mut best: Option<(EntityId, f64)> = None;
    let ents = &*t.ents;
    ents.store.for_each_in(&area, true, |id| {
        let (Some(e), Some(pd)) = (ents.store.get(id), ents.player(id)) else {
            return;
        };
        if pd.game_mode == soulshale_config::GameMode::Spectator || pd.survival.is_dead_or_dying() {
            return;
        }
        let d = e.pos().distance_to_sqr(p);
        if d > 100.0 || best.is_some_and(|(_, b)| d >= b) {
            return;
        }
        let visible = (10.0 * crate::mob::brain::sensing::visibility_percent(t, id)).max(2.0);
        if d <= visible * visible {
            best = Some((id, d));
        }
    });
    best.map(|(id, _)| id)
}

fn is_swimming(t: &Tick<'_, '_>, player: EntityId) -> bool {
    t.ents
        .store
        .get(player)
        .is_some_and(|e| e.flags().contains(EntityFlags::SWIMMING))
}

/// `hasMovedHorizontallyRecently` of a player.
fn moved_recently(t: &Tick<'_, '_>, player: EntityId) -> bool {
    t.ents.player(player).is_some_and(|p| {
        let v = p.survival.known_speed;
        (v.x * v.x + v.z * v.z).sqrt().abs() > f64::from(1.0e-5_f32)
    })
}

/// The players controlling the boats (`nautilus` false) or nautiluses within 5 blocks of the
/// mob's box (`getEntitiesOfClass(...).getControllingPassenger() instanceof Player`), in the
/// order of the entity sections.
fn ridden_players(t: &mut Tick<'_, '_>, nautilus: bool) -> Vec<EntityId> {
    let area = t.aabb().inflate(5.0, 5.0, 5.0);
    let mut ids = std::mem::take(&mut t.cx.ids);
    ids.clear();
    t.ents.store.for_each_in(&area, false, |id| ids.push(id));
    let mut out = Vec::new();
    for &id in &ids {
        let class = if nautilus {
            t.ents.mob(id).is_some_and(|m| {
                matches!(m.kind, Kind::Nautilus | Kind::ZombieNautilus)
                    && crate::mob::fam::mount::nautilus::is_saddled(m)
            })
        } else {
            t.ents.boat(id).is_some()
        };
        if !class {
            continue;
        }
        if let Some(&first) = t.ents.riding.passengers_of(id).first()
            && t.ents.player(first).is_some()
        {
            out.push(first);
        }
    }
    t.cx.ids = ids;
    out
}

/// `Entity.distanceTo` in floats.
fn distance_to(a: Vec3, b: Vec3) -> f32 {
    #[allow(clippy::cast_possible_truncation)]
    let (dx, dy, dz) = ((a.x - b.x) as f32, (a.y - b.y) as f32, (a.z - b.z) as f32);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// `FollowPlayerRiddenEntityGoal.tick`.
fn follow_ridden_tick(
    t: &mut Tick<'_, '_>,
    following: Option<EntityId>,
    recalc: &mut i32,
    in_direction: &mut bool,
) {
    let speed = if *in_direction { 0.01 } else { 0.015 };
    let m = t.mob_ref();
    let input = Vec3::new(f64::from(m.xxa), f64::from(m.yya), f64::from(m.zza));
    living::move_relative(t, speed, input);
    let v = t.velocity();
    living::move_self(t, v);
    *recalc -= 1;
    if *recalc > 0 {
        return;
    }
    *recalc = crate::mob::goals::reduced(10);
    let Some((pos, y_rot)) = following
        .and_then(|p| t.ents.store.get(p))
        .map(|e| (e.pos(), e.rot().y_rot))
    else {
        return;
    };
    let at = BlockPos::containing(pos.x, pos.y, pos.z);
    let facing = crate::block::place::util::from_y_rot(f64::from(y_rot));
    if *in_direction {
        let [dx, _, dz] = facing.normal();
        let go = at.offset(dx * 10, 0, dz * 10);
        let goal = Vec3::new(f64::from(go.x), f64::from(go.y - 1), f64::from(go.z));
        nav::move_to_pos(t, goal, 1.0);
        if distance_to(t.pos(), pos) > 12.0 {
            *recalc = 0;
            *in_direction = false;
        }
    } else {
        let [dx, _, dz] = facing.opposite().normal();
        let behind = at.offset(dx, -1, dz);
        let goal = Vec3::new(
            f64::from(behind.x),
            f64::from(behind.y),
            f64::from(behind.z),
        );
        nav::move_to_pos(t, goal, 1.0);
        if distance_to(t.pos(), pos) < 4.0 {
            *recalc = 0;
            *in_direction = true;
        }
    }
}

pub(super) fn can_use(t: &mut Tick<'_, '_>, g: &mut Goal) -> bool {
    match g {
        Goal::BreathAir => t.mob_ref().air < 140,
        Goal::TryFindWater => t.on_ground() && !is_water(t.level.block(t.block_pos())),
        Goal::DolphinSwimToTreasure { .. } => st(t.mob_ref()).got_fish && t.mob_ref().air >= 100,
        Goal::DolphinSwimWithPlayer { player, .. } => {
            *player = swimming_player(t);
            player.is_some_and(|p| is_swimming(t, p) && t.mob_ref().target != Some(p))
        }
        Goal::DolphinJump { interval, .. } => {
            if t.mob().random.next_int_bounded(*interval) != 0 {
                return false;
            }
            let (sx, sz) = motion_steps(t.core().rot().y_rot);
            let b = t.block_pos();
            for i in [0, 1, 4, 5, 6, 7] {
                let next = BlockPos::new(b.x + sx * i, b.y, b.z + sz * i);
                let state = t.level.block(next);
                let water = is_water(state) && !block_tags().blocks_dolphin_jump.contains(state);
                let above1 = t
                    .level
                    .block(BlockPos::new(next.x, next.y + 1, next.z))
                    .is_air();
                let above2 = t
                    .level
                    .block(BlockPos::new(next.x, next.y + 2, next.z))
                    .is_air();
                if !water || !above1 || !above2 {
                    return false;
                }
            }
            true
        }
        Goal::DolphinMoveToItem { cooldown } => {
            if *cooldown > t.mob_ref().tick_count {
                return false;
            }
            first_item(t).is_some()
        }
        Goal::DolphinPlayWithItems { .. } => !t
            .mob_ref()
            .equipment
            .get(EquipmentSlot::MainHand)
            .is_empty(),
        Goal::FollowRidden {
            nautilus,
            following,
            ..
        } => {
            if following.is_some_and(|p| moved_recently(t, p)) {
                return true;
            }
            let nautilus = *nautilus;
            ridden_players(t, nautilus)
                .into_iter()
                .any(|p| moved_recently(t, p))
        }
        _ => false,
    }
}

/// The structures of the tag `#minecraft:dolphin_located` (`#ocean_ruin` and `#shipwreck`) of
/// the Vanilla data pack.
const DOLPHIN_LOCATED: &[&str] = &[
    "minecraft:ocean_ruin_cold",
    "minecraft:ocean_ruin_warm",
    "minecraft:shipwreck",
    "minecraft:shipwreck_beached",
];

/// `player.addEffect(new MobEffectInstance(DOLPHINS_GRACE, 100), dolphin)`.
fn dolphins_grace(t: &mut Tick<'_, '_>, player: EntityId) {
    let dolphin = t.id;
    crate::effect::living::add_to_entity_from(
        t.level,
        t.ents,
        t.env,
        t.cx,
        player,
        crate::effect::EffectInstance::new(crate::effect::MobEffect::DOLPHINS_GRACE, 100, 0),
        Some(dolphin),
    );
}

pub(super) fn can_continue(t: &mut Tick<'_, '_>, g: &mut Goal) -> bool {
    match g {
        Goal::DolphinSwimToTreasure { stuck } => {
            let Some(pos) = st(t.mob_ref()).treasure_pos else {
                return false;
            };
            let p = t.pos();
            let at = BlockPos::containing(f64::from(pos.x), p.y, f64::from(pos.z));
            !super::closer_to_center(at, p, 4.0) && !*stuck && t.mob_ref().air >= 100
        }
        Goal::DolphinSwimWithPlayer { player, .. } => player.is_some_and(|p| {
            is_swimming(t, p)
                && t.other(p)
                    .is_some_and(|o| o.pos.distance_to_sqr(t.pos()) < 256.0)
        }),
        Goal::DolphinJump { .. } => {
            let v = t.velocity();
            let x_rot = t.core().rot().x_rot;
            (v.y * v.y >= f64::from(0.03_f32)
                || x_rot == 0.0
                || x_rot.abs() >= 10.0
                || !t.mob_ref().fluids.in_water())
                && !t.on_ground()
        }
        Goal::TryFindWater => false,
        Goal::FollowRidden { following, .. } => {
            following.is_some_and(|p| t.ents.vehicle_of(p).is_some() && moved_recently(t, p))
        }
        _ => can_use(t, g),
    }
}

pub(super) fn start(t: &mut Tick<'_, '_>, g: &mut Goal) {
    match g {
        Goal::BreathAir => {
            t.nav().stop();
            find_air(t);
        }
        Goal::TryFindWater => {
            let p = t.pos();
            let (x0, y0, z0) = (floor(p.x - 2.0), floor(p.y - 2.0), floor(p.z - 2.0));
            let (x1, y1, z1) = (floor(p.x + 2.0), t.block_pos().y, floor(p.z + 2.0));
            let mut found = None;
            'search: for y in y0..=y1 {
                for z in z0..=z1 {
                    for x in x0..=x1 {
                        let pos = BlockPos::new(x, y, z);
                        if is_water(t.level.block(pos)) {
                            found = Some(pos);
                            break 'search;
                        }
                    }
                }
            }
            if let Some(pos) = found {
                let at = Vec3::new(f64::from(pos.x), f64::from(pos.y), f64::from(pos.z));
                t.move_ctl().set_wanted_position(at, 1.0);
            }
        }
        Goal::DolphinSwimToTreasure { stuck } => {
            *stuck = false;
            t.nav().stop();
            // `findNearestMapStructure(#dolphin_located, pos, 50, false)`.
            let found =
                crate::level::locate::nearest_named(t.level, DOLPHIN_LOCATED, t.block_pos(), 50);
            if let Some(pos) = found {
                st_mut(t.mob()).treasure_pos = Some(pos);
                let id = t.id;
                living::entity_event(t, id, 38);
            } else {
                *stuck = true;
            }
        }
        Goal::DolphinSwimWithPlayer {
            player: Some(p), ..
        } => dolphins_grace(t, *p),
        Goal::DolphinJump { .. } => {
            let (sx, sz) = motion_steps(t.core().rot().y_rot);
            let v = t.velocity();
            t.set_velocity(Vec3::new(
                v.x + f64::from(sx) * 0.6,
                v.y + 0.7,
                v.z + f64::from(sz) * 0.6,
            ));
            t.nav().stop();
        }
        Goal::DolphinMoveToItem { cooldown } => {
            if let Some((_, pos)) = first_item(t) {
                nav::move_to_entity(t, pos, 1, f64::from(1.2_f32));
                kinds::play_sound(t, "minecraft:entity.dolphin.play", 1.0, 1.0);
            }
            *cooldown = 0;
        }
        Goal::FollowRidden {
            nautilus,
            following,
            recalc,
            in_direction,
        } => {
            *following = ridden_players(t, *nautilus).first().copied();
            *recalc = 0;
            *in_direction = false;
        }
        _ => {}
    }
}

pub(super) fn stop(t: &mut Tick<'_, '_>, g: &mut Goal) {
    match g {
        Goal::DolphinSwimToTreasure { stuck } => {
            let p = t.pos();
            let reached = st(t.mob_ref()).treasure_pos.is_some_and(|pos| {
                let at = BlockPos::containing(f64::from(pos.x), p.y, f64::from(pos.z));
                super::closer_to_center(at, p, 4.0)
            });
            if st(t.mob_ref()).treasure_pos.is_none() || reached || *stuck {
                st_mut(t.mob()).got_fish = false;
                t.core_mut().mark_data_dirty();
            }
        }
        Goal::DolphinSwimWithPlayer { player, .. } => {
            *player = None;
            t.nav().stop();
        }
        Goal::DolphinJump { .. } => {
            let rot = t.core().rot();
            t.core_mut().set_rot(Rotation { x_rot: 0.0, ..rot });
        }
        Goal::DolphinPlayWithItems { .. } => {
            drop_item(t);
        }
        Goal::DolphinMoveToItem { cooldown } => stop_move_to_item(t, cooldown),
        Goal::FollowRidden { following, .. } => *following = None,
        _ => {}
    }
}

pub(super) fn tick(t: &mut Tick<'_, '_>, g: &mut Goal) {
    match g {
        Goal::BreathAir => {
            find_air(t);
            let m = t.mob_ref();
            let input = Vec3::new(f64::from(m.xxa), f64::from(m.yya), f64::from(m.zza));
            living::move_relative(t, 0.02, input);
            let v = t.velocity();
            living::move_self(t, v);
        }
        Goal::DolphinSwimWithPlayer { speed, player } => {
            let Some(o) = player.and_then(|p| t.other(p)) else {
                return;
            };
            t.mob()
                .look
                .set_look_at(Vec3::new(o.pos.x, o.eye_y, o.pos.z), 21.0, 1.0);
            if t.pos().distance_to_sqr(o.pos) < 6.25 {
                t.nav().stop();
            } else {
                nav::move_to_entity(t, o.pos, 1, *speed);
            }
            if let Some(p) = *player
                && is_swimming(t, p)
                && t.env.random.next_int_bounded(6) == 0
            {
                dolphins_grace(t, p);
            }
        }
        Goal::DolphinJump { breached, .. } => {
            let already = *breached;
            if !already {
                *breached = is_water(t.level.block(t.block_pos()));
            }
            if *breached && !already {
                kinds::play_sound(t, "minecraft:entity.dolphin.jump", 1.0, 1.0);
            }
            let v = t.velocity();
            let rot = t.core().rot();
            if v.y * v.y < f64::from(0.03_f32) && rot.x_rot != 0.0 {
                let x = rot.x_rot + 0.2 * soulshale_base::math::wrap_degrees_f(0.0 - rot.x_rot);
                t.core_mut().set_rot(Rotation { x_rot: x, ..rot });
            } else if v.length() > f64::from(1.0e-5_f32) {
                let h = (v.x * v.x + v.z * v.z).sqrt();
                #[allow(clippy::cast_possible_truncation)]
                let x = ((-v.y).atan2(h) * 180.0 / f64::from(std::f32::consts::PI)) as f32;
                t.core_mut().set_rot(Rotation { x_rot: x, ..rot });
            }
        }
        Goal::DolphinMoveToItem { .. } => {
            if let Some((_, pos)) = first_item(t) {
                nav::move_to_entity(t, pos, 1, f64::from(1.2_f32));
            }
        }
        Goal::DolphinPlayWithItems { .. } => {
            drop_item(t);
        }
        Goal::DolphinSwimToTreasure { stuck } => swim_to_treasure(t, stuck),
        Goal::FollowRidden {
            following,
            recalc,
            in_direction,
            ..
        } => follow_ridden_tick(t, *following, recalc, in_direction),
        _ => {}
    }
}

/// `DolphinSwimToTreasureGoal.tick`: picks the next water position towards the treasure.
fn swim_to_treasure(t: &mut Tick<'_, '_>, stuck: &mut bool) {
    let Some(treasure) = st(t.mob_ref()).treasure_pos else {
        return;
    };
    // `closeToNextPos`: the navigation target is within 12 blocks.
    let p = t.pos();
    let close = t
        .mob_ref()
        .nav
        .target_pos()
        .is_some_and(|tp| super::closer_to_center(tp, p, 12.0));
    if !close && !t.nav_ref().is_done() {
        return;
    }
    let towards = Vec3::new(
        f64::from(treasure.x) + 0.5,
        f64::from(treasure.y) + 0.5,
        f64::from(treasure.z) + 0.5,
    );
    let eighth_pi = f64::from(std::f32::consts::FRAC_PI_8);
    let mut next = randompos::default_pos_towards(t, 16, 1, towards, eighth_pi)
        .or_else(|| randompos::default_pos_towards(t, 8, 4, towards, randompos::half_pi()));
    if let Some(n) = next {
        let at = BlockPos::containing(n.x, n.y, n.z);
        let state = t.level.block(at);
        if !is_water(state) || !path::is_pathfindable(state, path::Computation::Water) {
            next = randompos::default_pos_towards(t, 8, 5, towards, randompos::half_pi());
        }
    }
    let Some(n) = next else {
        *stuck = true;
        return;
    };
    // `getMaxHeadYRot() + 20`, `getMaxHeadXRot()` (both 1 for dolphins).
    t.mob().look.set_look_at(n, 21.0, 1.0);
    nav::move_to_pos(t, n, 1.3);
    // `adjustedTickDelay(80)`: the goal does not tick every tick.
    if t.env
        .random
        .next_int_bounded(crate::mob::goals::reduced(80))
        == 0
    {
        let id = t.id;
        living::entity_event(t, id, 38);
    }
}

/// `MoveToItemGoal.stop`: drops the item and waits up to 5 seconds.
fn stop_move_to_item(t: &mut Tick<'_, '_>, cooldown: &mut i32) {
    if drop_item(t) {
        *cooldown = t.mob_ref().tick_count + t.mob().random.next_int_bounded(100);
    }
}
