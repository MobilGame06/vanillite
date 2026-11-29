//! Providers: world generators, either named ([`Registrar::generator`], chosen per world with
//! `generator = "plugin:<name>[:<id>]"`) or replacing the `chunk-generator` slot
//! ([`Registrar::chunk_generator`]).
//!
//! [`Registrar::generator`]: crate::Registrar::generator
//! [`Registrar::chunk_generator`]: crate::Registrar::chunk_generator
//!
//! A provider is called from many worker threads at once and works with numeric block state
//! ids: resolve them once with [`Server::block_state_id`](crate::Server::block_state_id) when
//! the generator is created. Providers run outside the plugin lock (they must be thread-safe);
//! a panic in a provider stops the server in order, because a world cannot continue without
//! its generator.

use std::ffi::c_void;

use soulshale_abi::{self as abi, Status, status};

use crate::ffi::{guard, str};

/// The world a generator is created for.
#[derive(Clone, Debug)]
pub struct WorldInfo {
    /// Dimension key, e.g. `minecraft:overworld`.
    pub dimension: String,
    /// Lowest block Y.
    pub min_y: i32,
    /// Height in blocks.
    pub height: u32,
    /// World seed.
    pub seed: i64,
    /// The world's name: an extra world's folder, `level-name` for the default world's
    /// dimensions; empty in the `chunk-generator` slot.
    pub name: String,
    /// The id the world passes to a named generator (`plugin:<name>:<id>`); empty without one.
    pub generator_id: String,
    /// The world's biome keys by numeric biome id (e.g. `minecraft:plains`); empty on hosts
    /// before ABI 1.17.
    pub biomes: Vec<String>,
}

impl WorldInfo {
    /// The numeric id of a biome key, for [`ChunkBlocks::set_biome`].
    pub fn biome_id(&self, key: &str) -> Option<u32> {
        self.biomes
            .iter()
            .position(|b| b == key)
            .and_then(|i| u32::try_from(i).ok())
    }
}

/// Generation steps ([`ChunkGenerator::steps`]): in each step the built-in part runs first,
/// then the generator's (Bukkit's `shouldGenerate*`). Since ABI 1.17.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Steps(pub u32);

impl Steps {
    /// None.
    pub const NONE: Steps = Steps(0);
    /// The terrain shape; the generator's part is [`ChunkGenerator::generate`].
    pub const NOISE: Steps = Steps(abi::gen_step::NOISE);
    /// The surface rules.
    pub const SURFACE: Steps = Steps(abi::gen_step::SURFACE);
    /// The carvers.
    pub const CAVES: Steps = Steps(abi::gen_step::CAVES);
    /// The features (built-in only).
    pub const DECORATIONS: Steps = Steps(abi::gen_step::DECORATIONS);
    /// The structures (built-in only).
    pub const STRUCTURES: Steps = Steps(abi::gen_step::STRUCTURES);
    /// The first animals of new chunks (built-in only).
    pub const MOBS: Steps = Steps(abi::gen_step::MOBS);
    /// The biomes; the generator's part is [`ChunkGenerator::biomes`].
    pub const BIOMES: Steps = Steps(abi::gen_step::BIOMES);
    /// The generator's [`ChunkGenerator::populate`] after the features (plugin only).
    pub const POPULATE: Steps = Steps(abi::gen_step::POPULATE);
    /// The bedrock after the surface (plugin only).
    pub const BEDROCK: Steps = Steps(abi::gen_step::BEDROCK);

    /// Whether all of `other` is in it.
    pub fn contains(self, other: Steps) -> bool {
        self.0 & other.0 == other.0
    }
}

/// The steps of a generator: the built-in parts that run and its own parts. Since ABI 1.17.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GenSteps {
    /// The built-in parts.
    pub built_in: Steps,
    /// The generator's parts.
    pub plugin: Steps,
}

impl Default for GenSteps {
    /// The generator makes the terrain alone ([`ChunkGenerator::generate`]).
    fn default() -> Self {
        GenSteps {
            built_in: Steps::NONE,
            plugin: Steps::NOISE,
        }
    }
}

impl std::ops::BitOr for Steps {
    type Output = Steps;
    fn bitor(self, rhs: Steps) -> Steps {
        Steps(self.0 | rhs.0)
    }
}

