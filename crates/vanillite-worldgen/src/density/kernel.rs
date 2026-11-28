//! Compiled kernels for the pointwise parts of a [`Program`] (#291 S7).
//!
//! A *region* is a tree of pointwise instructions (arithmetic, clamps, `squeeze`, ...; see
//! [`Program::region`]) over *leaves*: the instructions below it that are not pointwise
//! (noises, interpolations, caches, branches). The interpreter runs a region as one pass over
//! the volume per instruction; a kernel runs it as one fused loop, keeping the intermediate
//! values in registers. The leaves are sampled exactly as the interpreter samples them (same
//! order, same mask), and the kernel applies the same `f32` operations in the same order to
//! every point (the functions of [`ops`], which the interpreter uses too), so the result is
//! bit for bit the interpreter's.
//!
//! A region is identified by its *shape*: the kernel's expression with the leaves as `l0, l1,
//! ...` and the constants as `c0, c1, ...` (constants are arguments, so a data pack that only
//! changes numbers keeps its kernels). The kernels are generated at build time ([`emit`]) for
//! the shapes of the Vanilla programs; [`Program::bind_kernels`] binds each region whose shape
//! has one. Any other region runs interpreted, as without kernels.

use std::fmt::Write as _;

use super::program::{Op, OpIndex, Program};

/// The per-point operations of the pointwise instructions, as the interpreter's volume path
/// computes them.
pub mod ops {
    use crate::mth::{clamp_f, cube_f, sqrt_f, square_f};

    /// `AddSampler`.
    #[inline(always)]
    pub fn add(l: f32, r: f32) -> f32 {
        l + r
    }
    /// `SubSampler`: `l + -r`.
    #[inline(always)]
    pub fn sub(l: f32, r: f32) -> f32 {
        l + -r
    }
    /// `MulSampler` over a volume (no per-point skip).
    #[inline(always)]
    pub fn mul(l: f32, r: f32) -> f32 {
        l * r
    }
    /// `DivSampler` over a volume.
    #[inline(always)]
    pub fn div(l: f32, r: f32) -> f32 {
        l / r
    }
    /// `MinSampler` without the skip of `right`.
    #[inline(always)]
    pub fn min(l: f32, r: f32) -> f32 {
        if r < l { r } else { l }
    }
    /// `MaxSampler` without the skip of `right`.
    #[inline(always)]
    pub fn max(l: f32, r: f32) -> f32 {
        if r > l { r } else { l }
    }
    /// `ConstAddSampler`.
    #[inline(always)]
    pub fn cadd(x: f32, value: f32) -> f32 {
        x + value
    }
    /// `ConstSubSampler`: `value - x`.
    #[inline(always)]
    pub fn csub(value: f32, x: f32) -> f32 {
        value - x
    }
    /// `ConstMulSampler`.
    #[inline(always)]
    pub fn cmul(x: f32, value: f32) -> f32 {
        x * value
    }
    /// `ConstDivSampler`: `value / x`.
    #[inline(always)]
    pub fn cdiv(value: f32, x: f32) -> f32 {
        value / x
    }
    /// `ConstMinSampler`.
    #[inline(always)]
    pub fn cmin(x: f32, value: f32) -> f32 {
        if value < x { value } else { x }
    }
    /// `ConstMaxSampler`.
    #[inline(always)]
    pub fn cmax(x: f32, value: f32) -> f32 {
        if value > x { value } else { x }
    }
    /// `AbsSampler`.
    #[inline(always)]
    pub fn abs(x: f32) -> f32 {
        x.abs()
    }
    /// `SquareSampler`.
    #[inline(always)]
    pub fn square(x: f32) -> f32 {
        square_f(x)
    }
    /// `CubeSampler`.
    #[inline(always)]
    pub fn cube(x: f32) -> f32 {
        cube_f(x)
    }
    /// `SqrtSampler`.
    #[inline(always)]
    pub fn sqrt(x: f32) -> f32 {
        sqrt_f(x)
    }
    /// `LeakyReLUSampler`.
    #[inline(always)]
    pub fn leaky_relu(x: f32, negative_factor: f32) -> f32 {
        super::super::function::leaky_relu(negative_factor, x)
    }
    /// `ReciprocalSampler`.
    #[inline(always)]
    pub fn reciprocal(x: f32) -> f32 {
        1.0 / x
    }
    /// `NegateSampler`.
    #[inline(always)]
    pub fn negate(x: f32) -> f32 {
        -x
    }
    /// `SqueezeSampler`.
    #[inline(always)]
    pub fn squeeze(x: f32) -> f32 {
        super::super::function::squeeze(x)
    }
    /// `ClampFunction.Sampler`.
    #[inline(always)]
    pub fn clamp(x: f32, min: f32, max: f32) -> f32 {
        clamp_f(x, min, max)
    }
    /// `RangeChoiceFunction.ConstSampler`.
    #[inline(always)]
    pub fn range_choice(
        x: f32,
        min_inclusive: f32,
        max_exclusive: f32,
        inside: f32,
        outside: f32,
    ) -> f32 {
        if (x >= min_inclusive) & (x < max_exclusive) {
            inside
        } else {
            outside
        }
    }
}

