//! Plugin generators: the `chunk-generator` slot filled by a plugin and the named generators
//! worlds choose (`plugin:<name>[:<id>]`), adapters that implement the slot's Rust trait over
//! the provider's C table.
//!
//! The provider fills the terrain step (Vanilla's noise step) of a batch of chunks in one call,
//! as dense arrays of numeric block state ids; the adapter writes them into the chunks. The
//! other steps are left to the server (light, finishing). A world for which the slot's
//! provider creates no generator keeps the built-in one; a world whose named generator creates
//! none does not start.
//!
//! Since ABI 1.17 an instance reports its steps ([`abi::GenStepMask`]): the built-in parts that
//! run (Bukkit's `shouldGenerate*`; the adapter then wraps the world's built-in generator) and
//! its own parts, which `run_step` runs right after the built-in part of the same step (biomes,
//! noise, surface and bedrock, carvers, and the populators on the 3×3 area of each chunk after
//! the features). An instance without steps costs what it did before.

use std::sync::{Arc, PoisonError};

use soulshale_abi::{self as abi, gen_step, status};
use soulshale_base::ChunkPos;
use soulshale_chunk::chunk::Chunk;
use soulshale_chunk::slots::{
    ChunkGenerator, ChunkGeneratorProvider, ChunkStatus, FeatureSteps, Neighbours, ProtoChunk,
    TerrainChunk, TerrainStep, TerrainSteps, WorldInfo,
};
use soulshale_data::block::BlockState;

use crate::{Inner, Plugin, PluginHost};

/// Reads a plugin's generator table: a table of this ABI whole, one from before ABI 1.17 up to
/// its size (the later functions unset). `None` for null or a table too small.
///
/// # Safety
///
/// `table` is null or points to a table of at least its `size` readable bytes.
pub(crate) unsafe fn read_table(
    table: *const abi::ChunkGeneratorProvider,
) -> Option<abi::ChunkGeneratorProvider> {
    if table.is_null() {
        return None;
    }
    // SAFETY: non-null; every version of the table starts with `size`.
    let size = unsafe { table.cast::<u32>().read() } as usize;
    if size >= size_of::<abi::ChunkGeneratorProvider>() {
        // SAFETY: a table of at least this ABI's size.
        return Some(unsafe { *table });
    }
    if size < std::mem::offset_of!(abi::ChunkGeneratorProvider, steps) {
        return None;
    }
    // SAFETY: the fields read lie within the table's `size` bytes.
    Some(unsafe {
        abi::ChunkGeneratorProvider {
            size: size as u32,
            data_version: (&raw const (*table).data_version).read(),
            user: (&raw const (*table).user).read(),
            create: (&raw const (*table).create).read(),
            generate: (&raw const (*table).generate).read(),
            destroy: (&raw const (*table).destroy).read(),
            steps: None,
            run_step: None,
        }
    })
}

/// The provider of a plugin, with the built-in provider for the worlds it leaves alone.
pub struct PluginGeneratorProvider {
    host: Arc<Inner>,
    plugin: Arc<Plugin>,
    table: abi::ChunkGeneratorProvider,
    fallback: Box<dyn ChunkGeneratorProvider>,
}

// SAFETY: the table holds the plugin's functions and user data, which providers declare
// thread-safe by contract.
unsafe impl Send for PluginGeneratorProvider {}
// SAFETY: as above.
unsafe impl Sync for PluginGeneratorProvider {}

impl std::fmt::Debug for PluginGeneratorProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginGeneratorProvider")
            .field("plugin", &self.plugin.id())
            .finish_non_exhaustive()
    }
}

impl PluginHost {
    /// The plugin that fills the `chunk-generator` slot, if any: its id and the provider,
    /// which falls back to `built_in` for worlds the plugin leaves alone.
    pub fn take_chunk_generator(
        &self,
        built_in: impl FnOnce() -> Box<dyn ChunkGeneratorProvider>,
    ) -> Option<(String, PluginGeneratorProvider)> {
        let (local, table) = self
            .inner
            .generator
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()?;
        let plugin = self.inner.plugin(local)?;
        Some((
            plugin.id().to_owned(),
            PluginGeneratorProvider {
                host: Arc::clone(&self.inner),
                plugin,
                table,
                fallback: built_in(),
            },
        ))
    }
}

