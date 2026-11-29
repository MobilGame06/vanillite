//! The host functions added with ABI 1.27: plugin NPCs (mobs and player NPCs a plugin
//! controls), straight movement and melee attacks of mobs.

use vanillite_abi::{self as abi, Status, status};

use super::{arg, done, name_arg, on_world, valid_pos, write};
use crate::NpcSpawn;

/// The longest properties JSON of a player NPC (a skin's texture is about 1 KiB).
const MAX_PROPERTIES: usize = 1 << 16;

/// A player NPC's profile name: 1 to 16 characters without control characters.
fn valid_profile_name(name: &str) -> bool {
    (1..=16).contains(&name.chars().count()) && !name.chars().any(char::is_control)
}

fn properties<'a>(s: abi::Str) -> Result<&'a str, Status> {
    let p = arg(s)?;
    if p.len() > MAX_PROPERTIES {
        return Err(status::INVALID_ARGUMENT);
    }
    Ok(p)
}

/// `npc_spawn` (ABI 1.27).
pub(crate) unsafe extern "C" fn npc_spawn(
    raw: *mut abi::Context,
    world: u32,
    spec: *const abi::NpcSpec,
    out: *mut abi::Uuid,
) -> Status {
    on_world(raw, world, |w| {
        // SAFETY: the plugin passes a valid record or null, valid for the call.
        let Some(spec) = (unsafe { spec.as_ref() }) else {
            return status::INVALID_ARGUMENT;
        };
        if (spec.size as usize) < size_of::<abi::NpcSpec>() {
            return status::INVALID_ARGUMENT;
        }
        let (Ok(kind), Ok(name), Ok(props)) = (
            name_arg(spec.entity_type),
            arg(spec.name),
            properties(spec.properties),
        ) else {
            return status::INVALID_ARGUMENT;
        };
        let pos = [spec.pos.x, spec.pos.y, spec.pos.z];
        if !valid_pos(pos) || !spec.yaw.is_finite() || !spec.pitch.is_finite() {
            return status::INVALID_ARGUMENT;
        }
        let player = kind == "minecraft:player" || kind == "player";
        if player && !valid_profile_name(name) {
            return status::INVALID_ARGUMENT;
        }
        let uuid = spec.uuid.to_u128();
        let npc = NpcSpawn {
            kind,
            pos,
            yaw: spec.yaw,
            pitch: spec.pitch,
            uuid: (uuid != 0).then_some(uuid),
            name,
            properties: props,
            flags: spec.flags,
        };
        match w.spawn_npc(&npc) {
            Ok(_) if out.is_null() => status::OK,
            Ok(uuid) => write(out, abi::Uuid::from_u128(uuid)),
            Err(s) => s,
        }
    })
}

/// `npc_set_profile` (ABI 1.27).
pub(crate) unsafe extern "C" fn npc_set_profile(
    raw: *mut abi::Context,
    world: u32,
    npc: abi::Uuid,
    name: abi::Str,
    props: abi::Str,
) -> Status {
    on_world(raw, world, |w| {
        let (Ok(name), Ok(props)) = (arg(name), properties(props)) else {
            return status::INVALID_ARGUMENT;
        };
        if !valid_profile_name(name) {
            return status::INVALID_ARGUMENT;
        }
        done(w.set_npc_profile(npc.to_u128(), name, props))
    })
}

/// `mob_move_to` (ABI 1.27).
pub(crate) unsafe extern "C" fn mob_move_to(
    raw: *mut abi::Context,
    world: u32,
    mob: abi::Uuid,
    to: abi::Vec3,
    speed: f64,
) -> Status {
    on_world(raw, world, |w| {
        let to = [to.x, to.y, to.z];
        if !valid_pos(to) || !speed.is_finite() || !(0.0..=100.0).contains(&speed) {
            return status::INVALID_ARGUMENT;
        }
        done(w.move_to(mob.to_u128(), to, speed))
    })
}

/// `entity_attack` (ABI 1.27).
pub(crate) unsafe extern "C" fn entity_attack(
    raw: *mut abi::Context,
    world: u32,
    mob: abi::Uuid,
    target: abi::Uuid,
    out: *mut u32,
) -> Status {
    on_world(raw, world, |w| {
        if mob.to_u128() == target.to_u128() {
            return status::INVALID_ARGUMENT;
        }
        match w.attack(mob.to_u128(), target.to_u128()) {
            Ok(_) if out.is_null() => status::OK,
            Ok(hit) => write(out, u32::from(hit)),
            Err(s) => s,
        }
    })
}
