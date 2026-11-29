//! The batch block functions of plugin ABI 1.26: whole sections of a chunk read and written
//! as palette and indices (world editors), with biomes and block entities.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use vanillite_abi::{limits, status};
use vanillite_base::{BlockPos, ChunkPos};
use vanillite_chunk::SectionBlocks;
use vanillite_data::block::BlockState;
use vanillite_game::level::{Level, update};
use vanillite_nbt::Tag;
use vanillite_plugin_host::{ChunkRead, ChunkWrite, WorldTask};

use super::PluginWorld;
use crate::global::Global;
use crate::world::{ServerWorld, WorldId};

type Result<T> = std::result::Result<T, i32>;

/// How long a world's owner runs queued batch calls before it lets its next tick run.
const SLICE: Duration = Duration::from_millis(20);

/// The batch block calls of plugin threads, queued per world and run by the world's owner
/// between its ticks in slices of at most [`SLICE`]: an edit from many plugin threads at once
/// holds a tick back by one slice at most.
#[derive(Default)]
pub(crate) struct Queues(Mutex<HashMap<u32, Arc<Queue>>>);

#[derive(Default)]
struct Queue {
    tasks: Mutex<VecDeque<WorldTask>>,
    /// A drain of this queue is on its way to the world's owner.
    scheduled: AtomicBool,
}

impl Queue {
    fn pop(&self) -> Option<WorldTask> {
        self.tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }

    /// Drops every queued call unrun: their callers get [`status::NOT_FOUND`].
    fn abandon(&self) {
        self.tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.scheduled.store(false, Ordering::Release);
    }
}

/// A scheduled drain; abandons its queue when the world's owner drops it unrun (the world
/// unloaded, the server stopped).
struct Drain(Option<Arc<Queue>>);

impl Drop for Drain {
    fn drop(&mut self) {
        if let Some(queue) = self.0.take() {
            queue.abandon();
        }
    }
}

impl Queues {
    /// Queues `task` for the owner of `world`; `false` for an unknown or unloaded world.
    pub(crate) fn run(&self, global: &Weak<Global>, world: u32, task: WorldTask) -> bool {
        let queue = Arc::clone(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(world)
                .or_default(),
        );
        queue
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(task);
        if !queue.scheduled.swap(true, Ordering::AcqRel) && !schedule(global, world, &queue) {
            queue.abandon();
            return false;
        }
        true
    }
}

/// Sends a drain of `queue` to the owner of `world`.
fn schedule(global: &Weak<Global>, world: u32, queue: &Arc<Queue>) -> bool {
    let (Some(g), Ok(id)) = (global.upgrade(), u16::try_from(world)) else {
        return false;
    };
    let Some(handle) = g.handle.get() else {
        return false;
    };
    let (weak, drain) = (Weak::clone(global), Drain(Some(Arc::clone(queue))));
    handle.run_in_world(WorldId(id), move |w| run_slice(w, &weak, world, drain))
}

/// Runs queued calls for one slice, then schedules the rest behind the world's next tick.
fn run_slice(w: &mut ServerWorld, global: &Weak<Global>, world: u32, mut drain: Drain) {
    let (Some(g), Some(queue)) = (global.upgrade(), drain.0.take()) else {
        return;
    };
    let start = Instant::now();
    while start.elapsed() < SLICE {
        if let Some(task) = queue.pop() {
            task(&mut PluginWorld(w, &g));
            continue;
        }
        queue.scheduled.store(false, Ordering::Release);
        // A call queued between the pop and the store saw the drain still scheduled: take it.
        let empty = queue
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty();
        if empty || queue.scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
    }
    if !schedule(global, world, &queue) {
        queue.abandon();
    }
}

/// The chunk at `x`, `z` loaded full, loading it first with `load`.
fn chunk(level: &mut Level, x: i32, z: i32, load: bool) -> Result<ChunkPos> {
    let limit = 30_000_000 >> 4;
    if x.abs() > limit || z.abs() > limit {
        return Err(status::INVALID_ARGUMENT);
    }
    let pos = ChunkPos::new(x, z);
    if load && level.chunks.chunk(pos).is_none() {
        level.load_chunk(pos);
    }
    if level.chunks.chunk(pos).is_none() {
        return Err(status::NOT_FOUND);
    }
    Ok(pos)
}

