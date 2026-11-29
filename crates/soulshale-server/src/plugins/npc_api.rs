//! Plugin NPCs (ABI 1.27): spawning mobs and player NPCs a plugin controls, their profile,
//! rotation, pose and AI switch, straight movement and melee attacks ([`vanillite_game::npc`]).

use vanillite_abi::{entity_prop, npc_flag, status};
use vanillite_data::entity::EntityTypeId;
use vanillite_game::effect::attribute::Attribute;
use vanillite_game::entities::Entities;
use vanillite_game::mob::{Kind, Tick};
use vanillite_game::npc::{Npc, NpcPlayer};
use vanillite_game::player::{GameProfile, ProfileProperty};
use vanillite_nbt::{Compound, List, Tag};
use vanillite_plugin_host::NpcSpawn;
use vanillite_world::entity::{EntityId, Pose, Rotation};
use vanillite_world::tracking::{EntityUpdate, TrackerOutput};

use super::PluginWorld;
use super::world_api::{any_entity, float, position, qualified, spawn_entity, whole};
use crate::survival::WorldSurvival;

type Result<T> = std::result::Result<T, i32>;

/// How far a player NPC's paths reach (a mannequin has no `follow_range` of its own).
const PLAYER_FOLLOW_RANGE: f64 = 32.0;

/// The most properties a player NPC's profile has (Mojang's have one or two).
const MAX_PROPERTIES: usize = 16;

/// `Pose` by its protocol id.
const POSES: [Pose; 18] = [
    Pose::Standing,
    Pose::FallFlying,
    Pose::Sleeping,
    Pose::Swimming,
    Pose::SpinAttack,
    Pose::Crouching,
    Pose::LongJumping,
    Pose::Dying,
    Pose::Croaking,
    Pose::UsingTongue,
    Pose::Sitting,
    Pose::Roaring,
    Pose::Sniffing,
    Pose::Emerging,
    Pose::Digging,
    Pose::Sliding,
    Pose::Shooting,
    Pose::Inhaling,
];

/// The poses a mannequin (a player NPC) takes (`Mannequin.VALID_POSES`).
const MANNEQUIN_POSES: [Pose; 5] = [
    Pose::Standing,
    Pose::Crouching,
    Pose::Swimming,
    Pose::FallFlying,
    Pose::Sleeping,
];

/// Profile properties from their JSON (`[{"name", "value", "signature"}]`).
fn parse_properties(json: &str) -> Result<Vec<ProfileProperty>> {
    if json.trim().is_empty() {
        return Ok(Vec::new());
    }
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|_| status::INVALID_ARGUMENT)?;
    let list = value.as_array().ok_or(status::INVALID_ARGUMENT)?;
    if list.len() > MAX_PROPERTIES {
        return Err(status::INVALID_ARGUMENT);
    }
    list.iter()
        .map(|p| {
            let text = |key: &str| p.get(key).and_then(serde_json::Value::as_str);
            let (Some(name), Some(value)) = (text("name"), text("value")) else {
                return Err(status::INVALID_ARGUMENT);
            };
            Ok(ProfileProperty {
                name: name.to_owned(),
                value: value.to_owned(),
                signature: text("signature")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            })
        })
        .collect()
}

/// A mannequin's `profile` (`ResolvableProfile` NBT) of a game profile.
fn profile_tag(profile: &GameProfile) -> Tag {
    let mut c = Compound::new();
    c.insert("name", profile.name.as_str());
    let properties: Vec<Tag> = profile
        .properties
        .iter()
        .map(|p| {
            let mut t = Compound::new();
            t.insert("name", p.name.as_str());
            t.insert("value", p.value.as_str());
            if let Some(s) = &p.signature {
                t.insert("signature", s.as_str());
            }
            Tag::Compound(t)
        })
        .collect();
    if !properties.is_empty() {
        c.insert("properties", Tag::List(List(properties)));
    }
    Tag::Compound(c)
}

