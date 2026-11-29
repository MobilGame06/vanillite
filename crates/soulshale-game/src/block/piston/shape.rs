//! The cell grid of a moving piston's collision shape: Vanilla builds it with `Shapes.or`
//! (`joinUnoptimized(...).optimize()`), whose boxes come back from `Shapes.create` with their
//! power-of-two cell lines. Entities inside such a shape stop at its inner cell lines, so the
//! grid (not only its boxes) decides how far they move.

use std::cell::RefCell;
use std::collections::HashMap;

use soulshale_data::block::{BlockState, CollisionGrid};

/// `Shapes.EPSILON` and the merge tolerance of `IndirectMerger`.
const EPSILON: f64 = 1.0e-7;
/// Distinct moving piston shapes kept per thread; others collide by their boxes.
const CACHED_SHAPES: usize = 1024;

/// A `VoxelShape`: cell lines per axis and which cells are full (x, then y, then z).
#[derive(Clone, Debug)]
struct Shape {
    coords: [Vec<f64>; 3],
    full: Vec<bool>,
}

impl Shape {
    fn cells(&self, axis: usize) -> usize {
        self.coords[axis].len() - 1
    }

    fn index(&self, x: usize, y: usize, z: usize) -> usize {
        (x * self.cells(1) + y) * self.cells(2) + z
    }

    fn is_full(&self, x: usize, y: usize, z: usize) -> bool {
        x < self.cells(0)
            && y < self.cells(1)
            && z < self.cells(2)
            && self.full[self.index(x, y, z)]
    }

    /// The shape of a block state's collision grid, or of its single box.
    fn of_state(state: BlockState) -> Option<Shape> {
        if let Some(g) = state.collision_grid() {
            let coords = [g.x.to_vec(), g.y.to_vec(), g.z.to_vec()];
            let (nx, ny, nz) = (g.x.len() - 1, g.y.len() - 1, g.z.len() - 1);
            let mut full = Vec::with_capacity(nx * ny * nz);
            for x in 0..nx {
                for y in 0..ny {
                    for z in 0..nz {
                        full.push(g.is_full(x, y, z));
                    }
                }
            }
            return Some(Shape { coords, full });
        }
        let mut out = None;
        for b in state.collision_shape() {
            out = or(
                out,
                Some(Shape {
                    coords: [vec![b[0], b[3]], vec![b[1], b[4]], vec![b[2], b[5]]],
                    full: vec![true],
                }),
            );
        }
        out
    }

    /// `move(dx, dy, dz)` (`OffsetDoubleList`).
    fn moved(mut self, d: [f64; 3]) -> Shape {
        for (axis, coords) in self.coords.iter_mut().enumerate() {
            for c in coords {
                *c += d[axis];
            }
        }
        self
    }

    /// Whether the cell around `p` is full.
    fn full_at(&self, p: [f64; 3]) -> bool {
        let mut i = [0; 3];
        for axis in 0..3 {
            let c = &self.coords[axis];
            let above = c.partition_point(|&v| v <= p[axis]);
            if above == 0 || above >= c.len() {
                return false;
            }
            i[axis] = above - 1;
        }
        self.is_full(i[0], i[1], i[2])
    }

    /// `optimize()`: the shape rebuilt from its boxes.
    fn optimize(&self) -> Option<Shape> {
        let mut out = None;
        self.for_all_boxes(|b| out = or(out.take(), create(b)));
        out
    }

    /// `VoxelShape.forAllBoxes` (`BitSetDiscreteVoxelShape.forAllBoxes` with merged
    /// neighbours).
    fn for_all_boxes(&self, mut f: impl FnMut([f64; 6])) {
        let (nx, ny, nz) = (self.cells(0), self.cells(1), self.cells(2));
        let mut full = self.full.clone();
        let at = |x: usize, y: usize, z: usize| (x * ny + y) * nz + z;
        let strip_full = |full: &[bool], sz: usize, ez: usize, x: usize, y: usize| {
            x < nx && y < ny && (sz..ez).all(|z| full[at(x, y, z)])
        };
        let clear = |full: &mut [bool], sz: usize, ez: usize, x: usize, y: usize| {
            for z in sz..ez {
                full[at(x, y, z)] = false;
            }
        };
        let [cx, cy, cz] = &self.coords;
        for y in 0..ny {
            for x in 0..nx {
                let mut start: Option<usize> = None;
                for z in 0..=nz {
                    if z < nz && full[at(x, y, z)] {
                        start.get_or_insert(z);
                    } else if let Some(sz) = start.take() {
                        let (mut ex, mut ey) = (x, y);
                        clear(&mut full, sz, z, x, y);
                        while strip_full(&full, sz, z, ex + 1, y) {
                            clear(&mut full, sz, z, ex + 1, y);
                            ex += 1;
                        }
                        while (x..=ex).all(|xx| strip_full(&full, sz, z, xx, ey + 1)) {
                            for xx in x..=ex {
                                clear(&mut full, sz, z, xx, ey + 1);
                            }
                            ey += 1;
                        }
                        f([cx[x], cy[y], cz[sz], cx[ex + 1], cy[ey + 1], cz[z]]);
                    }
                }
            }
        }
    }
}

