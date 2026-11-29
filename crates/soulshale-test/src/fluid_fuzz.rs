//! Fluid fuzzing (#372): a seed picks a piece of terrain and turns random air blocks into water
//! and lava (sources, flowing and falling levels) and random waterloggable blocks into
//! waterlogged ones, some at once and some over the first ticks; `cargo xtask parity fluids`
//! records the scenario in Vanilla, runs it in Vanillite (in the `vanilla`, `paper` and
//! `performance` profiles) and shrinks a divergence like `parity fuzz` does.
//!
//! The terrain ([`Site`]):
//! - `snapshot` sites: real generated terrain (villages, ocean edges, slopes, rivers, caves),
//!   generated and saved by Vanilla (`cargo xtask parity fluids` prepares them) and read here
//!   from the snapshot's region files, so only air is replaced and waterloggable blocks are
//!   known.
//! - `fresh`: a place the snapshot has not generated: both servers generate its chunks while
//!   the scenario starts, and the fluids are set by `execute if block ... #minecraft:air run
//!   setblock` commands (nothing about the terrain is known before).
//! - `flat` and `nether` (always there, no Vanilla preparation): random boxes, slopes, pits
//!   and waterloggable blocks on a flat overworld, or on the flat Nether (lava flows faster
//!   there, water evaporates, basalt forms).
//!
//! Every region crosses a chunk border. Some scenarios unload the chunks on one side of the
//! region during the run (`unforce`: ticking, border and unloaded chunks next to the flowing
//! fluids) and load them again later from their saved state (`force`).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use vanillite_base::ChunkPos;
use vanillite_nbt::{Compound, Tag};

use crate::fuzz::Rng;

/// The Nether in scenario ops.
const NETHER: &str = "minecraft:the_nether";

/// A piece of terrain the fuzzer can flood.
#[derive(Clone, Debug)]
pub struct Site {
    pub name: String,
    /// `village`, `ocean_edge`, `slope`, `river`, `plain`, `cave` (snapshot terrain), `fresh`
    /// (generated during the run), `flat` or `nether` (synthetic).
    pub kind: String,
    pub seed: i64,
    /// The overworld folder with `region/` (snapshot and fresh sites).
    pub snapshot: Option<PathBuf>,
    /// Block x, y (`None`: the surface) and z.
    pub center: [Option<i32>; 3],
}

impl Site {
    /// The synthetic sites that need no preparation.
    pub fn synthetic() -> Vec<Site> {
        ["flat", "nether"]
            .into_iter()
            .map(|kind| Site {
                name: kind.to_owned(),
                kind: kind.to_owned(),
                seed: 0,
                snapshot: None,
                center: [Some(0), None, Some(0)],
            })
            .collect()
    }

    /// The prepared sites of `sites.json` (written by `cargo xtask parity fluids`).
    pub fn read(path: &Path) -> Result<Vec<Site>, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let v: Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        v.as_array()
            .ok_or_else(|| format!("{}: no array", path.display()))?
            .iter()
            .map(|s| {
                let c = |i: usize| s["center"][i].as_i64().map(|v| v as i32);
                Ok(Site {
                    name: s["name"].as_str().ok_or("a site needs a name")?.to_owned(),
                    kind: s["kind"].as_str().ok_or("a site needs a kind")?.to_owned(),
                    seed: s["seed"].as_i64().unwrap_or(0),
                    snapshot: s["snapshot"].as_str().map(PathBuf::from),
                    center: [c(0), c(1), c(2)],
                })
            })
            .collect()
    }
}

/// The blocks of a box, as palette indices (x fastest, then z, then y).
struct Blocks {
    min: [i32; 3],
    size: [i32; 3],
    cells: Vec<u16>,
    palette: Vec<String>,
}

impl Blocks {
    fn new(min: [i32; 3], max: [i32; 3], fill: &str) -> Self {
        let size = [
            max[0] - min[0] + 1,
            max[1] - min[1] + 1,
            max[2] - min[2] + 1,
        ];
        Blocks {
            min,
            size,
            cells: vec![0; (size[0] * size[1] * size[2]) as usize],
            palette: vec![fill.to_owned()],
        }
    }

