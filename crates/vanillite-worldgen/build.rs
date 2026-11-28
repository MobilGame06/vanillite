//! Generates the compiled kernels of the pointwise regions of the Vanilla density function
//! programs (`density::kernel`, #291 S7) into `OUT_DIR/density_kernels.rs`. Every Vanilla
//! `noise_settings` is parsed and compiled with this crate's own parser and compiler (the
//! modules below are the crate's sources; noises with seed 0: a program's shape does not depend
//! on the seed), from the built-in data pack files the Vanilla data cache keeps
//! (`vanillite-data` passes its directory as `DEP_VANILLITE_DATA_DIR`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use vanillite_base::random::{LegacyRandom, PositionalRandomFactory, RandomSource};

#[allow(dead_code, unused_imports, clippy::all)]
#[path = "src/density/mod.rs"]
mod density;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "src/interval.rs"]
mod interval;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "src/mth.rs"]
mod mth;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "src/noise/mod.rs"]
mod noise;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "src/random.rs"]
mod random;
#[allow(dead_code, unused_imports, clippy::all)]
#[path = "src/volume.rs"]
mod volume;

/// The crate's `Error`, as the included modules use it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Error(String);

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

use density::{CompileContext, DensityCompiler, DensityParser, DensityRegistries, FnId, kernel};
use noise::{Noise, NormalNoise};
use random::{AnyPositional, AnyRandom};

/// The cache entry's directory of the built-in data pack files (`vanillite-datagen`).
const WORLDGEN_PACK: &str = "worldgen-pack";
/// The sources the included modules come from.
const SOURCES: &[&str] = &[
    "src/density",
    "src/interval.rs",
    "src/mth.rs",
    "src/noise",
    "src/random.rs",
    "src/volume.rs",
];

const NOISE: &str = "minecraft:worldgen/noise";
const NOISE_SETTINGS: &str = "minecraft:worldgen/noise_settings";
const MATERIAL_RULE: &str = "minecraft:worldgen/material_rule";

/// The JSON files of the worldgen registries a program needs, by registry and id.
struct Pack {
    entries: HashMap<(String, String), String>,
}

impl Pack {
    fn load(root: &Path) -> Self {
        let mut entries = HashMap::new();
        let data = root.join("data");
        for namespace in read_dir(&data) {
            let ns = name(&namespace);
            for registry in [
                "density_function",
                "noise",
                "noise_settings",
                "material_rule",
            ] {
                let dir = namespace.join("worldgen").join(registry);
                let mut files = Vec::new();
                collect_json(&dir, &mut files);
                for file in files {
                    let rel = file.strip_prefix(&dir).expect("prefix").with_extension("");
                    let id = format!("{ns}:{}", rel.to_string_lossy().replace('\\', "/"));
                    let json = std::fs::read_to_string(&file).expect("read worldgen file");
                    entries.insert((format!("minecraft:worldgen/{registry}"), id), json);
                }
            }
        }
        Self { entries }
    }

    fn ids(&self, registry: &str) -> Vec<&str> {
        let mut ids: Vec<&str> = self
            .entries
            .keys()
            .filter(|(r, _)| r == registry)
            .map(|(_, id)| id.as_str())
            .collect();
        ids.sort_unstable();
        ids
    }

    fn json(&self, registry: &str, id: &str) -> Value {
        serde_json::from_str(self.entry_json(registry, id).expect("entry")).expect("worldgen json")
    }
}

impl DensityRegistries for Pack {
    fn entry_json(&self, registry: &str, id: &str) -> Option<&str> {
        self.entries
            .get(&(registry.to_owned(), id.to_owned()))
            .map(String::as_str)
    }
}

/// A compile context with seed 0.
struct Context {
    random: AnyPositional,
    parameters: HashMap<String, NormalNoise>,
}

impl CompileContext for Context {
    fn create_noise(&self, id: &str) -> Arc<Noise> {
        let parameters = self.parameters.get(id).expect("noise parameters");
        Arc::new(parameters.create(&mut self.random.with_hash_of(id)))
    }

    fn noise_parameters(&self, id: &str) -> Option<&NormalNoise> {
        self.parameters.get(id)
    }

    fn create_random(&self, id: &str) -> AnyRandom {
        self.random.with_hash_of(id)
    }

    fn create_end_island_random(&self) -> LegacyRandom {
        LegacyRandom::new(0)
    }
}