/// A named generator of a plugin (`register_generator`), chosen per world with
/// `generator = "plugin:<name>[:<id>]"`.
pub struct NamedGenerator {
    host: Arc<Inner>,
    plugin: Arc<Plugin>,
    table: abi::ChunkGeneratorProvider,
}

// SAFETY: as for `PluginGeneratorProvider`.
unsafe impl Send for NamedGenerator {}
// SAFETY: as above.
unsafe impl Sync for NamedGenerator {}

impl std::fmt::Debug for NamedGenerator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NamedGenerator")
            .field("plugin", &self.plugin.id())
            .finish_non_exhaustive()
    }
}

impl PluginHost {
    /// The generator a plugin registered as `name`, if any.
    pub fn named_generator(&self, name: &str) -> Option<NamedGenerator> {
        let named = self
            .inner
            .named_generators
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (_, local, table) = named.iter().find(|(n, _, _)| n == name)?;
        Some(NamedGenerator {
            host: Arc::clone(&self.inner),
            plugin: self.inner.plugin(*local)?,
            table: *table,
        })
    }

    /// The names of the registered generators, in registration order.
    pub fn generator_names(&self) -> Vec<String> {
        self.inner
            .named_generators
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(n, _, _)| n.clone())
            .collect()
    }
}

impl NamedGenerator {
    /// The id of the plugin that registered it.
    pub fn plugin(&self) -> &str {
        self.plugin.id()
    }

    /// The generator of the world `name` with the id `id` (`plugin:<generator>:<id>`);
    /// `built_in` runs the built-in steps the plugin asks for ([`abi::gen_step`]). An error
    /// when the plugin fails or has no generator for the world: the world must not start then.
    pub fn create(
        &self,
        world: &WorldInfo,
        name: &str,
        id: &str,
        built_in: &dyn ChunkGeneratorProvider,
    ) -> Result<Arc<dyn ChunkGenerator>, String> {
        let instance = create_instance(&self.plugin, &self.table, world, name, id)?;
        if instance.is_null() {
            return Err(format!(
                "plugin {} has no generator{} for {}",
                self.plugin.id(),
                if id.is_empty() {
                    String::new()
                } else {
                    format!(" {id:?}")
                },
                world.dimension
            ));
        }
        log::info!("Plugin {} generates {}", self.plugin.id(), world.dimension);
        PluginGenerator::create(
            &self.host,
            &self.plugin,
            self.table,
            instance,
            world,
            built_in,
        )
    }
}

/// Calls a provider's `create`: the instance, null when the provider has none for the world.
fn create_instance(
    plugin: &Plugin,
    table: &abi::ChunkGeneratorProvider,
    world: &WorldInfo,
    name: &str,
    id: &str,
) -> Result<*mut std::ffi::c_void, String> {
    let biomes: Vec<abi::Str> = world.biomes.iter().map(|b| abi::Str::new(b)).collect();
    let info = abi::WorldInfo {
        size: abi::size_of::<abi::WorldInfo>(),
        dimension: abi::Str::new(&world.dimension),
        min_y: world.min_y,
        height: world.height,
        seed: world.seed,
        name: abi::Str::new(name),
        generator_id: abi::Str::new(id),
        biomes: biomes.as_ptr(),
        biome_count: biomes.len(),
    };
    let mut instance = std::ptr::null_mut();
    let s = plugin.call_provider(|| {
        // SAFETY: the provider's function and user data live as long as its library; the
        // record and output are valid for the call.
        unsafe { (table.create)(table.user, &info, &mut instance) }
    });
    if s != status::OK {
        return Err(format!(
            "plugin {} could not create a generator (status {s})",
            plugin.id()
        ));
    }
    Ok(instance)
}

impl ChunkGeneratorProvider for PluginGeneratorProvider {
    fn create(&self, world: &WorldInfo) -> Result<Arc<dyn ChunkGenerator>, String> {
        let instance = create_instance(&self.plugin, &self.table, world, "", "")?;
        if instance.is_null() {
            log::info!(
                "Plugin {} keeps the built-in generator for {}",
                self.plugin.id(),
                world.dimension
            );
            return self.fallback.create(world);
        }
        log::info!("Plugin {} generates {}", self.plugin.id(), world.dimension);
        PluginGenerator::create(
            &self.host,
            &self.plugin,
            self.table,
            instance,
            world,
            &*self.fallback,
        )
    }
}