    fn index(&self, p: [i32; 3]) -> Option<usize> {
        let r = [p[0] - self.min[0], p[1] - self.min[1], p[2] - self.min[2]];
        (0..3)
            .all(|i| r[i] >= 0 && r[i] < self.size[i])
            .then(|| ((r[1] * self.size[2] + r[2]) * self.size[0] + r[0]) as usize)
    }

    fn get(&self, p: [i32; 3]) -> Option<&str> {
        self.index(p)
            .map(|i| self.palette[usize::from(self.cells[i])].as_str())
    }

    fn set(&mut self, p: [i32; 3], state: &str) {
        let Some(i) = self.index(p) else { return };
        let id = match self.palette.iter().position(|s| s == state) {
            Some(id) => id,
            None => {
                self.palette.push(state.to_owned());
                self.palette.len() - 1
            }
        };
        self.cells[i] = id as u16;
    }

    fn positions(&self) -> impl Iterator<Item = [i32; 3]> + '_ {
        let [x0, y0, z0] = self.min;
        let [sx, sy, sz] = self.size;
        (y0..y0 + sy).flat_map(move |y| {
            (z0..z0 + sz).flat_map(move |z| (x0..x0 + sx).map(move |x| [x, y, z]))
        })
    }
}

fn is_air(state: &str) -> bool {
    matches!(
        state,
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    )
}

/// Reads the blocks of the box `min..=max` from the region files of `dir`; `None` if one of
/// its chunks is not there or not fully generated.
fn read_snapshot(dir: &Path, min: [i32; 3], max: [i32; 3]) -> Result<Option<Blocks>, String> {
    let mut blocks = Blocks::new(min, max, "minecraft:air");
    for cx in min[0] >> 4..=max[0] >> 4 {
        for cz in min[2] >> 4..=max[2] >> 4 {
            let pos = ChunkPos::new(cx, cz);
            let (rx, rz) = pos.region();
            let path = dir.join("region").join(format!("r.{rx}.{rz}.mca"));
            let Some(mut file) = vanillite_storage::region::RegionFile::open(&path, false)
                .map_err(|e| format!("{}: {e}", path.display()))?
            else {
                return Ok(None);
            };
            let Some((compression, data)) = file
                .read(pos)
                .map_err(|e| format!("{}: {e}", path.display()))?
            else {
                return Ok(None);
            };
            let nbt = compression
                .decompress(&data)
                .map_err(|e| format!("chunk {cx} {cz}: {e}"))?;
            let root = vanillite_nbt::read::read_named(
                &mut nbt.as_slice(),
                &mut vanillite_nbt::read::Budget::file(),
            )
            .map_err(|e| format!("chunk {cx} {cz}: {e:?}"))?;
            if root.get("Status").and_then(Tag::as_str) != Some("minecraft:full") {
                return Ok(None);
            }
            let Some(Tag::List(sections)) = root.get("sections") else {
                return Ok(None);
            };
            for section in &sections.0 {
                let Some(section) = section.as_compound() else {
                    continue;
                };
                let Some(Tag::Byte(sy)) = section.get("Y") else {
                    continue;
                };
                read_section(&mut blocks, cx, i32::from(*sy), cz, section);
            }
        }
    }
    Ok(Some(blocks))
}

/// The block states of one chunk section into `blocks`.
fn read_section(blocks: &mut Blocks, cx: i32, sy: i32, cz: i32, section: &Compound) {
    let Some(states) = section.get("block_states").and_then(Tag::as_compound) else {
        return;
    };
    let Some(Tag::List(palette)) = states.get("palette") else {
        return;
    };
    let names: Vec<String> = palette
        .0
        .iter()
        .filter_map(Tag::as_compound)
        .map(state_name)
        .collect();
    let data = match states.get("data") {
        Some(Tag::LongArray(d)) => d.as_slice(),
        _ => &[],
    };
    let bits = (usize::BITS - (names.len().max(1) - 1).leading_zeros()).max(4) as usize;
    let per_long = 64 / bits;
    for i in 0..4096usize {
        let id = if data.is_empty() {
            0
        } else {
            let word = data.get(i / per_long).copied().unwrap_or(0) as u64;
            ((word >> ((i % per_long) * bits)) & ((1u64 << bits) - 1)) as usize
        };
        let (x, z, y) = ((i & 15) as i32, ((i >> 4) & 15) as i32, (i >> 8) as i32);
        let p = [cx * 16 + x, sy * 16 + y, cz * 16 + z];
        if blocks.index(p).is_some()
            && let Some(name) = names.get(id)
        {
            blocks.set(p, name);
        }
    }
}

