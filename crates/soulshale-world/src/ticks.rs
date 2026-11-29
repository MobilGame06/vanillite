//! Scheduled block and fluid ticks (Vanilla's `LevelTicks`, `LevelChunkTicks` and
//! `ScheduledTick`).
//!
//! Every full chunk has a container of its ticks, ordered by trigger time, priority and the
//! sub-tick counter (Vanilla's `DRAIN_ORDER`) and unique per type and position. The ticks a chunk
//! was stored with stay pending (delays frozen, not drained) until the chunk starts ticking
//! ([`LevelTicks::unpack`], `LevelChunk.unpackTicks`). Once per world
//! tick [`LevelTicks::collect`] drains the due ticks of all ticking chunks in Vanilla's order (at
//! most a budget per tick); the world then runs them one by one ([`LevelTicks::next_to_run`])
//! and new ticks scheduled meanwhile wait for a later tick. The type of a tick is a block id for
//! block ticks and a fluid id for fluid ticks.

mod java;

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, VecDeque};

use soulshale_base::hash::{FxHashMap, FxHashSet};
use soulshale_base::{BlockPos, ChunkPos};
use soulshale_chunk::slots::SavedTick;

/// `TickPriority`: lower values run first within a game tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TickPriority(pub i8);

impl TickPriority {
    /// `EXTREMELY_HIGH`.
    pub const EXTREMELY_HIGH: TickPriority = TickPriority(-3);
    /// `VERY_HIGH`.
    pub const VERY_HIGH: TickPriority = TickPriority(-2);
    /// `HIGH`.
    pub const HIGH: TickPriority = TickPriority(-1);
    /// `NORMAL`.
    pub const NORMAL: TickPriority = TickPriority(0);
    /// `LOW`.
    pub const LOW: TickPriority = TickPriority(1);
    /// `VERY_LOW`.
    pub const VERY_LOW: TickPriority = TickPriority(2);
    /// `EXTREMELY_LOW`.
    pub const EXTREMELY_LOW: TickPriority = TickPriority(3);
}

/// A scheduled tick (`ScheduledTick`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScheduledTick {
    /// Block id or fluid id.
    pub kind: u16,
    /// Position.
    pub pos: BlockPos,
    /// Game time at which it runs.
    pub trigger: i64,
    /// Priority within the game tick.
    pub priority: TickPriority,
    /// The level's sub-tick counter when it was scheduled: the order among equal priorities.
    pub sub_tick: i64,
}

impl ScheduledTick {
    /// `DRAIN_ORDER`: trigger time, priority, sub-tick.
    fn drain_key(&self) -> (i64, TickPriority, i64) {
        (self.trigger, self.priority, self.sub_tick)
    }

    /// `INTRA_TICK_DRAIN_ORDER`: priority, sub-tick.
    fn intra_tick_key(&self) -> (TickPriority, i64) {
        (self.priority, self.sub_tick)
    }
}

/// A tick in a container's queue, ordered by `DRAIN_ORDER`: [`ScheduledTick`] with its
/// position relative to the container's chunk (24 instead of 40 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Queued {
    trigger: i64,
    sub_tick: i64,
    kind: u16,
    y: i16,
    x: i8,
    z: i8,
    priority: TickPriority,
}

impl Queued {
    /// `tick` in the container of the chunk at block `origin`; `None` if its position is too
    /// far from the chunk to pack (only possible for corrupt saved ticks).
    fn pack(tick: &ScheduledTick, origin: (i32, i32)) -> Option<Queued> {
        Some(Queued {
            trigger: tick.trigger,
            sub_tick: tick.sub_tick,
            kind: tick.kind,
            y: i16::try_from(tick.pos.y).ok()?,
            x: i8::try_from(tick.pos.x.wrapping_sub(origin.0)).ok()?,
            z: i8::try_from(tick.pos.z.wrapping_sub(origin.1)).ok()?,
            priority: tick.priority,
        })
    }