/// The built-in parts of the terrain step.
const TERRAIN_BUILT_IN: u32 = gen_step::NOISE | gen_step::SURFACE | gen_step::CAVES;
/// The plugin's parts of the terrain step, in order.
const TERRAIN_PLUGIN: [u32; 4] = [
    gen_step::NOISE,
    gen_step::SURFACE,
    gen_step::BEDROCK,
    gen_step::CAVES,
];
/// Chunks per populate call: each brings the arrays of its 3×3 area.
const POPULATE_BATCH: usize = 4;

/// The steps of an instance ([`abi::GenStepMask`]).
#[derive(Clone, Copy, Debug)]
struct Steps {
    built_in: u32,
    plugin: u32,
}

/// The generator of one world, created by a plugin.
struct PluginGenerator {
    host: Arc<Inner>,
    plugin: Arc<Plugin>,
    table: abi::ChunkGeneratorProvider,
    instance: crate::SendPtr,
    world: WorldInfo,
    /// The steps with the plugin's `run_step`; `None` for an instance that fills the terrain
    /// with `generate` alone (a provider without `steps`, from before ABI 1.17).
    steps: Option<(Steps, abi::GeneratorStepFn)>,
    /// The world's built-in generator, for the built-in parts.
    built_in: Option<Arc<dyn ChunkGenerator>>,
}

// SAFETY: the table holds the plugin's functions and user data and the instance, which
// providers declare thread-safe by contract.
unsafe impl Send for PluginGenerator {}
// SAFETY: as above.
unsafe impl Sync for PluginGenerator {}

impl std::fmt::Debug for PluginGenerator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginGenerator")
            .field("plugin", &self.plugin.id())
            .field("world", &self.world.dimension)
            .field("steps", &self.steps.map(|(s, _)| s))
            .finish_non_exhaustive()
    }
}

impl PluginGenerator {
    /// The adapter of a created instance; asks it for its steps and creates the world's
    /// built-in generator when it has built-in parts.
    fn create(
        host: &Arc<Inner>,
        plugin: &Arc<Plugin>,
        table: abi::ChunkGeneratorProvider,
        instance: *mut std::ffi::c_void,
        world: &WorldInfo,
        built_in: &dyn ChunkGeneratorProvider,
    ) -> Result<Arc<dyn ChunkGenerator>, String> {
        let mut generator = PluginGenerator {
            host: Arc::clone(host),
            plugin: Arc::clone(plugin),
            table,
            instance: crate::SendPtr(instance),
            world: world.clone(),
            steps: None,
            built_in: None,
        };
        if let (Some(steps), Some(run)) = (table.steps, table.run_step) {
            let mut mask = abi::GenStepMask {
                size: abi::size_of::<abi::GenStepMask>(),
                built_in: 0,
                plugin: 0,
            };
            let s = plugin.call_provider(|| {
                // SAFETY: the instance comes from `create`; the record is valid for the call.
                unsafe { steps(instance, &mut mask) }
            });
            if s != status::OK {
                return Err(format!(
                    "plugin {} could not report its generator's steps (status {s})",
                    plugin.id()
                ));
            }
            let mask = Steps {
                built_in: mask.built_in,
                plugin: mask.plugin,
            };
            generator.steps = Some((mask, run));
            if mask.built_in != 0 {
                log::info!(
                    "Plugin {} generates {} with built-in steps {:#x}",
                    plugin.id(),
                    world.dimension,
                    mask.built_in
                );
                generator.built_in = Some(built_in.create(world)?);
            }
        }
        Ok(Arc::new(generator))
    }

    /// The built-in parts (none without steps).
    fn built_in_steps(&self) -> u32 {
        self.steps.map_or(0, |(s, _)| s.built_in)
    }

    /// The plugin's parts (none without steps).
    fn plugin_steps(&self) -> u32 {
        self.steps.map_or(0, |(s, _)| s.plugin)
    }