/// `name[key=value,...]` of a palette entry.
fn state_name(entry: &Compound) -> String {
    let name = entry
        .get("Name")
        .and_then(Tag::as_str)
        .unwrap_or("minecraft:air");
    let props: Vec<String> = entry
        .get("Properties")
        .and_then(Tag::as_compound)
        .map(|p| {
            p.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| format!("{k}={v}")))
                .collect()
        })
        .unwrap_or_default();
    if props.is_empty() {
        name.to_owned()
    } else {
        format!("{name}[{}]", props.join(","))
    }
}

/// Waterloggable blocks the synthetic terrain scatters.
const WATERLOGGABLE: &[&str] = &[
    "minecraft:oak_stairs[facing=north,half=bottom,shape=straight,waterlogged=false]",
    "minecraft:stone_brick_stairs[facing=east,half=top,shape=straight,waterlogged=false]",
    "minecraft:oak_slab[type=bottom,waterlogged=false]",
    "minecraft:stone_slab[type=top,waterlogged=false]",
    "minecraft:oak_fence[east=false,north=false,south=false,waterlogged=false,west=false]",
    "minecraft:glass_pane[east=false,north=false,south=false,waterlogged=false,west=false]",
    "minecraft:iron_bars[east=false,north=false,south=false,waterlogged=false,west=false]",
    "minecraft:oak_trapdoor[facing=south,half=bottom,open=false,powered=false,waterlogged=false]",
    "minecraft:oak_trapdoor[facing=west,half=top,open=true,powered=false,waterlogged=false]",
    "minecraft:iron_chain[axis=y,waterlogged=false]",
    "minecraft:lantern[hanging=false,waterlogged=false]",
    "minecraft:oak_leaves[distance=1,persistent=true,waterlogged=false]",
    "minecraft:mangrove_roots[waterlogged=false]",
    "minecraft:copper_grate[waterlogged=false]",
];

/// Solid blocks of the synthetic overworld terrain.
const OVERWORLD_BLOCKS: &[&str] = &[
    "minecraft:stone",
    "minecraft:dirt",
    "minecraft:cobblestone",
    "minecraft:glass",
    "minecraft:oak_planks",
    "minecraft:sand",
    "minecraft:gravel",
    "minecraft:packed_ice",
    "minecraft:soul_sand",
    "minecraft:magma_block",
    "minecraft:sponge",
];

/// Solid blocks of the synthetic Nether terrain (soul soil and blue ice make basalt).
const NETHER_BLOCKS: &[&str] = &[
    "minecraft:netherrack",
    "minecraft:soul_soil",
    "minecraft:soul_sand",
    "minecraft:basalt[axis=y]",
    "minecraft:blackstone",
    "minecraft:blue_ice",
    "minecraft:magma_block",
    "minecraft:obsidian",
];

/// What a scenario starts from: its world, region, setup and the known blocks (`None` for
/// fresh terrain).
struct Terrain {
    world: Value,
    dimension: Option<&'static str>,
    min: [i32; 3],
    max: [i32; 3],
    setup: Vec<Value>,
    blocks: Option<Blocks>,
}

/// A region of 14 to 24 blocks across that crosses the chunk border near `x`/`z`.
fn region_xz(rng: &mut Rng, x: i32, z: i32) -> ([i32; 2], [i32; 2]) {
    let border = |rng: &mut Rng, v: i32| {
        let b = (v >> 4) * 16 + 16;
        let lo = b - rng.range(3, 12);
        (lo, lo + rng.range(13, 23))
    };
    let (x0, x1) = border(rng, x);
    let (z0, z1) = if rng.chance(0.5) {
        border(rng, z)
    } else {
        let lo = (z >> 4) * 16 + rng.range(0, 4);
        (lo, lo + rng.range(9, 15))
    };
    ([x0, z0], [x1, z1])
}

