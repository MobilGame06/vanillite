//! Example Soulshale anti-cheat plugin. It shows the anti-cheat interface of ABI 1.28: the
//! checks ask the server's own physics instead of rebuilding it.
//!
//! - **Movement** (`on_player_move`, per movement packet on the world's owner): `collide_move`
//!   tells whether there really is ground under the box the client moved to. A client that
//!   claims ground in the air fails `nofall`; one that rises or hovers against gravity fails
//!   `fly`; one that covers more ground per move than sprinting and jumping allow fails
//!   `speed`. Failed moves are set back. Liquids, climbable blocks, gliding, vehicles and
//!   knockback are left alone.
//! - **Timer** (a serverbound packet listener on the network threads): a client sends at most
//!   one movement packet per 50 ms of real time; one that sends them faster fails `timer`.
//! - **Combat** (`on_player_attack_entity`): the distance from the attacker's eyes to the
//!   target's box beyond the reach fails `reach`; a target far off the attacker's line of
//!   sight, or a second target within the same tick, fails `killaura`. The attack is cancelled.
//! - **Transactions**: every knockback (`set_entity_motion` to the player it pushes) is put
//!   between two transactions, so the movement checks know when the client applied it; a
//!   transaction every two seconds measures each player's round trip.
//!
//! `/anticheat` shows every player's client, round trip and violation levels.
//!
//! Build it with `cargo build -p soulshale-example-anticheat` and put `plugin.toml`,
//! `config.toml` and the library into `plugins/anticheat/`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use soulshale_plugin::packet::PacketFilter;
use soulshale_plugin::prelude::*;
use soulshale_plugin::protocol::packets::play::clientbound::SetEntityMotion;
use soulshale_plugin::{Aabb, GameEvent, abi, info};

/// Gravity per tick and the air drag of a player (`LivingEntity.travel`).
const GRAVITY: f64 = 0.08;
const DRAG: f64 = 0.98;
/// Vertical slack of the fly check per move.
const FLY_SLACK: f64 = 0.03;
/// The most a player covers per move: sprinting on the ground, and the first move of a
/// sprint jump (with slack).
const GROUND_SPEED: f64 = 0.36;
const AIR_SPEED: f64 = 0.65;
/// How far a player reaches entities in survival (`entity_interaction_range`).
const REACH: f64 = 3.0;
/// The widest angle between the line of sight and a target that still counts as aiming.
const AIM_DEGREES: f64 = 60.0;
/// Moves after a knockback arrived during which movement checks rest.
const KNOCKBACK_MOVES: u32 = 30;
/// The real time one movement packet stands for, and how far ahead a client may get.
const TICK_MS: f64 = 50.0;
const TIMER_AHEAD_MS: f64 = 250.0;
const TIMER_BEHIND_MS: f64 = -1000.0;

/// The checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Check {
    Fly,
    Speed,
    NoFall,
    Timer,
    Reach,
    KillAura,
}

impl Check {
    const ALL: [Check; 6] = [
        Check::Fly,
        Check::Speed,
        Check::NoFall,
        Check::Timer,
        Check::Reach,
        Check::KillAura,
    ];

    fn name(self) -> &'static str {
        match self {
            Check::Fly => "fly",
            Check::Speed => "speed",
            Check::NoFall => "nofall",
            Check::Timer => "timer",
            Check::Reach => "reach",
            Check::KillAura => "killaura",
        }
    }
}

/// What the checks know about one player; shared between the world's owner and the network
/// threads.
#[derive(Debug, Default)]
struct Player {
    name: String,
    violations: HashMap<Check, f64>,
    /// Vertical movement of the last move, and the moves in the air since the ground.
    last_dy: f64,
    air_moves: u32,
    /// The timer balance in milliseconds and the arrival of the last movement packet.
    timer: f64,
    last_packet: Option<Instant>,
    /// The entity id the client knows the player by.
    network_id: Option<i32>,
    /// The transaction after a knockback that has not come back yet.
    knockback: Option<i32>,
    /// Moves left in which the checks rest after a knockback.
    knockback_moves: u32,
    /// The last attack: when and whom.
    last_attack: Option<(Instant, Uuid)>,
    round_trip: Option<Duration>,
}