    /// The built-in generator when one of `steps` is a built-in part.
    fn built_in_for(&self, steps: u32) -> Option<&Arc<dyn ChunkGenerator>> {
        if self.built_in_steps() & steps != 0 {
            self.built_in.as_ref()
        } else {
            None
        }
    }

    /// The generator failed: the world cannot continue without it, so the server saves and
    /// stops.
    fn failed(&self, what: &str, s: abi::Status) {
        let reason = format!(
            "the chunk generator of plugin {} failed ({what}: {})",
            self.plugin.id(),
            if s == status::PANICKED {
                "it panicked"
            } else {
                "it returned an error"
            }
        );
        log::error!("{reason}; stopping the server");
        if let Some(server) = self.host.server() {
            server.shutdown(&reason);
        }
    }

    /// Calls the plugin's `generate` (`step` `None`) or `run_step` on `records`; `false` (and
    /// the server stops) when it fails.
    fn run(&self, step: Option<u32>, records: &[abi::GenChunk]) -> bool {
        let stride = size_of::<abi::GenChunk>();
        let s = self.plugin.call_provider(|| {
            // SAFETY: the instance comes from `create`; the records and arrays are valid for
            // the call.
            unsafe {
                match (step, self.steps) {
                    (Some(step), Some((_, run))) => run(
                        self.instance.0,
                        step,
                        records.as_ptr(),
                        records.len(),
                        stride,
                    ),
                    _ => (self.table.generate)(
                        self.instance.0,
                        records.as_ptr(),
                        records.len(),
                        stride,
                    ),
                }
            }
        });
        if s != status::OK {
            let what = match step {
                None => "terrain",
                Some(gen_step::BIOMES) => "biomes",
                Some(gen_step::POPULATE) => "populators",
                Some(_) => "a terrain step",
            };
            self.failed(what, s);
            return false;
        }
        true
    }

    /// The plugin's terrain without built-in terrain parts: `generate` (`steps` empty) or each
    /// of `steps` in order, on blocks pre-filled with air; blocks and biomes are written back.
    fn terrain(&self, targets: &mut [ProtoChunk], steps: &[u32]) {
        let area = Area::new(0, &self.world);
        let air = u32::from(self.world.air);
        let mut blocks: Vec<Vec<u32>> = Vec::with_capacity(targets.len());
        let mut biomes: Vec<Vec<u32>> = Vec::with_capacity(targets.len());
        for t in targets.iter() {
            let mut q = vec![0; area.biomes_len()];
            area.read(&t.chunk, 0, 0, None, &mut q);
            blocks.push(vec![air; area.blocks_len()]);
            biomes.push(q);
        }
        let records: Vec<abi::GenChunk> = targets
            .iter()
            .zip(blocks.iter_mut().zip(biomes.iter_mut()))
            .map(|(t, (b, q))| area.record(t.pos, Some(b), q))
            .collect();
        if steps.is_empty() {
            if !self.run(None, &records) {
                return;
            }
        } else {
            for &step in steps {
                if !self.run(Some(step), &records) {
                    return;
                }
            }
        }
        drop(records);
        for (t, (b, q)) in targets.iter_mut().zip(blocks.iter().zip(&biomes)) {
            area.write(
                &mut t.chunk,
                0,
                0,
                Some(b),
                q,
                Some(air),
                self.world.biomes.len(),
            );
        }
    }

    /// The plugin's parts `steps` of one chunk inside the built-in terrain step: its blocks are
    /// copied out and the changed ones written back; biomes are read only.
    fn terrain_hook(&self, chunk: &mut dyn TerrainChunk, steps: &[u32]) {
        let area = Area::new(0, &self.world);
        let mut blocks = vec![0; area.blocks_len()];
        let mut biomes = vec![0; area.biomes_len()];
        chunk.read_blocks(&mut blocks);
        chunk.read_biomes(&mut biomes);
        let records = [area.record(chunk.pos(), Some(&mut blocks), &mut biomes)];
        for &step in steps {
            if !self.run(Some(step), &records) {
                return;
            }
        }
        chunk.write_blocks(&blocks);
    }