/// Random terrain on a flat ground (overworld or Nether): boxes, slopes, pits and
/// waterloggable blocks, as `set`/`fill` setup steps, mirrored into `blocks`.
fn synthetic(rng: &mut Rng, nether: bool) -> Terrain {
    let ([x0, z0], [x1, z1]) = region_xz(rng, 0, 0);
    // Flat overworld: bedrock -64, dirt -63 and -62, grass -61. Flat Nether: bedrock 0,
    // netherrack 1 to 3.
    let (ground, ground_block, solids) = if nether {
        (3, "minecraft:netherrack", NETHER_BLOCKS)
    } else {
        (-61, "minecraft:grass_block[snowy=false]", OVERWORLD_BLOCKS)
    };
    let min = [x0, ground - 2, z0];
    let max = [x1, ground + rng.range(8, 12), z1];
    let mut blocks = Blocks::new(min, max, "minecraft:air");
    for p in blocks.positions().collect::<Vec<_>>() {
        if p[1] <= ground {
            blocks.set(p, ground_block);
        }
    }
    let dimension = nether.then_some(NETHER);
    let mut setup = Vec::new();
    let mut fill = |blocks: &mut Blocks, from: [i32; 3], to: [i32; 3], block: &str| {
        let lo = [from[0].min(to[0]), from[1].min(to[1]), from[2].min(to[2])];
        let hi = [from[0].max(to[0]), from[1].max(to[1]), from[2].max(to[2])];
        let mut op = if lo == hi {
            json!({"op": "set", "pos": lo, "block": block})
        } else {
            json!({"op": "fill", "from": lo, "to": hi, "block": block})
        };
        if let Some(d) = dimension {
            op["dimension"] = json!(d);
        }
        setup.push(op);
        for y in lo[1]..=hi[1] {
            for z in lo[2]..=hi[2] {
                for x in lo[0]..=hi[0] {
                    blocks.set([x, y, z], block);
                }
            }
        }
    };
    let at = |rng: &mut Rng| [rng.range(x0, x1), ground + 1, rng.range(z0, z1)];
    for _ in 0..rng.range(5, 14) {
        let p = at(rng);
        match rng.below(4) {
            // A box, on the ground or floating (an overhang).
            0 => {
                let lift = if rng.chance(0.3) { rng.range(2, 5) } else { 0 };
                let from = [p[0], p[1] + lift, p[2]];
                let to = [
                    p[0] + rng.range(0, 5),
                    from[1] + rng.range(0, 3),
                    p[2] + rng.range(0, 5),
                ];
                fill(&mut blocks, from, to, rng.pick(solids));
            }
            // A slope: steps down along x or z.
            1 => {
                let block = *rng.pick(solids);
                let along_x = rng.chance(0.5);
                let steps = rng.range(2, 6);
                let wide = rng.range(0, 4);
                for i in 0..steps {
                    let (dx, dz) = if along_x { (i, 0) } else { (0, i) };
                    let from = [p[0] + dx, p[1], p[2] + dz];
                    let to = [
                        from[0] + if along_x { 0 } else { wide },
                        p[1] + steps - i - 1,
                        from[2] + if along_x { wide } else { 0 },
                    ];
                    fill(&mut blocks, from, to, block);
                }
            }
            // A pit into the ground.
            2 => {
                let to = [
                    p[0] + rng.range(0, 3),
                    ground - rng.range(0, 1),
                    p[2] + rng.range(0, 3),
                ];
                fill(&mut blocks, [p[0], ground, p[2]], to, "minecraft:air");
            }
            // A wall with a gap.
            _ => {
                let block = *rng.pick(solids);
                let len = rng.range(3, 8);
                let high = rng.range(1, 3);
                fill(&mut blocks, p, [p[0] + len, p[1] + high, p[2]], block);
                let gap = p[0] + rng.range(0, len);
                fill(
                    &mut blocks,
                    [gap, p[1], p[2]],
                    [gap, p[1], p[2]],
                    "minecraft:air",
                );
            }
        }
    }
    for _ in 0..rng.range(2, 9) {
        let p = at(rng);
        let mut top = p;
        while blocks.get(top).is_some_and(|s| !is_air(s)) {
            top[1] += 1;
        }
        if blocks.get(top).is_some() {
            fill(&mut blocks, top, top, rng.pick(WATERLOGGABLE));
        }
    }
    Terrain {
        world: json!({"seed": 0}),
        dimension,
        min,
        max,
        setup,
        blocks: Some(blocks),
    }
}

