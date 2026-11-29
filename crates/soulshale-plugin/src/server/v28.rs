//! Functions added with ABI 1.28 for anti-cheat plugins: collision queries with the server's
//! own physics, a player's movement state, what the server knows about a client, and
//! transactions (a `ping` the client answers once it has handled every packet before it).

use std::ffi::c_void;
use std::time::Duration;

use soulshale_abi::{self as abi, Status, status};

use super::{Ctx, Server};
use crate::ffi::guard;
use crate::types::{Error, Uuid, Vec3, World};

/// An axis-aligned box in world coordinates. Since ABI 1.28.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Aabb {
    /// The lowest corner.
    pub min: Vec3,
    /// The highest corner.
    pub max: Vec3,
}

impl Aabb {
    /// The box from `min` to `max`.
    pub fn new(min: Vec3, max: Vec3) -> Aabb {
        Aabb { min, max }
    }

    /// An entity's box with its feet at `pos` (`EntityDimensions.makeBoundingBox`).
    pub fn at_feet(pos: Vec3, width: f64, height: f64) -> Aabb {
        let half = width / 2.0;
        Aabb {
            min: Vec3 {
                x: pos.x - half,
                y: pos.y,
                z: pos.z - half,
            },
            max: Vec3 {
                x: pos.x + half,
                y: pos.y + height,
                z: pos.z + half,
            },
        }
    }

    /// The box moved by `d`.
    pub fn offset(self, d: Vec3) -> Aabb {
        let add = |v: Vec3| Vec3 {
            x: v.x + d.x,
            y: v.y + d.y,
            z: v.z + d.z,
        };
        Aabb {
            min: add(self.min),
            max: add(self.max),
        }
    }

    /// The box grown by `x`, `y` and `z` on each side (negative values shrink it).
    pub fn inflate(self, x: f64, y: f64, z: f64) -> Aabb {
        Aabb {
            min: Vec3 {
                x: self.min.x - x,
                y: self.min.y - y,
                z: self.min.z - z,
            },
            max: Vec3 {
                x: self.max.x + x,
                y: self.max.y + y,
                z: self.max.z + z,
            },
        }
    }

    /// The distance from `point` to the nearest point of the box (0 inside), as reach checks
    /// measure it from a player's eyes to a target's box.
    pub fn distance_to(&self, point: Vec3) -> f64 {
        let axis = |v: f64, lo: f64, hi: f64| (lo - v).max(0.0).max(v - hi);
        let dx = axis(point.x, self.min.x, self.max.x);
        let dy = axis(point.y, self.min.y, self.max.y);
        let dz = axis(point.z, self.min.z, self.max.z);
        (dx * dx + dy * dy + dz * dz).sqrt()
    }

    pub(crate) fn to_abi(self) -> abi::Aabb {
        abi::Aabb {
            min: self.min.to_abi(),
            max: self.max.to_abi(),
        }
    }

    pub(crate) fn from_abi(b: abi::Aabb) -> Aabb {
        Aabb {
            min: Vec3::from_abi(b.min),
            max: Vec3::from_abi(b.max),
        }
    }
}

/// What a box overlaps ([`Ctx::box_check`]). Since ABI 1.28.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct BoxCheck {
    /// A block's collision shape (or the world border) overlaps it; touching faces do not
    /// count (Vanilla's `noCollision` is false).
    pub collision: bool,
    /// A block it touches holds a fluid (`containsAnyLiquid`).
    pub liquid: bool,
}

/// What is left of a movement after the collisions ([`Ctx::collide_move`]). Since ABI 1.28.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Collided {
    /// The movement that is left, including a step up.
    pub movement: Vec3,
    /// It ends on the ground (`verticalCollisionBelow`).
    pub on_ground: bool,
    /// Cut along X.
    pub x: bool,
    /// Cut along Y.
    pub y: bool,
    /// Cut along Z.
    pub z: bool,
}

impl Collided {
    /// Cut along X or Z (`horizontalCollision`).
    pub fn horizontal(&self) -> bool {
        self.x || self.z
    }
}

/// The keys of a client's last `player_input`. Since ABI 1.28.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Input {
    /// Forward.
    pub forward: bool,
    /// Backward.
    pub backward: bool,
    /// Left.
    pub left: bool,
    /// Right.
    pub right: bool,
    /// Jump.
    pub jump: bool,
    /// Sneak.
    pub sneak: bool,
    /// Sprint.
    pub sprint: bool,
}

