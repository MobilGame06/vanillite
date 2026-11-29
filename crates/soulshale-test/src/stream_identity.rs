//! Stream identity on the real server (#284): the same scripted crowd runs twice, once with
//! every tick phase on the tick thread and once with the phases on helper threads (players'
//! collisions and block walks worked out ahead, parallel tracking and fan-out), and every
//! connection's clientbound packets must be byte for byte the same, tick by tick.
//!
//! The crowd walks lanes back and forth across pressure plates, tripwires, sweet berry bushes,
//! fire and stone walls (moves that are turned back), next to a sticky piston that a redstone
//! block switches every few ticks. A placer, the first player and so handled first, puts stone
//! into the cell another player walks into in the same tick: that player's move must be turned
//! back although its collision was worked out ahead before the stone was there. With the
//! world's change epoch frozen ([`soulshale_world::chunks::Chunks::freeze_change_epoch`]) the
//! answers worked out ahead are taken for stale blocks, and the streams must differ ([`check`]
//! proves it on every run).
//!
//! Two things are normalised ([`normalise`]), both set to 0: the wall-clock times at which
//! advancement criteria were obtained (`update_advancements`) and the seeds of `sound` and
//! `sound_entity` (drawn from a clock-seeded random, `survival::sound_seed`). Nothing else
//! needs it: the server runs
//! without network and clock (no keepalives or latencies), its background jobs run inline
//! (chunks arrive in the same tick), and both runs start from the same seeds. The crowd sets
//! `respawn_radius` 0: the join's spawn search draws from an unseeded random otherwise.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;

use soulshale_base::{BlockPos, Vec3};
use soulshale_protocol::packets::play::serverbound::{
    AcceptTeleportation, ClientTickEnd, Hand, MoveFlags, MovePlayerPos, UseItemOn,
};
use soulshale_protocol::sets::ServerboundPlay;
use soulshale_server::{Job, Scheduler};

use crate::scenario::{EntitySpec, Scenario};
use crate::server_world::ServerWorld;
use crate::world::{ScenarioWorld, parse_state};

/// Ticks the crowd walks (half forwards, half back).
const TICKS: u32 = 120;
/// Blocks a walker moves per tick.
const SPEED: f64 = 0.15;
/// Lanes per row of walkers (one block apart in Z).
const LANES: usize = 16;
/// Blocks between the rows' starts in X.
const ROW: i32 = 12;
/// The surface of the flat world (the top of the grass at y -61).
const GROUND: f64 = -60.0;
/// Ticks between two switches of the piston. While it moves nothing is worked out ahead, so
/// the placer's first stone (tick 8) falls into a pause of it.
const PISTON_TICKS: u32 = 10;
/// Tick phase threads of the parallel run.
const PHASE_THREADS: usize = 4;

/// One connection's packets: the tick each arrived in and its id and body.
type Stream = Vec<(u32, Vec<u8>)>;

/// How a run executes its tick phases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Every phase on the tick thread: nothing is worked out ahead.
    Serial,
    /// The phases on helper threads.
    Parallel,
    /// [`Mode::Parallel`] with the change epoch frozen: work done ahead is taken for stale
    /// blocks (the broken variant the check must catch).
    Stale,
}