#[derive(Debug, Default)]
struct Shared {
    players: HashMap<Uuid, Player>,
}

type State = Arc<Mutex<Shared>>;

fn lock(state: &State) -> std::sync::MutexGuard<'_, Shared> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy, Debug)]
struct Settings {
    kick_at: f64,
    setback: bool,
    cancel_attacks: bool,
    reach_tolerance: f64,
}

struct AntiCheat {
    state: State,
    settings: Settings,
}

/// Raises a player's violation level of a check and logs it; kicks at the configured level.
/// Returns whether the action should be undone.
fn flag(state: &State, settings: Settings, player: Uuid, check: Check, detail: &str) -> bool {
    let (name, level) = {
        let mut shared = lock(state);
        let p = shared.players.entry(player).or_default();
        let level = p.violations.entry(check).or_default();
        *level += 1.0;
        (p.name.clone(), *level)
    };
    info!(
        "{name} failed {} ({detail}), violation level {level:.0}",
        check.name()
    );
    if settings.kick_at > 0.0
        && level >= settings.kick_at
        && let Some(server) = Server::get()
    {
        let _ = server.kick(player, "Unfair advantage");
    }
    true
}

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    Vec3 {
        x: a.x - b.x,
        y: a.y - b.y,
        z: a.z - b.z,
    }
}

/// The unit vector a player looks along (`Entity.calculateViewVector`).
fn view(yaw: f32, pitch: f32) -> Vec3 {
    let (yaw, pitch) = (f64::from(yaw).to_radians(), f64::from(pitch).to_radians());
    Vec3 {
        x: -yaw.sin() * pitch.cos(),
        y: -pitch.sin(),
        z: yaw.cos() * pitch.cos(),
    }
}

fn exempt_mode(server: Server, player: Uuid) -> bool {
    server
        .player_info(player)
        .is_none_or(|i| matches!(i.game_mode, GameMode::Creative | GameMode::Spectator))
}