fn main() {
    for source in SOURCES {
        println!("cargo::rerun-if-changed={source}");
    }
    let data = std::env::var("DEP_VANILLITE_DATA_DIR").expect("vanillite-data's data directory");
    let pack = Path::new(&data).join(WORLDGEN_PACK);
    println!(
        "cargo::rerun-if-changed={}",
        Path::new(&data).join("version.toml").display()
    );
    let shapes = if pack.is_dir() {
        // The parser and compiler recurse deeply; build scripts are not optimised.
        std::thread::Builder::new()
            .stack_size(512 << 20)
            .spawn(move || shapes(&pack))
            .expect("thread")
            .join()
            .expect("kernel shapes")
    } else {
        println!(
            "cargo::warning=no {WORLDGEN_PACK} in {data}: no density kernels (the interpreter runs everything)"
        );
        Vec::new()
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("density_kernels.rs");
    std::fs::write(&out, kernel::emit(&shapes)).expect("write density_kernels.rs");
}

/// The region shapes of all Vanilla noise settings.
fn shapes(root: &Path) -> Vec<String> {
    let pack = Pack::load(root);
    let parameters = pack
        .ids(NOISE)
        .into_iter()
        .map(|id| {
            let params = NormalNoise::from_json(&pack.json(NOISE, id)).expect("noise");
            (id.to_owned(), params)
        })
        .collect();
    let context = Context {
        random: AnyRandom::new(false, 0).fork_positional(),
        parameters,
    };
    let mut shapes = Vec::new();
    for id in pack.ids(NOISE_SETTINGS) {
        let settings = pack.json(NOISE_SETTINGS, id);
        let mut parser = DensityParser::new(&pack);
        let mut compiler = DensityCompiler::new(&context);
        let mut compile =
            |json: &Value| compiler.compile(&parser.parse(json).expect("density function"));
        let router = &settings["noise_router"];
        // The order of `TerrainGenerator::build`.
        for name in [
            "temperature",
            "vegetation",
            "continents",
            "erosion",
            "depth",
            "ridges",
        ] {
            compile(&router[name]);
        }
        let final_density: FnId = compile(&router["final_density"]);
        if let Some(aquifers) = settings.get("aquifers") {
            for name in [
                "barrier",
                "fluid_level_floodedness",
                "fluid_level_spread",
                "lava",
                "exclusion",
                "surface_level",
            ] {
                compile(&aquifers[name]);
            }
        }
        let mut veins = Vec::new();
        let mut seen = Vec::new();
        ore_veins(&pack, &settings["material_rule"], &mut seen, &mut veins);
        for vein in veins {
            for name in ["density", "richness", "filler_gap"] {
                compile(&vein[name]);
            }
        }
        compile(&router["chunk_surface_level"]);
        let mut program = compiler.finish();
        program.set_masked_cache_root(final_density);
        shapes.extend(program.kernel_shapes());
    }
    shapes.sort();
    shapes.dedup();
    shapes
}

/// The `ore_vein` rules of a material rule, through referenced `material_rule` entries.
fn ore_veins(pack: &Pack, json: &Value, seen: &mut Vec<String>, out: &mut Vec<Value>) {
    match json {
        Value::String(id) => {
            let id = if id.contains(':') {
                id.clone()
            } else {
                format!("minecraft:{id}")
            };
            if pack.entry_json(MATERIAL_RULE, &id).is_some() && !seen.contains(&id) {
                seen.push(id.clone());
                ore_veins(pack, &pack.json(MATERIAL_RULE, &id), seen, out);
            }
        }
        Value::Object(map) => {
            if ["density", "richness", "filler_gap"]
                .iter()
                .all(|k| map.contains_key(*k))
            {
                out.push(json.clone());
            }
            for value in map.values() {
                ore_veins(pack, value, seen, out);
            }
        }
        Value::Array(values) => {
            for value in values {
                ore_veins(pack, value, seen, out);
            }
        }
        _ => {}
    }
}

fn read_dir(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(_) => Vec::new(),
    };
    entries.sort();
    entries
}

fn collect_json(dir: &Path, out: &mut Vec<PathBuf>) {
    for path in read_dir(dir) {
        if path.is_dir() {
            collect_json(&path, out);
        } else if path.extension().is_some_and(|e| e == "json") {
            out.push(path);
        }
    }
}

fn name(path: &Path) -> String {
    path.file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned()
}
