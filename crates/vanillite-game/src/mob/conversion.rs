//! `ConversionType.SINGLE` and `convertCommon`: what a mob that turns into another kind
//! (`Mob.convertTo`) hands to the new mob, shared by every family's conversion.

use vanillite_world::entity::{EntityFlags, EntityId};

use super::brain::{self, MemoryType};
use super::{MobData, Tick, WorldAction};
use crate::entities::Entities;
use crate::survival::player::Env;

/// The `MobData` part of `SINGLE.convert` and `convertCommon`, before the conversion's
/// `afterConversion` runs: equipment with its drop chances, fall distance, hurt state, body
/// yaw, absorption, effects, baby and age, the brain's `ANGRY_AT`, loot pickup, handedness,
/// `NoAI`, persistence, silence, invulnerable time, the custom name and a zombie's door
/// breaking. The fire ticks stay with the old mob (only the shared flag is copied).
pub fn copy_data(old: &MobData, new: &mut MobData, keep_equipment: bool, preserve_loot: bool) {
    if keep_equipment {
        for slot in super::equipment::SLOTS {
            let stack = old.equipment.get(slot);
            if !stack.is_empty() {
                new.equipment.set(slot, stack.clone());
                let i = usize::from(slot.ordinal());
                new.equipment.drop_chances[i] = old.equipment.drop_chances[i];
            }
        }
    }
    new.fall_distance = old.fall_distance;
    new.last_hurt_by_player_time = old.last_hurt_by_player_time;
    new.hurt_time = old.hurt_time;
    new.y_body_rot = old.y_body_rot;
    new.absorption = old.absorption;
    for e in old.effects.iter() {
        crate::effect::living::add_to_mob(new, e.clone());
    }
    if old.baby {
        super::fam::undead::set_baby(new, true);
    }
    if old.kind.ageable() && new.kind.ageable() {
        new.age = old.age;
        new.forced_age = old.forced_age;
        new.forced_age_timer = old.forced_age_timer;
    }
    if let Some(angry) = old
        .brain
        .as_deref()
        .and_then(|b| b.uuid(MemoryType::AngryAt))
        && let Some(b) = new.brain.as_deref_mut()
    {
        b.set(MemoryType::AngryAt, brain::MemValue::Uuid(angry));
    }
    if preserve_loot {
        new.can_pick_up_loot = old.can_pick_up_loot;
    }
    new.left_handed = old.left_handed;
    new.no_ai = old.no_ai;
    if old.persistent {
        new.persistent = true;
    }
    new.invulnerable_time = old.invulnerable_time;
    new.silent = old.silent;
    new.custom_name.clone_from(&old.custom_name);
    let zombie = super::fam::undead::zombies::is_zombie;
    if old.can_break_doors && zombie(old.kind) && zombie(new.kind) {
        super::movement::set_can_break_doors(new, true);
    }
}

/// The shared entity flags `SINGLE.convert` and `convertCommon` copy: on ground, fall flying,
/// custom name visible, invulnerable and no gravity; on fire from `isOnFire()`.
pub fn copied_flags(old_flags: EntityFlags, old: &MobData) -> EntityFlags {
    let keep = [
        EntityFlags::ON_GROUND,
        EntityFlags::FALL_FLYING,
        EntityFlags::NAME_VISIBLE,
        EntityFlags::INVULNERABLE,
        EntityFlags::NO_GRAVITY,
    ];
    let mut out = EntityFlags::EMPTY;
    for f in keep {
        if old_flags.contains(f) {
            out = out | f;
        }
    }
    if old.fire_ticks > 0 && !old.kind.type_id().info().fire_immune {
        out = out | EntityFlags::ON_FIRE;
    }
    out
}

/// The entity part of `SINGLE.convert` and `convertCommon` once the new mob `new` is in the
/// world: the old mob's first passenger rides the new one (the others get off), the vehicle,
/// the lead, the portal cooldown, the tags and the scoreboard team move over, and the flags
/// of [`copied_flags`] are set.
pub fn finish(t: &mut Tick<'_, '_>, new: EntityId, flags: EntityFlags) {
    finish_in(t.ents, t.env, &mut t.cx.actions, t.id, new, flags);
}

/// [`finish`] outside the old mob's tick (an interaction).
pub fn finish_in(
    ents: &mut Entities,
    env: &mut Env<'_>,
    actions: &mut Vec<WorldAction>,
    old: EntityId,
    new: EntityId,
    flags: EntityFlags,
) {
    if let Some(mut e) = ents.store.get_mut(new) {
        let all = EntityFlags::ON_GROUND
            | EntityFlags::FALL_FLYING
            | EntityFlags::NAME_VISIBLE
            | EntityFlags::INVULNERABLE
            | EntityFlags::NO_GRAVITY
            | EntityFlags::ON_FIRE;
        e.set_flags(all, false);
        e.set_flags(flags, true);
        e.mark_data_dirty();
    }
    if let Some(&root) = ents.riding.passengers_of(old).first() {
        crate::riding::stop_riding(ents, env, root);
        crate::riding::start_riding(ents, env, root, new, false);
    }
    if let Some(v) = ents.vehicle_of(old) {
        ents.riding.remove(old);
        ents.riding.add(new, v, false);
    }
    if let Some(holder) = crate::mob::tame::leash_holder(ents, old) {
        ents.leashes.remove(&old);
        crate::mob::tame::set_leashed_to(ents, env, new, holder);
    }
    let cooldown = ents.portals.get(&old).map_or(0, |p| p.cooldown);
    if cooldown > 0 {
        ents.portals.entry(new).or_default().cooldown = cooldown;
    }
    let tags = ents.tags_of(old).to_vec();
    if !tags.is_empty() {
        let mut mine = ents.tags_of(new).to_vec();
        for tag in tags {
            if !mine.contains(&tag) {
                mine.push(tag);
            }
        }
        ents.set_tags(new, mine);
    }
    if let (Some(from), Some(to)) = (
        ents.store.get(old).map(|e| e.uuid()),
        ents.store.get(new).map(|e| e.uuid()),
    ) {
        actions.push(WorldAction::ConvertTeam {
            from,
            to,
            leave: true,
        });
    }
}