/// `npc_spawn`: a mob (its kind's behaviour, AI per [`npc_flag::AI`]) or a player NPC (a
/// mannequin with a player's movement speed and attack damage that clients see as a player).
pub(super) fn spawn_npc(w: &mut PluginWorld<'_>, npc: &NpcSpawn<'_>) -> Result<u128> {
    let name = qualified(npc.kind);
    let player = name == "minecraft:player";
    let kind = if player {
        Kind::Mannequin
    } else {
        Kind::by_name(&name).ok_or(status::INVALID_ARGUMENT)?
    };
    if kind == Kind::ArmorStand || EntityTypeId::by_name(&qualified(kind.name())).is_none() {
        return Err(status::INVALID_ARGUMENT);
    }
    let profile = if player {
        Some(GameProfile {
            name: npc.name.to_owned(),
            properties: parse_properties(npc.properties)?,
        })
    } else {
        None
    };
    if let Some(uuid) = npc.uuid
        && any_entity(w.0.entities(), uuid).is_ok()
    {
        return Err(status::INVALID_ARGUMENT);
    }
    let yaw = npc.yaw;
    let pitch = npc.pitch.clamp(-90.0, 90.0);
    let mut nbt = Compound::new();
    nbt.insert(
        "Rotation",
        Tag::List(List(vec![Tag::Float(yaw), Tag::Float(pitch)])),
    );
    nbt.insert("PersistenceRequired", Tag::Byte(1));
    if let Some(uuid) = npc.uuid {
        nbt.insert("UUID", vanillite_game::mob::nbt::uuid_tag(uuid));
    }
    if let Some(profile) = &profile {
        nbt.insert("profile", profile_tag(profile));
        nbt.insert("hide_description", Tag::Byte(1));
    }
    let uuid = spawn_entity(w, kind.name(), npc.pos, &nbt)?;
    let entities = w.0.entities_mut();
    let id = any_entity(entities, uuid)?;
    entities.npcs.insert(
        id,
        Npc {
            ai: npc.flags & npc_flag::AI != 0,
            player: profile.map(|profile| {
                Box::new(NpcPlayer {
                    profile,
                    listed: npc.flags & npc_flag::LISTED != 0,
                })
            }),
        },
    );
    if player {
        if let Some(m) = entities.mob_mut(id) {
            m.persistent = true;
        }
        // `Player.createAttributes`: a player walks at 0.1 and hits with 1.
        let _ = vanillite_game::effect::attribute_map::set_base(
            entities,
            id,
            Attribute::MOVEMENT_SPEED,
            0.1,
            false,
        );
        if let Some(m) = entities.mob_mut(id) {
            m.attrs.movement_speed = 0.1;
            m.attrs.attack_damage = 1.0;
            // A mannequin has no follow range; a player NPC finds paths as far as a mob does.
            m.attrs.follow_range = PLAYER_FOLLOW_RANGE;
        }
    }
    if let Some(mut e) = entities.store.get_mut(id) {
        e.set_rot(Rotation {
            y_rot: yaw,
            x_rot: pitch,
            y_head_rot: yaw,
        });
        e.mark_data_dirty();
    }
    if let Some(m) = entities.mob_mut(id) {
        m.y_body_rot = yaw;
    }
    Ok(uuid)
}

/// `npc_set_profile`: the new profile, then the player again for everyone who sees it.
pub(super) fn set_profile(
    w: &mut PluginWorld<'_>,
    npc: u128,
    name: &str,
    properties: &str,
) -> Result<()> {
    let properties = parse_properties(properties)?;
    let id = any_entity(w.0.entities(), npc)?;
    let profile = GameProfile {
        name: name.to_owned(),
        properties,
    };
    let tag = profile_tag(&profile);
    let entities = w.0.entities_mut();
    let player = entities
        .npc_mut(id)
        .and_then(|n| n.player.as_mut())
        .ok_or(status::INVALID_ARGUMENT)?;
    if player.profile == profile {
        return Ok(());
    }
    player.profile = profile;
    if let Some(m) = entities.mob_mut(id) {
        vanillite_game::decoration::stand::state_mut(m).profile = tag;
    }
    respawn_for_viewers(w, id);
    Ok(())
}