    fn unpack(&self, origin: (i32, i32)) -> ScheduledTick {
        ScheduledTick {
            kind: self.kind,
            pos: BlockPos::new(
                origin.0.wrapping_add(i32::from(self.x)),
                i32::from(self.y),
                origin.1.wrapping_add(i32::from(self.z)),
            ),
            trigger: self.trigger,
            priority: self.priority,
            sub_tick: self.sub_tick,
        }
    }

    /// The key of the container's set of scheduled types and positions.
    fn unique(&self) -> u64 {
        unique_key(self.kind, self.y, self.x, self.z)
    }
}

fn unique_key(kind: u16, y: i16, x: i8, z: i8) -> u64 {
    (u64::from(kind) << 32)
        | (u64::from(y as u16) << 16)
        | (u64::from(x as u8) << 8)
        | u64::from(z as u8)
}

impl Ord for Queued {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.trigger, self.priority, self.sub_tick).cmp(&(
            other.trigger,
            other.priority,
            other.sub_tick,
        ))
    }
}

impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The ticks of one chunk (`LevelChunkTicks`).
#[derive(Debug)]
pub struct ChunkTicks {
    /// Block coordinates of the chunk's corner.
    origin: (i32, i32),
    queue: BinaryHeap<Reverse<Queued>>,
    unique: FxHashSet<u64>,
    /// `pendingTicks`: the stored ticks until the chunk starts ticking, in stored order.
    pending: Vec<SavedTick>,
}

impl ChunkTicks {
    fn new(chunk: ChunkPos) -> Self {
        ChunkTicks {
            origin: (chunk.x.wrapping_shl(4), chunk.z.wrapping_shl(4)),
            queue: BinaryHeap::new(),
            unique: FxHashSet::default(),
            pending: Vec::new(),
        }
    }

    /// The next tick.
    fn peek(&self) -> Option<ScheduledTick> {
        self.queue
            .peek()
            .map(|Reverse(queued)| queued.unpack(self.origin))
    }

    fn poll(&mut self) -> Option<ScheduledTick> {
        let Reverse(queued) = self.queue.pop()?;
        self.unique.remove(&queued.unique());
        Some(queued.unpack(self.origin))
    }

    /// Adds a tick unless one of the same type is scheduled at its position.
    fn schedule(&mut self, tick: ScheduledTick) -> bool {
        let Some(queued) = Queued::pack(&tick, self.origin) else {
            return false;
        };
        if self.unique.insert(queued.unique()) {
            self.queue.push(Reverse(queued));
            true
        } else {
            false
        }
    }

    /// The unique key of a position and type, `None` if too far from the chunk to pack.
    fn key(&self, pos: BlockPos, kind: u16) -> Option<u64> {
        Some(unique_key(
            kind,
            i16::try_from(pos.y).ok()?,
            i8::try_from(pos.x.wrapping_sub(self.origin.0)).ok()?,
            i8::try_from(pos.z.wrapping_sub(self.origin.1)).ok()?,
        ))
    }

    /// Whether a tick of `kind` is scheduled at `pos`.
    fn contains(&self, pos: BlockPos, kind: u16) -> bool {
        self.key(pos, kind)
            .is_some_and(|key| self.unique.contains(&key))
    }

    /// The scheduled ticks, unordered (`getAll`: not the pending ones).
    fn iter(&self) -> impl Iterator<Item = ScheduledTick> + '_ {
        self.queue
            .iter()
            .map(|Reverse(queued)| queued.unpack(self.origin))
    }

    /// Number of ticks, pending ones included (`count`).
    pub fn len(&self) -> usize {
        self.queue.len() + self.pending.len()
    }

    /// Whether there are no ticks.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `pack(gameTime)`: the pending ticks as stored, then the scheduled ones in sub-tick
    /// order with delays relative to `game_time`.
    fn pack(&self, game_time: i64) -> Vec<SavedTick> {
        let mut ticks: Vec<ScheduledTick> = self.iter().collect();
        ticks.sort_unstable_by_key(|t| t.sub_tick);
        let mut out = Vec::with_capacity(self.pending.len() + ticks.len());
        out.extend_from_slice(&self.pending);
        out.extend(ticks.into_iter().map(|t| SavedTick {
            kind: t.kind,
            pos: t.pos,
            delay: i32::try_from(t.trigger - game_time).unwrap_or(i32::MAX),
            priority: t.priority.0,
        }));
        out
    }
}

