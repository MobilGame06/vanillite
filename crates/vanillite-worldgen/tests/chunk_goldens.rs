//! Per-stage chunk parity with Vanilla: biomes, then the three steps of the terrain stage (noise
//! fill with aquifers, material rules, carvers), compared by per-section hashes recorded by
//! `ChunkGoldens.java`.

mod common;

use std::collections::HashMap;

use serde_json::{Value, json};
use vanillite_base::ChunkPos;
use vanillite_base::math::java_string_hash;
use vanillite_worldgen::proto::WgHeightmap;
use vanillite_worldgen::{
    DimensionSpec, NeighbourBiomes, ProtoChunk, ReferencedStarts, TerrainGenerator, TerrainJob,
    TerrainStep,
};

fn biome_source(dimension: &str) -> Value {
    match dimension {
        "minecraft:nether" => {
            json!({"type": "minecraft:multi_noise", "preset": "minecraft:nether"})
        }
        "minecraft:end" => json!({"type": "minecraft:the_end"}),
        _ => json!({"type": "minecraft:multi_noise", "preset": "minecraft:overworld"}),
    }
}

fn biome_hash(generator: &TerrainGenerator, chunk: &ProtoChunk) -> i64 {
    let mut hash = 0_i64;
    let pos = chunk.pos();
    let min_quart = chunk.min_y() >> 2;
    for qy in min_quart..min_quart + (chunk.height() >> 2) {
        for qz in 0..4 {
            for qx in 0..4 {
                let biome = chunk.noise_biome((pos.x << 2) + qx, qy, (pos.z << 2) + qz);
                let name = &generator.biomes().get(biome).name;
                hash = hash
                    .wrapping_mul(31)
                    .wrapping_add(i64::from(java_string_hash(name)));
            }
        }
    }
    hash
}

/// Differences between a chunk and a golden snapshot, as readable lines.
fn compare(chunk: &ProtoChunk, golden: &Value) -> Vec<String> {
    let mut packed = chunk.clone();
    packed.pack_blocks();
    let chunk = &packed;
    let mut diffs = Vec::new();
    for (index, (section, expected)) in chunk
        .sections()
        .iter()
        .zip(golden["sections"].as_array().unwrap())
        .enumerate()
    {
        let mut hash = 0_i64;
        for y in 0..16 {
            for z in 0..16 {
                for x in 0..16 {
                    hash = hash
                        .wrapping_mul(31)
                        .wrapping_add(i64::from(section.block(x, y, z)));
                }
            }
        }
        if hash != expected.as_i64().unwrap() {
            diffs.push(format!(
                "section {index} (y {})",
                chunk.min_y() + index as i32 * 16
            ));
        }
    }
    for (map, key) in [
        (WgHeightmap::WorldSurface, "world_surface_wg"),
        (WgHeightmap::OceanFloor, "ocean_floor_wg"),
    ] {
        let mut hash = 0_i64;
        for z in 0..16 {
            for x in 0..16 {
                hash = hash
                    .wrapping_mul(31)
                    .wrapping_add(i64::from(chunk.height_at(map, x, z)));
            }
        }
        if hash != golden[key].as_i64().unwrap() {
            diffs.push(format!("heightmap {key}"));
        }
    }
    let mut lists: Vec<Vec<i16>> = vec![Vec::new(); chunk.sections().len()];
    for &(x, y, z) in chunk.post_processing() {
        let packed = (x & 15) | ((y & 15) << 4) | ((z & 15) << 8);
        lists[chunk.section_index(y)].push(packed as i16);
    }
    for (index, (list, expected)) in lists
        .iter()
        .zip(golden["post_processing"].as_array().unwrap())
        .enumerate()
    {
        let hash = list
            .iter()
            .fold(0_i64, |h, &v| h.wrapping_mul(31).wrapping_add(i64::from(v)));
        if list.len() as i64 != expected[0].as_i64().unwrap()
            || hash != expected[1].as_i64().unwrap()
        {
            diffs.push(format!(
                "post processing of section {index}: {} marks, expected {}",
                list.len(),
                expected[0]
            ));
        }
    }
    diffs
}