/// The part of [`PlayerState`] that needs the player's data: not readable while the server
/// handles that player's packets (events fired from a packet, such as `on_player_move`).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct PlayerDetails {
    /// Flying (`Abilities.flying`).
    pub flying: bool,
    /// The id of the teleport the client has not confirmed yet; its moves are ignored until
    /// then.
    pub awaiting_teleport: Option<i32>,
    /// The client has loaded the world after joining or respawning.
    pub client_loaded: bool,
    /// The distance fallen since it last stood on the ground.
    pub fall_distance: f64,
    /// The attack strength an attack would have now, 0 to 1.
    pub attack_strength: f32,
    /// The keys of the client's last `player_input`.
    pub input: Input,
}

/// A player's movement state as the server holds it ([`Ctx::player_state`]). Since ABI 1.28.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct PlayerState {
    /// Position of the feet.
    pub pos: Vec3,
    /// The bounding box in its current pose.
    pub bounds: Aabb,
    /// Motion in blocks per tick.
    pub velocity: Vec3,
    /// Yaw in degrees.
    pub yaw: f32,
    /// Pitch in degrees.
    pub pitch: f32,
    /// On the ground (the last accepted move's claim).
    pub on_ground: bool,
    /// Sprinting.
    pub sprinting: bool,
    /// The sneak key is held.
    pub sneaking: bool,
    /// Swimming.
    pub swimming: bool,
    /// Gliding with an elytra.
    pub fall_flying: bool,
    /// Riding a vehicle.
    pub passenger: bool,
    /// What needs the player's data, when it was readable.
    pub details: Option<PlayerDetails>,
}

/// The edition of a client. Since ABI 1.28.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Edition {
    /// Java Edition.
    #[default]
    Java,
    /// Bedrock Edition, through the server's Bedrock frontend.
    Bedrock,
}

/// The input mode of a Bedrock client. Since ABI 1.28.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum InputMode {
    /// Not known (Java clients do not tell).
    #[default]
    Unknown,
    /// Mouse and keyboard.
    Mouse,
    /// Touch screen.
    Touch,
    /// Gamepad.
    Gamepad,
    /// Motion controller (VR).
    MotionController,
}

/// What the server knows about a player's client ([`Server::client_info`]). Since ABI 1.28.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ClientInfo {
    /// Java or Bedrock.
    pub edition: Edition,
    /// The Java protocol version it speaks (older ones through the multi-version layer); for
    /// Bedrock clients the server's own, which the frontend speaks for them.
    pub protocol: i32,
    /// The game version's name, e.g. `1.20.4` or a Bedrock version such as `1.26.60`.
    pub version: String,
    /// The brand it sent (`minecraft:brand`, e.g. `vanilla`); empty when it sent none.
    pub brand: String,
    /// The multi-version layer translates for it.
    pub translated: bool,
    /// An in-process connection (a test bot, the Bedrock frontend): Java packets to it make no
    /// network round trip, so transactions measure nothing of the client.
    pub in_process: bool,
    /// A Bedrock client's input mode.
    pub input_mode: InputMode,
    /// A Bedrock client's `DeviceOS` number, 0 for Java.
    pub device_os: i32,
}

/// A client answered a transaction ([`Server::on_transaction`]). Since ABI 1.28.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transaction {
    /// The id [`Server::send_transaction`] or the packet event returned.
    pub id: i32,
    /// The player.
    pub player: Uuid,
    /// The connection.
    pub connection: u64,
    /// From when the server wrote it to the connection until the answer arrived.
    pub round_trip: Duration,
}

/// A registered transaction handler; remove it with [`Server::remove_transaction_handler`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TransactionHandler(pub u64);

type Handler = Box<dyn Fn(&Transaction) + Send + Sync>;

unsafe extern "C" fn on_transaction(
    user: *mut c_void,
    _ctx: *mut abi::Context,
    event: *const abi::TransactionEvent,
) -> Status {
    guard(|| {
        // SAFETY: `user` is the handler boxed in `Server::on_transaction`; the host keeps it
        // alive while calls run.
        let handler = unsafe { &*user.cast::<Handler>() };
        // SAFETY: the host passes a record valid for the call, or null.
        let Some(e) = (unsafe { event.as_ref() }) else {
            return status::INVALID_ARGUMENT;
        };
        if (e.size as usize) < size_of::<abi::TransactionEvent>() {
            return status::UNSUPPORTED;
        }
        handler(&Transaction {
            id: e.id,
            player: Uuid(e.player.to_u128()),
            connection: e.connection,
            round_trip: Duration::from_nanos(e.round_trip),
        });
        status::OK
    })
}

unsafe extern "C" fn drop_handler(user: *mut c_void) {
    let _ = guard(|| {
        // SAFETY: the box made in `Server::on_transaction`, freed once by the host.
        drop(unsafe { Box::from_raw(user.cast::<Handler>()) });
        status::OK
    });
}

