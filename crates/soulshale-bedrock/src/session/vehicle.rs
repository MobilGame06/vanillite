//! Riding: Java passengers as Bedrock entity links, the movement keys, the vehicle the client
//! steers (boats, horses and the like move where the client predicts them, like on Java) and
//! leaving a vehicle.

use vanillite_protocol::packets::play::clientbound as pcb;
use vanillite_protocol::packets::play::serverbound as psb;

use super::{Session, rid, uid};
use crate::num::f32_of;
use crate::packets::{self as bp, id, input};

/// Most passengers of one vehicle tracked (Vanilla vehicles carry at most a few).
const MAX_PASSENGERS: usize = 16;

/// The Java movement keys of a `player_auth_input`.
pub(super) fn keys(i: &bp::AuthInput, jump: bool, shift: bool, sprint: bool) -> psb::Input {
    const DEAD_ZONE: f32 = 0.01;
    let [x, y] = i.move_vector;
    psb::Input {
        forward: y > DEAD_ZONE
            || i.has(input::UP)
            || i.has(input::UP_LEFT)
            || i.has(input::UP_RIGHT),
        backward: y < -DEAD_ZONE || i.has(input::DOWN),
        left: x > DEAD_ZONE || i.has(input::LEFT) || i.has(input::UP_LEFT),
        right: x < -DEAD_ZONE || i.has(input::RIGHT) || i.has(input::UP_RIGHT),
        jump,
        shift,
        sprint,
    }
}

/// Whether the client moves a vehicle of this Java type itself (`isControlledByClient`
/// vehicles: boats and rafts, horses and the other steerable mounts).
fn client_moved(java: &str) -> bool {
    let base = java.strip_prefix("minecraft:").unwrap_or(java);
    base.ends_with("_boat")
        || base.ends_with("_raft")
        || matches!(
            base,
            "horse"
                | "donkey"
                | "mule"
                | "skeleton_horse"
                | "zombie_horse"
                | "camel"
                | "camel_husk"
                | "pig"
                | "strider"
                | "happy_ghast"
                | "nautilus"
                | "zombie_nautilus"
        )
}

/// Mounts that jump or dash with a held jump key (`PlayerRideableJumping`: horses, camels,
/// nautiluses).
fn jumping_mount(java: &str) -> bool {
    let base = java.strip_prefix("minecraft:").unwrap_or(java);
    matches!(
        base,
        "horse"
            | "donkey"
            | "mule"
            | "skeleton_horse"
            | "zombie_horse"
            | "camel"
            | "camel_husk"
            | "nautilus"
            | "zombie_nautilus"
    )
}

/// The Java client's charge of a mount jump (`LocalPlayer.jumpRidingTicks`/`Scale`).
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct RideJump {
    ticks: i32,
    scale: f32,
    held: bool,
}

impl RideJump {
    /// One client tick with the jump key `held`; the jump strength (0-100) when released.
    fn tick(&mut self, held: bool) -> Option<i32> {
        if self.ticks < 0 {
            self.ticks = self.ticks.saturating_add(1);
            if self.ticks == 0 {
                self.scale = 0.0;
            }
        }
        let was = std::mem::replace(&mut self.held, held);
        if was && !held {
            self.ticks = -10;
            return Some(crate::num::f32_to_i32((self.scale * 100.0).floor()));
        }
        if !was && held {
            self.ticks = 0;
            self.scale = 0.0;
        } else if held {
            self.ticks = self.ticks.saturating_add(1);
            self.scale = if self.ticks < 10 {
                crate::num::f32_of(f64::from(self.ticks) * 0.1)
            } else {
                0.8 + 2.0 / crate::num::f32_of(f64::from(self.ticks.saturating_sub(9))) * 0.1
            };
        }
        None
    }
}

fn is_boat(java: &str) -> bool {
    java.ends_with("_boat") || java.ends_with("_raft")
}

impl Session {
    /// Bedrock unique id of a Java entity id (the own player keeps its first id).
    fn unique(&self, java: i32) -> i64 {
        match &self.world {
            Some(w) if java == w.java_id => uid(w.entity_id),
            _ => uid(java),
        }
    }