/// Runs the crowd of `players` (one placer, the rest walkers) with `mode` and returns every
/// connection's stream in join order.
pub fn run(players: usize, mode: Mode) -> Result<Vec<(String, Stream)>, String> {
    if players < 2 {
        return Err("the crowd needs a placer and a walker".to_owned());
    }
    let walkers = players - 1;
    let lanes = walkers.min(LANES);
    let rows = walkers.div_ceil(LANES);
    let lanes_i = i32::try_from(lanes).map_err(|e| e.to_string())?;
    let rows_i = i32::try_from(rows).map_err(|e| e.to_string())?;
    let scenario = Scenario::parse(
        "stream_identity",
        &format!(
            r#"{{"dimensions": true, "client_view": true, "ticks": {TICKS},
                "rules": {{"respawn_radius": "0"}},
                "region": [[0, -61, -4], [{}, -56, {}]]}}"#,
            rows_i * ROW,
            lanes_i + 2
        ),
    )?;
    let scheduler: Box<dyn Scheduler> = match mode {
        Mode::Serial => Box::new(soulshale_server::InlineScheduler),
        Mode::Parallel | Mode::Stale => Box::new(PhaseThreads::new(PHASE_THREADS - 1)),
    };
    let mut world = ServerWorld::with_scheduler(&scenario.world, scheduler)?;
    let block = |s: &str| parse_state(s);
    let target_lane = lanes_i - 1;
    // The lanes' blocks: one kind per lane, walls in some, none in the placer's target lane.
    for row in 0..rows_i {
        let x = 1 + row * ROW;
        for lane in 0..lanes_i - 1 {
            let kind = match lane % 4 {
                0 => "minecraft:stone_pressure_plate",
                1 => "minecraft:tripwire",
                2 => "minecraft:sweet_berry_bush[age=3]",
                _ => "minecraft:fire",
            };
            world.set_block_raw(BlockPos::new(x + 3, -60, lane), block(kind)?);
            if lane % 8 == 6 {
                for y in [-60, -59] {
                    world.set_block_raw(BlockPos::new(x + 7, y, lane), block("minecraft:stone")?);
                }
            }
        }
    }
    // A sticky piston beside lane 0 pushes stone into it while its redstone block is there.
    world.place_block(
        BlockPos::new(6, -60, -2),
        block("minecraft:sticky_piston[facing=south]")?,
    );
    world.place_block(BlockPos::new(6, -60, -1), block("minecraft:stone")?);
    let mut entities = vec![player(
        "placer",
        [5.5, GROUND, f64::from(lanes_i) + 1.5],
        180.0,
        0,
    )];
    for w in 0..walkers {
        let (lane, row) = (w % LANES, w / LANES);
        let x = f64::from(1 + i32::try_from(row).map_err(|e| e.to_string())? * ROW) + 0.5;
        let z = f64::from(i32::try_from(lane).map_err(|e| e.to_string())?) + 0.5;
        entities.push(player(&format!("w{w}"), [x, GROUND, z], -90.0, w + 1));
    }
    world.add_entities(&entities, 0)?;
    if mode == Mode::Stale {
        world
            .server_mut()
            .world(soulshale_server::WorldId(0))
            .level_mut()
            .chunks
            .freeze_change_epoch(true);
    }
    let mut pos: Vec<Vec3> = entities
        .iter()
        .map(|e| Vec3::new(e.pos[0], e.pos[1], e.pos[2]))
        .collect();
    let mut placed: Vec<i32> = Vec::new();
    let mut streams: Vec<(String, Stream)> = Vec::new();
    for tick in 0..TICKS {
        // The clients accept the server's teleports (the join's, turned back moves).
        for (i, spec) in entities.iter().enumerate() {
            let id = world.player_id(&spec.name)?;
            let pending = world
                .server_mut()
                .world(soulshale_server::WorldId(0))
                .level()
                .entities
                .player(id)
                .and_then(|p| p.connection.movement.pending_teleport());
            if let Some((teleport, to)) = pending {
                world.send_packet(
                    &spec.name,
                    ServerboundPlay::AcceptTeleportation(AcceptTeleportation {
                        id: teleport,
                        x: to.x,
                        y: to.y,
                        z: to.z,
                        y_rot: 0.0,
                        x_rot: 0.0,
                    }),
                )?;
                if let Some(p) = pos.get_mut(i) {
                    *p = to;
                }
            }
        }
        let forwards = tick < TICKS / 2;
        let step = if forwards { SPEED } else { -SPEED };
        // The placer puts stone into the cell the target walker enters now.
        if let Some(walker) = pos.get(usize::try_from(target_lane).map_err(|e| e.to_string())? + 1)
        {
            let (now, next) = (walker.x, walker.x + step);
            let cell =
                |x: f64| soulshale_base::math::floor(if forwards { x + 0.3 } else { x - 0.3 });
            let entered = cell(next);
            if entered != cell(now) && (3..=8).contains(&entered) && !placed.contains(&entered) {
                placed.push(entered);
                world.send_packet("placer", place_on(BlockPos::new(entered, -61, target_lane)))?;
            }
        }
        for (i, spec) in entities.iter().enumerate().skip(1) {
            let Some(p) = pos.get_mut(i) else { continue };
            p.x += step;
            world.send_packet(
                &spec.name,
                ServerboundPlay::MovePlayerPos(MovePlayerPos {
                    x: p.x,
                    y: p.y,
                    z: p.z,
                    flags: MoveFlags {
                        on_ground: true,
                        horizontal_collision: false,
                    },
                }),
            )?;
        }
        for spec in &entities {
            world.send_packet(&spec.name, ServerboundPlay::ClientTickEnd(ClientTickEnd))?;
        }
        if tick % PISTON_TICKS == 0 {
            let state = if tick % (2 * PISTON_TICKS) == 0 {
                "minecraft:redstone_block"
            } else {
                "minecraft:air"
            };
            world.command(&format!("setblock 6 -60 -3 {state}"))?;
        }
        world.step();
        for (i, (name, packets)) in world.take_streams().into_iter().enumerate() {
            if streams.len() <= i {
                streams.push((name, Vec::new()));
            }
            if let Some((_, stream)) = streams.get_mut(i) {
                stream.extend(packets.into_iter().map(|p| (tick, normalise(p))));
            }
        }
    }
    Ok(streams)
}