impl Plugin for AntiCheat {
    fn load(registrar: &mut Registrar<Self>) -> Result<Self, Error> {
        registrar.config(include_str!("../config.toml"))?;
        let server = registrar.server();
        let settings = Settings {
            kick_at: server.config_float("kick-at").unwrap_or(0.0),
            setback: server.config_bool("setback").unwrap_or(true),
            cancel_attacks: server.config_bool("cancel-attacks").unwrap_or(true),
            reach_tolerance: server.config_float("reach-tolerance").unwrap_or(0.3),
        };
        let state = State::default();

        // Transactions: the answer after a knockback starts the moves in which the checks
        // rest; every answer gives the round trip.
        let answers = Arc::clone(&state);
        server.on_transaction(move |t| {
            let mut shared = lock(&answers);
            if let Some(p) = shared.players.get_mut(&t.player) {
                p.round_trip = Some(t.round_trip);
                if p.knockback == Some(t.id) {
                    p.knockback = None;
                    p.knockback_moves = KNOCKBACK_MOVES;
                }
            }
        })?;

        // Knockback: a transaction before and after the velocity for the player it pushes.
        let pushes = Arc::clone(&state);
        server.on_packet_of::<SetEntityMotion>(PacketFilter::of::<SetEntityMotion>(), {
            move |event, packet| {
                let Some(receiver) = event.player() else {
                    return;
                };
                let own = lock(&pushes)
                    .players
                    .get(&receiver)
                    .is_some_and(|p| p.network_id == Some(packet.entity_id));
                if !own {
                    return;
                }
                let _ = event.transaction_before();
                if let Ok(after) = event.transaction_after()
                    && let Some(p) = lock(&pushes).players.get_mut(&receiver)
                {
                    p.knockback = Some(after);
                }
            }
        })?;

        // Timer: movement packets as they arrive, on the network threads.
        for name in [
            "move_player_pos",
            "move_player_pos_rot",
            "move_player_rot",
            "move_player_status_only",
        ] {
            let timer = Arc::clone(&state);
            server.on_packet(PacketFilter::serverbound(name), move |event| {
                let Some(player) = event.player() else {
                    return;
                };
                let now = Instant::now();
                let ahead = {
                    let mut shared = lock(&timer);
                    let p = shared.players.entry(player).or_default();
                    let elapsed = p
                        .last_packet
                        .map_or(TICK_MS, |t| now.duration_since(t).as_secs_f64() * 1000.0);
                    p.last_packet = Some(now);
                    p.timer = (p.timer + TICK_MS - elapsed).max(TIMER_BEHIND_MS);
                    let ahead = p.timer > TIMER_AHEAD_MS;
                    if ahead {
                        p.timer -= TICK_MS;
                    }
                    ahead
                };
                if ahead && flag(&timer, settings, player, Check::Timer, "packets too fast") {
                    event.cancel();
                }
            })?;
        }

        registrar.on_join(priority::MONITOR, |ac, ctx, event| {
            let player = event.player();
            let id = ctx
                .entity_prop(event.world(), player, abi::entity_prop::NETWORK_ID)
                .ok();
            {
                let mut shared = lock(&ac.state);
                let p = shared.players.entry(player).or_default();
                p.name = event.name().to_owned();
                #[allow(clippy::cast_possible_truncation)]
                let id = id.map(|v| v as i32);
                p.network_id = id;
            }
            if let Ok(client) = ctx.server().client_info(player) {
                info!(
                    "{} plays {:?} {} (protocol {}, brand '{}')",
                    event.name(),
                    client.edition,
                    client.version,
                    client.protocol,
                    client.brand
                );
            }
        });
        registrar.on_leave(priority::MONITOR, |ac, _, event| {
            lock(&ac.state).players.remove(&event.player());
        });
        registrar.on_respawn(priority::MONITOR, |ac, ctx, event| {
            ac.remember_id(ctx, event.world(), event.player());
        });
        registrar.on_change_world(priority::MONITOR, |ac, ctx, event| {
            ac.remember_id(ctx, event.world(), event.player());
        });
        registrar.on_player_teleport(priority::MONITOR, |ac, _, event| {
            if let Some(player) = event.entity()
                && let Some(p) = lock(&ac.state).players.get_mut(&player)
            {
                p.air_moves = 0;
                p.last_dy = 0.0;
            }
        });
        registrar.on_player_move(priority::LOW, |ac, ctx, event| ac.movement(ctx, event));
        registrar.on_player_attack_entity(priority::LOW, |ac, ctx, event| ac.combat(ctx, event));

        registrar.command(Command::literal("anticheat").requires_level(2).executes(
            |ac: &mut AntiCheat, ctx, invocation| {
                let shared = lock(&ac.state);
                for (uuid, p) in &shared.players {
                    let client = ctx.server().client_info(*uuid).ok();
                    let levels: Vec<String> = Check::ALL
                        .iter()
                        .map(|c| {
                            let level = p.violations.get(c).copied().unwrap_or(0.0);
                            format!("{} {level:.0}", c.name())
                        })
                        .collect();
                    invocation.reply(
                        ctx,
                        format!(
                            "{}: {} {}, round trip {}, {}",
                            p.name,
                            client
                                .as_ref()
                                .map_or("?".to_owned(), |c| format!("{:?}", c.edition)),
                            client.as_ref().map_or("", |c| c.version.as_str()),
                            p.round_trip
                                .map_or("?".to_owned(), |d| format!("{} ms", d.as_millis())),
                            levels.join(", ")
                        ),
                    );
                }
                Ok(1)
            },
        ));

        Ok(AntiCheat { state, settings })
    }

    fn enable(&mut self, ctx: &mut Ctx<'_>) {
        // A transaction to every player every two seconds: the round trip.
        let _ = ctx.server().schedule(Owner::Global, 40, 40, |ctx| {
            let server = ctx.server();
            for player in server.online_players() {
                let _ = server.send_transaction(player);
            }
        });
    }
}