/// The blocks and biomes of one chunk being generated (dense arrays, the blocks pre-filled with
/// air or the built-in terrain), or with [`ChunkGenerator::populate`] of the 3×3 area around it:
/// positions are then relative to the centre chunk's corner, from -16 to 31.
#[derive(Debug)]
pub struct ChunkBlocks<'a> {
    x: i32,
    z: i32,
    min_y: i32,
    height: u32,
    radius: u32,
    blocks: &'a mut [u32],
    biomes: &'a mut [u32],
}

impl<'a> ChunkBlocks<'a> {
    pub(crate) fn new(x: i32, z: i32, min_y: i32, height: u32, blocks: &'a mut [u32]) -> Self {
        ChunkBlocks {
            x,
            z,
            min_y,
            height,
            radius: 0,
            blocks,
            biomes: &mut [],
        }
    }

    /// Chunk X.
    pub fn chunk_x(&self) -> i32 {
        self.x
    }

    /// Chunk Z.
    pub fn chunk_z(&self) -> i32 {
        self.z
    }

    /// Lowest block Y.
    pub fn min_y(&self) -> i32 {
        self.min_y
    }

    /// Height in blocks.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Columns per side of the arrays.
    fn width(&self) -> u32 {
        16 * (2 * self.radius + 1)
    }

    /// Array coordinates of a position relative to the centre chunk's corner.
    fn local(&self, x: i32, z: i32) -> Option<(u32, u32)> {
        let r = 16 * self.radius as i32;
        let (x, z) = (u32::try_from(x + r).ok()?, u32::try_from(z + r).ok()?);
        (x < self.width() && z < self.width()).then_some((x, z))
    }

    fn index(&self, x: u32, y: i32, z: u32) -> Option<usize> {
        let (x, z) = self.local(i32::try_from(x).ok()?, i32::try_from(z).ok()?)?;
        let dy = u32::try_from(y.checked_sub(self.min_y)?).ok()?;
        let w = self.width();
        (dy < self.height)
            .then(|| usize::try_from((dy * w + z) * w + x).ok())
            .flatten()
    }

    fn biome_index(&self, x: i32, y: i32, z: i32) -> Option<usize> {
        let (x, z) = self.local(x, z)?;
        let qy = u32::try_from(y.checked_sub(self.min_y)?).ok()? / 4;
        let q = self.width() / 4;
        (qy < self.height / 4)
            .then(|| usize::try_from((qy * q + z / 4) * q + x / 4).ok())
            .flatten()
    }

    /// The biome id ([`WorldInfo::biomes`]) of the 4×4×4 cell at a block position, `None`
    /// outside or on hosts before ABI 1.17.
    pub fn biome(&self, x: i32, y: i32, z: i32) -> Option<u32> {
        self.biome_index(x, y, z)
            .and_then(|i| self.biomes.get(i).copied())
    }

    /// Sets the biome of the 4×4×4 cell at a block position; outside positions are ignored.
    pub fn set_biome(&mut self, x: i32, y: i32, z: i32, biome: u32) {
        if let Some(i) = self.biome_index(x, y, z)
            && let Some(slot) = self.biomes.get_mut(i)
        {
            *slot = biome;
        }
    }

    /// Sets a block (`x`, `z` in `0..16` within the chunk); outside positions are ignored.
    pub fn set(&mut self, x: u32, y: i32, z: u32, state: u32) {
        if let Some(i) = self.index(x, y, z)
            && let Some(slot) = self.blocks.get_mut(i)
        {
            *slot = state;
        }
    }

    /// The block at a position, air outside.
    pub fn get(&self, x: u32, y: i32, z: u32) -> u32 {
        self.index(x, y, z)
            .and_then(|i| self.blocks.get(i).copied())
            .unwrap_or(0)
    }

    /// Sets a block of the area of [`ChunkGenerator::populate`] (`x`, `z` relative to the
    /// centre chunk's corner); outside positions are ignored.
    pub fn set_at(&mut self, x: i32, y: i32, z: i32, state: u32) {
        if let Some((x, z)) = self.local(x, z)
            && let Some(dy) = y
                .checked_sub(self.min_y)
                .and_then(|d| u32::try_from(d).ok())
            && dy < self.height
        {
            let w = self.width();
            if let Some(slot) = self.blocks.get_mut(((dy * w + z) * w + x) as usize) {
                *slot = state;
            }
        }
    }