/// The packet `id + body` with what differs between runs by itself set to fixed values: the
/// times advancement criteria were obtained and the sound seeds.
fn normalise(packet: Vec<u8>) -> Vec<u8> {
    use soulshale_protocol::sets::ClientboundPlay;
    match ClientboundPlay::decode(&packet) {
        Ok(ClientboundPlay::UpdateAdvancements(mut p)) => {
            for progress in &mut p.progress {
                for (_, obtained) in &mut progress.criteria {
                    if obtained.is_some() {
                        *obtained = Some(0);
                    }
                }
            }
            ClientboundPlay::UpdateAdvancements(p).encode_body()
        }
        Ok(ClientboundPlay::Sound(mut p)) => {
            p.seed = 0;
            ClientboundPlay::Sound(p).encode_body()
        }
        Ok(ClientboundPlay::SoundEntity(mut p)) => {
            p.seed = 0;
            ClientboundPlay::SoundEntity(p).encode_body()
        }
        _ => packet,
    }
}

/// The scenario player `name` at `pos` facing `yaw`, a client driven by packets, with stone in
/// its hand.
fn player(name: &str, pos: [f64; 3], yaw: f32, index: usize) -> EntitySpec {
    EntitySpec {
        name: name.to_owned(),
        kind: "minecraft:player".to_owned(),
        pos,
        rot: [yaw, 0.0],
        seed: i64::try_from(index).unwrap_or(0) + 1,
        baby: None,
        finalize: false,
        motion: None,
        weather_state: None,
        client: true,
        inventory: vec![(0, "minecraft:stone".to_owned(), 64)],
        food: None,
        game_mode: None,
        join: None,
    }
}

/// A click with the main hand on the top of `pos`.
fn place_on(pos: BlockPos) -> ServerboundPlay {
    ServerboundPlay::UseItemOn(UseItemOn {
        hand: Hand::MainHand,
        pos: soulshale_protocol::types::BlockPos {
            x: pos.x,
            y: pos.y,
            z: pos.z,
        },
        face: 1,
        cursor_x: 0.5,
        cursor_y: 1.0,
        cursor_z: 0.5,
        inside: false,
        world_border_hit: false,
        sequence: 0,
    })
}