    /// The plugin's biomes: records with the chunks' biomes and no blocks.
    fn biomes(&self, targets: &mut [ProtoChunk]) {
        let area = Area::new(0, &self.world);
        let mut biomes: Vec<Vec<u32>> = targets
            .iter()
            .map(|t| {
                let mut q = vec![0; area.biomes_len()];
                area.read(&t.chunk, 0, 0, None, &mut q);
                q
            })
            .collect();
        let records: Vec<abi::GenChunk> = targets
            .iter()
            .zip(biomes.iter_mut())
            .map(|(t, q)| area.record(t.pos, None, q))
            .collect();
        if !self.run(Some(gen_step::BIOMES), &records) {
            return;
        }
        drop(records);
        for (t, q) in targets.iter_mut().zip(&biomes) {
            area.write(&mut t.chunk, 0, 0, None, q, None, self.world.biomes.len());
        }
    }

    /// The plugin's populators on the 3×3 area of each target, a few targets per call; the
    /// chunks of the area that changed take the changes (nothing outside the area is kept).
    fn populate(&self, targets: &mut [ProtoChunk], neighbours: &mut Neighbours<'_>) {
        let area = Area::new(1, &self.world);
        let air = u32::from(self.world.air);
        let count = self.world.biomes.len();
        for group in targets.chunks_mut(POPULATE_BATCH) {
            let mut blocks: Vec<Vec<u32>> = Vec::with_capacity(group.len());
            let mut biomes: Vec<Vec<u32>> = Vec::with_capacity(group.len());
            for t in group.iter() {
                let mut b = vec![air; area.blocks_len()];
                let mut q = vec![u32::from(self.world.default_biome); area.biomes_len()];
                for (ox, oz, pos) in area.chunks(t.pos) {
                    let chunk = if pos == t.pos {
                        Some(&t.chunk)
                    } else {
                        neighbours.get(pos).map(|n| &n.chunk)
                    };
                    if let Some(chunk) = chunk {
                        area.read(chunk, ox, oz, Some(&mut b), &mut q);
                    }
                }
                blocks.push(b);
                biomes.push(q);
            }
            let records: Vec<abi::GenChunk> = group
                .iter()
                .zip(blocks.iter_mut().zip(biomes.iter_mut()))
                .map(|(t, (b, q))| area.record(t.pos, Some(b), q))
                .collect();
            if !self.run(Some(gen_step::POPULATE), &records) {
                return;
            }
            drop(records);
            for (t, (b, q)) in group.iter_mut().zip(blocks.iter().zip(&biomes)) {
                for (ox, oz, pos) in area.chunks(t.pos) {
                    if pos == t.pos {
                        area.write(&mut t.chunk, ox, oz, Some(b), q, None, count);
                    } else if neighbours
                        .get(pos)
                        .is_some_and(|n| area.differs(&n.chunk, ox, oz, b, q, count))
                        && let Some(n) = neighbours.get_mut(pos)
                    {
                        area.write(&mut n.chunk, ox, oz, Some(b), q, None, count);
                    }
                }
            }
        }
    }

    /// The terrain step: the built-in parts with the plugin's after each, or the plugin's
    /// alone.
    fn terrain_step(&self, targets: &mut [ProtoChunk], neighbours: &mut Neighbours<'_>) {
        let Some((steps, _)) = self.steps else {
            self.terrain(targets, &[]);
            return;
        };
        let plugin: Vec<u32> = TERRAIN_PLUGIN
            .into_iter()
            .filter(|s| steps.plugin & s != 0)
            .collect();
        let Some(built_in) = self.built_in_for(TERRAIN_BUILT_IN) else {
            if !plugin.is_empty() {
                self.terrain(targets, &plugin);
            }
            return;
        };
        let parts = TerrainSteps {
            noise: steps.built_in & gen_step::NOISE != 0,
            surface: steps.built_in & gen_step::SURFACE != 0,
            carvers: steps.built_in & gen_step::CAVES != 0,
        };
        let after = |part: TerrainStep| -> Vec<u32> {
            let ids: &[u32] = match part {
                TerrainStep::Noise => &[gen_step::NOISE],
                TerrainStep::Surface => &[gen_step::SURFACE, gen_step::BEDROCK],
                TerrainStep::Carvers => &[gen_step::CAVES],
            };
            ids.iter().copied().filter(|s| plugin.contains(s)).collect()
        };
        let parts_after = [
            after(TerrainStep::Noise),
            after(TerrainStep::Surface),
            after(TerrainStep::Carvers),
        ];
        built_in.generate_terrain_steps(targets, neighbours, parts, &mut |part, chunk| {
            let ids = &parts_after[part as usize];
            if !ids.is_empty() {
                self.terrain_hook(chunk, ids);
            }
        });
    }
}

