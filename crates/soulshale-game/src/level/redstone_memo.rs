//! Facts about block positions that redstone wire cascades read again and again and that stay
//! true while only wire states change: the neighbourhood of a wire position (the signal of the
//! blocks around it, whether wire survives there, which nearby positions hold wire) and whether
//! a neighbour update of a position does nothing (its block has no `neighborChanged`).
//!
//! The memo is bound to the chunks' read key, which every chunk change moves.
//! The memo also keeps, per position, which of its six neighbours a neighbour update would
//! reach a block with `neighborChanged` at ([`RedstoneMemo::neighbours`]), so a wire's
//! multi-neighbour updates skip the ones that do nothing with one lookup.
//!
//! [`Level::set_block_depth`] explains its own moves: a wire-to-wire change keeps every entry
//! ([`RedstoneMemo::wire_changed`]), any other block change drops the entries within two blocks
//! of it ([`RedstoneMemo::block_changed`]), as far as the facts above reach. Any other move
//! (chunk loads and unloads, ticket changes) starts a new generation, which drops all entries
//! at once. Entries are only used while block reads have no side effects
//! ([`soulshale_world::chunks::Chunks::reads_are_pure`]), so the reads they save are the ones
//! Vanilla could not tell apart.

use soulshale_base::BlockPos;

/// Slots of the direct-mapped table: 128 KiB once a wire updates. While entries keep
/// replacing live entries of other positions (many wires at once), the table doubles up to
/// [`MAX_SLOTS`] (1 MiB).
const SLOTS: usize = 8192;

/// See [`SLOTS`].
const MAX_SLOTS: usize = 1 << 16;

/// [`Entry::facts`]: a neighbour update at the position does nothing.
const INERT: u32 = 1 << 31;

/// [`Entry::facts`]: the block's shape never changes ([`Known::plain`]).
const PLAIN: u32 = 1 << 27;

/// [`Entry::facts`]: the bits of the packed wire neighbourhood.
const WIRE: u32 = 1 << 30 | 0xF_FFFF;

/// [`Entry::facts`]: [`NEIGHBOURS_SHIFT`] holds the neighbour mask.
const NEIGHBOURS_KNOWN: u32 = 1 << 26;

/// [`Entry::facts`]: the first of the six bits of the neighbour mask.
const NEIGHBOURS_SHIFT: u32 = 20;

/// One slot.
#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    /// [`BlockPos::as_long`] of the position.
    pos: i64,
    /// [`INERT`], the neighbour mask and the packed wire neighbourhood (0 if not known).
    facts: u32,
    /// The generation the entry belongs to; 0 marks an empty slot.
    generation: u16,
    /// With a wire neighbourhood: the wire state at the position, if it holds wire in a
    /// chunk that is loaded now (else 0). Wire-to-wire changes keep it up to date.
    state: u16,
}

/// What the memo knows about one position ([`RedstoneMemo::known`]); nothing by default.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Known {
    facts: u32,
    state: u16,
}

impl Known {
    /// The block at the position is plain: its shape update does nothing.
    #[inline]
    pub(crate) fn plain(self) -> bool {
        self.facts & PLAIN != 0
    }

    /// A neighbour update at the position does nothing ([`RedstoneMemo::put_inert`]).
    #[inline]
    pub(crate) fn inert(self) -> bool {
        self.facts & INERT != 0
    }

    /// The packed wire neighbourhood ([`RedstoneMemo::wire`]); known whenever
    /// [`Self::wire_state`] is.
    #[inline]
    pub(crate) fn wire(self) -> u32 {
        self.facts & WIRE
    }

    /// The wire state at the position ([`RedstoneMemo::wire_state`]).
    #[inline]
    pub(crate) fn wire_state(self) -> Option<u16> {
        (self.facts & WIRE != 0 && self.state != 0).then_some(self.state)
    }
}