/// A compiled region: `out[i] = f(out[i], leaves[0][i], ..., consts)`, where `out` holds the
/// region's first leaf on entry and `leaves` the others.
pub type Kernel = fn(out: &mut [f32], leaves: &[&[f32]], consts: &[f32]);

/// The kernels of a build, sorted by shape.
#[derive(Clone, Copy, Debug)]
pub struct KernelSet {
    pub entries: &'static [(&'static str, Kernel)],
}

impl KernelSet {
    /// No kernels: every region runs interpreted.
    pub const EMPTY: Self = Self { entries: &[] };

    /// The kernel of `shape`.
    pub fn get(&self, shape: &str) -> Option<Kernel> {
        self.entries
            .binary_search_by(|(s, _)| (*s).cmp(shape))
            .ok()
            .map(|i| self.entries[i].1)
    }
}

/// Most leaves a region may have (kernels take them from a fixed array).
pub const MAX_LEAVES: usize = 8;

/// A region bound to its kernel.
#[derive(Clone, Debug)]
pub(super) struct Fused {
    pub kernel: Kernel,
    /// The leaves in the interpreter's sampling order; the first is sampled into the output.
    pub leaves: Box<[OpIndex]>,
    pub consts: Box<[f32]>,
}

/// A pointwise instruction: the name of its function in [`ops`], its inputs (`None` where the
/// function takes a constant first) and its constants.
type Pointwise = (&'static str, [Option<OpIndex>; 2], Vec<f32>);

/// The region rooted at an instruction: its shape, leaves and constants.
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub shape: String,
    pub leaves: Vec<OpIndex>,
    pub consts: Vec<f32>,
    /// Pointwise instructions in it.
    pub ops: usize,
}

impl Program {
    /// The region rooted at `op`, if `op` is pointwise and the region has at least two
    /// pointwise instructions and at most [`MAX_LEAVES`] leaves.
    pub fn region(&self, op: OpIndex) -> Option<Region> {
        self.pointwise_inputs(op)?;
        let mut region = Region {
            shape: String::new(),
            leaves: Vec::new(),
            consts: Vec::new(),
            ops: 0,
        };
        self.region_expr(op, &mut region);
        (region.ops >= 2 && region.leaves.len() <= MAX_LEAVES).then_some(region)
    }

    /// The shapes of all regions of the program, sorted, without duplicates.
    pub fn kernel_shapes(&self) -> Vec<String> {
        let mut shapes: Vec<String> = (0..self.ops.len() as OpIndex)
            .filter_map(|op| self.region(op).map(|r| r.shape))
            .collect();
        shapes.sort();
        shapes.dedup();
        shapes
    }

    /// Binds every region whose shape `set` has a kernel for; returns how many were bound.
    /// An empty set unbinds all (the interpreter runs everything).
    pub fn bind_kernels(&mut self, set: &KernelSet) -> usize {
        self.fused.clear();
        if set.entries.is_empty() {
            return 0;
        }
        let fused: Vec<Option<Fused>> = (0..self.ops.len() as OpIndex)
            .map(|op| {
                let region = self.region(op)?;
                Some(Fused {
                    kernel: set.get(&region.shape)?,
                    leaves: region.leaves.into(),
                    consts: region.consts.into(),
                })
            })
            .collect();
        let bound = fused.iter().filter(|f| f.is_some()).count();
        if bound > 0 {
            self.fused = fused;
        }
        bound
    }

    /// The name of `op`'s per-point function in [`ops`] and its inputs (instructions, then
    /// constants), if it is pointwise over a volume: every point of the output depends on the
    /// same point of the inputs only, and the inputs are sampled with the output's mask.
    fn pointwise_inputs(&self, op: OpIndex) -> Option<Pointwise> {
        let skips =
            |right: OpIndex| self.maskable[right as usize] && self.skippable[right as usize];
        Some(match self.ops[op as usize] {
            Op::Add { left, right } => ("add", [Some(left), Some(right)], vec![]),
            Op::Sub { left, right } => ("sub", [Some(left), Some(right)], vec![]),
            Op::Mul { left, right } => ("mul", [Some(left), Some(right)], vec![]),
            Op::Div { left, right } => ("div", [Some(left), Some(right)], vec![]),
            Op::Min { left, right, .. } if !skips(right) => {
                ("min", [Some(left), Some(right)], vec![])
            }
            Op::Max { left, right, .. } if !skips(right) => {
                ("max", [Some(left), Some(right)], vec![])
            }
            Op::ConstAdd { input, value } => ("cadd", [Some(input), None], vec![value]),
            Op::ConstSub { value, input } => ("csub", [None, Some(input)], vec![value]),
            Op::ConstMul { input, value } => ("cmul", [Some(input), None], vec![value]),
            Op::ConstDiv { value, input } => ("cdiv", [None, Some(input)], vec![value]),
            Op::ConstMin { input, value } => ("cmin", [Some(input), None], vec![value]),
            Op::ConstMax { input, value } => ("cmax", [Some(input), None], vec![value]),
            Op::Abs { input } => ("abs", [Some(input), None], vec![]),
            Op::Square { input } => ("square", [Some(input), None], vec![]),
            Op::Cube { input } => ("cube", [Some(input), None], vec![]),
            Op::Sqrt { input } => ("sqrt", [Some(input), None], vec![]),
            Op::LeakyRelu {
                input,
                negative_factor,
            } => ("leaky_relu", [Some(input), None], vec![negative_factor]),
            Op::Reciprocal { input } => ("reciprocal", [Some(input), None], vec![]),
            Op::Negate { input } => ("negate", [Some(input), None], vec![]),
            Op::Squeeze { input } => ("squeeze", [Some(input), None], vec![]),
            Op::Clamp { input, min, max } => ("clamp", [Some(input), None], vec![min, max]),
            Op::RangeChoiceConst {
                input,
                min_inclusive,
                max_exclusive,
                when_in_range,
                when_out_of_range,
            } => (
                "range_choice",
                [Some(input), None],
                vec![
                    min_inclusive,
                    max_exclusive,
                    when_in_range,
                    when_out_of_range,
                ],
            ),
            _ => return None,
        })
    }