/// Sends an entity again to the players that see it (remove, then its spawn with the pairing
/// data), as a changed skin needs.
fn respawn_for_viewers(w: &mut PluginWorld<'_>, id: EntityId) {
    let viewers = w.0.seen_by(id).to_vec();
    if viewers.is_empty() {
        return;
    }
    let entities = w.0.entities();
    let Some(e) = entities.store.get(id) else {
        return;
    };
    let rot = e.rot();
    let spawn = EntityUpdate::Spawn {
        kind: e.kind(),
        uuid: e.uuid(),
        pos: e.pos(),
        velocity: e.velocity(),
        y_rot: vanillite_base::math::pack_degrees(rot.y_rot),
        x_rot: vanillite_base::math::pack_degrees(rot.x_rot),
        y_head_rot: vanillite_base::math::pack_degrees(rot.y_head_rot),
    };
    let mut out = TrackerOutput::default();
    let span = out.push_viewer_list(&viewers, None);
    out.push(id, e.network_id(), EntityUpdate::Remove, span);
    out.push(id, e.network_id(), spawn, span);
    for message in out.messages() {
        let Some(packets) = vanillite_game::player::encode::encode_update(message, entities) else {
            continue;
        };
        for &viewer in &viewers {
            if let Some(p) = entities.player(viewer) {
                for packet in &packets {
                    p.connection.sink.send_shared(packet);
                }
            }
        }
    }
}

/// A mob of a UUID: `INVALID_ARGUMENT` for another entity.
fn mob_id(entities: &Entities, uuid: u128) -> Result<EntityId> {
    let id = any_entity(entities, uuid)?;
    if entities.mob(id).is_some() {
        Ok(id)
    } else {
        Err(status::INVALID_ARGUMENT)
    }
}

/// `mob_move_to`: `MoveControl.setWantedPosition` for the mob's next AI tick.
pub(super) fn move_to(w: &mut PluginWorld<'_>, mob: u128, to: [f64; 3], speed: f64) -> Result<()> {
    let pos = position(to)?;
    let entities = w.0.entities_mut();
    let id = mob_id(entities, mob)?;
    let m = entities.mob_mut(id).ok_or(status::NOT_FOUND)?;
    m.move_ctl.set_wanted_position(pos, speed);
    Ok(())
}

/// `entity_attack`: `Mob.doHurtTarget` with the swing of the main hand.
pub(super) fn attack(w: &mut PluginWorld<'_>, mob: u128, target: u128) -> Result<bool> {
    let id = mob_id(w.0.entities(), mob)?;
    let target = any_entity(w.0.entities(), target)?;
    let dimension = w.0.dimension().to_owned();
    Ok(WorldSurvival::with_entities(
        w.0.level_mut(),
        w.1,
        &dimension,
        |level, ents, env, cx| {
            let mut t = Tick {
                level,
                ents,
                env,
                cx,
                id,
            };
            if !t.exists() {
                return false;
            }
            vanillite_game::mob::brain::behavior::swing(&mut t, false);
            t.exists() && vanillite_game::mob::combat::mob_attack(&mut t, target)
        },
    ))
}

/// The ABI 1.27 properties of `entity_get`; `None` for the others.
pub(super) fn get(entities: &Entities, id: EntityId, prop: u32) -> Option<Result<f64>> {
    use entity_prop as p;
    let e = entities.store.get(id)?;
    let rot = e.rot();
    Some(match prop {
        p::YAW => Ok(f64::from(rot.y_rot)),
        p::PITCH => Ok(f64::from(rot.x_rot)),
        p::HEAD_YAW => Ok(f64::from(rot.y_head_rot)),
        p::BODY_YAW => match entities.mob(id) {
            Some(m) => Ok(f64::from(m.y_body_rot)),
            None => match entities.player(id) {
                Some(_) => Ok(f64::from(rot.y_rot)),
                None => Err(status::INVALID_ARGUMENT),
            },
        },
        p::POSE => Ok(f64::from(vanillite_game::player::encode::pose_id(e.pose()))),
        p::NPC_AI => entities
            .npc(id)
            .map(|n| f64::from(u8::from(n.ai)))
            .ok_or(status::INVALID_ARGUMENT),
        p::NPC_LISTED => entities
            .npc_player(id)
            .map(|n| f64::from(u8::from(n.listed)))
            .ok_or(status::INVALID_ARGUMENT),
        p::NAVIGATING => entities
            .mob(id)
            .map(|m| f64::from(u8::from(m.nav.is_in_progress())))
            .ok_or(status::INVALID_ARGUMENT),
        p::JUMP => Ok(0.0),
        _ => return None,
    })
}