/// [`BlockPos::as_long`] of `pos` if it fits its 26, 12 and 26 bits (positions far outside
/// the world do not and are not kept).
#[inline(always)]
fn key_of(pos: BlockPos) -> Option<i64> {
    let horizontal = (pos.x as u32).wrapping_add(1 << 25) | (pos.z as u32).wrapping_add(1 << 25);
    let vertical = (pos.y as u32).wrapping_add(1 << 11);
    (horizontal >> 26 | vertical >> 12 == 0).then(|| pos.as_long())
}

/// See the module documentation.
#[derive(Debug, Default)]
pub(crate) struct RedstoneMemo {
    /// The chunks' read key the entries of [`Self::generation`] are valid for.
    key: (u64, u64),
    generation: u16,
    slots: Option<Box<[Entry]>>,
    /// Entries added since the last growth check, and how many of them replaced a live entry
    /// of another position.
    added: u32,
    replaced: u32,
}

/// The positions within two blocks (Manhattan distance) of the origin.
const NEAR: [(i32, i32, i32); 25] = {
    let mut near = [(0, 0, 0); 25];
    let mut i = 0;
    let mut dx: i32 = -2;
    while dx <= 2 {
        let mut dy: i32 = -2;
        while dy <= 2 {
            let mut dz: i32 = -2;
            while dz <= 2 {
                let distance = dx.abs() + dy.abs() + dz.abs();
                if distance <= 2 {
                    near[i] = (dx, dy, dz);
                    i += 1;
                }
                dz += 1;
            }
            dy += 1;
        }
        dx += 1;
    }
    near
};

impl RedstoneMemo {
    /// Moves the memo to `key`: entries of another key are dropped.
    #[inline(always)]
    fn sync(&mut self, key: (u64, u64)) {
        if key != self.key {
            self.new_generation(key);
        }
    }