    /// Whether the own player rides something.
    pub(super) fn riding(&self) -> bool {
        self.world.as_ref().is_some_and(|w| w.vehicle.is_some())
    }

    /// `set_passengers`: links to add and remove; the first passenger steers.
    pub(super) fn java_passengers(&mut self, vehicle: i32, mut passengers: Vec<i32>) {
        passengers.truncate(MAX_PASSENGERS);
        let Some(w) = &mut self.world else {
            return;
        };
        let old = if passengers.is_empty() {
            w.passengers.remove(&vehicle)
        } else {
            w.passengers.insert(vehicle, passengers.clone())
        }
        .unwrap_or_default();
        let own = w.java_id;
        if passengers.contains(&own) {
            w.vehicle = Some(vehicle);
        } else if w.vehicle == Some(vehicle) {
            w.vehicle = None;
            w.predicted_vehicle = None;
        }
        let mut links: Vec<(i32, u8)> = old
            .iter()
            .filter(|p| !passengers.contains(p))
            .map(|&p| (p, 0))
            .collect();
        for (i, &p) in passengers.iter().enumerate() {
            let kind = if i == 0 { 1 } else { 2 };
            let old_kind = old
                .iter()
                .position(|&o| o == p)
                .map(|j| if j == 0 { 1 } else { 2 });
            if old_kind != Some(kind) {
                links.push((p, kind));
            }
        }
        for &(p, kind) in &links {
            if let Some(e) = w.entities.get_mut(&p) {
                e.riding = kind != 0;
            }
        }
        let ridden = self.unique(vehicle);
        for (p, kind) in links {
            let rider = self.unique(p);
            self.send(
                id::SET_ACTOR_LINK,
                &bp::set_actor_link(ridden, rider, kind, false),
            );
            if p != own {
                self.send_actor_flags(p);
            }
        }
    }

    /// The server's position of the vehicle the client moves (a correction).
    pub(super) fn java_move_vehicle(&mut self, m: &pcb::MoveVehicleBack) {
        let Some(vehicle) = self.world.as_ref().and_then(|w| w.vehicle) else {
            return;
        };
        let pos = [m.position.x, m.position.y, m.position.z].map(f32_of);
        let runtime = self.actor(vehicle);
        self.send(
            id::MOVE_ACTOR_ABSOLUTE,
            &bp::move_actor_absolute(runtime, false, true, pos, [m.x_rot, m.y_rot, m.y_rot]),
        );
    }

    /// Whether the server's moves of `java` are left out (the client moves it itself).
    pub(super) fn client_moves(&self, java: i32) -> bool {
        self.world
            .as_ref()
            .is_some_and(|w| w.predicted_vehicle == Some(java))
    }

    /// While riding: the steered vehicle's position and paddles from the client's prediction.
    pub(super) fn steer_vehicle(&mut self, i: &bp::AuthInput, rotation: Option<[f32; 2]>) {
        let Some(w) = &mut self.world else {
            return;
        };
        let Some(vehicle) = w.vehicle else {
            return;
        };
        let steers = w
            .passengers
            .get(&vehicle)
            .and_then(|p| p.first())
            .is_some_and(|&p| p == w.java_id);
        let java = w
            .entities
            .get(&vehicle)
            .map_or("", |e| super::play::java_type_name(e.java_type));
        let predicted = steers && client_moved(java) && i.has(input::CLIENT_PREDICTED_VEHICLE);
        w.predicted_vehicle = predicted.then_some(vehicle);
        let (true, Some([pitch, yaw])) = (predicted, rotation) else {
            return;
        };
        let boat = is_boat(java);
        let jump = if jumping_mount(java) {
            w.ride_jump
                .tick(i.has(input::JUMPING) || i.has(input::JUMP_DOWN))
                .filter(|&s| s > 0)
        } else {
            w.ride_jump = RideJump::default();
            None
        };
        let entity_id = w.java_id;
        if let Some(data) = jump {
            // Released: the Java client sends the jump's strength.
            self.java_send(&psb::PlayerCommand {
                entity_id,
                action: psb::PlayerAction::StartRidingJump,
                data,
            });
        }
        let Some(w) = &mut self.world else {
            return;
        };
        // In a predicted vehicle the input position is the vehicle's.
        let pos = i.position.map(f64::from);
        if let Some(e) = w.entities.get_mut(&vehicle) {
            e.pos = pos;
        }
        self.java_send(&psb::MoveVehicle {
            x: pos[0],
            y: pos[1],
            z: pos[2],
            // Bedrock boats face 90 degrees off the Java ones.
            y_rot: if boat { yaw - 90.0 } else { yaw },
            x_rot: pitch,
            on_ground: i.has(input::VERTICAL_COLLISION),
        });
        if boat {
            self.java_send(&psb::PaddleBoat {
                left: i.has(input::PADDLING_LEFT),
                right: i.has(input::PADDLING_RIGHT),
            });
        }
    }