/// A container in the drain queue, ordered by its next tick's `INTRA_TICK_DRAIN_ORDER`.
#[derive(Debug, PartialEq, Eq)]
struct Candidate {
    key: (TickPriority, i64),
    chunk: ChunkPos,
}

impl Ord for Candidate {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key.cmp(&other.key)
    }
}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The scheduled ticks of one type (block or fluid) in a world (`LevelTicks`).
#[derive(Debug, Default)]
pub struct LevelTicks {
    containers: FxHashMap<ChunkPos, ChunkTicks>,
    /// The trigger time of every container's next tick (`nextTickForContainer`), by packed
    /// chunk position: its iteration order decides the order of tying containers.
    next_tick: java::Long2LongMap,
    /// Ticks collected for this game tick, in run order.
    to_run: VecDeque<ScheduledTick>,
    /// `toRunThisTickSet`, built on demand.
    to_run_set: FxHashSet<(u16, BlockPos)>,
}

impl LevelTicks {
    /// Gives back the room of ticks that ran and of containers that left.
    pub fn shrink_to_fit(&mut self) {
        self.containers.shrink_to_fit();
        self.next_tick.shrink_to_fit();
        self.to_run.shrink_to_fit();
        self.to_run_set.shrink_to_fit();
    }

    /// Adds the container of a chunk that became full (`registerTickContainerInLevel`), with
    /// the ticks it was stored with: they stay pending until [`Self::unpack`] (they block
    /// ticks of the same type and position, are saved as they are and do not run).
    pub fn add_container(&mut self, chunk: ChunkPos, saved: Vec<SavedTick>) {
        let mut container = ChunkTicks::new(chunk);
        container.unique.reserve(saved.len());
        for tick in &saved {
            if let Some(key) = container.key(tick.pos, tick.kind) {
                container.unique.insert(key);
            }
        }
        container.pending = saved;
        self.containers.insert(chunk, container);
    }

    /// `LevelChunkTicks.unpack(gameTime)` when the chunk starts ticking: its pending ticks are
    /// scheduled in stored order with sub-tick values `-n..0` (below every new tick), each
    /// moving the container's next tick like a new one (`chunkScheduleUpdater`). Returns
    /// whether there were any.
    pub fn unpack(&mut self, chunk: ChunkPos, game_time: i64) -> bool {
        let Some(container) = self.containers.get_mut(&chunk) else {
            return false;
        };
        if container.pending.is_empty() {
            return false;
        }
        let pending = std::mem::take(&mut container.pending);
        // Exactly the stored ticks: grown by doubling, a fresh chunk's queue kept up to twice
        // the room (several MiB around one player, #313).
        container.queue.reserve_exact(pending.len());
        let first = -i64::try_from(pending.len()).unwrap_or(i64::MAX);
        for (sub_tick, tick) in (first..).zip(&pending) {
            let tick = ScheduledTick {
                kind: tick.kind,
                pos: tick.pos,
                trigger: game_time + i64::from(tick.delay),
                priority: TickPriority(tick.priority),
                sub_tick,
            };
            // `scheduleUnchecked`: the unique set already holds the pending ticks.
            let Some(queued) = Queued::pack(&tick, container.origin) else {
                continue;
            };
            container.queue.push(Reverse(queued));
            if container.peek() == Some(tick) {
                self.next_tick.put(chunk.as_long(), tick.trigger);
            }
        }
        true
    }

    /// Whether a chunk's container still holds pending stored ticks.
    pub fn has_pending(&self, chunk: ChunkPos) -> bool {
        self.containers
            .get(&chunk)
            .is_some_and(|c| !c.pending.is_empty())
    }

    /// Removes the container of a chunk that unloads and returns its ticks relative to
    /// `game_time`.
    pub fn remove_container(&mut self, chunk: ChunkPos, game_time: i64) -> Vec<SavedTick> {
        self.next_tick.remove(chunk.as_long());
        self.containers
            .remove(&chunk)
            .map(|c| c.pack(game_time))
            .unwrap_or_default()
    }