thread_local! {
    /// Palette index by block state id plus one (0: not in the palette) of the section being
    /// read; cleared again after each section.
    static INDEX: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn read_chunk(w: &mut PluginWorld<'_>, read: &mut ChunkRead<'_>) -> Result<()> {
    let level = w.0.level_mut();
    let pos = chunk(level, read.x, read.z, read.load)?;
    let proto = level.chunks.chunk(pos).ok_or(status::NOT_FOUND)?;
    let chunk = &proto.chunk;
    let min = chunk.min_section();
    let count = chunk.section_count();
    let mut states = [0u16; 4096];
    for section in &mut read.sections {
        let index = usize::try_from(section.y - min)
            .ok()
            .filter(|&i| i < count)
            .ok_or(status::INVALID_ARGUMENT)?;
        match chunk.section_blocks(index) {
            SectionBlocks::Paletted(s) => s.blocks().copy_to(&mut states),
            blocks @ SectionBlocks::Dense(_) => {
                for (i, state) in states.iter_mut().enumerate() {
                    *state = blocks.block((i & 15) as u32, (i >> 8) as u32, ((i >> 4) & 15) as u32);
                }
            }
        }
        let mut len = 0u32;
        INDEX.with_borrow_mut(|lookup| {
            if lookup.is_empty() {
                lookup.resize(usize::from(u16::MAX) + 1, 0);
            }
            for (i, &state) in states.iter().enumerate() {
                let slot = &mut lookup[usize::from(state)];
                if *slot == 0 {
                    section.palette[len as usize] = u32::from(state);
                    len += 1;
                    *slot = len as u16;
                }
                section.indices[i] = *slot - 1;
            }
            for &state in &section.palette[..len as usize] {
                lookup[state as usize] = 0;
            }
        });
        section.palette_len = len;
        if let Some(biomes) = section.biomes.as_deref_mut() {
            let cells = &chunk.biome_sections()[index];
            for (i, biome) in biomes.iter_mut().enumerate() {
                *biome =
                    u32::from(cells.biome((i & 3) as u32, (i >> 4) as u32, ((i >> 2) & 3) as u32));
            }
        }
    }
    if let Some(out) = &mut read.block_entities {
        let mut positions: Vec<BlockPos> =
            level.block_entities.in_chunk(pos).map(|(p, _)| p).collect();
        positions.extend(proto.block_entities.iter().map(|d| d.pos));
        positions.sort_unstable_by_key(|p| (p.y, p.z, p.x));
        positions.dedup();
        out.extend(
            positions
                .into_iter()
                .filter_map(|p| level.block_entity_nbt(p)),
        );
    }
    Ok(())
}

pub(super) fn write_chunk(w: &mut PluginWorld<'_>, write: &ChunkWrite<'_>) -> Result<u32> {
    let level = w.0.level_mut();
    let pos = chunk(level, write.x, write.z, write.load)?;
    let (min, count) = {
        let chunk = &level.chunks.chunk(pos).ok_or(status::NOT_FOUND)?.chunk;
        (chunk.min_section(), chunk.section_count())
    };
    let biome_count = level.climate().map_or(0, |c| c.biomes.all().len());
    let mut indices = Vec::with_capacity(write.sections.len());
    for section in &write.sections {
        let index = usize::try_from(section.y - min)
            .ok()
            .filter(|&i| i < count)
            .ok_or(status::INVALID_ARGUMENT)?;
        let block_ok = |&s: &u32| {
            s == limits::NO_BLOCK || u16::try_from(s).is_ok_and(|s| BlockState(s).is_valid())
        };
        let biome_ok = |&b: &u32| b == limits::NO_BLOCK || (b as usize) < biome_count;
        if !section.palette.iter().all(block_ok)
            || !section.biomes.is_none_or(|b| b.iter().all(biome_ok))
        {
            return Err(status::INVALID_ARGUMENT);
        }
        indices.push(index);
    }
    let mut changed = 0usize;
    for section in &write.sections {
        let Some(ids) = section.indices else {
            continue;
        };
        let palette = section.palette;
        let state = |i: usize| {
            let s = palette[usize::from(ids[i])];
            (s != limits::NO_BLOCK).then_some(s as u16)
        };
        if write.update {
            for i in 0..4096 {
                let Some(s) = state(i) else {
                    continue;
                };
                let at = BlockPos::new(
                    (pos.x << 4) | (i & 15) as i32,
                    (section.y << 4) | (i >> 8) as i32,
                    (pos.z << 4) | ((i >> 4) & 15) as i32,
                );
                if level.set_block(at, BlockState(s), update::ALL) {
                    changed += 1;
                }
            }
        } else {
            changed += level
                .set_section_blocks(pos, section.y, state)
                .ok_or(status::NOT_FOUND)?;
        }
    }
    if write.sections.iter().any(|s| s.biomes.is_some()) {
        let biomes_changed = level
            .chunks
            .modify_chunk(pos, |proto| {
                let mut any = false;
                for (section, &index) in write.sections.iter().zip(&indices) {
                    let Some(biomes) = section.biomes else {
                        continue;
                    };
                    let cells = proto.chunk.section_mut(index).biomes_mut();
                    for (i, &b) in biomes.iter().enumerate() {
                        if b == limits::NO_BLOCK {
                            continue;
                        }
                        let (x, y, z) = ((i & 3) as u32, (i >> 4) as u32, ((i >> 2) & 3) as u32);
                        any |= cells.set_at(x, y, z, b as u16) != b as u16;
                    }
                }
                any
            })
            .ok_or(status::NOT_FOUND)?;
        if biomes_changed {
            crate::commands::resend_biomes(level, &[pos]);
        }
    }
    for nbt in &write.block_entities {
        let int = |key: &str| match nbt.get(key) {
            Some(Tag::Int(v)) => Some(*v),
            _ => None,
        };
        let (Some(x), Some(y), Some(z)) = (int("x"), int("y"), int("z")) else {
            continue;
        };
        if x >> 4 != pos.x || z >> 4 != pos.z {
            continue;
        }
        match super::world_api::merge_block_entity_nbt(w, [x, y, z], nbt) {
            Ok(()) | Err(status::NOT_FOUND) => {}
            Err(s) => return Err(s),
        }
    }
    Ok(u32::try_from(changed).unwrap_or(u32::MAX))
}