impl AntiCheat {
    fn remember_id(&self, ctx: &mut Ctx<'_>, world: World, player: Uuid) {
        let id = ctx
            .entity_prop(world, player, abi::entity_prop::NETWORK_ID)
            .ok();
        if let Some(p) = lock(&self.state).players.get_mut(&player) {
            #[allow(clippy::cast_possible_truncation)]
            let id = id.map(|v| v as i32);
            p.network_id = id;
        }
    }

    /// Whether there is ground right under `bounds`: the server's collision stops a small
    /// step down.
    fn ground(ctx: &mut Ctx<'_>, world: World, bounds: Aabb) -> bool {
        let down = Vec3 {
            x: 0.0,
            y: -0.03,
            z: 0.0,
        };
        ctx.collide_move(world, bounds, down, 0.0, false)
            .is_ok_and(|c| c.on_ground)
    }

    /// Liquid, climbable or bouncy blocks around the box: the simple checks below do not
    /// model them.
    fn special(ctx: &mut Ctx<'_>, world: World, bounds: Aabb) -> bool {
        if ctx
            .box_check(world, bounds.inflate(0.1, 0.1, 0.1), false)
            .is_ok_and(|c| c.liquid)
        {
            return true;
        }
        let (min, max) = (bounds.min, bounds.max);
        #[allow(clippy::cast_possible_truncation)]
        let block = |v: f64| v.floor() as i32;
        for x in block(min.x - 0.1)..=block(max.x + 0.1) {
            for z in block(min.z - 0.1)..=block(max.z + 0.1) {
                for y in block(min.y - 1.0)..=block(max.y) {
                    let Ok(name) = ctx.block(world, BlockPos { x, y, z }) else {
                        continue;
                    };
                    if [
                        "ladder",
                        "vine",
                        "scaffolding",
                        "cobweb",
                        "powder_snow",
                        "slime",
                        "honey",
                        "bed",
                        "bubble",
                        "ice",
                        "soul_sand",
                    ]
                    .iter()
                    .any(|s| name.contains(s))
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn movement(&mut self, ctx: &mut Ctx<'_>, event: &mut GameEvent<'_>) {
        let Some(player) = event.entity() else {
            return;
        };
        let (world, from, to) = (event.world(), event.from().pos, event.to().pos);
        let delta = sub(to, from);
        if delta.x == 0.0 && delta.y == 0.0 && delta.z == 0.0 {
            return;
        }
        let Ok(state) = ctx.player_state(world, player) else {
            return;
        };
        let rests = {
            let mut shared = lock(&self.state);
            let p = shared.players.entry(player).or_default();
            let rests = p.knockback.is_some() || p.knockback_moves > 0;
            p.knockback_moves = p.knockback_moves.saturating_sub(1);
            rests
        };
        let width = state.bounds.max.x - state.bounds.min.x;
        let height = state.bounds.max.y - state.bounds.min.y;
        let before = Aabb::at_feet(from, width, height);
        let after = Aabb::at_feet(to, width, height);
        if rests
            || state.fall_flying
            || state.passenger
            || state.swimming
            || exempt_mode(ctx.server(), player)
            || Self::special(ctx, world, before)
            || Self::special(ctx, world, after)
        {
            self.reset(player);
            return;
        }
        let claims_ground = event.flags() & abi::move_flag::ON_GROUND != 0;
        let ground_before = Self::ground(ctx, world, before);
        let ground_after = Self::ground(ctx, world, after);
        let (last_dy, air_moves) = {
            let shared = lock(&self.state);
            shared
                .players
                .get(&player)
                .map_or((0.0, 0), |p| (p.last_dy, p.air_moves))
        };
        let mut failed = false;
        if claims_ground && !ground_after && delta.y < 0.0 {
            failed |= flag(
                &self.state,
                self.settings,
                player,
                Check::NoFall,
                &format!("claims ground {:.2} blocks above it", -delta.y),
            );
        }
        let airborne = !ground_before && !ground_after;
        if airborne && air_moves > 0 {
            let expected = (last_dy - GRAVITY) * DRAG;
            if delta.y > expected + FLY_SLACK {
                failed |= flag(
                    &self.state,
                    self.settings,
                    player,
                    Check::Fly,
                    &format!("moved {:.3} up, gravity allows {expected:.3}", delta.y),
                );
            }
        }
        let horizontal = delta.x.hypot(delta.z);
        let limit = if ground_before && ground_after {
            GROUND_SPEED
        } else {
            AIR_SPEED
        };
        if horizontal > limit {
            failed |= flag(
                &self.state,
                self.settings,
                player,
                Check::Speed,
                &format!("{horizontal:.3} blocks in one move, at most {limit}"),
            );
        }
        if failed && self.settings.setback {
            event.set_cancelled(true);
            self.reset(player);
            return;
        }
        if let Some(p) = lock(&self.state).players.get_mut(&player) {
            p.last_dy = delta.y;
            p.air_moves = if airborne { p.air_moves + 1 } else { 0 };
        }
    }

    fn reset(&self, player: Uuid) {
        if let Some(p) = lock(&self.state).players.get_mut(&player) {
            p.last_dy = 0.0;
            p.air_moves = 0;
        }
    }

    fn combat(&mut self, ctx: &mut Ctx<'_>, event: &mut GameEvent<'_>) {
        let (Some(attacker), Some(target)) = (event.entity(), event.other()) else {
            return;
        };
        let world = event.world();
        if exempt_mode(ctx.server(), attacker) {
            return;
        }
        let (Ok(state), Ok(at)) = (
            ctx.player_state(world, attacker),
            ctx.location(world, target),
        ) else {
            return;
        };
        let width = ctx
            .entity_prop(world, target, abi::entity_prop::WIDTH)
            .unwrap_or(0.6);
        let height = ctx
            .entity_prop(world, target, abi::entity_prop::HEIGHT)
            .unwrap_or(1.8);
        let target_box = Aabb::at_feet(at.pos, width, height);
        let eye_height = if state.sneaking { 1.27 } else { 1.62 };
        let eye = Vec3 {
            x: state.pos.x,
            y: state.pos.y + eye_height,
            z: state.pos.z,
        };
        let mut failed = false;
        let distance = target_box.distance_to(eye);
        if distance > REACH + self.settings.reach_tolerance {
            failed |= flag(
                &self.state,
                self.settings,
                attacker,
                Check::Reach,
                &format!("hit at {distance:.2} blocks"),
            );
        }
        let centre = Vec3 {
            x: at.pos.x,
            y: at.pos.y + height / 2.0,
            z: at.pos.z,
        };
        let to_target = sub(centre, eye);
        let length =
            (to_target.x * to_target.x + to_target.y * to_target.y + to_target.z * to_target.z)
                .sqrt();
        if length > 1.0 {
            let look = view(state.yaw, state.pitch);
            let cos = (look.x * to_target.x + look.y * to_target.y + look.z * to_target.z) / length;
            let angle = cos.clamp(-1.0, 1.0).acos().to_degrees();
            if angle > AIM_DEGREES {
                failed |= flag(
                    &self.state,
                    self.settings,
                    attacker,
                    Check::KillAura,
                    &format!("target {angle:.0} degrees off the line of sight"),
                );
            }
        }
        let now = Instant::now();
        let other_target = {
            let mut shared = lock(&self.state);
            let p = shared.players.entry(attacker).or_default();
            let other = p.last_attack.is_some_and(|(when, whom)| {
                whom != target && now.duration_since(when) < Duration::from_millis(40)
            });
            p.last_attack = Some((now, target));
            other
        };
        if other_target {
            failed |= flag(
                &self.state,
                self.settings,
                attacker,
                Check::KillAura,
                "two targets in one tick",
            );
        }
        if failed && self.settings.cancel_attacks {
            event.set_cancelled(true);
        }
    }
}

soulshale_plugin::export_plugin!(AntiCheat);