impl Server {
    /// What the server knows about an online player's client. From any thread.
    pub fn client_info(&self, player: Uuid) -> Result<ClientInfo, Error> {
        let (api, id) = (self.api(), self.host().id);
        let mut version = vec![0u8; 64];
        let mut brand = vec![0u8; 64];
        loop {
            let mut out = abi::ClientInfo {
                size: abi::size_of::<abi::ClientInfo>(),
                edition: 0,
                protocol: 0,
                flags: 0,
                input_mode: 0,
                device_os: 0,
            };
            let mut v = abi::StrBuf {
                ptr: version.as_mut_ptr(),
                cap: version.len(),
                len: 0,
            };
            let mut b = abi::StrBuf {
                ptr: brand.as_mut_ptr(),
                cap: brand.len(),
                len: 0,
            };
            // SAFETY: valid host function, record and buffers.
            Error::check(unsafe {
                (api.client_info)(id, player.to_abi(), &mut out, &mut v, &mut b)
            })?;
            if v.len > version.len() || b.len > brand.len() {
                version.resize(v.len.max(version.len()), 0);
                brand.resize(b.len.max(brand.len()), 0);
                continue;
            }
            version.truncate(v.len);
            brand.truncate(b.len);
            return Ok(ClientInfo {
                edition: if out.edition == abi::client_edition::BEDROCK {
                    Edition::Bedrock
                } else {
                    Edition::Java
                },
                protocol: out.protocol,
                version: String::from_utf8_lossy(&version).into_owned(),
                brand: String::from_utf8_lossy(&brand).into_owned(),
                translated: out.flags & abi::client_flag::TRANSLATED != 0,
                in_process: out.flags & abi::client_flag::VIRTUAL != 0,
                input_mode: match out.input_mode {
                    abi::input_mode::MOUSE => InputMode::Mouse,
                    abi::input_mode::TOUCH => InputMode::Touch,
                    abi::input_mode::GAMEPAD => InputMode::Gamepad,
                    abi::input_mode::MOTION_CONTROLLER => InputMode::MotionController,
                    _ => InputMode::Unknown,
                },
                device_os: out.device_os,
            });
        }
    }

    /// Adds a transaction handler: it gets the answers to this plugin's transactions, on the
    /// network thread that reads them, before the client's packets after the answer are
    /// handled. Without a handler the server looks at no `ping` or `pong` packet.
    pub fn on_transaction(
        &self,
        handler: impl Fn(&Transaction) + Send + Sync + 'static,
    ) -> Result<TransactionHandler, Error> {
        let handler: Handler = Box::new(handler);
        let spec = abi::TransactionSpec {
            size: abi::size_of::<abi::TransactionSpec>(),
            run: on_transaction,
            drop: Some(drop_handler),
            user: Box::into_raw(Box::new(handler)).cast(),
        };
        let mut handle = 0;
        // SAFETY: valid host function, spec and output; the host frees `user` through `drop`
        // when it refuses the handler or removes it.
        Error::check(unsafe {
            (self.api().transaction_subscribe)(self.host().id, &spec, &mut handle)
        })?;
        Ok(TransactionHandler(handle))
    }

    /// Removes a transaction handler; calls that are running finish first.
    pub fn remove_transaction_handler(&self, handler: TransactionHandler) -> Result<(), Error> {
        // SAFETY: valid host function.
        Error::check(unsafe { (self.api().transaction_unsubscribe)(self.host().id, handler.0) })
    }

    /// Sends a transaction to a player, in order with the packets this thread sends, and
    /// returns its id; the answer comes to [`Server::on_transaction`]. Needs a handler.
    pub fn send_transaction(&self, player: Uuid) -> Result<i32, Error> {
        let mut id = 0;
        // SAFETY: valid host function and output.
        Error::check(unsafe {
            (self.api().transaction_send)(self.host().id, player.to_abi(), &mut id)
        })?;
        Ok(id)
    }
}