    /// The block at a position of the area (as [`set_at`](Self::set_at)), air outside.
    pub fn get_at(&self, x: i32, y: i32, z: i32) -> u32 {
        let Some((x, z)) = self.local(x, z) else {
            return 0;
        };
        let Some(dy) = y
            .checked_sub(self.min_y)
            .and_then(|d| u32::try_from(d).ok())
        else {
            return 0;
        };
        let w = self.width();
        if dy >= self.height {
            return 0;
        }
        self.blocks
            .get(((dy * w + z) * w + x) as usize)
            .copied()
            .unwrap_or(0)
    }

    /// Fills one whole layer of the chunk.
    pub fn fill_layer(&mut self, y: i32, state: u32) {
        if self.radius != 0 {
            for z in 0..16 {
                for x in 0..16 {
                    self.set(x, y, z, state);
                }
            }
            return;
        }
        if let Some(start) = self.index(0, y, 0)
            && let Some(layer) = self.blocks.get_mut(start..start + 256)
        {
            layer.fill(state);
        }
    }
}

/// The generator of one world. Called from several threads at once.
pub trait ChunkGenerator: Send + Sync + 'static {
    /// Generates the terrain of a chunk (Vanilla's noise step; the server lights and finishes
    /// it). The blocks start as air, or as the built-in noise when that runs.
    fn generate(&self, chunk: &mut ChunkBlocks<'_>);

    /// The steps (asked once): by default the generator makes the terrain alone. Since ABI
    /// 1.17.
    fn steps(&self) -> GenSteps {
        GenSteps::default()
    }

    /// The generator's biomes of a chunk, before its terrain ([`Steps::BIOMES`]; no blocks:
    /// only [`ChunkBlocks::set_biome`]). Since ABI 1.17.
    fn biomes(&self, chunk: &mut ChunkBlocks<'_>) {
        let _ = chunk;
    }

    /// The generator's part of [`Steps::SURFACE`], [`Steps::BEDROCK`] or [`Steps::CAVES`].
    /// Since ABI 1.17.
    fn generate_step(&self, step: Steps, chunk: &mut ChunkBlocks<'_>) {
        let _ = (step, chunk);
    }

    /// Populates the 3×3 area around a chunk after the features step ([`Steps::POPULATE`];
    /// [`ChunkBlocks::set_at`]). Since ABI 1.17.
    fn populate(&self, area: &mut ChunkBlocks<'_>) {
        let _ = area;
    }
}

/// Creates the generator of each world.
pub trait ChunkGeneratorProvider: Send + Sync + 'static {
    /// The generator of a world; `None` keeps the built-in generator for that world (a named
    /// generator: the plugin has none for it, and the world does not start).
    fn create(&self, world: &WorldInfo) -> Option<Box<dyn ChunkGenerator>>;
}

/// A generator instance with the world's height.
struct Instance {
    generator: Box<dyn ChunkGenerator>,
    min_y: i32,
    height: u32,
}

pub(crate) unsafe extern "C" fn create(
    user: *mut c_void,
    world: *const abi::WorldInfo,
    instance: *mut *mut c_void,
) -> Status {
    guard(|| {
        if world.is_null() || instance.is_null() {
            return status::INVALID_ARGUMENT;
        }
        // SAFETY: `user` is the leaked provider box of the registration; `world` is valid for
        // the call.
        let (provider, world) =
            unsafe { (&*user.cast::<Box<dyn ChunkGeneratorProvider>>(), &*world) };
        // Fields since ABI 1.15 only when the host's record has them.
        let since_1_15 = world.size as usize >= std::mem::offset_of!(abi::WorldInfo, biomes);
        let text = |s: abi::Str| {
            if since_1_15 {
                // SAFETY: the host's strings are valid for the call.
                unsafe { str(s) }.to_owned()
            } else {
                String::new()
            }
        };
        let info = WorldInfo {
            // SAFETY: the host's strings are valid for the call.
            dimension: unsafe { str(world.dimension) }.to_owned(),
            min_y: world.min_y,
            height: world.height,
            seed: world.seed,
            name: text(world.name),
            generator_id: text(world.generator_id),
            biomes: if world.size >= abi::size_of::<abi::WorldInfo>() && !world.biomes.is_null() {
                // SAFETY: the host passes `biome_count` strings, valid for the call.
                unsafe { std::slice::from_raw_parts(world.biomes, world.biome_count) }
                    .iter()
                    // SAFETY: as above.
                    .map(|&s| unsafe { str(s) }.to_owned())
                    .collect()
            } else {
                Vec::new()
            },
        };
        let created = provider
            .create(&info)
            .map_or(std::ptr::null_mut(), |generator| {
                Box::into_raw(Box::new(Instance {
                    generator,
                    min_y: info.min_y,
                    height: info.height,
                }))
                .cast()
            });
        // SAFETY: checked above.
        unsafe { *instance = created };
        status::OK
    })
}