/// `Shapes.findBits(min, max)`: the power-of-two grid both bounds lie on, -1 for none.
fn find_bits(min: f64, max: f64) -> i32 {
    if min < -EPSILON || max > 1.0 + EPSILON {
        return -1;
    }
    for bits in 0..=3 {
        let n = f64::from(1 << bits);
        let (smin, smax) = (min * n, max * n);
        // `Math.round`.
        let on = |v: f64| (v - (v + 0.5).floor()).abs() < EPSILON * n;
        if on(smin) && on(smax) {
            return bits;
        }
    }
    -1
}

/// `Shapes.create(box)` (`Shapes.box`).
fn create(b: [f64; 6]) -> Option<Shape> {
    if (0..3).any(|a| b[a + 3] - b[a] < EPSILON) {
        return None;
    }
    let bits = [0, 1, 2].map(|a| find_bits(b[a], b[a + 3]));
    if bits.iter().any(|&v| v < 0) {
        return Some(Shape {
            coords: [vec![b[0], b[3]], vec![b[1], b[4]], vec![b[2], b[5]]],
            full: vec![true],
        });
    }
    // `CubeVoxelShape` over `CubePointRange`s: the lines `i / n`.
    let n = bits.map(|v| 1_usize << v);
    let coords = n.map(|n| {
        #[allow(clippy::cast_precision_loss)]
        (0..=n).map(|i| i as f64 / n as f64).collect::<Vec<_>>()
    });
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let range = |a: usize| {
        let f = |v: f64| (v * n[a] as f64 + 0.5).floor() as usize;
        f(b[a])..f(b[a + 3])
    };
    let (rx, ry, rz) = (range(0), range(1), range(2));
    let mut full = vec![false; n[0] * n[1] * n[2]];
    for x in rx {
        for y in ry.clone() {
            for z in rz.clone() {
                full[(x * n[1] + y) * n[2] + z] = true;
            }
        }
    }
    Some(Shape { coords, full })
}

/// The lines of `IndirectMerger(first, second)` for `OR`: both in order, a line closer than
/// the tolerance to the one before dropped.
fn merge(first: &[f64], second: &[f64]) -> Vec<f64> {
    let mut out = Vec::with_capacity(first.len() + second.len());
    let mut last = f64::NAN;
    let (mut i, mut j) = (0, 0);
    while i < first.len() || j < second.len() {
        let from_first = i < first.len() && (j >= second.len() || first[i] < second[j] + EPSILON);
        let v = if from_first {
            i += 1;
            first[i - 1]
        } else {
            j += 1;
            second[j - 1]
        };
        if last.is_nan() || last < v - EPSILON {
            out.push(v);
            last = v;
        }
    }
    out
}

/// `Shapes.joinUnoptimized(first, second, OR)`.
fn or(first: Option<Shape>, second: Option<Shape>) -> Option<Shape> {
    let (a, b) = match (first, second) {
        (None, s) | (s, None) => return s,
        (Some(a), Some(b)) => (a, b),
    };
    let coords = [0, 1, 2].map(|axis| merge(&a.coords[axis], &b.coords[axis]));
    let [cx, cy, cz] = &coords;
    let mut full = Vec::with_capacity((cx.len() - 1) * (cy.len() - 1) * (cz.len() - 1));
    for x in cx.windows(2) {
        for y in cy.windows(2) {
            for z in cz.windows(2) {
                let mid = [
                    f64::midpoint(x[0], x[1]),
                    f64::midpoint(y[0], y[1]),
                    f64::midpoint(z[0], z[1]),
                ];
                full.push(a.full_at(mid) || b.full_at(mid));
            }
        }
    }
    full.iter().any(|&f| f).then_some(Shape { coords, full })
}

/// The grid of a shape, kept for the rest of the process.
fn leak(s: Shape) -> &'static CollisionGrid {
    let mut bits = vec![0_u64; s.full.len().div_ceil(64)];
    for (i, &f) in s.full.iter().enumerate() {
        if f {
            bits[i / 64] |= 1 << (i % 64);
        }
    }
    let [x, y, z] = s.coords;
    Box::leak(Box::new(CollisionGrid {
        x: Vec::leak(x),
        y: Vec::leak(y),
        z: Vec::leak(z),
        full: Vec::leak(bits),
    }))
}

/// What decides a moving piston's shape.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub base: Option<BlockState>,
    pub moved: BlockState,
    pub offset: [u64; 3],
}

thread_local! {
    static SHAPES: RefCell<HashMap<Key, Option<&'static CollisionGrid>>> =
        RefCell::new(HashMap::new());
}

/// `Shapes.or(base, moved.getCollisionShape().move(offset))` of `key`; `None` when empty or
/// when this thread keeps too many shapes already.
pub(super) fn joined(key: Key) -> Option<&'static CollisionGrid> {
    SHAPES.with_borrow_mut(|shapes| {
        if let Some(&grid) = shapes.get(&key) {
            return grid;
        }
        if shapes.len() >= CACHED_SHAPES {
            return None;
        }
        let offset = key.offset.map(f64::from_bits);
        let base = key.base.and_then(Shape::of_state);
        let moved = Shape::of_state(key.moved).map(|s| s.moved(offset));
        let grid = or(base, moved).and_then(|s| s.optimize()).map(leak);
        shapes.insert(key, grid);
        grid
    })
}