    /// Appends the expression of `op` to `region`: a pointwise instruction as a call of its
    /// [`ops`] function, a constant as a constant, anything else as a leaf.
    fn region_expr(&self, op: OpIndex, region: &mut Region) {
        match self.ops[op as usize] {
            Op::Constant { value } => return self.constant_expr(value, region),
            // The identity (no blender is bound).
            Op::BlendDensity { input } => return self.region_expr(input, region),
            _ => {}
        }
        let Some((name, inputs, consts)) = self.pointwise_inputs(op) else {
            let _ = write!(region.shape, "l{}", region.leaves.len());
            region.leaves.push(op);
            return;
        };
        region.ops += 1;
        region.shape.push_str(name);
        region.shape.push('(');
        let mut first = true;
        let mut separator = |shape: &mut String| {
            if !std::mem::take(&mut first) {
                shape.push_str(", ");
            }
        };
        // `csub`/`cdiv` take the constant first; every other op its inputs first.
        let constant_first = inputs[0].is_none();
        if constant_first {
            for &value in &consts {
                separator(&mut region.shape);
                self.constant_expr(value, region);
            }
        }
        for input in inputs.into_iter().flatten() {
            separator(&mut region.shape);
            self.region_expr(input, region);
        }
        if !constant_first {
            for &value in &consts {
                separator(&mut region.shape);
                self.constant_expr(value, region);
            }
        }
        region.shape.push(')');
    }

    fn constant_expr(&self, value: f32, region: &mut Region) {
        let _ = write!(region.shape, "c{}", region.consts.len());
        region.consts.push(value);
    }
}

/// The Rust source of the kernels of `shapes` (sorted, without duplicates) and of
/// `pub static KERNELS: KernelSet` (`crate::density_kernels`, generated by `build.rs`).
pub fn emit(shapes: &[String]) -> String {
    let mut out = String::from(
        "// Generated by `density::kernel::emit` in `build.rs` (#291 S7).\n\
         #[allow(unused_imports)]\n\
         use crate::density::kernel::{KernelSet, ops::*};\n\n",
    );
    for (index, shape) in shapes.iter().enumerate() {
        let leaves = count_vars(shape, 'l');
        let consts = count_vars(shape, 'c');
        let _ = writeln!(
            out,
            "#[allow(unused_variables, clippy::all)]\n\
             fn k{index}(out: &mut [f32], leaves: &[&[f32]], consts: &[f32]) {{\n    \
             let n = out.len();"
        );
        for leaf in 1..leaves {
            let _ = writeln!(out, "    let s{leaf} = &leaves[{}][..n];", leaf - 1);
        }
        for c in 0..consts {
            let _ = writeln!(out, "    let c{c} = consts[{c}];");
        }
        let _ = writeln!(out, "    for i in 0..n {{");
        if leaves > 0 {
            let _ = writeln!(out, "        let l0 = out[i];");
        }
        for leaf in 1..leaves {
            let _ = writeln!(out, "        let l{leaf} = s{leaf}[i];");
        }
        let _ = writeln!(out, "        out[i] = {shape};\n    }}\n}}\n");
    }
    out.push_str("/// The kernels of the Vanilla programs, sorted by shape.\n");
    out.push_str("pub static KERNELS: KernelSet = KernelSet { entries: &[\n");
    for (index, shape) in shapes.iter().enumerate() {
        let _ = writeln!(out, "    ({shape:?}, k{index}),");
    }
    out.push_str("] };\n");
    out
}

/// How many distinct variables `<prefix><n>` `shape` uses (they are numbered from 0).
fn count_vars(shape: &str, prefix: char) -> usize {
    let bytes = shape.as_bytes();
    let mut count = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let starts = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if b == prefix as u8 && starts {
            let digits: String = shape[i + 1..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if let Ok(n) = digits.parse::<usize>() {
                count = count.max(n + 1);
            }
        }
    }
    count
}