impl ChunkGenerator for PluginGenerator {
    fn new_chunk(&self, pos: ChunkPos) -> ProtoChunk {
        match &self.built_in {
            Some(built_in) => built_in.new_chunk(pos),
            None => ProtoChunk::empty(pos, &self.world),
        }
    }

    fn generate(
        &self,
        status: ChunkStatus,
        targets: &mut [ProtoChunk],
        neighbours: &mut Neighbours<'_>,
    ) {
        if targets.is_empty() {
            return;
        }
        match status {
            ChunkStatus::StructureStarts | ChunkStatus::StructureReferences => {
                if let Some(built_in) = self.built_in_for(gen_step::STRUCTURES) {
                    built_in.generate(status, targets, neighbours);
                }
            }
            ChunkStatus::Biomes => {
                if let Some(built_in) = self.built_in_for(gen_step::BIOMES) {
                    built_in.generate(status, targets, neighbours);
                }
                if self.plugin_steps() & gen_step::BIOMES != 0 {
                    self.biomes(targets);
                }
            }
            ChunkStatus::Terrain => self.terrain_step(targets, neighbours),
            ChunkStatus::Features => {
                let steps = self.built_in_steps();
                if let Some(built_in) =
                    self.built_in_for(gen_step::DECORATIONS | gen_step::STRUCTURES)
                {
                    built_in.generate_features_steps(
                        targets,
                        neighbours,
                        FeatureSteps {
                            features: steps & gen_step::DECORATIONS != 0,
                            structures: steps & gen_step::STRUCTURES != 0,
                        },
                    );
                }
                if self.plugin_steps() & gen_step::POPULATE != 0 {
                    self.populate(targets, neighbours);
                }
            }
            _ => {}
        }
    }

    fn prepare(&self) {
        if let Some(built_in) = self.built_in_for(gen_step::STRUCTURES) {
            built_in.prepare();
        }
    }

    fn release_memory(&self) {
        if let Some(built_in) = &self.built_in {
            built_in.release_memory();
        }
    }

    fn trim_idle(&self) {
        if let Some(built_in) = &self.built_in {
            built_in.trim_idle();
        }
    }

    fn spawns_original_mobs(&self) -> bool {
        match self.steps {
            // Providers from before ABI 1.17 keep the trait's default.
            None => true,
            Some(_) => self
                .built_in_for(gen_step::MOBS)
                .is_some_and(|g| g.spawns_original_mobs()),
        }
    }
}

impl Drop for PluginGenerator {
    fn drop(&mut self) {
        let table = &self.table;
        self.plugin.call_provider(|| {
            // SAFETY: the instance comes from `create` and is destroyed once.
            unsafe { (table.destroy)(self.instance.0) };
            status::OK
        });
    }
}

/// The geometry of a [`abi::GenChunk`]'s arrays: `w` block columns per side (`2 * radius + 1`
/// chunks), the world's height.
#[derive(Clone, Copy, Debug)]
struct Area {
    radius: u32,
    w: usize,
    min_y: i32,
    height: usize,
}

impl Area {
    fn new(radius: u32, world: &WorldInfo) -> Self {
        Area {
            radius,
            w: 16 * (2 * radius as usize + 1),
            min_y: world.min_y,
            height: world.height as usize,
        }
    }

    fn blocks_len(&self) -> usize {
        self.w * self.w * self.height
    }

    fn biomes_len(&self) -> usize {
        (self.w / 4) * (self.w / 4) * (self.height / 4)
    }

    /// The chunks of the area around `center`: offset in chunks from its lowest corner, and
    /// position.
    fn chunks(&self, center: ChunkPos) -> impl Iterator<Item = (usize, usize, ChunkPos)> {
        let side = 2 * self.radius as usize + 1;
        let r = self.radius as i32;
        (0..side * side).map(move |i| {
            let (ox, oz) = (i % side, i / side);
            (
                ox,
                oz,
                ChunkPos::new(center.x - r + ox as i32, center.z - r + oz as i32),
            )
        })
    }

