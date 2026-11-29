//! `cargo xtask parity fluids`: the fluid fuzzer (#372). Random air in real and synthetic
//! terrain becomes water and lava; Vanilla and Vanillite (profiles `vanilla`, `paper`,
//! `performance`) are compared tick by tick and a divergence is shrunk
//! (`crates/vanillite-test/src/fluid_fuzz.rs`, run by the `parity_fuzz` driver).
//!
//! The real terrain is prepared once per world seed and Minecraft version into
//! `<cache>/parity-fluids/<version>-<seed>-v<N>/` (`~/.cache/vanillite/parity-fluids/`, never
//! committed, #213): the pinned Vanilla server generates a normal world with structures,
//! finds a village, a beach (ocean edge), windswept hills (slopes), a river, dripstone and lush
//! caves (`/locate`), force-loads the chunks around them and the spawn with the game frozen
//! and saves them. Each place becomes a site of `target/parity-fluids/sites.json`; a `fresh`
//! site far away from them makes both servers generate the terrain during the run.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::Result;
use crate::golden;
use crate::parity_worlds::{Exchange, forceload, free_port, vanilla_server};
use crate::vanilla::remove_dir;

/// World seeds of the prepared terrain, the first `--worlds` of them.
const WORLD_SEEDS: &[i64] = &[372, -6_143_020_883_471_955_411, 20_261_129];
/// Bumped when the preparation changes.
const PREPARATION: u32 = 1;
/// The places of a world: kind and `/locate` arguments.
const LOCATE: &[(&str, &str)] = &[
    ("village", "structure #minecraft:village"),
    ("ocean_edge", "biome minecraft:beach"),
    ("slope", "biome minecraft:windswept_hills"),
    ("river", "biome minecraft:river"),
    ("cave", "biome minecraft:dripstone_caves"),
    ("cave", "biome minecraft:lush_caves"),
];

/// `cargo xtask parity fluids [--synthetic] [--worlds N] [--adopt N] [parity_fuzz options]`.
pub fn fluids(root: &Path, args: &[&str]) -> Result<()> {
    let mut synthetic = false;
    let mut worlds = 2usize;
    let mut adopt = 0usize;
    let mut pass: Vec<&str> = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().copied().ok_or(format!("{name} needs a value"));
        match *arg {
            "--synthetic" => synthetic = true,
            "--worlds" => {
                worlds = value("--worlds")?
                    .parse()
                    .map_err(|e| format!("--worlds: {e}"))?;
            }
            "--adopt" => {
                adopt = value("--adopt")?
                    .parse()
                    .map_err(|e| format!("--adopt: {e}"))?;
            }
            a @ ("--seed" | "--count" | "--minutes" | "--jobs" | "--ticks" | "--profiles"
            | "--shrink-rounds") => {
                pass.push(a);
                pass.push(value(a)?);
            }
            other => return Err(format!("unknown option {other}")),
        }
    }
    let out = root.join("target/parity-fluids");
    let sites_file = root.join("target/parity-fluids-sites.json");
    let sites_arg;
    if synthetic {
        pass.extend(["--fluids", "synthetic"]);
    } else {
        let key = golden::Key::current(root)?;
        let (_, _, work_dir) = crate::parity::recorder(root)?;
        let cache = vanillite_datagen::cache::cache_root(root).join("parity-fluids");
        let mut sites = Vec::new();
        for &seed in WORLD_SEEDS.iter().take(worlds) {
            match prepare(&cache, &key.minecraft, &work_dir, seed) {
                Ok(s) => sites.extend(s),
                Err(e) => println!("parity fluids: world {seed}: {e}"),
            }
        }
        println!("parity fluids: {} prepared sites", sites.len());
        std::fs::write(&sites_file, Value::Array(sites).to_string())
            .map_err(|e| format!("{}: {e}", sites_file.display()))?;
        sites_arg = sites_file.to_string_lossy().into_owned();
        pass.extend(["--fluids", sites_arg.as_str()]);
    }
    crate::parity::driver_to(root, "parity-fluids", &pass, None)?;
    if adopt > 0 {
        adopt_equal(root, &out, adopt)?;
    }
    Ok(())
}