/// Calls `f` with a view of each of the host's records.
///
/// # Safety
///
/// `instance` comes from `create`; the host passes `count` records `stride` bytes apart, each
/// with its own arrays of the given lengths, valid for the call.
unsafe fn each(
    instance: *mut c_void,
    chunks: *const abi::GenChunk,
    count: usize,
    stride: usize,
    f: impl Fn(&dyn ChunkGenerator, &mut ChunkBlocks<'_>),
) -> Status {
    guard(|| {
        // SAFETY: `instance` comes from `create`; generators are `Sync`.
        let instance = unsafe { &*instance.cast::<Instance>() };
        // Fields since ABI 1.17 only when the host's records have them.
        let since_1_17 = stride >= size_of::<abi::GenChunk>();
        for i in 0..count {
            let chunk = chunks
                .cast::<u8>()
                .wrapping_add(i * stride)
                .cast::<abi::GenChunk>();
            // SAFETY: the record lies within the host's array; fields after `len` are only
            // read when the stride covers them.
            let (x, z, blocks, len) = unsafe {
                (
                    (&raw const (*chunk).x).read(),
                    (&raw const (*chunk).z).read(),
                    (&raw const (*chunk).blocks).read(),
                    (&raw const (*chunk).len).read(),
                )
            };
            let (biomes, biomes_len, radius) = if since_1_17 {
                // SAFETY: as above; the stride covers these fields.
                unsafe {
                    (
                        (&raw const (*chunk).biomes).read(),
                        (&raw const (*chunk).biomes_len).read(),
                        (&raw const (*chunk).radius).read(),
                    )
                }
            } else {
                (std::ptr::null_mut(), 0, 0)
            };
            let blocks: &mut [u32] = if blocks.is_null() {
                &mut []
            } else {
                // SAFETY: every record has its own block array of `len` entries.
                unsafe { std::slice::from_raw_parts_mut(blocks, len) }
            };
            let biomes: &mut [u32] = if biomes.is_null() {
                &mut []
            } else {
                // SAFETY: every record has its own biome array of `biomes_len` entries.
                unsafe { std::slice::from_raw_parts_mut(biomes, biomes_len) }
            };
            let mut view = ChunkBlocks {
                x,
                z,
                min_y: instance.min_y,
                height: instance.height,
                radius,
                blocks,
                biomes,
            };
            f(&*instance.generator, &mut view);
        }
        status::OK
    })
}

pub(crate) unsafe extern "C" fn generate(
    instance: *mut c_void,
    chunks: *const abi::GenChunk,
    count: usize,
    stride: usize,
) -> Status {
    // SAFETY: the host's arguments, as `each` needs them.
    unsafe { each(instance, chunks, count, stride, |g, c| g.generate(c)) }
}

pub(crate) unsafe extern "C" fn run_step(
    instance: *mut c_void,
    step: u32,
    chunks: *const abi::GenChunk,
    count: usize,
    stride: usize,
) -> Status {
    // SAFETY: the host's arguments, as `each` needs them.
    unsafe {
        each(instance, chunks, count, stride, |g, c| match step {
            abi::gen_step::NOISE => g.generate(c),
            abi::gen_step::BIOMES => g.biomes(c),
            abi::gen_step::POPULATE => g.populate(c),
            other => g.generate_step(Steps(other), c),
        })
    }
}

pub(crate) unsafe extern "C" fn steps(instance: *mut c_void, out: *mut abi::GenStepMask) -> Status {
    guard(|| {
        if out.is_null() {
            return status::INVALID_ARGUMENT;
        }
        // SAFETY: `instance` comes from `create`.
        let steps = unsafe { &*instance.cast::<Instance>() }.generator.steps();
        // SAFETY: the host passes a record of at least the fields of ABI 1.17.
        unsafe {
            (&raw mut (*out).built_in).write(steps.built_in.0);
            (&raw mut (*out).plugin).write(steps.plugin.0);
        }
        status::OK
    })
}

pub(crate) unsafe extern "C" fn destroy(instance: *mut c_void) {
    let _ = guard(|| {
        // SAFETY: `instance` comes from `create` and is destroyed once.
        drop(unsafe { Box::from_raw(instance.cast::<Instance>()) });
        status::OK
    });
}