    /// The ticks of a chunk relative to `game_time`, for saving.
    pub fn pack(&self, chunk: ChunkPos, game_time: i64) -> Vec<SavedTick> {
        self.containers
            .get(&chunk)
            .map(|c| c.pack(game_time))
            .unwrap_or_default()
    }

    /// `schedule(tick)`: ignored if its chunk has no container (not live) or a tick of the same
    /// type is scheduled at the position. Returns whether it was added.
    pub fn schedule(&mut self, tick: ScheduledTick) -> bool {
        let chunk = tick.pos.chunk();
        let Some(container) = self.containers.get_mut(&chunk) else {
            return false;
        };
        if !container.schedule(tick) {
            return false;
        }
        // `chunkScheduleUpdater`: the new tick is the container's next one.
        if container.peek() == Some(tick) {
            self.next_tick.put(chunk.as_long(), tick.trigger);
        }
        true
    }

    /// `hasScheduledTick(pos, type)`.
    pub fn has_scheduled(&self, pos: BlockPos, kind: u16) -> bool {
        self.containers
            .get(&pos.chunk())
            .is_some_and(|c| c.contains(pos, kind))
    }

    /// `willTickThisTick(pos, type)`: the tick is collected and has not run yet.
    pub fn will_tick_this_tick(&mut self, pos: BlockPos, kind: u16) -> bool {
        if self.to_run_set.is_empty() && !self.to_run.is_empty() {
            self.to_run_set
                .extend(self.to_run.iter().map(|t| (t.kind, t.pos)));
        }
        self.to_run_set.contains(&(kind, pos))
    }

    /// `clearArea(area)`: drops the ticks inside `min..=max` (scheduled and collected).
    /// Returns the chunks whose ticks changed.
    pub fn clear_area(&mut self, min: BlockPos, max: BlockPos) -> Vec<ChunkPos> {
        let inside = |p: BlockPos| {
            (min.x..=max.x).contains(&p.x)
                && (min.y..=max.y).contains(&p.y)
                && (min.z..=max.z).contains(&p.z)
        };
        let mut changed = Vec::new();
        for cz in (min.z >> 4)..=(max.z >> 4) {
            for cx in (min.x >> 4)..=(max.x >> 4) {
                let chunk = ChunkPos::new(cx, cz);
                let Some(container) = self.containers.get_mut(&chunk) else {
                    continue;
                };
                let before = container.queue.len();
                let origin = container.origin;
                let kept: Vec<Reverse<Queued>> = std::mem::take(&mut container.queue)
                    .into_iter()
                    .filter(|Reverse(queued)| !inside(queued.unpack(origin).pos))
                    .collect();
                let mut unique: FxHashSet<u64> =
                    kept.iter().map(|Reverse(queued)| queued.unique()).collect();
                for tick in &container.pending {
                    if let Some(key) = container.key(tick.pos, tick.kind) {
                        unique.insert(key);
                    }
                }
                container.unique = unique;
                container.queue = kept.into_iter().collect();
                if container.queue.len() == before {
                    continue;
                }
                changed.push(chunk);
                match container.peek() {
                    Some(next) => {
                        self.next_tick.put(chunk.as_long(), next.trigger);
                    }
                    None => {
                        self.next_tick.remove(chunk.as_long());
                    }
                }
            }
        }
        self.to_run.retain(|t| !inside(t.pos));
        self.to_run_set.retain(|(_, p)| !inside(*p));
        changed
    }