    /// The record of the chunk at `pos` over the arrays.
    fn record(
        &self,
        pos: ChunkPos,
        blocks: Option<&mut Vec<u32>>,
        biomes: &mut [u32],
    ) -> abi::GenChunk {
        let (blocks, len) = blocks.map_or((std::ptr::null_mut(), 0), |b| (b.as_mut_ptr(), b.len()));
        abi::GenChunk {
            x: pos.x,
            z: pos.z,
            blocks,
            len,
            biomes: biomes.as_mut_ptr(),
            biomes_len: biomes.len(),
            radius: self.radius,
            min_y: self.min_y,
            height: self.height as u32,
        }
    }

    /// Index of a block of the chunk at offset `ox`, `oz` (local `x`, `z`, section-relative `y`
    /// of section `s`).
    fn block_index(&self, ox: usize, oz: usize, s: usize, x: usize, y: usize, z: usize) -> usize {
        ((s * 16 + y) * self.w + oz * 16 + z) * self.w + ox * 16 + x
    }

    fn biome_index(&self, ox: usize, oz: usize, s: usize, x: usize, y: usize, z: usize) -> usize {
        let q = self.w / 4;
        ((s * 4 + y) * q + oz * 4 + z) * q + ox * 4 + x
    }

    /// Copies the chunk at offset `ox`, `oz` into the arrays.
    fn read(
        &self,
        chunk: &Chunk,
        ox: usize,
        oz: usize,
        blocks: Option<&mut [u32]>,
        biomes: &mut [u32],
    ) {
        let sections = &chunk.sections()[..chunk.sections().len().min(self.height / 16)];
        if let Some(blocks) = blocks {
            for (s, section) in sections.iter().enumerate() {
                for y in 0..16 {
                    for z in 0..16 {
                        for x in 0..16 {
                            blocks[self.block_index(ox, oz, s, x, y, z)] =
                                u32::from(section.block(x as u32, y as u32, z as u32));
                        }
                    }
                }
            }
        }
        for (s, section) in sections.iter().enumerate() {
            for y in 0..4 {
                for z in 0..4 {
                    for x in 0..4 {
                        biomes[self.biome_index(ox, oz, s, x, y, z)] =
                            u32::from(section.biome(x as u32, y as u32, z as u32));
                    }
                }
            }
        }
    }

