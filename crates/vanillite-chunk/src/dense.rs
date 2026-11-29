//! Dense block storage of a chunk during generation (#291 D, #340).
//!
//! From the terrain step until its light is done, a generated chunk keeps its block states in
//! plain `u16` arrays, one per section, column after column (`x + z * 16`), each bottom up,
//! instead of paletted sections: generation writes and reads nearly every block (terrain column
//! by column, features in their 3 × 3 area, the light grid), which is much cheaper there. The
//! sections then hold only the biomes (their block containers are air);
//! [`Chunk::pack_blocks`](crate::Chunk::pack_blocks) packs the blocks into palettes once.
//!
//! The section arrays are shared copy-on-write: a snapshot of a chunk shares them, a write
//! copies only the section it changes, and all sections of only air share one array until a
//! block is written there. They come from a [`DensePool`] and go back to it, so a flight
//! through new terrain reuses them instead of allocating, and the pool caps how many chunks
//! are dense at once (above the cap a chunk stays paletted, as without dense storage).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::container::{BlockStates, PalettedContainer};
use crate::facts::{self, BlockStateId};
use crate::section::Section;

/// The block state id of `minecraft:air` (the first state of the first block).
const AIR: u16 = 0;

/// Blocks of one section.
const ENTRIES: usize = 4096;

/// The block states of one section, column after column: `(column << 4) | y`.
type SectionArray = [u16; ENTRIES];

/// Most section arrays a pool keeps unused for the next chunks (16 chunks of 24 sections).
const IDLE: usize = 16 * 24;

/// Reusable section arrays of one world's generation, with a cap on the chunks that are
/// dense at once.
#[derive(Debug)]
pub struct DensePool {
    idle: Mutex<Vec<Arc<SectionArray>>>,
    /// The array every section of only air shares until it is written.
    air: Arc<SectionArray>,
    live: AtomicUsize,
    limit: usize,
}