    #[cold]
    #[inline(never)]
    fn new_generation(&mut self, key: (u64, u64)) {
        self.key = key;
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            // Old generations would come back: empty the table.
            if let Some(slots) = self.slots.as_deref_mut() {
                slots.fill(Entry::default());
            }
            self.generation = 1;
        }
    }

    /// The facts known about `pos` under `key` (0 if none).
    #[inline(always)]
    fn facts(&mut self, key: (u64, u64), pos: BlockPos) -> u32 {
        self.entry(key, pos).map_or(0, |entry| entry.facts)
    }

    /// The entry of `pos` under `key`.
    #[inline(always)]
    fn entry(&mut self, key: (u64, u64), pos: BlockPos) -> Option<Entry> {
        self.sync(key);
        let (Some(slots), Some(packed)) = (self.slots.as_deref(), key_of(pos)) else {
            return None;
        };
        let entry = slots[slot(packed, slots.len())];
        (entry.generation == self.generation && entry.pos == packed).then_some(entry)
    }

    /// Adds `facts` to what is known about `pos` under `key`; an entry of another position in
    /// its slot is replaced.
    fn add(&mut self, key: (u64, u64), pos: BlockPos, facts: u32, state: Option<u16>) {
        self.sync(key);
        let Some(packed) = key_of(pos) else {
            return;
        };
        let generation = self.generation;
        let slots = self
            .slots
            .get_or_insert_with(|| vec![Entry::default(); SLOTS].into_boxed_slice());
        let len = slots.len();
        let mut index = slot(packed, len);
        let entry = slots[index];
        if entry.generation != generation || entry.pos != packed {
            self.added += 1;
            self.replaced += u32::from(entry.generation == generation);
            if self.added as usize >= len {
                self.check_growth(len);
            }
        }
        let Some(slots) = self.slots.as_deref_mut() else {
            return;
        };
        if slots.len() != len {
            index = slot(packed, slots.len());
        }
        let entry = &mut slots[index];
        if entry.generation != generation || entry.pos != packed {
            *entry = Entry {
                pos: packed,
                generation,
                facts: 0,
                state: 0,
            };
        }
        entry.facts |= facts;
        if let Some(state) = state {
            entry.state = state;
        }
    }

    /// After [`SLOTS`]-many additions to a table of `len` slots: a table where more than a
    /// quarter of them replaced live entries doubles (empty, the entries come back as they
    /// are read again).
    #[cold]
    #[inline(never)]
    fn check_growth(&mut self, len: usize) {
        if self.replaced as usize * 4 > self.added as usize && len < MAX_SLOTS {
            self.slots = Some(vec![Entry::default(); len * 2].into_boxed_slice());
        }
        self.added = 0;
        self.replaced = 0;
    }

    /// The packed wire neighbourhood of `pos` if it is known under `key`.
    #[inline]
    pub(crate) fn wire(&mut self, key: (u64, u64), pos: BlockPos) -> Option<u32> {
        Some(self.facts(key, pos) & WIRE).filter(|&wire| wire != 0)
    }

    /// Keeps the packed wire neighbourhood `wire` of `pos` under `key` (not 0, in [`WIRE`])
    /// and the wire state there if it holds wire in a chunk that is loaded now (else 0).
    pub(crate) fn put_wire(&mut self, key: (u64, u64), pos: BlockPos, wire: u32, state: u16) {
        debug_assert!(wire != 0 && wire & !WIRE == 0);
        self.add(key, pos, wire, Some(state));
    }

    /// The wire state at `pos` if it is known under `key` (see [`Self::put_wire`]): `pos`
    /// holds that wire in a chunk that is loaded now.
    #[inline]
    pub(crate) fn wire_state(&mut self, key: (u64, u64), pos: BlockPos) -> Option<u16> {
        self.known(key, pos).wire_state()
    }

    /// What is known about `pos` under `key`.
    #[inline]
    pub(crate) fn known(&mut self, key: (u64, u64), pos: BlockPos) -> Known {
        self.entry(key, pos)
            .map_or(Known::default(), |entry| Known {
                facts: entry.facts,
                state: entry.state,
            })
    }

    /// Notes that the block at `pos` is plain under `key` ([`Known::plain`]).
    pub(crate) fn put_plain(&mut self, key: (u64, u64), pos: BlockPos) {
        self.add(key, pos, PLAIN, None);
    }

    /// Bit `i` for the neighbour of `pos` in `NeighborUpdater.UPDATE_ORDER[i]`: a neighbour
    /// update there may do something (0: its block has no `neighborChanged`), if known under
    /// `key`.
    #[inline]
    pub(crate) fn neighbours(&mut self, key: (u64, u64), pos: BlockPos) -> Option<u8> {
        let facts = self.facts(key, pos);
        (facts & NEIGHBOURS_KNOWN != 0).then_some((facts >> NEIGHBOURS_SHIFT) as u8 & 63)
    }

    /// Keeps the neighbour mask ([`Self::neighbours`]) of `pos` under `key`.
    pub(crate) fn put_neighbours(&mut self, key: (u64, u64), pos: BlockPos, mask: u8) {
        debug_assert!(mask < 64);
        self.add(
            key,
            pos,
            NEIGHBOURS_KNOWN | u32::from(mask) << NEIGHBOURS_SHIFT,
            None,
        );
    }

    /// Notes that a neighbour update at `pos` does nothing under `key`.
    pub(crate) fn put_inert(&mut self, key: (u64, u64), pos: BlockPos) {
        self.add(key, pos, INERT, None);
    }

    /// A block change from wire to wire `state` at `pos` moved the chunks' read key from
    /// `before` to `after`: no fact changes, so the entries stay valid if they were valid
    /// before; the wire state kept for `pos` follows.
    #[inline]
    pub(crate) fn wire_changed(
        &mut self,
        before: (u64, u64),
        after: (u64, u64),
        pos: BlockPos,
        state: u16,
    ) {
        if self.key != before {
            return;
        }
        self.key = after;
        let (Some(slots), Some(packed)) = (self.slots.as_deref_mut(), key_of(pos)) else {
            return;
        };
        let entry = &mut slots[slot(packed, slots.len())];
        if entry.generation == self.generation && entry.pos == packed && entry.state != 0 {
            entry.state = state;
        }
    }

    /// Another block change at `pos` moved the chunks' read key from `before` to `after`: the
    /// facts within two blocks of `pos` may have changed, the others stay valid if they were
    /// valid before.
    pub(crate) fn block_changed(&mut self, before: (u64, u64), after: (u64, u64), pos: BlockPos) {
        if self.key != before {
            return;
        }
        self.key = after;
        let Some(slots) = self.slots.as_mut() else {
            return;
        };
        let len = slots.len();
        for (dx, dy, dz) in NEAR {
            if let Some(near) = key_of(pos.offset(dx, dy, dz)) {
                let entry = &mut slots[slot(near, len)];
                if entry.pos == near {
                    entry.generation = 0;
                }
            }
        }
    }
}