    /// Whether the arrays differ from the chunk at offset `ox`, `oz` (in valid entries).
    fn differs(
        &self,
        chunk: &Chunk,
        ox: usize,
        oz: usize,
        blocks: &[u32],
        biomes: &[u32],
        biome_count: usize,
    ) -> bool {
        let sections = &chunk.sections()[..chunk.sections().len().min(self.height / 16)];
        for (s, section) in sections.iter().enumerate() {
            for y in 0..16 {
                for z in 0..16 {
                    for x in 0..16 {
                        let state = blocks[self.block_index(ox, oz, s, x, y, z)];
                        if valid_state(state)
                            .is_some_and(|id| id != section.block(x as u32, y as u32, z as u32))
                        {
                            return true;
                        }
                    }
                }
            }
            for y in 0..4 {
                for z in 0..4 {
                    for x in 0..4 {
                        let biome = biomes[self.biome_index(ox, oz, s, x, y, z)];
                        if valid_biome(biome, biome_count)
                            .is_some_and(|id| id != section.biome(x as u32, y as u32, z as u32))
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// Writes the arrays into the chunk at offset `ox`, `oz`: changed valid entries, blocks
    /// equal to `skip` left alone.
    #[allow(clippy::too_many_arguments)]
    fn write(
        &self,
        chunk: &mut Chunk,
        ox: usize,
        oz: usize,
        blocks: Option<&[u32]>,
        biomes: &[u32],
        skip: Option<u32>,
        biome_count: usize,
    ) {
        let count = chunk.sections().len().min(self.height / 16);
        for s in 0..count {
            for y in 0..4 {
                for z in 0..4 {
                    for x in 0..4 {
                        let Some(id) =
                            valid_biome(biomes[self.biome_index(ox, oz, s, x, y, z)], biome_count)
                        else {
                            continue;
                        };
                        let (x, y, z) = (x as u32, y as u32, z as u32);
                        if chunk.sections()[s].biome(x, y, z) != id {
                            chunk.section_mut(s).biomes_mut().set_at(x, y, z, id);
                        }
                    }
                }
            }
        }
        let Some(blocks) = blocks else {
            return;
        };
        for s in 0..count {
            let base_y = self.min_y + 16 * s as i32;
            for y in 0..16 {
                for z in 0..16 {
                    for x in 0..16 {
                        let state = blocks[self.block_index(ox, oz, s, x, y, z)];
                        if Some(state) == skip {
                            continue;
                        }
                        if let Some(id) = valid_state(state) {
                            chunk.set_block(x as u32, base_y + y as i32, z as u32, id);
                        }
                    }
                }
            }
        }
    }
}

/// A plugin's block state id, if it names one.
fn valid_state(state: u32) -> Option<u16> {
    u16::try_from(state)
        .ok()
        .filter(|&id| BlockState(id).is_valid())
}

/// A plugin's biome id, if the world has it.
fn valid_biome(biome: u32, count: usize) -> Option<u16> {
    u16::try_from(biome)
        .ok()
        .filter(|&id| usize::from(id) < count)
}

/// A chunk populator of a plugin ([`abi::ChunkPopulatorProvider`]): runs on generated chunks
/// after a stage of the built-in generation. Thread-safe by the provider's contract.
pub struct PluginPopulator {
    plugin: Arc<Plugin>,
    table: abi::ChunkPopulatorProvider,
}

// SAFETY: populators are thread-safe by contract (they run on generation threads).
unsafe impl Send for PluginPopulator {}
// SAFETY: as above.
unsafe impl Sync for PluginPopulator {}

impl std::fmt::Debug for PluginPopulator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginPopulator")
            .field("plugin", &self.plugin.id())
            .field("stage", &self.table.stage)
            .finish_non_exhaustive()
    }
}

impl PluginHost {
    /// The chunk populators in registration order (call once at startup).
    pub fn chunk_populators(&self) -> Vec<PluginPopulator> {
        self.inner
            .populators
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(|&(local, table)| {
                Some(PluginPopulator {
                    plugin: self.inner.plugin(local)?,
                    table,
                })
            })
            .collect()
    }
}

impl PluginPopulator {
    /// The stage it runs after ([`abi::gen_stage`]).
    pub fn stage(&self) -> u32 {
        self.table.stage
    }

    /// The plugin's id.
    pub fn plugin(&self) -> &str {
        self.plugin.id()
    }

    /// Populates chunks: `chunks` holds per chunk its position and its block state ids
    /// (`((y - min_y) * 16 + z) * 16 + x`), changed in place. Returns `false` when the plugin
    /// failed or is disabled (the chunks keep what it wrote before).
    pub fn populate(&self, world: &WorldInfo, chunks: &mut [(ChunkPos, Vec<u32>)]) -> bool {
        if chunks.is_empty() {
            return true;
        }
        let info = abi::WorldInfo {
            size: abi::size_of::<abi::WorldInfo>(),
            dimension: abi::Str::new(&world.dimension),
            min_y: world.min_y,
            height: world.height,
            seed: world.seed,
            name: abi::Str::EMPTY,
            generator_id: abi::Str::EMPTY,
            biomes: std::ptr::null(),
            biome_count: 0,
        };
        let records: Vec<abi::GenChunk> = chunks
            .iter_mut()
            .map(|(pos, blocks)| abi::GenChunk {
                x: pos.x,
                z: pos.z,
                blocks: blocks.as_mut_ptr(),
                len: blocks.len(),
                biomes: std::ptr::null_mut(),
                biomes_len: 0,
                radius: 0,
                min_y: world.min_y,
                height: world.height,
            })
            .collect();
        let table = &self.table;
        let s = self.plugin.call("a chunk populator", || {
            // SAFETY: the provider's function and user data live as long as its library; the
            // records and arrays are valid for the call.
            unsafe {
                (table.populate)(
                    table.user,
                    &info,
                    records.as_ptr(),
                    records.len(),
                    size_of::<abi::GenChunk>(),
                )
            }
        });
        s == status::OK
    }
}