/// The sites of world `seed`, prepared by Vanilla (cached).
fn prepare(cache: &Path, minecraft: &str, work_dir: &Path, seed: i64) -> Result<Vec<Value>> {
    let dir = cache.join(format!("{minecraft}-{seed}-v{PREPARATION}"));
    let marker = dir.join("sites.json");
    if let Ok(text) = std::fs::read_to_string(&marker) {
        let v: Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", marker.display()))?;
        return Ok(v.as_array().cloned().unwrap_or_default());
    }
    remove_dir(&dir)?;
    println!("parity fluids: preparing world {seed} with Vanilla {minecraft}");
    let run_dir = dir.join("run");
    std::fs::create_dir_all(&run_dir).map_err(|e| format!("{}: {e}", run_dir.display()))?;
    std::fs::write(run_dir.join("eula.txt"), "eula=true\n").map_err(|e| e.to_string())?;
    std::fs::write(
        run_dir.join("server.properties"),
        format!(
            "level-name=world\nlevel-seed={seed}\nonline-mode=false\nserver-ip=127.0.0.1\n\
             server-port={}\nenable-query=false\nenable-rcon=false\nenable-status=false\n\
             spawn-protection=0\nmax-tick-time=-1\nview-distance=2\nsimulation-distance=2\n\
             generate-structures=true\nsync-chunk-writes=true\n",
            free_port()?
        ),
    )
    .map_err(|e| e.to_string())?;
    let mut places: Vec<(String, [Option<i32>; 3])> =
        vec![("plain".to_owned(), [Some(0), None, Some(0)])];
    let log = dir.join("vanilla.log");
    vanilla_server(
        work_dir,
        &run_dir,
        false,
        &log,
        &mut |exchange: &mut Exchange<'_>| {
            exchange(Some("tick freeze"), &[], Duration::ZERO)?;
            for (kind, what) in LOCATE {
                let line = exchange(
                    Some(&format!("locate {what}")),
                    &["The nearest", "Could not find", "There is no", "Unknown"],
                    Duration::from_secs(300),
                )?;
                if let Some(at) = located(&line) {
                    places.push(((*kind).to_owned(), at));
                } else {
                    println!("parity fluids: world {seed}: no {what}");
                }
            }
            for (_, at) in &places {
                let (x, z) = (at[0].unwrap_or(0) >> 4, at[2].unwrap_or(0) >> 4);
                for c in forceload([x - 2, z - 2], [x + 2, z + 2]) {
                    exchange(
                        Some(&c),
                        &["force loaded", "No chunks"],
                        Duration::from_secs(60),
                    )?;
                }
            }
            // Until the outermost forced chunks are there.
            for (_, at) in &places {
                let (x, z) = (at[0].unwrap_or(0), at[2].unwrap_or(0));
                for (dx, dz) in [(-1, -1), (-1, 1), (1, -1), (1, 1)] {
                    let test = format!("execute if loaded {} 0 {}", x + dx * 128, z + dz * 128);
                    let mut tries = 0;
                    while !exchange(
                        Some(&test),
                        &["Test passed", "Test failed"],
                        Duration::from_secs(60),
                    )?
                    .contains("Test passed")
                    {
                        tries += 1;
                        if tries > 600 {
                            return Err(format!("`{test}` never passed; see {}", log.display()));
                        }
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
            Ok(())
        },
    )?;
    let world = run_dir.join("world");
    let dimension = world.join("dimensions/minecraft/overworld");
    let snapshot = if dimension.join("region").is_dir() {
        dimension
    } else {
        world
    };
    if !snapshot.join("region").is_dir() {
        return Err(format!("{}: no region folder", snapshot.display()));
    }
    std::fs::create_dir_all(snapshot.join("poi")).map_err(|e| e.to_string())?;
    for leftover in ["libraries", "versions", "logs"] {
        remove_dir(&run_dir.join(leftover))?;
    }
    let snapshot: PathBuf = std::fs::canonicalize(&snapshot).map_err(|e| e.to_string())?;
    let snapshot = snapshot.to_string_lossy();
    let mut sites: Vec<Value> = places
        .iter()
        .enumerate()
        .map(|(i, (kind, at))| {
            json!({"name": format!("w{seed}_{kind}_{i}"), "kind": kind, "seed": seed,
                   "snapshot": snapshot, "center": at})
        })
        .collect();
    // Far from everything Vanilla generated: both servers generate it during the run.
    sites.push(
        json!({"name": format!("w{seed}_fresh"), "kind": "fresh", "seed": seed,
                      "snapshot": snapshot, "center": [4000, null, -4000]}),
    );
    std::fs::write(&marker, Value::Array(sites.clone()).to_string())
        .map_err(|e| format!("{}: {e}", marker.display()))?;
    Ok(sites)
}

/// The `[x, y, z]` of a `/locate` answer (`~` for y: `None`).
fn located(line: &str) -> Option<[Option<i32>; 3]> {
    let (_, rest) = line.split_once("is at [")?;
    let (inner, _) = rest.split_once(']')?;
    let v: Vec<Option<i32>> = inner.split(',').map(|c| c.trim().parse().ok()).collect();
    match v[..] {
        [Some(x), y, Some(z)] => Some([Some(x), y, Some(z)]),
        _ => None,
    }
}

/// The first `count` synthetic scenarios that equal Vanilla in every profile become fast
/// parity scenarios (`scenarios/fluid_fuzz_<seed>.json`) with their goldens: the fluid fuzzer's
/// tier for every push.
fn adopt_equal(root: &Path, out: &Path, count: usize) -> Result<()> {
    let equal = std::fs::read_to_string(out.join("equal.txt")).unwrap_or_default();
    let scenarios = root.join("crates/vanillite-test/scenarios");
    let mut names = Vec::new();
    for name in equal.lines().filter(|l| l.starts_with("fluid_")) {
        if names.len() >= count {
            break;
        }
        let file = out.join("work").join(format!("{name}.json"));
        let text =
            std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let mut json: Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        if json["world"].get("snapshot").is_some() {
            continue;
        }
        json["tier"] = json!("fast");
        let adopted = format!("fluid_fuzz_{}", name.trim_start_matches("fluid_"));
        let path = scenarios.join(format!("{adopted}.json"));
        let text = serde_json::to_string_pretty(&json).map_err(|e| e.to_string())? + "\n";
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        names.push(adopted);
    }
    if names.is_empty() {
        return Err("no synthetic fluid scenario equals Vanilla to adopt".to_owned());
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    golden::regen(root, &refs)?;
    println!("parity fluids: adopted {}", names.join(", "));
    Ok(())
}