impl Ctx<'_> {
    /// The collision boxes of the blocks that intersect `area` (each side at most 64 blocks),
    /// as entities collide with them; with `border` the world border's too, cut to the area.
    /// On the world's owner, also inside events fired from a player's packets.
    pub fn collision_boxes(
        &mut self,
        world: World,
        area: Aabb,
        border: bool,
    ) -> Result<Vec<Aabb>, Error> {
        let (api, raw) = (self.api(), self.raw);
        let flags = if border { abi::collide_flag::BORDER } else { 0 };
        let mut out = vec![Aabb::default().to_abi(); 32];
        loop {
            let mut count = 0;
            // SAFETY: valid host function, context of this call and room for `out.len()`.
            Error::check(unsafe {
                (api.collision_boxes)(
                    raw,
                    world.0,
                    area.to_abi(),
                    flags,
                    out.as_mut_ptr(),
                    out.len(),
                    &mut count,
                )
            })?;
            if count <= out.len() {
                return Ok(out.iter().take(count).map(|b| Aabb::from_abi(*b)).collect());
            }
            out.resize(count, Aabb::default().to_abi());
        }
    }

    /// What `area` (each side at most 64 blocks) overlaps; with `border` the world border
    /// counts as a collision too.
    pub fn box_check(&mut self, world: World, area: Aabb, border: bool) -> Result<BoxCheck, Error> {
        let (api, raw) = (self.api(), self.raw);
        let flags = if border { abi::collide_flag::BORDER } else { 0 };
        let mut hit = 0;
        // SAFETY: valid host function, context of this call and output.
        Error::check(unsafe { (api.box_check)(raw, world.0, area.to_abi(), flags, &mut hit) })?;
        Ok(BoxCheck {
            collision: hit & abi::box_hit::COLLISION != 0,
            liquid: hit & abi::box_hit::LIQUID != 0,
        })
    }

    /// Collides `movement` of the box `bounds` with the world as Vanilla's `Entity.collide`
    /// (blocks, the world border, stepping up `step_height` blocks from the ground): the same
    /// physics the server's own movement check uses.
    pub fn collide_move(
        &mut self,
        world: World,
        bounds: Aabb,
        movement: Vec3,
        step_height: f32,
        on_ground: bool,
    ) -> Result<Collided, Error> {
        let (api, raw) = (self.api(), self.raw);
        let query = abi::MoveQuery {
            size: abi::size_of::<abi::MoveQuery>(),
            flags: if on_ground {
                abi::move_flag::ON_GROUND
            } else {
                0
            },
            bounds: bounds.to_abi(),
            movement: movement.to_abi(),
            step_height,
        };
        let mut out = abi::MoveResult {
            size: abi::size_of::<abi::MoveResult>(),
            flags: 0,
            movement: movement.to_abi(),
        };
        // SAFETY: valid host function, context of this call, query and output.
        Error::check(unsafe { (api.collide_move)(raw, world.0, &query, &mut out) })?;
        let bit = |b: u32| out.flags & b != 0;
        Ok(Collided {
            movement: Vec3::from_abi(out.movement),
            on_ground: bit(abi::move_flag::ON_GROUND),
            x: bit(abi::move_flag::COLLIDED_X),
            y: bit(abi::move_flag::COLLIDED_Y),
            z: bit(abi::move_flag::COLLIDED_Z),
        })
    }

    /// A player's movement state in `world`.
    pub fn player_state(&mut self, world: World, player: Uuid) -> Result<PlayerState, Error> {
        let (api, raw) = (self.api(), self.raw);
        let zero = Vec3::default().to_abi();
        let mut s = abi::PlayerState {
            size: abi::size_of::<abi::PlayerState>(),
            flags: 0,
            pos: zero,
            bounds: Aabb::default().to_abi(),
            velocity: zero,
            yaw: 0.0,
            pitch: 0.0,
            fall_distance: 0.0,
            attack_strength: 0.0,
            input: 0,
            teleport_id: -1,
        };
        // SAFETY: valid host function, context of this call and output.
        Error::check(unsafe { (api.player_state)(raw, world.0, player.to_abi(), &mut s) })?;
        let flag = |b: u32| s.flags & b != 0;
        let key = |b: u32| s.input & b != 0;
        use abi::{input_key as k, player_flag as f};
        Ok(PlayerState {
            pos: Vec3::from_abi(s.pos),
            bounds: Aabb::from_abi(s.bounds),
            velocity: Vec3::from_abi(s.velocity),
            yaw: s.yaw,
            pitch: s.pitch,
            on_ground: flag(f::ON_GROUND),
            sprinting: flag(f::SPRINTING),
            sneaking: flag(f::SNEAKING),
            swimming: flag(f::SWIMMING),
            fall_flying: flag(f::FALL_FLYING),
            passenger: flag(f::PASSENGER),
            details: flag(f::DETAILED).then(|| PlayerDetails {
                flying: flag(f::FLYING),
                awaiting_teleport: flag(f::AWAITING_TELEPORT).then_some(s.teleport_id),
                client_loaded: flag(f::CLIENT_LOADED),
                fall_distance: s.fall_distance,
                attack_strength: s.attack_strength,
                input: Input {
                    forward: key(k::FORWARD),
                    backward: key(k::BACKWARD),
                    left: key(k::LEFT),
                    right: key(k::RIGHT),
                    jump: key(k::JUMP),
                    sneak: key(k::SHIFT),
                    sprint: key(k::SPRINT),
                },
            }),
        })
    }
}