/// Real generated terrain of a prepared snapshot around the site.
fn snapshot_terrain(rng: &mut Rng, site: &Site) -> Result<Terrain, String> {
    let dir = site
        .snapshot
        .as_ref()
        .ok_or("a snapshot site needs a snapshot")?;
    let (cx, cz) = (site.center[0].unwrap_or(0), site.center[2].unwrap_or(0));
    let (jx, jz) = (rng.range(-8, 8), rng.range(-8, 8));
    let ([x0, z0], [x1, z1]) = region_xz(rng, cx + jx, cz + jz);
    let mut world = json!({"seed": site.seed, "snapshot": dir.to_string_lossy()});
    if site.kind == "fresh" {
        world["generated"] = json!(true);
        let y = rng.range(54, 72);
        return Ok(Terrain {
            world,
            dimension: None,
            min: [x0, y, z0],
            max: [x1, y + 18, z1],
            setup: Vec::new(),
            blocks: None,
        });
    }
    let column = read_snapshot(dir, [x0, -64, z0], [x1, 319, z1])?.ok_or_else(|| {
        format!(
            "{}: the snapshot lacks the site {}",
            dir.display(),
            site.name
        )
    })?;
    let mid = [(x0 + x1) / 2, 0, (z0 + z1) / 2];
    let surface = (-64..=319)
        .rev()
        .find(|&y| column.get([mid[0], y, mid[2]]).is_some_and(|s| !is_air(s)))
        .unwrap_or(63);
    let y = match site.center[1] {
        Some(y) if site.kind == "cave" => y,
        _ => surface,
    };
    let (y0, y1) = ((y - 8).max(-64), (y + 8).min(319));
    let mut blocks = Blocks::new([x0, y0, z0], [x1, y1, z1], "minecraft:air");
    for p in blocks.positions().collect::<Vec<_>>() {
        if let Some(s) = column.get(p) {
            let s = s.to_owned();
            blocks.set(p, &s);
        }
    }
    Ok(Terrain {
        world,
        dimension: None,
        min: [x0, y0, z0],
        max: [x1, y1, z1],
        setup: Vec::new(),
        blocks: Some(blocks),
    })
}

/// A fluid state: a source, a flowing level (1-7) or falling (8-15).
fn fluid(rng: &mut Rng, lava: bool) -> String {
    let level = match rng.below(10) {
        0..6 => 0,
        6..9 => rng.range(1, 7),
        _ => rng.range(8, 15),
    };
    let name = if lava { "lava" } else { "water" };
    format!("minecraft:{name}[level={level}]")
}