    /// The ticks scheduled in a chunk, unordered (observation, e.g. parity traces).
    pub fn ticks_in(&self, chunk: ChunkPos) -> impl Iterator<Item = ScheduledTick> + '_ {
        self.containers
            .get(&chunk)
            .into_iter()
            .flat_map(ChunkTicks::iter)
    }

    /// `DRAIN_ORDER` key of a tick (trigger time, priority, sub-tick).
    pub fn drain_order(tick: &ScheduledTick) -> (i64, TickPriority, i64) {
        tick.drain_key()
    }

    /// Number of scheduled ticks.
    pub fn count(&self) -> usize {
        self.containers.values().map(ChunkTicks::len).sum()
    }

    /// Collects the ticks due at `now` of chunks where `ticking` holds, at most `max`, in
    /// Vanilla's order (`collectTicks`). Calls `drained` for every chunk that lost ticks (its
    /// stored data changed). Run them with [`Self::next_to_run`].
    pub fn collect(
        &mut self,
        now: i64,
        max: usize,
        ticking: impl Fn(ChunkPos) -> bool,
        mut drained: impl FnMut(ChunkPos),
    ) {
        self.to_run.clear();
        self.to_run_set.clear();
        // `sortContainersToTick`.
        let mut heap: java::PriorityQueue<Candidate> = java::PriorityQueue::new();
        let containers = &self.containers;
        self.next_tick.retain(|packed, next| {
            let chunk = ChunkPos::from_long(packed);
            if *next > now {
                return true;
            }
            let Some(peek) = containers.get(&chunk).and_then(ChunkTicks::peek) else {
                return false;
            };
            if peek.trigger > now {
                *next = peek.trigger;
                true
            } else if ticking(chunk) {
                heap.offer(Candidate {
                    key: peek.intra_tick_key(),
                    chunk,
                });
                false
            } else {
                true
            }
        });
        // `drainContainers`.
        while self.to_run.len() < max {
            let Some(top) = heap.poll() else {
                break;
            };
            let Some(container) = self.containers.get_mut(&top.chunk) else {
                continue;
            };
            drained(top.chunk);
            if let Some(tick) = container.poll() {
                self.to_run.push_back(tick);
            }
            // `drainFromCurrentContainer`.
            let next_best = heap.peek().map(|c| c.key);
            while self.to_run.len() < max {
                let Some(next) = container.peek() else {
                    break;
                };
                if next.trigger > now || next_best.is_some_and(|best| next.intra_tick_key() > best)
                {
                    break;
                }
                if let Some(tick) = container.poll() {
                    self.to_run.push_back(tick);
                }
            }
            if let Some(next) = container.peek() {
                if next.trigger <= now && self.to_run.len() < max {
                    heap.offer(Candidate {
                        key: next.intra_tick_key(),
                        chunk: top.chunk,
                    });
                } else {
                    self.next_tick.put(top.chunk.as_long(), next.trigger);
                }
            }
        }
        // `rescheduleLeftoverContainers`.
        for left in heap.into_vec() {
            if let Some(next) = self.containers.get(&left.chunk).and_then(ChunkTicks::peek) {
                self.next_tick.put(left.chunk.as_long(), next.trigger);
            }
        }
    }

    /// The next collected tick to run: its position and type.
    pub fn next_to_run(&mut self) -> Option<(BlockPos, u16)> {
        let tick = self.to_run.pop_front()?;
        if !self.to_run_set.is_empty() {
            self.to_run_set.remove(&(tick.kind, tick.pos));
        }
        Some((tick.pos, tick.kind))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(kind: u16, x: i32, trigger: i64, priority: i8, sub_tick: i64) -> ScheduledTick {
        ScheduledTick {
            kind,
            pos: BlockPos::new(x, 0, 0),
            trigger,
            priority: TickPriority(priority),
            sub_tick,
        }
    }

    fn run(ticks: &mut LevelTicks, now: i64, max: usize) -> Vec<i32> {
        ticks.collect(now, max, |_| true, |_| {});
        std::iter::from_fn(|| ticks.next_to_run())
            .map(|(pos, _)| pos.x)
            .collect()
    }

    #[test]
    fn drains_by_priority_then_schedule_order_across_chunks() {
        let mut ticks = LevelTicks::default();
        ticks.add_container(ChunkPos::new(0, 0), Vec::new());
        ticks.add_container(ChunkPos::new(1, 0), Vec::new());
        assert!(ticks.schedule(tick(1, 1, 5, 0, 1)));
        assert!(ticks.schedule(tick(1, 17, 5, 0, 2)));
        assert!(ticks.schedule(tick(1, 2, 5, 0, 3)));
        assert!(ticks.schedule(tick(1, 18, 5, -1, 4)));
        assert!(ticks.schedule(tick(1, 3, 6, -3, 5)));
        // Same type at the same position: ignored.
        assert!(!ticks.schedule(tick(1, 2, 5, 0, 6)));
        assert!(ticks.has_scheduled(BlockPos::new(2, 0, 0), 1));
        assert_eq!(run(&mut ticks, 4, 100), Vec::<i32>::new());
        assert_eq!(run(&mut ticks, 5, 100), [18, 1, 17, 2]);
        assert!(!ticks.has_scheduled(BlockPos::new(2, 0, 0), 1));
        assert_eq!(run(&mut ticks, 6, 100), [3]);
    }

    #[test]
    fn budget_leaves_the_rest_for_later() {
        let mut ticks = LevelTicks::default();
        ticks.add_container(ChunkPos::new(0, 0), Vec::new());
        for i in 0..5 {
            ticks.schedule(tick(1, i, 1, 0, i64::from(i)));
        }
        assert_eq!(run(&mut ticks, 1, 2), [0, 1]);
        assert_eq!(run(&mut ticks, 2, 10), [2, 3, 4]);
    }

    #[test]
    fn saved_ticks_round_trip_and_run_before_new_ones() {
        let mut ticks = LevelTicks::default();
        let chunk = ChunkPos::new(0, 0);
        ticks.add_container(chunk, Vec::new());
        ticks.schedule(tick(7, 4, 103, 1, 10));
        ticks.schedule(tick(7, 5, 101, 0, 11));
        let saved = ticks.remove_container(chunk, 100);
        assert_eq!(saved.iter().map(|t| t.delay).collect::<Vec<_>>(), [3, 1]);
        ticks.add_container(chunk, saved);
        // Pending until the chunk ticks: they block the same tick, keep their delays and do
        // not run.
        assert!(!ticks.schedule(tick(7, 5, 60, 0, 0)));
        assert_eq!(run(&mut ticks, 53, 10), Vec::<i32>::new());
        assert_eq!(
            ticks
                .pack(chunk, 40)
                .iter()
                .map(|t| t.delay)
                .collect::<Vec<_>>(),
            [3, 1]
        );
        assert!(ticks.unpack(chunk, 50));
        ticks.schedule(tick(7, 6, 53, 1, 0));
        assert_eq!(run(&mut ticks, 53, 10), [5, 4, 6]);
    }

    /// Drain order of one tick in each of 8 ticking chunks (all tying), with `ring` more
    /// chunks whose stored ticks are pending or, with `unpack_ring`, unpacked.
    fn drain_with_ring(ring: i32, unpack_ring: bool) -> Vec<i32> {
        let mut ticks = LevelTicks::default();
        let saved = |x: i32, z: i32| {
            vec![SavedTick {
                kind: 1,
                pos: BlockPos::new(x * 16, 0, z * 16),
                delay: 1,
                priority: 0,
            }]
        };
        for x in 0..8 {
            ticks.add_container(ChunkPos::new(x, 0), saved(x, 0));
            ticks.unpack(ChunkPos::new(x, 0), 0);
        }
        for x in 0..ring {
            ticks.add_container(ChunkPos::new(x, 1), saved(x, 1));
            if unpack_ring {
                ticks.unpack(ChunkPos::new(x, 1), 0);
            }
        }
        ticks.collect(1, 100, |c| c.z == 0, |_| {});
        std::iter::from_fn(|| ticks.next_to_run())
            .map(|(pos, _)| pos.x >> 4)
            .collect()
    }

    #[test]
    fn pending_stored_ticks_leave_the_drain_order_alone() {
        // `nextTickForContainer` holds only containers with scheduled ticks: those of chunks
        // that do not tick yet (stored ticks still pending) do not resize it (#389).
        let alone = drain_with_ring(0, false);
        assert_eq!(drain_with_ring(24, false), alone);
        assert_ne!(drain_with_ring(24, true), alone);
    }
}
