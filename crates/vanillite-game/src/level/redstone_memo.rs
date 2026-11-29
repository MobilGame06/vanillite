//! Facts about block positions that redstone wire cascades read again and again and that stay
//! true while only wire states change: the neighbourhood of a wire position (the signal of the
//! blocks around it, whether wire survives there, which nearby positions hold wire) and whether
//! a neighbour update of a position does nothing (its block has no `neighborChanged`).
//!
//! The memo is bound to the chunks' read key, which every chunk change moves.
//! [`Level::set_block_depth`] explains its own moves: a wire-to-wire change keeps every entry
//! ([`RedstoneMemo::wire_changed`]), any other block change drops the entries within two blocks
//! of it ([`RedstoneMemo::block_changed`]), as far as the facts above reach. Any other move
//! (chunk loads and unloads, ticket changes) starts a new generation, which drops all entries
//! at once. Entries are only used while block reads have no side effects
//! ([`vanillite_world::chunks::Chunks::reads_are_pure`]), so the reads they save are the ones
//! Vanilla could not tell apart.

use vanillite_base::BlockPos;

/// Slots of the direct-mapped table: 128 KiB once a wire updates.
const SLOTS: usize = 8192;

/// [`Entry::facts`]: a neighbour update at the position does nothing.
const INERT: u32 = 1 << 31;

/// One slot.
#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    /// [`BlockPos::as_long`] of the position.
    pos: i64,
    /// The generation the entry belongs to; 0 marks an empty slot.
    generation: u32,
    /// [`INERT`] and the packed wire neighbourhood in the other bits (0 if not known).
    facts: u32,
}

/// [`BlockPos::as_long`] of `pos` if it fits its 26, 12 and 26 bits (positions far outside
/// the world do not and are not kept).
#[inline(always)]
fn key_of(pos: BlockPos) -> Option<i64> {
    let fits = |v: i32, bits: u32| (v as u32).wrapping_add(1 << (bits - 1)) < 1 << bits;
    (fits(pos.x, 26) && fits(pos.y, 12) && fits(pos.z, 26)).then(|| pos.as_long())
}

/// See the module documentation.
#[derive(Debug, Default)]
pub(crate) struct RedstoneMemo {
    /// The chunks' read key the entries of [`Self::generation`] are valid for.
    key: (u64, u64),
    generation: u32,
    slots: Option<Box<[Entry]>>,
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
            self.slots = None;
            self.generation = 1;
        }
    }

    /// The facts known about `pos` under `key` (0 if none).
    #[inline(always)]
    fn facts(&mut self, key: (u64, u64), pos: BlockPos) -> u32 {
        self.sync(key);
        let (Some(slots), Some(packed)) = (self.slots.as_deref(), key_of(pos)) else {
            return 0;
        };
        let entry = slots[slot(packed)];
        if entry.generation == self.generation && entry.pos == packed {
            entry.facts
        } else {
            0
        }
    }

    /// Adds `facts` to what is known about `pos` under `key`; an entry of another position in
    /// its slot is replaced.
    fn add(&mut self, key: (u64, u64), pos: BlockPos, facts: u32) {
        self.sync(key);
        let Some(packed) = key_of(pos) else {
            return;
        };
        let generation = self.generation;
        let slots = self
            .slots
            .get_or_insert_with(|| vec![Entry::default(); SLOTS].into_boxed_slice());
        let entry = &mut slots[slot(packed)];
        if entry.generation != generation || entry.pos != packed {
            *entry = Entry {
                pos: packed,
                generation,
                facts: 0,
            };
        }
        entry.facts |= facts;
    }

    /// The packed wire neighbourhood of `pos` if it is known under `key`.
    #[inline]
    pub(crate) fn wire(&mut self, key: (u64, u64), pos: BlockPos) -> Option<u32> {
        Some(self.facts(key, pos) & !INERT).filter(|&wire| wire != 0)
    }

    /// Keeps the packed wire neighbourhood `wire` of `pos` under `key`: not 0, bit 31 clear.
    pub(crate) fn put_wire(&mut self, key: (u64, u64), pos: BlockPos, wire: u32) {
        debug_assert!(wire != 0 && wire & INERT == 0);
        self.add(key, pos, wire);
    }

    /// Whether a neighbour update at `pos` is known to do nothing under `key`.
    #[inline]
    pub(crate) fn inert(&mut self, key: (u64, u64), pos: BlockPos) -> bool {
        self.facts(key, pos) & INERT != 0
    }

    /// Notes that a neighbour update at `pos` does nothing under `key`.
    pub(crate) fn put_inert(&mut self, key: (u64, u64), pos: BlockPos) {
        self.add(key, pos, INERT);
    }

    /// A block change from wire to wire moved the chunks' read key from `before` to `after`:
    /// no fact changes, so the entries stay valid if they were valid before.
    #[inline]
    pub(crate) fn wire_changed(&mut self, before: (u64, u64), after: (u64, u64)) {
        if self.key == before {
            self.key = after;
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
        for (dx, dy, dz) in NEAR {
            if let Some(near) = key_of(pos.offset(dx, dy, dz)) {
                let entry = &mut slots[slot(near)];
                if entry.pos == near {
                    entry.generation = 0;
                }
            }
        }
    }
}

/// The slot of a packed position.
#[inline(always)]
fn slot(packed: i64) -> usize {
    ((packed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - SLOTS.trailing_zeros())) as usize
        & (SLOTS - 1)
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
        memo.put_wire((1, 1), a, 5);
        memo.put_inert((1, 1), b);
        // Wire changes keep everything.
        memo.wire_changed((1, 1), (1, 2));
        assert_eq!(memo.wire((1, 2), a), Some(5));
        // A block change drops what is near it only.
        memo.block_changed((1, 2), (1, 3), BlockPos::new(1, 1, 0));
        assert_eq!(memo.wire((1, 3), a), None);
        assert!(memo.inert((1, 3), b));
        // An unexplained move drops everything.
        assert!(!memo.inert((1, 4), b));
    }
}