/// The ABI 1.27 properties of `entity_set`; `None` for the others.
pub(super) fn set(
    w: &mut PluginWorld<'_>,
    id: EntityId,
    prop: u32,
    value: f64,
) -> Option<Result<()>> {
    use entity_prop as p;
    if !matches!(
        prop,
        p::YAW
            | p::PITCH
            | p::HEAD_YAW
            | p::BODY_YAW
            | p::POSE
            | p::NPC_AI
            | p::NPC_LISTED
            | p::NAVIGATING
            | p::JUMP
    ) {
        return None;
    }
    Some(set_known(w, id, prop, value))
}

fn set_known(w: &mut PluginWorld<'_>, id: EntityId, prop: u32, value: f64) -> Result<()> {
    use entity_prop as p;
    let entities = w.0.entities_mut();
    let is_player = entities.player(id).is_some();
    match prop {
        p::YAW | p::PITCH | p::HEAD_YAW if !is_player => {
            let mut v = float(value, f32::MIN..=f32::MAX)?;
            if prop == p::PITCH {
                v = v.clamp(-90.0, 90.0);
            } else {
                v = vanillite_base::math::wrap_degrees_f(v);
            }
            let mut e = entities.store.get_mut(id).ok_or(status::NOT_FOUND)?;
            let mut rot = e.as_ref().rot();
            match prop {
                p::YAW => rot.y_rot = v,
                p::PITCH => rot.x_rot = v,
                _ => rot.y_head_rot = v,
            }
            e.set_rot(rot);
            Ok(())
        }
        p::BODY_YAW if !is_player => {
            let v = vanillite_base::math::wrap_degrees_f(float(value, f32::MIN..=f32::MAX)?);
            let m = entities.mob_mut(id).ok_or(status::INVALID_ARGUMENT)?;
            m.y_body_rot = v;
            Ok(())
        }
        p::POSE => {
            let pose = usize::try_from(whole(value, 0..=17)?)
                .ok()
                .and_then(|i| POSES.get(i).copied())
                .ok_or(status::INVALID_ARGUMENT)?;
            let mannequin = entities.mob(id).is_some_and(|m| m.kind == Kind::Mannequin);
            if entities.npc(id).is_none() && !mannequin {
                return Err(status::INVALID_ARGUMENT);
            }
            if mannequin {
                if !MANNEQUIN_POSES.contains(&pose) {
                    return Err(status::INVALID_ARGUMENT);
                }
                let m = entities.mob_mut(id).ok_or(status::NOT_FOUND)?;
                vanillite_game::decoration::stand::state_mut(m).mannequin_pose = pose;
                let dims = vanillite_game::mob::kinds::mob_dimensions(m);
                let mut e = entities.store.get_mut(id).ok_or(status::NOT_FOUND)?;
                e.set_pose(pose);
                if e.as_ref().dims() != dims {
                    e.set_dims(dims);
                }
            } else {
                let mut e = entities.store.get_mut(id).ok_or(status::NOT_FOUND)?;
                e.set_pose(pose);
            }
            Ok(())
        }
        p::NPC_AI => {
            let on = whole(value, 0..=1)? == 1;
            let npc = entities.npc_mut(id).ok_or(status::INVALID_ARGUMENT)?;
            npc.ai = on;
            if !on && let Some(m) = entities.mob_mut(id) {
                m.nav.stop();
            }
            Ok(())
        }
        p::NPC_LISTED => {
            let on = whole(value, 0..=1)? == 1;
            let uuid = entities.store.get(id).ok_or(status::NOT_FOUND)?.uuid();
            let player = entities
                .npc_mut(id)
                .and_then(|n| n.player.as_mut())
                .ok_or(status::INVALID_ARGUMENT)?;
            if player.listed == on {
                return Ok(());
            }
            player.listed = on;
            let update = vanillite_game::npc::info_update(uuid, player);
            crate::border::broadcast_world(entities.players.iter(), &update);
            Ok(())
        }
        p::JUMP => {
            if whole(value, 0..=1)? == 1 {
                let m = entities.mob_mut(id).ok_or(status::INVALID_ARGUMENT)?;
                // `JumpControl.jump`.
                m.jump = true;
            }
            Ok(())
        }
        _ => Err(status::INVALID_ARGUMENT),
    }
}