#[test]
fn chunks_match_vanilla() {
    let packs = common::packs();
    let golden = common::golden("chunk");
    let mut generators: HashMap<(String, i64), TerrainGenerator> = HashMap::new();
    let mut failures = Vec::new();
    for case in golden["chunks"].as_array().unwrap() {
        let dimension = case["dimension"].as_str().unwrap();
        let seed = case["seed"].as_i64().unwrap();
        let generator = generators
            .entry((dimension.to_owned(), seed))
            .or_insert_with(|| {
                let source = biome_source(dimension);
                let spec = DimensionSpec {
                    noise_settings: dimension,
                    biome_source: &source,
                    min_y: case["min_y"].as_i64().unwrap() as i32,
                    height: case["height"].as_i64().unwrap() as i32,
                    has_sky_light: dimension == "minecraft:overworld",
                };
                TerrainGenerator::new(packs, spec, seed).expect("generator")
            });
        let center = ChunkPos::new(
            case["x"].as_i64().unwrap() as i32,
            case["z"].as_i64().unwrap() as i32,
        );
        let label = format!("{dimension} seed {seed} chunk {} {}", center.x, center.z);

        let mut area: Vec<ProtoChunk> = (0..9)
            .map(|i| generator.new_chunk(ChunkPos::new(center.x + i % 3 - 1, center.z + i / 3 - 1)))
            .collect();
        generator.generate_biomes(&mut area);
        if biome_hash(generator, &area[4]) != case["biomes"].as_i64().unwrap() {
            failures.push(format!("{label}: biomes differ"));
            continue;
        }
        let neighbours = NeighbourBiomes::collect(|dx, dz| &area[((dz + 1) * 3 + dx + 1) as usize]);
        let mut job = TerrainJob {
            chunk: area.swap_remove(4),
            neighbours,
            structures: ReferencedStarts::empty(),
        };
        let mut step_failures = Vec::new();
        generator.generate_terrain_observed(&mut job, |step, chunk| {
            let key = match step {
                TerrainStep::Noise => "noise",
                TerrainStep::Surface => "surface",
                TerrainStep::Carvers => "carvers",
            };
            for diff in compare(chunk, &case[key]) {
                step_failures.push(format!("{label}: after {key}: {diff}"));
            }
        });
        failures.extend(step_failures);
    }
    assert!(
        failures.is_empty(),
        "{} differences:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The `chunk-generator` slot, driven like the chunk runtime drives it (biomes for the 3×3
/// area, then terrain with the neighbours as snapshots), yields Vanilla's chunk.
#[test]
fn slot_chunk_matches_vanilla() {
    slot_chunk(false);
}

/// The same chunk built after its eight neighbours: it takes the interpolation corners on its
/// borders from what they sampled (#291) and is still Vanilla's chunk.
#[test]
fn slot_chunk_after_its_neighbours_matches_vanilla() {
    slot_chunk(true);
}

fn slot_chunk(neighbours_first: bool) {
    use std::sync::Arc;
    use vanillite_chunk::slots::{self, ChunkGenerator, ChunkStatus, Neighbours, WorldInfo};
    use vanillite_worldgen::VanillaChunkGenerator;

    let packs = common::packs();
    let golden = common::golden("chunk");
    let case = golden["chunks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["dimension"] == "minecraft:overworld" && c["seed"].as_i64() != Some(0))
        .expect("an overworld case");
    let seed = case["seed"].as_i64().unwrap();
    let (min_y, height) = (
        case["min_y"].as_i64().unwrap() as i32,
        case["height"].as_i64().unwrap() as i32,
    );
    let source = biome_source("minecraft:overworld");
    let spec = DimensionSpec {
        noise_settings: "minecraft:overworld",
        biome_source: &source,
        min_y,
        height,
        has_sky_light: true,
    };
    let terrain = TerrainGenerator::new(packs, spec, seed).expect("generator");
    let biomes: Arc<[String]> = terrain
        .biomes()
        .all()
        .iter()
        .map(|b| b.name.clone())
        .collect();
    let world = WorldInfo {
        dimension: "minecraft:overworld".to_owned(),
        dir: std::env::temp_dir(),
        min_y,
        height: height as u32,
        seed,
        has_sky_light: true,
        default_biome: terrain.biomes().id_of("minecraft:plains").unwrap(),
        biomes,
        air: 0,
    };
    let generator = VanillaChunkGenerator::new(terrain, world);
    let center = ChunkPos::new(
        case["x"].as_i64().unwrap() as i32,
        case["z"].as_i64().unwrap() as i32,
    );
    let mut area: Vec<slots::ProtoChunk> = (0..25)
        .map(|i| generator.new_chunk(ChunkPos::new(center.x + i % 5 - 2, center.z + i / 5 - 2)))
        .collect();
    generator.generate(
        ChunkStatus::Biomes,
        &mut area,
        &mut Neighbours::new(&mut []),
    );
    for chunk in &mut area {
        chunk.status = ChunkStatus::Biomes;
    }
    let mut target = [area.swap_remove(12)];
    let mut snapshots: Vec<Arc<slots::ProtoChunk>> = area.into_iter().map(Arc::new).collect();
    if neighbours_first {
        for i in 0..9 {
            let pos = ChunkPos::new(center.x + i % 3 - 1, center.z + i / 3 - 1);
            if pos == center {
                continue;
            }
            let at = snapshots.iter().position(|c| c.pos == pos).unwrap();
            let mut neighbour = [slots::ProtoChunk::clone(&snapshots[at])];
            let mut around: Vec<Arc<slots::ProtoChunk>> = snapshots
                .iter()
                .filter(|c| c.pos != pos)
                .cloned()
                .chain(std::iter::once(Arc::new(target[0].clone())))
                .collect();
            generator.generate(
                ChunkStatus::Terrain,
                &mut neighbour,
                &mut Neighbours::new(&mut around),
            );
        }
    }
    generator.generate(
        ChunkStatus::Terrain,
        &mut target,
        &mut Neighbours::new(&mut snapshots),
    );

    let expected = case["carvers"]["sections"].as_array().unwrap();
    // The chunk keeps its blocks dense until it is full (#291 D).
    let chunk = &target[0].chunk;
    assert!(chunk.is_dense());
    assert_eq!(chunk.section_count(), expected.len());
    for (index, expected) in expected.iter().enumerate() {
        let section = chunk.section_blocks(index);
        let mut hash = 0_i64;
        for y in 0..16 {
            for z in 0..16 {
                for x in 0..16 {
                    hash = hash
                        .wrapping_mul(31)
                        .wrapping_add(i64::from(section.block(x, y, z)));
                }
            }
        }
        assert_eq!(hash, expected.as_i64().unwrap(), "section {index}");
    }
}
