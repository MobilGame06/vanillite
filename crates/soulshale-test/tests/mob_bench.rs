//! Microbenchmark of many mobs (#422): mixed mobs on a flat world at night, ticked by the
//! scenario server (`vanilla` profile, compute jobs inline). Prints the tick times. Run with
//! `cargo test --release -p soulshale-test --test mob_bench -- --ignored --nocapture`;
//! `MOBS=zombie,cow` picks the kinds (default: zombie, villager, cow, sheep, bat, cod),
//! `COUNT` the number of mobs (default 1000) and `TICKS` the ticks (default 100). Under
//! callgrind (`--toggle-collect='*mob_bench_step*'`) the cost per tick is the difference of a `TICKS=N` and a `TICKS=2N` run.

use soulshale_base::BlockPos;
use soulshale_test::scenario::Scenario;
use soulshale_test::world::{Execution, parse_state};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn env<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[test]
#[ignore = "benchmark"]
fn mob_scale_bench() {
    let kinds: Vec<String> = std::env::var("MOBS")
        .unwrap_or_else(|_| "zombie,villager,cow,sheep,bat,cod".to_owned())
        .split(',')
        .map(|k| format!("minecraft:{k}"))
        .collect();
    let count: usize = env("COUNT", 1000);
    let ticks: u32 = env("TICKS", 100);
    // A square of mobs 3 blocks apart; fish swim in a pool under their part of the square.
    let side = (count as f64).sqrt().ceil() as usize;
    let size = i32::try_from(side * 3).unwrap();
    let mut entities = Vec::new();
    for i in 0..count {
        let kind = &kinds[i % kinds.len()];
        let (x, z) = ((i % side) * 3, (i / side) * 3);
        let y = if kind.ends_with(":cod") { -62.0 } else { -60.0 };
        entities.push(serde_json::json!({
            "name": format!("m{i}"),
            "type": kind,
            "pos": [x as f64 + 1.5, y, z as f64 + 1.5],
            "seed": i,
            "finalize": false,
        }));
    }
    let text = serde_json::json!({
        "description": "mob scale bench",
        "time": 18000,
        "difficulty": "normal",
        // The real server's tick (`WorldMobs`), not the headless game level.
        "dimensions": true,
        "region": [[0, -64, 0], [size, -50, size]],
        "ticks": ticks,
        "entities": entities,
    });
    let scenario = Scenario::parse("mob_scale_bench", &text.to_string()).unwrap();
    let mut world = soulshale_test::server_world::factory(&scenario.world, Execution::Serial);
    let water = parse_state("minecraft:water").unwrap();
    for i in 0..count {
        if kinds[i % kinds.len()].ends_with(":cod") {
            let (x, z) = (
                i32::try_from((i % side) * 3).unwrap(),
                i32::try_from((i / side) * 3).unwrap(),
            );
            for dx in 0..3 {
                for dz in 0..3 {
                    for y in -63..=-61 {
                        world.set_block_raw(BlockPos::new(x + dx, y, z + dz), water);
                    }
                }
            }
        }
    }
    world.settle_light();
    world.add_entities(&scenario.entities, 0).unwrap();
    world.settle_light();
    let mut times = Vec::new();
    for _ in 0..ticks {
        let started = std::time::Instant::now();
        mob_bench_step(world.as_mut());
        times.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    let mut obs = Vec::new();
    world.entities(
        BlockPos::new(-64, -64, -64),
        BlockPos::new(size + 64, 0, size + 64),
        &mut obs,
    );
    // The observed state, so that runs of two builds can be compared.
    let state = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        format!("{obs:?}").hash(&mut h);
        h.finish()
    };
    let total: f64 = times.iter().sum();
    times.sort_by(f64::total_cmp);
    let p = |q: f64| times[((times.len() - 1) as f64 * q) as usize];
    println!(
        "mob scale: {count} mobs of {kinds:?}, {} alive (state {state:016x}), {ticks} ticks, \
         total {total:.1} ms, p50 {:.2} ms, p99 {:.2} ms",
        obs.len(),
        p(0.5),
        p(0.99)
    );
}

/// One tick; its own function so callgrind can collect only the ticks.
#[inline(never)]
fn mob_bench_step(world: &mut dyn soulshale_test::world::ScenarioWorld) {
    world.step();
}