/// The first difference of two runs' streams, readable.
pub fn first_difference(a: &[(String, Stream)], b: &[(String, Stream)]) -> Option<String> {
    if a.len() != b.len() {
        return Some(format!("{} against {} connections", a.len(), b.len()));
    }
    let name = |p: &[u8]| {
        soulshale_protocol::codec::Reader::new(p)
            .varint()
            .ok()
            .and_then(|id| usize::try_from(id).ok())
            .and_then(|id| soulshale_protocol::ids::play::clientbound::NAMES.get(id))
            .map_or("?", |n| *n)
    };
    for ((player, x), (_, y)) in a.iter().zip(b) {
        for (i, (p, q)) in x.iter().zip(y).enumerate() {
            if p != q {
                let hex = |b: &[u8]| {
                    b.iter()
                        .take(48)
                        .map(|x| format!("{x:02x}"))
                        .collect::<String>()
                };
                return Some(format!(
                    "{player}, packet {i}: tick {} {} {} against tick {} {} {}",
                    p.0,
                    name(&p.1),
                    hex(&p.1),
                    q.0,
                    name(&q.1),
                    hex(&q.1)
                ));
            }
        }
        if x.len() != y.len() {
            return Some(format!("{player}: {} against {} packets", x.len(), y.len()));
        }
    }
    None
}

/// Runs the crowd of `players` serially, in parallel and in parallel with stale blocks: the
/// first two must give identical streams, the stale one must differ. Returns a summary.
pub fn check(players: usize) -> Result<String, String> {
    let serial = run(players, Mode::Serial)?;
    let parallel = run(players, Mode::Parallel)?;
    if let Some(diff) = first_difference(&serial, &parallel) {
        return Err(format!(
            "{players} players: the parallel streams differ from the serial ones: {diff}"
        ));
    }
    let stale = run(players, Mode::Stale)?;
    let Some(stale_diff) = first_difference(&serial, &stale) else {
        return Err(format!(
            "{players} players: the run with stale blocks gave the serial streams, so the \
             check would not see a wrong answer worked out ahead"
        ));
    };
    let packets: usize = serial.iter().map(|(_, s)| s.len()).sum();
    let bytes: usize = serial
        .iter()
        .flat_map(|(_, s)| s.iter().map(|(_, p)| p.len()))
        .sum();
    Ok(format!(
        "{players} players, {TICKS} ticks: {packets} packets ({bytes} bytes) identical; \
         stale blocks differ ({stale_diff})"
    ))
}

/// A scheduler with `helpers` threads for the urgent jobs of the tick phases and every
/// background job inline (chunks generate and load in the tick that asks, as with
/// [`soulshale_server::InlineScheduler`]).
struct PhaseThreads {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    helpers: usize,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    stop: bool,
}

impl PhaseThreads {
    fn new(helpers: usize) -> PhaseThreads {
        let queue: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        let threads = (0..helpers)
            .map(|_| {
                let queue = Arc::clone(&queue);
                std::thread::spawn(move || {
                    loop {
                        let job = {
                            let (lock, ready) = &*queue;
                            let mut q = lock.lock().unwrap_or_else(PoisonError::into_inner);
                            loop {
                                if let Some(job) = q.jobs.pop_front() {
                                    break job;
                                }
                                if q.stop {
                                    return;
                                }
                                q = ready.wait(q).unwrap_or_else(PoisonError::into_inner);
                            }
                        };
                        job();
                    }
                })
            })
            .collect();
        PhaseThreads {
            queue,
            helpers,
            threads: Mutex::new(threads),
        }
    }
}

impl Scheduler for PhaseThreads {
    fn workers(&self) -> usize {
        0
    }
    fn phase_helpers(&self) -> usize {
        self.helpers
    }
    fn spawn_urgent(&self, job: Job) {
        let (lock, ready) = &*self.queue;
        lock.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .jobs
            .push_back(job);
        ready.notify_one();
    }
    fn spawn_background(&self, _priority: u32, job: Job) {
        job();
    }
    fn help(&self) -> bool {
        let job = self
            .queue
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .jobs
            .pop_front();
        job.map(|job| job()).is_some()
    }
    fn spawn_thread(&self, name: String, body: Job) -> std::io::Result<JoinHandle<()>> {
        std::thread::Builder::new().name(name).spawn(body)
    }
    fn shutdown(&self) {
        let (lock, ready) = &*self.queue;
        lock.lock().unwrap_or_else(PoisonError::into_inner).stop = true;
        ready.notify_all();
        let threads =
            std::mem::take(&mut *self.threads.lock().unwrap_or_else(PoisonError::into_inner));
        for thread in threads {
            let _ = thread.join();
        }
    }
}

impl Drop for PhaseThreads {
    fn drop(&mut self) {
        self.shutdown();
    }
}