/// The slot of a packed position in a table of `len` (a power of two) slots.
#[inline(always)]
fn slot(packed: i64, len: usize) -> usize {
    ((packed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - len.trailing_zeros())) as usize
        & (len - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_holds_the_positions_within_two_blocks() {
        let mut near = NEAR.to_vec();
        near.sort_unstable();
        near.dedup();
        assert_eq!(near.len(), 25);
        assert!(
            near.iter()
                .all(|(x, y, z)| x.abs() + y.abs() + z.abs() <= 2)
        );
    }

    #[test]
    fn keys_are_the_positions_that_pack() {
        let edge = BlockPos::new((1 << 25) - 1, -(1 << 11), -(1 << 25));
        assert_eq!(key_of(edge).map(BlockPos::from_long), Some(edge));
        assert_eq!(key_of(BlockPos::new(1 << 25, 0, 0)), None);
        assert_eq!(key_of(BlockPos::new(0, 1 << 11, 0)), None);
        assert_eq!(key_of(BlockPos::new(0, 0, -(1 << 25) - 1)), None);
    }

    #[test]
    fn changes_keep_or_drop_entries() {
        let mut memo = RedstoneMemo::default();
        let (a, b) = (BlockPos::new(0, 0, 0), BlockPos::new(10, 0, 0));
        memo.put_wire((1, 1), a, 5, 7);
        memo.put_inert((1, 1), b);
        // Wire changes keep everything, and the wire state follows.
        memo.wire_changed((1, 1), (1, 2), a, 9);
        assert_eq!(memo.wire((1, 2), a), Some(5));
        assert_eq!(memo.wire_state((1, 2), a), Some(9));
        // A block change drops what is near it only.
        memo.block_changed((1, 2), (1, 3), BlockPos::new(1, 1, 0));
        assert_eq!(memo.wire((1, 3), a), None);
        assert!(memo.known((1, 3), b).inert());
        // An unexplained move drops everything.
        assert!(!memo.known((1, 4), b).inert());
    }

    #[test]
    fn facts_of_one_position_stay_apart() {
        let mut memo = RedstoneMemo::default();
        let a = BlockPos::new(3, -60, 7);
        memo.put_wire((1, 1), a, 1 << 30 | 0xABC15, 0);
        assert_eq!(memo.neighbours((1, 1), a), None);
        memo.put_neighbours((1, 1), a, 0b10_0101);
        memo.put_inert((1, 1), a);
        assert_eq!(memo.wire((1, 1), a), Some(1 << 30 | 0xABC15));
        assert_eq!(memo.wire_state((1, 1), a), None);
        assert_eq!(memo.neighbours((1, 1), a), Some(0b10_0101));
        assert!(memo.known((1, 1), a).inert());
    }

    #[test]
    fn a_thrashed_table_grows() {
        let mut memo = RedstoneMemo::default();
        for i in 0..4 * SLOTS as i32 {
            memo.put_inert((1, 1), BlockPos::new(i, 0, 0));
        }
        assert!(memo.slots.as_ref().is_some_and(|s| s.len() > SLOTS));
        let pos = BlockPos::new(5, 0, 0);
        memo.put_inert((1, 1), pos);
        assert!(memo.known((1, 1), pos).inert());
    }
}