    /// A Java attribute of another entity: speed, jump strength and maximum health of a mount
    /// the client moves (it predicts the ride with them; Bedrock shows the mount's health).
    pub(super) fn mount_attribute(&mut self, java: i32, name: &str, value: f32) {
        let Some(e) = self.world.as_mut().and_then(|w| w.entities.get_mut(&java)) else {
            return;
        };
        if !client_moved(super::play::java_type_name(e.java_type)) {
            return;
        }
        let (name, max) = match name {
            "minecraft:movement_speed" => ("minecraft:movement", f32::MAX),
            "minecraft:jump_strength" => ("minecraft:horse.jump_strength", 2.0),
            _ => {
                e.max_health = value.clamp(1.0, 1024.0);
                return;
            }
        };
        let attribute = bp::Attribute {
            name,
            min: 0.0,
            max,
            value: value.clamp(0.0, max),
            default: value.clamp(0.0, max),
        };
        self.send(
            id::UPDATE_ATTRIBUTES,
            &bp::update_attributes(rid(java), &[attribute]),
        );
    }

    /// The health of another entity (entity data): shown for mounts as their health bar.
    pub(super) fn mount_health(&mut self, java: i32, health: f32) {
        let Some(e) = self.world.as_ref().and_then(|w| w.entities.get(&java)) else {
            return;
        };
        if !client_moved(super::play::java_type_name(e.java_type)) {
            return;
        }
        let max = if e.max_health > 0.0 {
            e.max_health
        } else {
            health.max(1.0)
        };
        let attribute = bp::Attribute {
            name: "minecraft:health",
            min: 0.0,
            max,
            value: health.clamp(0.0, max),
            default: max,
        };
        self.send(
            id::UPDATE_ATTRIBUTES,
            &bp::update_attributes(rid(java), &[attribute]),
        );
    }

    /// `interact` leave vehicle: Java dismounts with the sneak key.
    pub(super) fn leave_vehicle(&mut self) {
        let Some(w) = &mut self.world else {
            return;
        };
        if w.vehicle.is_none() {
            return;
        }
        let keys = psb::Input {
            shift: true,
            ..w.input
        };
        w.input = keys;
        self.java_send(&psb::PlayerInput(keys));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steerable_vehicles() {
        assert!(client_moved("minecraft:oak_boat"));
        assert!(client_moved("minecraft:bamboo_chest_raft"));
        assert!(client_moved("minecraft:horse"));
        assert!(!client_moved("minecraft:minecart"));
        assert!(!client_moved("minecraft:llama"));
        assert!(is_boat("minecraft:spruce_chest_boat"));
    }

    #[test]
    fn mount_jump_charges_like_java() {
        let mut j = RideJump::default();
        assert_eq!(j.tick(true), None);
        for _ in 0..5 {
            assert_eq!(j.tick(true), None);
        }
        // Five held ticks after the press: half strength.
        assert_eq!(j.tick(false), Some(50));
        // Released: no second jump while cooling down.
        assert_eq!(j.tick(false), None);
    }
}