impl DensePool {
    /// A pool that lets at most `limit` chunks become dense at once.
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            idle: Mutex::new(Vec::new()),
            air: Arc::new([AIR; ENTRIES]),
            live: AtomicUsize::new(0),
            limit,
        })
    }

    /// Dense chunks (including copies a write made while a snapshot held the original).
    pub fn live(&self) -> usize {
        self.live.load(Ordering::Relaxed)
    }

    /// The dense blocks of a chunk the terrain stage built column by column (`states`: column
    /// after column (`x + z * 16`), each `height` blocks bottom up; `air_only` tells per
    /// section whether it holds only `minecraft:air`), unless the cap is reached.
    pub fn from_columns(
        self: &Arc<Self>,
        states: &[u16],
        height: usize,
        air_only: impl Fn(usize) -> bool,
    ) -> Option<DenseBlocks> {
        if self.live.fetch_add(1, Ordering::Relaxed) >= self.limit {
            self.live.fetch_sub(1, Ordering::Relaxed);
            return None;
        }
        let count = height >> 4;
        let mut blocks = DenseBlocks {
            sections: vec![Arc::clone(&self.air); count],
            non_air: vec![0; count],
            air: Arc::clone(&self.air),
            pool: Arc::clone(self),
        };
        for section in (0..count).filter(|&section| !air_only(section)) {
            let mut own = self.array();
            let array = Arc::get_mut(&mut own).expect("fresh array");
            for (column, states) in states.chunks_exact(height).enumerate() {
                array[column << 4..][..16].copy_from_slice(&states[section << 4..][..16]);
            }
            blocks.non_air[section] = DenseBlocks::count_all(&array[..]);
            blocks.sections[section] = own;
        }
        Some(blocks)
    }

    /// Frees the unused arrays.
    pub fn release_memory(&self) {
        self.lock().clear();
    }

    /// A section array of its own (contents unspecified).
    fn array(&self) -> Arc<SectionArray> {
        self.lock()
            .pop()
            .unwrap_or_else(|| Arc::new([AIR; ENTRIES]))
    }

    fn give(&self, sections: &mut Vec<Arc<SectionArray>>) {
        let mut idle = self.lock();
        for mut array in sections.drain(..) {
            if idle.len() < IDLE
                && !Arc::ptr_eq(&array, &self.air)
                && Arc::get_mut(&mut array).is_some()
            {
                idle.push(array);
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Arc<SectionArray>>> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The block states of a whole chunk, one shared array per section (column after column, each
/// bottom up), with the non-air count of every section (`SectionSummary::non_air`: blocks that
/// are not air, cave air or void air). A flat index ([`Self::index`]) is
/// `(section << 12) | (column << 4) | y`.
#[derive(Debug)]
pub struct DenseBlocks {
    sections: Vec<Arc<SectionArray>>,
    non_air: Vec<u16>,
    /// The shared array of sections of only air.
    air: Arc<SectionArray>,
    pool: Arc<DensePool>,
}

impl Clone for DenseBlocks {
    fn clone(&self) -> Self {
        // A copy a write makes while a snapshot holds the original: it shares the sections
        // and counts as one more dense chunk of the pool (past its cap; the copy replaces the
        // original when the snapshot goes).
        self.pool.live.fetch_add(1, Ordering::Relaxed);
        Self {
            sections: self.sections.clone(),
            non_air: self.non_air.clone(),
            air: Arc::clone(&self.air),
            pool: Arc::clone(&self.pool),
        }
    }
}

impl Drop for DenseBlocks {
    fn drop(&mut self) {
        self.pool.live.fetch_sub(1, Ordering::Relaxed);
        self.pool.give(&mut self.sections);
    }
}

impl PartialEq for DenseBlocks {
    fn eq(&self, other: &Self) -> bool {
        self.sections.len() == other.sections.len()
            && self
                .sections
                .iter()
                .zip(&other.sections)
                .all(|(a, b)| Arc::ptr_eq(a, b) || a[..] == b[..])
    }
}

impl Eq for DenseBlocks {}

impl DenseBlocks {
    /// Heap bytes (`/vanillite memory`; arrays shared with snapshots counted here too).
    pub fn heap_bytes(&self) -> usize {
        let own = self
            .sections
            .iter()
            .filter(|s| !Arc::ptr_eq(s, &self.air))
            .count();
        own * ENTRIES * 2 + self.sections.capacity() * 8 + self.non_air.capacity() * 2
    }

    /// Number of sections.
    #[inline]
    pub fn sections(&self) -> usize {
        self.non_air.len()
    }

    /// Blocks per column.
    #[inline]
    pub fn height(&self) -> usize {
        self.non_air.len() << 4
    }

    /// The flat index of local x/z (the low four bits count) and `row`, the Y above the
    /// chunk's bottom (below [`Self::height`]).
    #[inline(always)]
    pub fn index(&self, x: i32, row: usize, z: i32) -> usize {
        ((row >> 4) << 12) | (((z & 15) as usize) << 8) | (((x & 15) as usize) << 4) | (row & 15)
    }

    /// The state at flat `index`.
    #[inline(always)]
    pub fn get(&self, index: usize) -> BlockStateId {
        self.sections[index >> 12][index & (ENTRIES - 1)]
    }

    /// Non-air blocks of `section`.
    #[inline]
    pub fn non_air(&self, section: usize) -> u16 {
        self.non_air[section]
    }

    /// Whether `section` is the shared array of only air (unwritten since it was air).
    #[inline]
    pub fn is_air(&self, section: usize) -> bool {
        Arc::ptr_eq(&self.sections[section], &self.air)
    }

    /// Whether `section` is the same array in `self` and `other` (unchanged between them).
    #[inline]
    pub fn same_section(&self, other: &Self, section: usize) -> bool {
        Arc::ptr_eq(&self.sections[section], &other.sections[section])
    }

    /// The states of `section` for writing (copied first if shared), and its non-air count
    /// for bulk writers, which keep it right themselves (see [`Self::count`]).
    #[inline]
    pub fn section_mut(&mut self, section: usize) -> (&mut SectionArray, &mut u16) {
        let slot = &mut self.sections[section];
        if Arc::ptr_eq(slot, &self.air) {
            let mut own = self.pool.array();
            Arc::get_mut(&mut own).expect("fresh array").fill(AIR);
            *slot = own;
        }
        (Arc::make_mut(slot), &mut self.non_air[section])
    }

    /// The state at flat `index` for writing; the caller keeps the non-air count right.
    #[inline]
    pub fn slot_mut(&mut self, index: usize) -> &mut BlockStateId {
        &mut self.section_mut(index >> 12).0[index & (ENTRIES - 1)]
    }

    /// Sets the state at flat `index` (in `section`) and returns the previous one.
    #[inline]
    pub fn set(&mut self, section: usize, index: usize, state: BlockStateId) -> BlockStateId {
        let old = self.get(index);
        if old == state {
            return old;
        }
        let (states, non_air) = self.section_mut(section);
        states[index & (ENTRIES - 1)] = state;
        let was = facts::block_flags(old) & facts::AIR == 0;
        let is = facts::block_flags(state) & facts::AIR == 0;
        *non_air = non_air
            .wrapping_add(u16::from(is))
            .wrapping_sub(u16::from(was));
        old
    }

    /// Whether `state` counts as non-air ([`Self::non_air`]).
    #[inline]
    pub fn count(state: BlockStateId) -> u16 {
        u16::from(facts::block_flags(state) & facts::AIR == 0)
    }

    /// The non-air states among `states` ([`Self::count`] summed, without a lookup per state).
    #[inline]
    pub fn count_all(states: &[u16]) -> u16 {
        match air_states() {
            Some([a, b, c]) => states
                .iter()
                .map(|&s| u16::from((s != a) & (s != b) & (s != c)))
                .sum(),
            None => states.iter().map(|&s| Self::count(s)).sum(),
        }
    }

    /// The states of `section`, column after column (`(column << 4) | y`).
    #[inline]
    pub fn section_states(&self, section: usize) -> &SectionArray {
        &self.sections[section]
    }

    /// The states of `section` in a section's entry order (`(y << 8) | (z << 4) | x`).
    pub fn copy_section(&self, section: usize, out: &mut [u16; ENTRIES]) {
        for (column, states) in self.sections[section]
            .as_chunks::<16>()
            .0
            .iter()
            .enumerate()
        {
            for (y, &state) in states.iter().enumerate() {
                out[(y << 8) | column] = state;
            }
        }
    }

    /// The paletted block container of `section` (palette in entry order of first occurrence).
    pub fn pack_section(&self, section: usize) -> PalettedContainer<BlockStates> {
        if self.is_air(section) {
            return PalettedContainer::new(AIR);
        }
        let mut scratch = [AIR; ENTRIES];
        self.copy_section(section, &mut scratch);
        PalettedContainer::from_values(&scratch)
    }

    /// A read view of `section`.
    #[inline]
    pub fn section(&self, section: usize) -> DenseSection<'_> {
        DenseSection {
            blocks: self,
            section,
        }
    }
}

/// The states that count as air (`isAir`: air, cave air, void air), if there are at most
/// three (repeated to fill the array).
fn air_states() -> Option<[u16; 3]> {
    static AIRS: OnceLock<Option<[u16; 3]>> = OnceLock::new();
    *AIRS.get_or_init(|| {
        let airs: Vec<u16> = (0..facts::block_state_count())
            .map(|state| state as u16)
            .filter(|&state| facts::block_flags(state) & facts::AIR != 0)
            .collect();
        (1..=3)
            .contains(&airs.len())
            .then(|| std::array::from_fn(|i| airs[i.min(airs.len() - 1)]))
    })
}

/// One section of [`DenseBlocks`].
#[derive(Clone, Copy, Debug)]
pub struct DenseSection<'a> {
    blocks: &'a DenseBlocks,
    section: usize,
}

impl DenseSection<'_> {
    #[inline(always)]
    fn block(&self, x: u32, y: u32, z: u32) -> BlockStateId {
        self.blocks.sections[self.section][((z as usize) << 8) | ((x as usize) << 4) | y as usize]
    }
}

/// The blocks of one section, paletted or dense: what readers of a chunk that may be dense
/// (the light engine) see instead of [`Section`].
#[derive(Clone, Copy, Debug)]
pub enum SectionBlocks<'a> {
    Paletted(&'a Section),
    Dense(DenseSection<'a>),
}

impl SectionBlocks<'_> {
    /// Only air in the section (`hasOnlyAir`).
    #[inline]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Paletted(section) => section.summary().is_empty(),
            Self::Dense(dense) => dense.blocks.non_air[dense.section] == 0,
        }
    }

    /// The state at local coordinates (0..16).
    #[inline(always)]
    pub fn block(&self, x: u32, y: u32, z: u32) -> BlockStateId {
        match self {
            Self::Paletted(section) => section.block(x, y, z),
            Self::Dense(dense) => dense.block(x, y, z),
        }
    }

    /// The state if the section is known to hold one state everywhere (paletted: the `Single`
    /// form; dense: the shared array of only air, otherwise never known without a scan).
    #[inline]
    pub fn single(&self) -> Option<BlockStateId> {
        match self {
            Self::Paletted(section) => section.blocks().single(),
            Self::Dense(dense) => dense.blocks.is_air(dense.section).then_some(AIR),
        }
    }

    /// Whether a state of the section may match `test` (a cheap filter for paletted sections;
    /// for dense ones only the shared array of only air is known).
    #[inline]
    pub fn may_contain(&self, test: impl Fn(u16) -> bool) -> bool {
        match self {
            Self::Paletted(section) => section.blocks().may_contain(test),
            Self::Dense(dense) => !dense.blocks.is_air(dense.section) || test(AIR),
        }
    }

    /// Copies the states in entry order (`(y << 8) | (z << 4) | x`).
    #[inline]
    pub fn copy_to(&self, out: &mut [u16; 4096]) {
        match self {
            Self::Paletted(section) => section.blocks().copy_to(out),
            Self::Dense(dense) => dense.blocks.copy_section(dense.section, out),
        }
    }
}