/// The scenario of `seed` on one of `sites`, `ticks` long.
pub fn generate(seed: u64, sites: &[Site], ticks: u32) -> Result<Value, String> {
    let mut rng = Rng::new(seed ^ 0x0F1D_0372);
    let site = rng.pick(sites).clone();
    let mut terrain = match site.kind.as_str() {
        "flat" => synthetic(&mut rng, false),
        "nether" => synthetic(&mut rng, true),
        _ => snapshot_terrain(&mut rng, &site)?,
    };
    let lava_share = match site.kind.as_str() {
        "nether" => 0.8,
        "cave" => 0.4,
        _ => 0.2,
    };
    let ticks = ticks.max(20);
    let late = |rng: &mut Rng| {
        if rng.chance(0.7) {
            1
        } else {
            rng.range(2, (ticks / 2) as i32) as u32
        }
    };
    let mut placed: Vec<(u32, Value)> = Vec::new();
    let count = rng.range(6, 36) as usize;
    let dimension = terrain.dimension;
    let op = |tick: u32, pos: [i32; 3], block: String| {
        let mut v = json!({"tick": tick, "op": "place", "pos": pos, "block": block});
        if let Some(d) = dimension {
            v["dimension"] = json!(d);
        }
        v
    };
    match &mut terrain.blocks {
        Some(blocks) => {
            // Air next to something takes part in more (flows along, falls down, meets);
            // waterloggable blocks are flooded too.
            let mut air = Vec::new();
            let mut weights = Vec::new();
            let mut loggable = Vec::new();
            for p in blocks.positions() {
                let Some(s) = blocks.get(p) else { continue };
                if is_air(s) {
                    let near = [[1, 0, 0], [-1, 0, 0], [0, -1, 0], [0, 0, 1], [0, 0, -1]]
                        .iter()
                        .any(|d| {
                            blocks
                                .get([p[0] + d[0], p[1] + d[1], p[2] + d[2]])
                                .is_some_and(|s| !is_air(s))
                        });
                    air.push(p);
                    weights.push(if near { 4 } else { 1 });
                } else if s.contains("waterlogged=false") {
                    loggable.push((p, s.replace("waterlogged=false", "waterlogged=true")));
                }
            }
            for _ in 0..count {
                if !loggable.is_empty() && rng.chance(0.15) {
                    let (p, s) = loggable.swap_remove(rng.below(loggable.len() as u32) as usize);
                    placed.push((late(&mut rng), op(0, p, s)));
                } else if !air.is_empty() {
                    let i = rng.weighted(&weights);
                    let p = air.swap_remove(i);
                    weights.swap_remove(i);
                    let lava = rng.chance(lava_share);
                    placed.push((late(&mut rng), op(0, p, fluid(&mut rng, lava))));
                }
            }
        }
        None => {
            for _ in 0..count {
                let p = [
                    rng.range(terrain.min[0], terrain.max[0]),
                    rng.range(terrain.min[1], terrain.max[1]),
                    rng.range(terrain.min[2], terrain.max[2]),
                ];
                let lava = rng.chance(lava_share);
                let state = fluid(&mut rng, lava);
                let command = format!(
                    "execute if block {x} {y} {z} #minecraft:air run setblock {x} {y} {z} {state}",
                    x = p[0],
                    y = p[1],
                    z = p[2]
                );
                placed.push((
                    late(&mut rng),
                    json!({"tick": 0, "op": "command", "command": command}),
                ));
            }
        }
    }
    let mut actions: Vec<(u32, Value)> = placed;
    // The chunks on one side of the region go and (mostly) come back: flowing fluids next to
    // block ticking, border and unloaded chunks, and their saved fluid ticks on the reload.
    if rng.chance(0.3) && dimension.is_none() {
        let (c0, c1) = ((terrain.min[0] >> 4) - 1, (terrain.max[0] >> 4) + 1);
        let split = rng.range(c0, c1 - 1);
        let chunks: Vec<[i32; 2]> = (split + 1..=c1)
            .flat_map(|x| {
                ((terrain.min[2] >> 4) - 1..=(terrain.max[2] >> 4) + 1).map(move |z| [x, z])
            })
            .collect();
        let gone = rng.range(1, (ticks / 3) as i32) as u32;
        actions.push((gone, json!({"tick": 0, "op": "unforce", "chunks": chunks})));
        if rng.chance(0.7) {
            let back = gone + rng.range(10, (ticks / 2) as i32) as u32;
            if back < ticks {
                actions.push((back, json!({"tick": 0, "op": "force", "chunks": chunks})));
            }
        }
    }
    actions.sort_by_key(|a| a.0);
    let actions: Vec<Value> = actions
        .into_iter()
        .map(|(t, mut v)| {
            v["tick"] = json!(t);
            v
        })
        .collect();
    let mut s = json!({
        "description": format!(
            "Fluid fuzz (#372) seed {seed}: {} {} ({}), {} fluid changes.",
            site.kind,
            site.name,
            if terrain.blocks.is_some() { "known terrain" } else { "generated during the run" },
            count
        ),
        "tier": "bulk",
        "world": terrain.world,
        "region": [terrain.min, terrain.max],
        "ticks": ticks,
        "actions": actions,
    });
    if !terrain.setup.is_empty() {
        s["setup"] = Value::Array(terrain.setup);
    }
    if let Some(d) = dimension {
        s["dimensions"] = json!(true);
        s["dimension"] = json!(d);
        // The flat Nether's own mobs stay away from the fluids.
        s["rules"] = json!({"spawn_monsters": "false"});
    }
    Ok(s)
}
