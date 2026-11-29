//! The anti-cheat queries of plugin ABI 1.27: block collision boxes, box checks and movement
//! collision with the physics the server's own movement check uses
//! ([`vanillite_game::mob::physics`]), and a player's movement state. Reads only: they work on
//! a world's owner and inside hooks that lend the level.

use super::ReadWorld;
use vanillite_abi::{self as abi, box_hit, move_flag, player_flag, status};
use vanillite_base::{Aabb, Vec3};
use vanillite_game::mob::physics::{self, Blocks, Collider};
use vanillite_world::entity::EntityFlags;

type Result<T> = std::result::Result<T, i32>;

fn to_aabb(b: [f64; 6]) -> Aabb {
    Aabb::new(b[0], b[1], b[2], b[3], b[4], b[5])
}

/// The border's collision boxes for an entity box `area`, cut to `area`.
fn border_boxes(blocks: &dyn Blocks, area: &Aabb, out: &mut Vec<[f64; 6]>) {
    let Some(border) = blocks.border() else {
        return;
    };
    let mut colliders = Vec::new();
    physics::border_boxes(border, area, area, &mut colliders);
    for c in colliders {
        if let Collider::Box(b) = c
            && b.intersects(area)
        {
            out.push([
                b.min_x.max(area.min_x),
                b.min_y.max(area.min_y),
                b.min_z.max(area.min_z),
                b.max_x.min(area.max_x),
                b.max_y.min(area.max_y),
                b.max_z.min(area.max_z),
            ]);
        }
    }
}

/// `collision_boxes`.
pub(super) fn collision_boxes(
    w: &impl ReadWorld,
    area: [f64; 6],
    border: bool,
    out: &mut Vec<[f64; 6]>,
) -> Result<()> {
    let level = w.level()?;
    let area = to_aabb(area);
    let mut boxes = Vec::new();
    physics::block_boxes(level, &area, &mut boxes);
    out.extend(
        boxes
            .iter()
            .map(|b| [b.min_x, b.min_y, b.min_z, b.max_x, b.max_y, b.max_z]),
    );
    if border {
        border_boxes(level, &area, out);
    }
    Ok(())
}

/// `box_check`.
pub(super) fn box_check(w: &impl ReadWorld, area: [f64; 6], border: bool) -> Result<u32> {
    let level = w.level()?;
    let area = to_aabb(area);
    let mut hit = 0;
    let mut borders = Vec::new();
    if border {
        border_boxes(level, &area, &mut borders);
    }
    // The border's boxes count like blocks: touching faces do not collide.
    let border_overlaps = borders.iter().any(|b| {
        b[3] - 1.0e-7 > area.min_x
            && b[0] + 1.0e-7 < area.max_x
            && b[5] - 1.0e-7 > area.min_z
            && b[2] + 1.0e-7 < area.max_z
    });
    if border_overlaps || !physics::no_collision(level, &area, &mut Vec::new()) {
        hit |= box_hit::COLLISION;
    }
    if physics::contains_any_liquid(level, &area) {
        hit |= box_hit::LIQUID;
    }
    Ok(hit)
}

/// `collide_move`: `Entity.collide` as the server's movement check runs it for players.
pub(super) fn collide_move(
    w: &impl ReadWorld,
    bounds: [f64; 6],
    [x, y, z]: [f64; 3],
    step_height: f32,
    on_ground: bool,
) -> Result<([f64; 3], u32)> {
    let level = w.level()?;
    let wanted = Vec3::new(x, y, z);
    let moved = physics::collide(
        level,
        to_aabb(bounds),
        wanted,
        step_height,
        on_ground,
        &mut Vec::new(),
    );
    let mut flags = 0;
    if moved.x != wanted.x {
        flags |= move_flag::COLLIDED_X | move_flag::HORIZONTAL_COLLISION;
    }
    if moved.z != wanted.z {
        flags |= move_flag::COLLIDED_Z | move_flag::HORIZONTAL_COLLISION;
    }
    if moved.y != wanted.y {
        flags |= move_flag::COLLIDED_Y;
        if wanted.y < 0.0 {
            flags |= move_flag::ON_GROUND;
        }
    }
    Ok(([moved.x, moved.y, moved.z], flags))
}

/// `player_state`: the entity's part always, the player data's part (`DETAILED`) when the
/// player's data is in the world (not while its packets are handled).
pub(super) fn player_state(w: &impl ReadWorld, player: u128) -> Result<abi::PlayerState> {
    let entities = w.entities()?;
    let id = entities.player_by_uuid(player).ok_or(status::NOT_FOUND)?;
    let e = entities.store.get(id).ok_or(status::NOT_FOUND)?;
    let vec = |v: Vec3| abi::Vec3 {
        x: v.x,
        y: v.y,
        z: v.z,
    };
    let b = e.aabb();
    let f = e.flags();
    let mut flags = 0;
    for (have, bit) in [
        (EntityFlags::ON_GROUND, player_flag::ON_GROUND),
        (EntityFlags::SPRINTING, player_flag::SPRINTING),
        (EntityFlags::CROUCHING, player_flag::SNEAKING),
        (EntityFlags::SWIMMING, player_flag::SWIMMING),
        (EntityFlags::FALL_FLYING, player_flag::FALL_FLYING),
        (EntityFlags::PASSENGER, player_flag::PASSENGER),
    ] {
        if f.contains(have) {
            flags |= bit;
        }
    }
    let rot = e.rot();
    let mut state = abi::PlayerState {
        size: abi::size_of::<abi::PlayerState>(),
        flags,
        pos: vec(e.pos()),
        bounds: abi::Aabb {
            min: vec(Vec3::new(b.min_x, b.min_y, b.min_z)),
            max: vec(Vec3::new(b.max_x, b.max_y, b.max_z)),
        },
        velocity: vec(e.velocity()),
        yaw: rot.y_rot,
        pitch: rot.x_rot,
        fall_distance: 0.0,
        attack_strength: 0.0,
        input: 0,
        teleport_id: -1,
    };
    if let Some(p) = entities.player(id) {
        let movement = &p.connection.movement;
        state.flags |= player_flag::DETAILED;
        if p.survival.flying {
            state.flags |= player_flag::FLYING;
        }
        if let Some((teleport, _)) = movement.pending_teleport() {
            state.flags |= player_flag::AWAITING_TELEPORT;
            state.teleport_id = teleport;
        }
        if movement.has_client_loaded() {
            state.flags |= player_flag::CLIENT_LOADED;
        }
        state.fall_distance = p.survival.fall_distance;
        state.attack_strength =
            vanillite_game::mob::attack::attack_strength_scale(entities, id, 0.5);
        let i = p.connection.vehicle.input;
        for (on, bit) in [
            (i.forward, abi::input_key::FORWARD),
            (i.backward, abi::input_key::BACKWARD),
            (i.left, abi::input_key::LEFT),
            (i.right, abi::input_key::RIGHT),
            (i.jump, abi::input_key::JUMP),
            (i.shift, abi::input_key::SHIFT),
            (i.sprint, abi::input_key::SPRINT),
        ] {
            if on {
                state.input |= bit;
            }
        }
    }
    Ok(state)
}
