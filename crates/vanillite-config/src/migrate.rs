//! First start in a Bukkit, Spigot or Paper server folder (#364).
//!
//! When `vanillite.toml` is missing and the folder holds `bukkit.yml`, `spigot.yml` or Paper's
//! `config/paper-*.yml`, the `vanillite.toml` written on the first start carries what that
//! server was configured to do: the profile `paper` (or `spigot`), every setting of
//! `bukkit.yml`, `spigot.yml`, `config/paper-global.yml`, `config/paper-world-defaults.yml`
//! and the per-world files (`world-settings.<world>` of `spigot.yml`, `paper-world.yml`) that
//! has a Vanillite equivalent and differs from the profile, each with a comment naming its
//! source, the plugin generators of `bukkit.yml` and the extra worlds (Multiverse's
//! `worlds.yml`, world folders next to the default world, the worlds Paper 26 keeps in
//! `<level>/dimensions/minecraft/<name>/`). Settings without an equivalent are listed once in
//! the log. The original files are only read.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::{
    EnvOverrides, ExtraWorld, Profile, RuleSet, ServerProperties, ServerRules, WorldRules,
};

/// `bukkit.yml`.
const BUKKIT_YML: &str = "bukkit.yml";
/// `spigot.yml`.
const SPIGOT_YML: &str = "spigot.yml";
/// Paper's server-wide configuration.
const PAPER_GLOBAL: &str = "config/paper-global.yml";
/// Paper's defaults of every world.
const PAPER_WORLD_DEFAULTS: &str = "config/paper-world-defaults.yml";
/// Paper's per-world file, in a world's (Paper 26: a dimension's) folder.
const PAPER_WORLD: &str = "paper-world.yml";
/// Multiverse-Core's worlds.
const MULTIVERSE_WORLDS: &str = "plugins/Multiverse-Core/worlds.yml";
/// Where the original `server.properties` is kept before Vanillite writes it back.
pub const BACKUP_DIR: &str = "vanillite-migration";

/// Whether `dir` is the folder of a Bukkit, Spigot or Paper server.
pub fn is_bukkit_folder(dir: &Path) -> bool {
    [
        BUKKIT_YML,
        SPIGOT_YML,
        PAPER_GLOBAL,
        PAPER_WORLD_DEFAULTS,
        "paper.yml",
    ]
    .iter()
    .any(|f| dir.join(f).is_file())
}

/// The result of a migration.
#[derive(Clone, Debug)]
pub struct Migration {
    /// The `vanillite.toml` to write.
    pub toml: String,
    /// What the log of the first start says about it, one line each.
    pub log: Vec<String>,
}

/// The `vanillite.toml` of the Bukkit, Spigot or Paper server in `dir`; `None` if `dir` is no
/// such folder.
pub fn migrate(dir: &Path, properties: &ServerProperties) -> Option<Migration> {
    if !is_bukkit_folder(dir) {
        return None;
    }
    let read = |name: &str| {
        let text = fs::read_to_string(dir.join(name)).ok()?;
        Some(Yaml::parse(&text))
    };
    let paper = dir.join(PAPER_GLOBAL).is_file()
        || dir.join(PAPER_WORLD_DEFAULTS).is_file()
        || dir.join("paper.yml").is_file();
    let profile = if paper {
        Profile::Paper
    } else {
        Profile::Spigot
    };
    let level = properties.level_name.as_str();
    let mut m = Migrator::new(profile);
    let bukkit = read(BUKKIT_YML);
    let spigot = read(SPIGOT_YML);
    let paper_global = read(PAPER_GLOBAL);
    let paper_defaults = read(PAPER_WORLD_DEFAULTS);

    // Server-wide and the defaults of every world, lowest first: bukkit.yml, spigot.yml, Paper.
    if let Some(yml) = &bukkit {
        m.apply_all(Scope::Global, BUKKIT_YML, "", yml, BUKKIT);
    }
    let spigot_default = spigot
        .as_ref()
        .and_then(|s| s.at(&["world-settings", "default"]));
    if let Some(yml) = spigot_default {
        m.apply_all(
            Scope::Global,
            SPIGOT_YML,
            "world-settings.default.",
            yml,
            SPIGOT_WORLD,
        );
    }
    if let Some(yml) = &paper_global {
        m.apply_all(Scope::Global, PAPER_GLOBAL, "", yml, PAPER_GLOBAL_MAP);
        m.velocity(yml);
    }
    if let Some(yml) = &paper_defaults {
        m.apply_all(
            Scope::Global,
            PAPER_WORLD_DEFAULTS,
            "",
            yml,
            PAPER_WORLD_MAP,
        );
        m.anti_xray(Scope::Global, PAPER_WORLD_DEFAULTS, yml, None);
    }

    // The worlds: the default world's dimensions under Bukkit's names, then the extra worlds.
    let mut worlds: Vec<(String, String)> = [
        ("minecraft:overworld", level.to_owned()),
        ("minecraft:the_nether", format!("{level}_nether")),
        ("minecraft:the_end", format!("{level}_the_end")),
    ]
    .into_iter()
    .map(|(d, n)| (d.to_owned(), n))
    .collect();
    let extra = find_worlds(dir, level, bukkit.as_ref(), &mut m.log);
    worlds.extend(extra.iter().map(|w| {
        (
            format!("minecraft:{}", w.world.name.to_ascii_lowercase()),
            w.world.name.clone(),
        )
    }));
    for (dimension, name) in &worlds {
        let scope = Scope::World(dimension.clone());
        if let Some(yml) = spigot
            .as_ref()
            .and_then(|s| s.at(&["world-settings", name.as_str()]))
        {
            let prefix = format!("world-settings.{name}.");
            m.apply_all(scope.clone(), SPIGOT_YML, &prefix, yml, SPIGOT_WORLD);
        }
        let path = dimension.strip_prefix("minecraft:").unwrap_or(dimension);
        let files = [
            format!("{level}/dimensions/minecraft/{path}/{PAPER_WORLD}"),
            format!("{name}/{PAPER_WORLD}"),
        ];
        if let Some(file) = files.iter().find(|f| dir.join(f).is_file())
            && let Some(yml) = read(file)
        {
            m.apply_all(scope.clone(), file, "", &yml, PAPER_WORLD_MAP);
            m.anti_xray(scope.clone(), file, &yml, paper_defaults.as_ref());
            m.unused(file, &yml);
        }
        let generator = bukkit
            .as_ref()
            .and_then(|b| b.at(&["worlds", name.as_str(), "generator"]))
            .and_then(Yaml::text);
        if let Some(generator) = generator
            && !generator.is_empty()
        {
            m.mark(BUKKIT_YML, &format!("worlds.{name}.generator"));
            if dimension.starts_with("minecraft:")
                && worlds[..3].iter().any(|(d, _)| d == dimension)
            {
                let value = toml::Value::String(format!("bukkit:{generator}"));
                let source = format!("{BUKKIT_YML} worlds.{name}.generator: {generator}");
                m.set(&scope, &["generation.generator"], &value, &source);
            }
        }
    }
    for (file, yml) in [
        (BUKKIT_YML, &bukkit),
        (SPIGOT_YML, &spigot),
        (PAPER_GLOBAL, &paper_global),
        (PAPER_WORLD_DEFAULTS, &paper_defaults),
    ] {
        if let Some(yml) = yml {
            m.unused(file, yml);
        }
    }

    let layout = spigot_layout(dir, level);
    if layout {
        let value = toml::Value::String("spigot".to_owned());
        let source = format!("the world folders {level}_nether/ and {level}_the_end/");
        m.set(&Scope::Global, &["storage.layout"], &value, &source);
    }

    let kind = if paper { "Paper" } else { "Spigot" };
    let mut text = crate::vanillite_toml(profile, &m.global_overrides(), &intro(kind));
    m.render_worlds(&mut text, &extra);
    // A migration never stops the server: an unloadable result falls back to the default.
    let check = text
        .parse::<toml::Table>()
        .map_err(|e| e.to_string())
        .and_then(|t| {
            crate::Config::from_parts(properties.clone(), t, &EnvOverrides::default()).map(|_| ())
        });
    if let Err(e) = check {
        let mut log = m.log;
        log.push(format!(
            "The migrated vanillite.toml is invalid ({e}); writing the default one instead"
        ));
        return Some(Migration {
            toml: crate::default_vanillite_toml(),
            log,
        });
    }

    let mut log = vec![format!(
        "First start in a {kind} server folder: writing vanillite.toml with profile \"{profile}\" \
         and the settings of {}; the original files are not changed",
        m.files_read().join(", ")
    )];
    let migrated: Vec<String> = m
        .global
        .iter()
        .map(|(k, e)| format!("{k} = {}", e.value))
        .chain(m.worlds.iter().flat_map(|(d, entries)| {
            entries
                .iter()
                .map(move |(k, e)| format!("worlds.\"{d}\".{k} = {}", e.value))
        }))
        .collect();
    if migrated.is_empty() {
        log.push(format!(
            "Every setting with a Vanillite equivalent matches the profile \"{profile}\""
        ));
    } else {
        log.push(format!(
            "Migrated {} setting(s) that differ from the profile \"{profile}\" (see the comments \
             in vanillite.toml): {}",
            migrated.len(),
            migrated.join(", ")
        ));
    }
    log.append(&mut m.log);
    for (file, keys) in &m.unmapped {
        if !keys.is_empty() {
            log.push(format!(
                "{file}: {} setting(s) have no Vanillite equivalent and are not used: {}",
                keys.len(),
                keys.iter().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
    }
    log.extend(m.problems);
    if layout {
        log.push(format!(
            "The Nether and the End are in {level}_nether/ and {level}_the_end/ (Spigot's \
             layout): storage.layout = \"spigot\" keeps them where they are"
        ));
    }
    let jars = plugin_jars(dir);
    if !jars.is_empty() {
        log.push(format!(
            "plugins/: {} Paper/Spigot plugin(s) ({}) run on the Bukkit layer \
             (plugins.bukkit.auto-setup installs it into plugins/bukkit/ if it is missing)",
            jars.len(),
            jars.join(", ")
        ));
    }
    Some(Migration { toml: text, log })
}

/// The comment at the top of a migrated `vanillite.toml`.
fn intro(kind: &str) -> String {
    format!(
        "#\n\
         # Written on the first start in a {kind} server folder: the profile and the keys set\n\
         # below come from bukkit.yml, spigot.yml and Paper's config/ files (each with its\n\
         # source); they are only read, never changed. Settings without a Vanillite equivalent\n\
         # are listed in the log of the first start.\n"
    )
}

/// Whether the default world keeps its Nether or End in Spigot's own world folders.
fn spigot_layout(dir: &Path, level: &str) -> bool {
    let has = |p: &Path| fs::read_dir(p).is_ok_and(|mut d| d.next().is_some());
    let vanilla = ["the_nether", "the_end"]
        .iter()
        .any(|d| has(&dir.join(level).join("dimensions/minecraft").join(d)));
    let spigot = [("_nether", "the_nether"), ("_the_end", "the_end")]
        .iter()
        .any(|(suffix, d)| {
            has(&dir
                .join(format!("{level}{suffix}"))
                .join("dimensions/minecraft")
                .join(d))
        });
    spigot && !vanilla
}

/// The jar files of `plugins/`, by name.
fn plugin_jars(dir: &Path) -> Vec<String> {
    let mut jars: Vec<String> = fs::read_dir(dir.join("plugins"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.to_ascii_lowercase().ends_with(".jar"))
        .collect();
    jars.sort();
    jars
}

/// An extra world found in the server folder.
#[derive(Clone, Debug)]
struct FoundWorld {
    world: ExtraWorld,
    /// Where it was found.
    source: String,
}

/// The extra worlds of the server: Multiverse's (if it is installed, the worlds it loads),
/// else every world folder next to the default world and every world Paper 26 keeps in the
/// default world's `dimensions/minecraft/`, with the generators of `bukkit.yml`.
fn find_worlds(
    dir: &Path,
    level: &str,
    bukkit: Option<&Yaml>,
    log: &mut Vec<String>,
) -> Vec<FoundWorld> {
    let default_names = [
        level.to_owned(),
        format!("{level}_nether"),
        format!("{level}_the_end"),
    ];
    let is_default = |name: &str| default_names.iter().any(|n| n.eq_ignore_ascii_case(name));
    let dimensions = dir.join(level).join("dimensions/minecraft");
    // (name, where it is, the environment its folders show)
    let mut on_disk: Vec<(String, String, Option<&'static str>)> = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if is_default(&name) || !path.join("level.dat").is_file() {
            continue;
        }
        let env = if path.join("dimensions/minecraft/the_nether").is_dir()
            || path.join("DIM-1").is_dir()
        {
            Some("nether")
        } else if path.join("dimensions/minecraft/the_end").is_dir() || path.join("DIM1").is_dir() {
            Some("the_end")
        } else {
            Some("normal")
        };
        on_disk.push((name.clone(), format!("{name}/"), env));
    }
    let packs_dir = dir.join(level).join("datapacks");
    let zipped_packs = fs::read_dir(&packs_dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.path().is_file());
    for entry in fs::read_dir(&dimensions).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if ["overworld", "the_nether", "the_end"].contains(&name.as_str())
            || !path.join("data/minecraft/world_gen_settings.dat").is_file()
            || on_disk
                .iter()
                .any(|(n, _, _)| n.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        let pack_dimension = fs::read_dir(&packs_dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|p| {
                p.path()
                    .join("data/minecraft/dimension")
                    .join(format!("{name}.json"))
                    .is_file()
            });
        if pack_dimension {
            continue;
        }
        let place = format!("{level}/dimensions/minecraft/{name}/");
        if zipped_packs {
            // A zipped data pack may declare it: only Multiverse or bukkit.yml can tell.
            on_disk.push((name, place, None));
        } else {
            on_disk.push((name, place, Some("unknown")));
        }
    }

    let multiverse = fs::read_to_string(dir.join(MULTIVERSE_WORLDS))
        .ok()
        .map(|t| Yaml::parse(&t));
    let mut found: Vec<FoundWorld> = Vec::new();
    fn push(found: &mut Vec<FoundWorld>, log: &mut Vec<String>, world: ExtraWorld, source: String) {
        if !crate::valid_world_name(&world.name) {
            log.push(format!(
                "World {:?} ({source}) is not registered: Vanillite's world names are letters, \
                 digits, _, - and .",
                world.name
            ));
        } else if !found
            .iter()
            .any(|f| f.world.name.eq_ignore_ascii_case(&world.name))
        {
            found.push(FoundWorld { world, source });
        }
    }
    let bukkit_generator = |name: &str| {
        bukkit
            .and_then(|b| b.at(&["worlds", name, "generator"]))
            .and_then(Yaml::text)
            .filter(|g| !g.is_empty())
            .map(|g| format!("bukkit:{g}"))
    };
    if let Some(mv) = &multiverse {
        for (name, entry) in multiverse_worlds(mv) {
            if is_default(&name) {
                continue;
            }
            let Some((_, place, _)) = on_disk
                .iter()
                .find(|(n, _, _)| n.eq_ignore_ascii_case(&name))
            else {
                log.push(format!(
                    "Multiverse world {name} is not on disk: not registered (Multiverse can \
                     create it again)"
                ));
                continue;
            };
            if !entry.auto_load {
                log.push(format!(
                    "Multiverse world {name} is not loaded at startup (auto-load: false): add \
                     [extra-worlds.\"{name}\"] to vanillite.toml to load it"
                ));
                continue;
            }
            let mut world = ExtraWorld::new(&name);
            world.environment = entry.environment;
            if let Some(generator) = entry.generator.or_else(|| bukkit_generator(&name)) {
                world.generator = generator;
            }
            push(
                &mut found,
                log,
                world,
                format!("{place}, Multiverse-Core worlds.yml"),
            );
        }
        for (name, place, _) in &on_disk {
            if !found
                .iter()
                .any(|f| f.world.name.eq_ignore_ascii_case(name))
            {
                log.push(format!(
                    "World {place} is not one of Multiverse's: not registered (add \
                     [extra-worlds.\"{name}\"] to vanillite.toml to load it)"
                ));
            }
        }
    } else {
        for (name, place, env) in &on_disk {
            let in_yml = bukkit.is_some_and(|b| b.at(&["worlds", name.as_str()]).is_some());
            let env = match env {
                Some(env) => *env,
                None if in_yml => "unknown",
                None => {
                    log.push(format!(
                        "{place} may be a dimension of a zipped data pack or a world: not \
                         registered (add [extra-worlds.\"{name}\"] to vanillite.toml if it is a \
                         world)"
                    ));
                    continue;
                }
            };
            let mut world = ExtraWorld::new(name);
            if env == "unknown" {
                log.push(format!(
                    "World {place}: Paper does not record its environment; registered as \
                     \"normal\" (set environment in [extra-worlds.\"{name}\"] for a Nether or \
                     End world)"
                ));
            } else {
                world.environment = env.to_owned();
            }
            if let Some(generator) = bukkit_generator(name) {
                world.generator = generator;
            }
            push(&mut found, log, world, place.clone());
        }
    }
    for f in &found {
        log.push(format!(
            "Extra world {} ({}, generator {}) from {}: registered as [extra-worlds.\"{}\"]",
            f.world.name, f.world.environment, f.world.generator, f.source, f.world.name
        ));
    }
    found
}

/// A world of Multiverse's `worlds.yml`.
struct MultiverseWorld {
    environment: String,
    generator: Option<String>,
    auto_load: bool,
}

/// The worlds of Multiverse-Core's `worlds.yml`: version 5 (world keys at the top, Bukkit's
/// name in `read-only.legacy-world-name`) and version 4 (`worlds.<name>`).
fn multiverse_worlds(mv: &Yaml) -> Vec<(String, MultiverseWorld)> {
    let environment = |e: Option<&str>| match e.map(str::to_ascii_lowercase).as_deref() {
        Some("nether") => "nether".to_owned(),
        Some("the_end") => "the_end".to_owned(),
        _ => "normal".to_owned(),
    };
    let generator = |entry: &Yaml| {
        entry
            .at(&["generator"])
            .and_then(Yaml::text)
            .filter(|g| !g.is_empty() && *g != "null")
            .map(|g| format!("bukkit:{g}"))
    };
    let auto_load = |entry: &Yaml| {
        entry
            .at(&["auto-load"])
            .or_else(|| entry.at(&["autoLoad"]))
            .and_then(Yaml::bool)
            .unwrap_or(true)
    };
    let mut out = Vec::new();
    if let Some(Yaml::Map(worlds)) = mv.at(&["worlds"]) {
        for (name, entry) in worlds {
            out.push((
                name.clone(),
                MultiverseWorld {
                    environment: environment(entry.at(&["environment"]).and_then(Yaml::text)),
                    generator: generator(entry),
                    auto_load: auto_load(entry),
                },
            ));
        }
        return out;
    }
    let Yaml::Map(entries) = mv else {
        return out;
    };
    for (key, entry) in entries {
        let Some(read_only) = entry.at(&["read-only"]) else {
            continue;
        };
        let name = read_only
            .at(&["legacy-world-name"])
            .and_then(Yaml::text)
            .filter(|n| !n.is_empty())
            .map_or_else(
                || {
                    key.split_once(':')
                        .map_or(key.as_str(), |(_, p)| p)
                        .to_owned()
                },
                str::to_owned,
            );
        out.push((
            name,
            MultiverseWorld {
                environment: environment(read_only.at(&["environment"]).and_then(Yaml::text)),
                generator: generator(entry),
                auto_load: auto_load(entry),
            },
        ));
    }
    out
}

/// Where a migrated value goes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Scope {
    /// The top level: server rules and the defaults of every world.
    Global,
    /// `[worlds."<dimension>"]`.
    World(String),
}

/// A migrated value.
#[derive(Clone, Debug)]
struct Entry {
    value: toml::Value,
    source: String,
}

/// How a YAML value becomes a rule value.
#[derive(Clone, Copy, Debug)]
enum Conv {
    /// A number, boolean or text as it is; `default` keeps the value below.
    Value,
    /// A boolean, inverted.
    Not,
    /// `default` or a negative number is `"vanilla"`.
    OrVanilla,
    /// A negative number or this one (Vanilla's) is `"vanilla"`.
    OrVanillaAt(i64),
    /// A negative number keeps the value below (Paper's "use bukkit.yml"); this one
    /// (Vanilla's) is `"vanilla"`.
    PositiveOrVanillaAt(i64),
    /// A negative number or `default` keeps the value below.
    Positive,
    /// A merge radius: below Vanilla's 0.5 (Spigot's -1: off) is 0.5.
    Radius,
    /// Milliseconds as seconds; 0 or less is `"disabled"`.
    Seconds,
    /// A duration (`10s`, `5m`, `20t`) in ticks.
    Ticks,
    /// `disabled` or a number.
    DisabledOr,
    /// Paper's `redstone-implementation`.
    Redstone,
    /// A list of block ids.
    Blocks,
}

/// A setting with a Vanillite equivalent: its YAML path (below the section) and the rules it
/// sets.
struct Mapping {
    path: &'static str,
    keys: &'static [&'static str],
    conv: Conv,
}

const fn map(path: &'static str, keys: &'static [&'static str], conv: Conv) -> Mapping {
    Mapping { path, keys, conv }
}

/// `bukkit.yml`.
const BUKKIT: &[Mapping] = &[
    map(
        "spawn-limits.monsters",
        &["performance.spawning.monster-cap"],
        Conv::OrVanillaAt(70),
    ),
    map(
        "spawn-limits.animals",
        &["performance.spawning.creature-cap"],
        Conv::OrVanillaAt(10),
    ),
    map(
        "spawn-limits.water-animals",
        &["performance.spawning.water-creature-cap"],
        Conv::OrVanillaAt(5),
    ),
    map(
        "spawn-limits.water-ambient",
        &["performance.spawning.water-ambient-cap"],
        Conv::OrVanillaAt(20),
    ),
    map(
        "spawn-limits.water-underground-creature",
        &["performance.spawning.underground-water-creature-cap"],
        Conv::OrVanillaAt(5),
    ),
    map(
        "spawn-limits.axolotls",
        &["performance.spawning.axolotls-cap"],
        Conv::OrVanillaAt(5),
    ),
    map(
        "spawn-limits.ambient",
        &["performance.spawning.ambient-cap"],
        Conv::OrVanillaAt(15),
    ),
    map(
        "ticks-per.animal-spawns",
        &["performance.spawning.creature-interval"],
        Conv::Positive,
    ),
    map(
        "ticks-per.monster-spawns",
        &["performance.spawning.monster-interval"],
        Conv::Positive,
    ),
    map(
        "ticks-per.water-spawns",
        &["performance.spawning.water-creature-interval"],
        Conv::Positive,
    ),
    map(
        "ticks-per.water-ambient-spawns",
        &["performance.spawning.water-ambient-interval"],
        Conv::Positive,
    ),
    map(
        "ticks-per.water-underground-creature-spawns",
        &["performance.spawning.underground-water-creature-interval"],
        Conv::Positive,
    ),
    map(
        "ticks-per.axolotl-spawns",
        &["performance.spawning.axolotls-interval"],
        Conv::Positive,
    ),
    map(
        "ticks-per.ambient-spawns",
        &["performance.spawning.ambient-interval"],
        Conv::Positive,
    ),
    map(
        "ticks-per.autosave",
        &["performance.autosave.interval"],
        Conv::OrVanillaAt(6000),
    ),
];

/// `world-settings.<world>` of `spigot.yml`.
const SPIGOT_WORLD: &[Mapping] = &[
    map(
        "view-distance",
        &["performance.distances.view-distance"],
        Conv::OrVanilla,
    ),
    map(
        "simulation-distance",
        &["performance.distances.simulation-distance"],
        Conv::OrVanilla,
    ),
    map(
        "merge-radius.item",
        &["performance.items.merge-radius"],
        Conv::Radius,
    ),
    map(
        "merge-radius.exp",
        &["performance.items.xp-merge-radius"],
        Conv::Radius,
    ),
    map(
        "item-despawn-rate",
        &["performance.items.despawn-ticks"],
        Conv::Value,
    ),
    map(
        "arrow-despawn-rate",
        &["performance.items.arrow-despawn-ticks"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.animals",
        &["performance.activation-range.animals"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.monsters",
        &["performance.activation-range.monsters"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.raiders",
        &["performance.activation-range.raiders"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.misc",
        &["performance.activation-range.misc"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.water",
        &["performance.activation-range.water"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.villagers",
        &["performance.activation-range.villagers"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.flying-monsters",
        &["performance.activation-range.flying"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.villagers-work-immunity-after",
        &["performance.activation-range.villagers-work-immunity-after"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.villagers-work-immunity-for",
        &["performance.activation-range.villagers-work-immunity-for"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.villagers-active-for-panic",
        &["performance.activation-range.villagers-active-for-panic"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.animals-max-per-tick",
        &["performance.activation-range.wake-up-inactive.animals-max-per-tick"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.animals-every",
        &["performance.activation-range.wake-up-inactive.animals-every"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.animals-for",
        &["performance.activation-range.wake-up-inactive.animals-for"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.monsters-max-per-tick",
        &["performance.activation-range.wake-up-inactive.monsters-max-per-tick"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.monsters-every",
        &["performance.activation-range.wake-up-inactive.monsters-every"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.monsters-for",
        &["performance.activation-range.wake-up-inactive.monsters-for"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.villagers-max-per-tick",
        &["performance.activation-range.wake-up-inactive.villagers-max-per-tick"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.villagers-every",
        &["performance.activation-range.wake-up-inactive.villagers-every"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.villagers-for",
        &["performance.activation-range.wake-up-inactive.villagers-for"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.flying-monsters-max-per-tick",
        &["performance.activation-range.wake-up-inactive.flying-max-per-tick"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.flying-monsters-every",
        &["performance.activation-range.wake-up-inactive.flying-every"],
        Conv::Value,
    ),
    map(
        "entity-activation-range.wake-up-inactive.flying-monsters-for",
        &["performance.activation-range.wake-up-inactive.flying-for"],
        Conv::Value,
    ),
    map(
        "entity-tracking-range.players",
        &["performance.entity-tracking.player-range"],
        Conv::Value,
    ),
    map(
        "entity-tracking-range.animals",
        &["performance.entity-tracking.animal-range"],
        Conv::Value,
    ),
    map(
        "entity-tracking-range.monsters",
        &["performance.entity-tracking.monster-range"],
        Conv::Value,
    ),
    map(
        "entity-tracking-range.misc",
        &["performance.entity-tracking.misc-range"],
        Conv::Value,
    ),
    map(
        "ticks-per.hopper-transfer",
        &["performance.hoppers.transfer-cooldown"],
        Conv::Value,
    ),
    map(
        "ticks-per.hopper-check",
        &["performance.hoppers.check-cooldown"],
        Conv::Value,
    ),
    map(
        "max-tnt-per-tick",
        &["performance.explosions.max-tnt-per-tick"],
        Conv::Value,
    ),
    map(
        "max-entity-collisions",
        &["performance.collisions.max-entity-collisions"],
        Conv::Value,
    ),
];

/// `config/paper-global.yml`.
const PAPER_GLOBAL_MAP: &[Mapping] = &[
    map(
        "misc.max-joins-per-tick",
        &["security.max-joins-per-tick"],
        Conv::Value,
    ),
    map(
        "watchdog.early-warning-delay",
        &["watchdog.early-warning-after"],
        Conv::Seconds,
    ),
    map(
        "watchdog.early-warning-every",
        &["watchdog.warning-interval"],
        Conv::Seconds,
    ),
    map(
        "chunk-system.io-threads",
        &["storage.io-threads"],
        Conv::Positive,
    ),
    map(
        "chunk-system.worker-threads",
        &["performance.threads.compute"],
        Conv::Positive,
    ),
    map(
        "unsupported-settings.allow-headless-pistons",
        &["exploits.headless-pistons"],
        Conv::Value,
    ),
    map(
        "unsupported-settings.allow-permanent-block-break-exploits",
        &["exploits.break-unbreakable-blocks"],
        Conv::Value,
    ),
    map(
        "unsupported-settings.allow-piston-duplication",
        &[
            "exploits.tnt-duplication",
            "exploits.carpet-duplication",
            "exploits.rail-duplication",
        ],
        Conv::Value,
    ),
    map(
        "unsupported-settings.allow-unsafe-end-portal-teleportation",
        &["exploits.gravity-block-duplication"],
        Conv::Value,
    ),
];

/// `config/paper-world-defaults.yml` and a world's `paper-world.yml`.
const PAPER_WORLD_MAP: &[Mapping] = &[
    map(
        "chunks.auto-save-interval",
        &["performance.autosave.interval"],
        Conv::Positive,
    ),
    map(
        "chunks.delay-chunk-unloads-by",
        &["performance.chunks.unload-delay"],
        Conv::Ticks,
    ),
    map(
        "collisions.max-entity-collisions",
        &["performance.collisions.max-entity-collisions"],
        Conv::Value,
    ),
    map(
        "entities.behavior.inactive-mob-goal-selector-throttle-rate",
        &["performance.activation-range.inactive-mob-goal-selector-throttle"],
        Conv::DisabledOr,
    ),
    map(
        "entities.spawning.despawn-ranges.monster.hard",
        &["performance.spawning.hard-despawn-range"],
        Conv::OrVanilla,
    ),
    map(
        "entities.spawning.despawn-ranges.monster.soft",
        &["performance.spawning.soft-despawn-range"],
        Conv::OrVanilla,
    ),
    map(
        "entities.spawning.spawn-limits.monster",
        &["performance.spawning.monster-cap"],
        Conv::PositiveOrVanillaAt(70),
    ),
    map(
        "entities.spawning.spawn-limits.creature",
        &["performance.spawning.creature-cap"],
        Conv::PositiveOrVanillaAt(10),
    ),
    map(
        "entities.spawning.spawn-limits.ambient",
        &["performance.spawning.ambient-cap"],
        Conv::PositiveOrVanillaAt(15),
    ),
    map(
        "entities.spawning.spawn-limits.axolotls",
        &["performance.spawning.axolotls-cap"],
        Conv::PositiveOrVanillaAt(5),
    ),
    map(
        "entities.spawning.spawn-limits.underground_water_creature",
        &["performance.spawning.underground-water-creature-cap"],
        Conv::PositiveOrVanillaAt(5),
    ),
    map(
        "entities.spawning.spawn-limits.water_creature",
        &["performance.spawning.water-creature-cap"],
        Conv::PositiveOrVanillaAt(5),
    ),
    map(
        "entities.spawning.spawn-limits.water_ambient",
        &["performance.spawning.water-ambient-cap"],
        Conv::PositiveOrVanillaAt(20),
    ),
    map(
        "entities.spawning.ticks-per-spawn.monster",
        &["performance.spawning.monster-interval"],
        Conv::Positive,
    ),
    map(
        "entities.spawning.ticks-per-spawn.creature",
        &["performance.spawning.creature-interval"],
        Conv::Positive,
    ),
    map(
        "entities.spawning.ticks-per-spawn.ambient",
        &["performance.spawning.ambient-interval"],
        Conv::Positive,
    ),
    map(
        "entities.spawning.ticks-per-spawn.axolotls",
        &["performance.spawning.axolotls-interval"],
        Conv::Positive,
    ),
    map(
        "entities.spawning.ticks-per-spawn.underground_water_creature",
        &["performance.spawning.underground-water-creature-interval"],
        Conv::Positive,
    ),
    map(
        "entities.spawning.ticks-per-spawn.water_creature",
        &["performance.spawning.water-creature-interval"],
        Conv::Positive,
    ),
    map(
        "entities.spawning.ticks-per-spawn.water_ambient",
        &["performance.spawning.water-ambient-interval"],
        Conv::Positive,
    ),
    map(
        "environment.max-block-ticks",
        &["performance.simulation.max-block-ticks"],
        Conv::Value,
    ),
    map(
        "environment.max-fluid-ticks",
        &["performance.simulation.max-fluid-ticks"],
        Conv::Value,
    ),
    map(
        "misc.redstone-implementation",
        &["performance.redstone.implementation"],
        Conv::Redstone,
    ),
    map(
        "unsupported-settings.fix-invulnerable-end-crystal-exploit",
        &["exploits.invulnerable-end-crystals"],
        Conv::Not,
    ),
];

/// YAML paths that carry no setting.
const IGNORED: &[&str] = &["_version", "config-version", "verbose", "settings.debug"];

/// Collects the migrated values.
struct Migrator {
    base_server: ServerRules,
    base_world: WorldRules,
    server: ServerRules,
    defaults: WorldRules,
    global: BTreeMap<String, Entry>,
    worlds: BTreeMap<String, BTreeMap<String, Entry>>,
    /// YAML paths read, per file.
    used: BTreeMap<String, BTreeSet<String>>,
    /// YAML paths without an equivalent, per file.
    unmapped: BTreeMap<String, BTreeSet<String>>,
    /// Values that have an equivalent but could not be taken.
    problems: Vec<String>,
    log: Vec<String>,
}

impl Migrator {
    fn new(profile: Profile) -> Migrator {
        Migrator {
            base_server: ServerRules::for_profile(profile),
            base_world: WorldRules::for_profile(profile),
            server: ServerRules::for_profile(profile),
            defaults: WorldRules::for_profile(profile),
            global: BTreeMap::new(),
            worlds: BTreeMap::new(),
            used: BTreeMap::new(),
            unmapped: BTreeMap::new(),
            problems: Vec::new(),
            log: Vec::new(),
        }
    }

    fn files_read(&self) -> Vec<String> {
        self.used.keys().cloned().collect()
    }

    fn mark(&mut self, file: &str, path: &str) {
        self.used
            .entry(file.to_owned())
            .or_default()
            .insert(path.to_owned());
    }

    /// Applies every mapping of `table` to the section `yml` of `file` (`prefix`: its path in
    /// the file).
    fn apply_all(&mut self, scope: Scope, file: &str, prefix: &str, yml: &Yaml, table: &[Mapping]) {
        self.used.entry(file.to_owned()).or_default();
        for mapping in table {
            let Some(value) = yml.at(&mapping.path.split('.').collect::<Vec<_>>()) else {
                continue;
            };
            let full = format!("{prefix}{}", mapping.path);
            self.mark(file, &full);
            let raw = value.describe();
            match convert(value, mapping.conv) {
                Ok(None) => {}
                Ok(Some(converted)) => {
                    let source = format!("{file} {full}: {raw}");
                    self.set(&scope, mapping.keys, &converted, &source);
                }
                Err(e) => self
                    .problems
                    .push(format!("{file}: {full} = {raw} is not migrated: {e}")),
            }
        }
    }

    /// Sets `keys` to `value` in `scope`; a value equal to the one below (the profile's, for a
    /// world the migrated defaults) removes an earlier entry.
    fn set(&mut self, scope: &Scope, keys: &[&str], value: &toml::Value, source: &str) {
        for &key in keys {
            let server_rule = ServerRules::RULES.iter().any(|r| r.key == key);
            match scope {
                Scope::Global => {
                    let (result, now, base) = if server_rule {
                        let result = self.server.set(key, value);
                        (result, self.server.get(key), self.base_server.get(key))
                    } else {
                        let result = self.defaults.set(key, value);
                        (result, self.defaults.get(key), self.base_world.get(key))
                    };
                    match result {
                        Ok(true) if now == base => {
                            self.global.remove(key);
                        }
                        Ok(true) => {
                            let entry = Entry {
                                value: now.unwrap_or_else(|| value.clone()),
                                source: source.to_owned(),
                            };
                            self.global.insert(key.to_owned(), entry);
                        }
                        Ok(false) => {}
                        Err(e) => self
                            .problems
                            .push(format!("{source} is not migrated to {key}: {e}")),
                    }
                }
                Scope::World(dimension) => {
                    if server_rule {
                        let mut probe = self.server.clone();
                        if probe.set(key, value).is_ok() && probe.get(key) != self.server.get(key) {
                            self.problems.push(format!(
                                "{source} is not migrated: {key} is server-wide in Vanillite, \
                                 the server keeps {}",
                                self.server
                                    .get(key)
                                    .map_or_else(String::new, |v| v.to_string())
                            ));
                        }
                        continue;
                    }
                    let mut rules = self.defaults.clone();
                    for (k, e) in self.worlds.get(dimension).into_iter().flatten() {
                        let _ = rules.set(k, &e.value);
                    }
                    let below = self.defaults.get(key);
                    match rules.set(key, value) {
                        Ok(true) => {
                            let now = rules.get(key);
                            let section = self.worlds.entry(dimension.clone()).or_default();
                            if now == below {
                                section.remove(key);
                            } else {
                                section.insert(
                                    key.to_owned(),
                                    Entry {
                                        value: now.unwrap_or_else(|| value.clone()),
                                        source: source.to_owned(),
                                    },
                                );
                            }
                        }
                        Ok(false) => {}
                        Err(e) => self.problems.push(format!(
                            "{source} is not migrated to worlds.\"{dimension}\".{key}: {e}"
                        )),
                    }
                }
            }
        }
    }

    /// `proxies.velocity` of `paper-global.yml`: the secret of modern forwarding.
    fn velocity(&mut self, yml: &Yaml) {
        let enabled = yml.at(&["proxies", "velocity", "enabled"]);
        let secret = yml
            .at(&["proxies", "velocity", "secret"])
            .and_then(Yaml::text);
        if enabled.is_none() {
            return;
        }
        self.mark(PAPER_GLOBAL, "proxies.velocity.enabled");
        self.mark(PAPER_GLOBAL, "proxies.velocity.secret");
        if enabled.and_then(Yaml::bool) != Some(true) {
            return;
        }
        match secret {
            Some(secret) if !secret.is_empty() => {
                let value = toml::Value::String(secret.to_owned());
                let source = format!("{PAPER_GLOBAL} proxies.velocity.secret (forwarding enabled)");
                self.set(&Scope::Global, &["proxy.velocity-secret"], &value, &source);
            }
            _ => self.problems.push(format!(
                "{PAPER_GLOBAL}: proxies.velocity is enabled without a secret: not migrated"
            )),
        }
    }

    /// `anticheat.anti-xray` of a Paper world file; `defaults` is `paper-world-defaults.yml`
    /// below a world's own file.
    fn anti_xray(&mut self, scope: Scope, file: &str, yml: &Yaml, defaults: Option<&Yaml>) {
        let Some(section) = yml.at(&["anticheat", "anti-xray"]) else {
            return;
        };
        let below = defaults.and_then(|d| d.at(&["anticheat", "anti-xray"]));
        let enabled_below = below.and_then(|b| b.at(&["enabled"])).and_then(Yaml::bool);
        let enabled = section.at(&["enabled"]).and_then(Yaml::bool);
        let mode = section.at(&["engine-mode"]).and_then(Yaml::text);
        for key in ["enabled", "engine-mode"] {
            if section.at(&[key]).is_some() {
                self.mark(file, &format!("anticheat.anti-xray.{key}"));
            }
        }
        if enabled.is_some() || mode.is_some() {
            let on = enabled.or(enabled_below).unwrap_or(false);
            let value = match (on, mode) {
                (false, _) => Some("disabled"),
                (true, Some("2" | "3")) => Some("obfuscate"),
                (true, Some("1") | None) => Some("hide"),
                (true, Some(other)) => {
                    self.problems.push(format!(
                        "{file}: anticheat.anti-xray.engine-mode = {other} is not migrated: \
                         Vanillite has the modes 1 (hide) and 2 (obfuscate)"
                    ));
                    None
                }
            };
            if let Some(value) = value {
                let source = format!(
                    "{file} anticheat.anti-xray.enabled: {}, engine-mode: {}",
                    enabled.or(enabled_below).unwrap_or(false),
                    mode.unwrap_or("1")
                );
                let value = toml::Value::String(value.to_owned());
                self.set(
                    &scope,
                    &["anticheat.anti-xray.engine-mode"],
                    &value,
                    &source,
                );
            }
        }
        let on = enabled.or(enabled_below).unwrap_or(false);
        for (path, key, conv) in [
            (
                "hidden-blocks",
                "anticheat.anti-xray.hidden-blocks",
                Conv::Blocks,
            ),
            (
                "replacement-blocks",
                "anticheat.anti-xray.replacement-blocks",
                Conv::Blocks,
            ),
            (
                "max-block-height",
                "anticheat.anti-xray.max-block-height",
                Conv::Value,
            ),
            (
                "update-radius",
                "anticheat.anti-xray.update-radius",
                Conv::Value,
            ),
        ] {
            let full = format!("anticheat.anti-xray.{path}");
            let own = section.at(&[path]);
            if own.is_some() {
                self.mark(file, &full);
            }
            // The lists matter only while Anti-Xray is on; a world that turns it on where the
            // defaults have it off takes the defaults' lists, which were not migrated.
            let value = match own {
                _ if !on => continue,
                Some(value) => value,
                None if enabled_below != Some(true) => match below.and_then(|b| b.at(&[path])) {
                    Some(value) => value,
                    None => continue,
                },
                None => continue,
            };
            match convert(value, conv) {
                Ok(Some(converted)) => {
                    let source = format!("{file} {full}");
                    self.set(&scope, &[key], &converted, &source);
                }
                Ok(None) => {}
                Err(e) => self
                    .problems
                    .push(format!("{file}: {full} is not migrated: {e}")),
            }
        }
    }

    /// Records the settings of `yml` that were not read.
    fn unused(&mut self, file: &str, yml: &Yaml) {
        let mut leaves = Vec::new();
        yml.leaves("", &mut leaves);
        let used = self.used.get(file).cloned().unwrap_or_default();
        let entry = self.unmapped.entry(file.to_owned()).or_default();
        for leaf in leaves {
            let ignored = IGNORED
                .iter()
                .any(|i| leaf == *i || leaf.ends_with(&format!(".{i}")));
            // A section of spigot.yml for a world the server does not have stays unused.
            if !ignored && !used.contains(&leaf) {
                entry.insert(leaf);
            }
        }
    }

    /// The top-level overrides for [`crate::vanillite_toml`].
    fn global_overrides(&self) -> BTreeMap<String, (toml::Value, String)> {
        self.global
            .iter()
            .map(|(k, e)| (k.clone(), (e.value.clone(), e.source.clone())))
            .collect()
    }

    /// Appends the per-world sections and the extra worlds.
    fn render_worlds(&self, out: &mut String, extra: &[FoundWorld]) {
        for (dimension, entries) in &self.worlds {
            if entries.is_empty() {
                continue;
            }
            let _ = write!(out, "\n[worlds.{}]\n", toml_key(dimension));
            for (key, entry) in entries {
                let _ = writeln!(out, "# Migrated from {}.", entry.source);
                let _ = writeln!(out, "{key} = {}", entry.value);
            }
        }
        for found in extra {
            let world = &found.world;
            let _ = write!(out, "\n[extra-worlds.{}]\n", toml_key(&world.name));
            let _ = writeln!(out, "# Found in {}.", found.source);
            let _ = writeln!(
                out,
                "environment = {}",
                toml::Value::String(world.environment.clone())
            );
            let _ = writeln!(
                out,
                "generator = {}",
                toml::Value::String(world.generator.clone())
            );
        }
    }
}

/// A TOML key, quoted.
fn toml_key(key: &str) -> String {
    toml::Value::String(key.to_owned()).to_string()
}

/// Converts a YAML value; `Ok(None)` keeps the value below.
fn convert(value: &Yaml, conv: Conv) -> Result<Option<toml::Value>, String> {
    use toml::Value as T;
    let text = value.text();
    let number = |s: &str| -> Option<T> {
        s.parse::<i64>()
            .map(T::Integer)
            .ok()
            .or_else(|| s.parse::<f64>().ok().map(T::Float))
    };
    let as_f64 = |v: &T| match v {
        T::Integer(i) => *i as f64,
        T::Float(f) => *f,
        _ => 0.0,
    };
    let vanilla = || T::String("vanilla".to_owned());
    let expect_number = |s: &str| number(s).ok_or_else(|| format!("{s:?} is no number"));
    match conv {
        Conv::Blocks => {
            let Yaml::List(items) = value else {
                return Err("expected a list".to_owned());
            };
            Ok(Some(T::Array(
                items
                    .iter()
                    .map(|b| {
                        T::String(if b.contains(':') {
                            b.clone()
                        } else {
                            format!("minecraft:{b}")
                        })
                    })
                    .collect(),
            )))
        }
        _ => {
            let Some(s) = text else {
                return Err("expected a single value".to_owned());
            };
            let default = s.eq_ignore_ascii_case("default");
            match conv {
                Conv::Value if default => Ok(None),
                Conv::Value => Ok(Some(match s {
                    "true" => T::Boolean(true),
                    "false" => T::Boolean(false),
                    _ => number(s).unwrap_or_else(|| T::String(s.to_owned())),
                })),
                Conv::Not => match s {
                    "true" => Ok(Some(T::Boolean(false))),
                    "false" => Ok(Some(T::Boolean(true))),
                    _ => Err(format!("{s:?} is no boolean")),
                },
                Conv::OrVanilla if default => Ok(Some(vanilla())),
                Conv::OrVanilla => {
                    let n = expect_number(s)?;
                    Ok(Some(if as_f64(&n) < 0.0 { vanilla() } else { n }))
                }
                Conv::OrVanillaAt(_) | Conv::PositiveOrVanillaAt(_) if default => Ok(None),
                Conv::OrVanillaAt(at) | Conv::PositiveOrVanillaAt(at) => {
                    let n = expect_number(s)?;
                    let below = as_f64(&n) < 0.0;
                    Ok(match conv {
                        Conv::PositiveOrVanillaAt(_) if below => None,
                        _ if below || n == T::Integer(at) => Some(vanilla()),
                        _ => Some(n),
                    })
                }
                Conv::Positive if default => Ok(None),
                Conv::Positive => {
                    let n = expect_number(s)?;
                    Ok((as_f64(&n) >= 0.0).then_some(n))
                }
                Conv::Radius => {
                    let n = as_f64(&expect_number(s)?);
                    Ok(Some(T::Float(n.max(0.5))))
                }
                Conv::Seconds => {
                    let n = as_f64(&expect_number(s)?);
                    Ok(Some(if n <= 0.0 {
                        T::String("disabled".to_owned())
                    } else {
                        T::Integer(((n / 1000.0).round() as i64).max(1))
                    }))
                }
                Conv::Ticks if default => Ok(None),
                Conv::Ticks => ticks(s)
                    .map(|t| Some(T::Integer(t)))
                    .ok_or_else(|| format!("{s:?} is no duration")),
                Conv::DisabledOr if s.eq_ignore_ascii_case("disabled") => {
                    Ok(Some(T::String("disabled".to_owned())))
                }
                Conv::DisabledOr if default => Ok(None),
                Conv::DisabledOr => expect_number(s).map(Some),
                Conv::Redstone => match s.to_ascii_uppercase().as_str() {
                    "VANILLA" => Ok(Some(T::String("vanilla".to_owned()))),
                    "ALTERNATE_CURRENT" => Ok(Some(T::String("alternate-current".to_owned()))),
                    other => Err(format!(
                        "{other} has no equivalent (Vanillite has VANILLA and ALTERNATE_CURRENT)"
                    )),
                },
                Conv::Blocks => unreachable!("handled above"),
            }
        }
    }
}

/// A duration of Paper's configuration in ticks: `<n>t`, `<n>s`, `<n>m`, `<n>h`, `<n>d`, or a
/// number of seconds.
fn ticks(s: &str) -> Option<i64> {
    let s = s.trim();
    let (number, factor) = match s.char_indices().last()? {
        (i, 't') => (&s[..i], 1),
        (i, 's') => (&s[..i], 20),
        (i, 'm') => (&s[..i], 20 * 60),
        (i, 'h') => (&s[..i], 20 * 3600),
        (i, 'd') => (&s[..i], 20 * 86_400),
        _ => (s, 20),
    };
    number.trim().parse::<i64>().ok()?.checked_mul(factor)
}

/// A YAML document as Bukkit, Spigot, Paper and Multiverse write it (block style): maps,
/// lists of scalars and scalars. Flow collections other than lists of scalars, block scalars
/// and anchors are read as empty values.
#[derive(Clone, Debug, PartialEq)]
enum Yaml {
    Scalar(String),
    List(Vec<String>),
    Map(Vec<(String, Yaml)>),
}

/// A line with content: its indentation and its text without the indentation.
struct Line<'a> {
    indent: usize,
    text: &'a str,
}

impl Yaml {
    fn parse(text: &str) -> Yaml {
        let lines: Vec<Line<'_>> = text
            .lines()
            .filter_map(|raw| {
                let line = raw.trim_end();
                let text = line.trim_start_matches(' ');
                let blank = text.is_empty() || text.starts_with('#');
                let marker = text == "---" || text == "...";
                (!blank && !marker).then(|| Line {
                    indent: line.len() - text.len(),
                    text,
                })
            })
            .collect();
        let mut i = 0;
        match lines.first() {
            Some(first) => Self::block(&lines, &mut i, first.indent),
            None => Yaml::Map(Vec::new()),
        }
    }

    fn is_item(text: &str) -> bool {
        text == "-" || text.starts_with("- ")
    }

    fn skip_deeper(lines: &[Line<'_>], i: &mut usize, indent: usize) {
        while lines.get(*i).is_some_and(|l| l.indent > indent) {
            *i += 1;
        }
    }

    fn block(lines: &[Line<'_>], i: &mut usize, indent: usize) -> Yaml {
        if Self::is_item(lines[*i].text) {
            Self::list(lines, i, indent)
        } else {
            Self::map(lines, i, indent)
        }
    }

    fn list(lines: &[Line<'_>], i: &mut usize, indent: usize) -> Yaml {
        let mut items = Vec::new();
        while let Some(line) = lines.get(*i)
            && line.indent == indent
            && Self::is_item(line.text)
        {
            if let Yaml::Scalar(s) = Self::scalar(line.text[1..].trim()) {
                items.push(s);
            }
            *i += 1;
            Self::skip_deeper(lines, i, indent);
        }
        Yaml::List(items)
    }

    fn map(lines: &[Line<'_>], i: &mut usize, indent: usize) -> Yaml {
        let mut entries = Vec::new();
        while let Some(line) = lines.get(*i) {
            if line.indent < indent {
                break;
            }
            let Some((key, value)) = (line.indent == indent)
                .then(|| Self::split_key(line.text))
                .flatten()
            else {
                *i += 1;
                Self::skip_deeper(lines, i, line.indent);
                continue;
            };
            *i += 1;
            let node = if value.is_empty() {
                match lines.get(*i) {
                    Some(next) if next.indent > indent => Self::block(lines, i, next.indent),
                    Some(next) if next.indent == indent && Self::is_item(next.text) => {
                        Self::list(lines, i, indent)
                    }
                    _ => Yaml::Scalar(String::new()),
                }
            } else {
                // Continuation lines of a long scalar are deeper.
                Self::skip_deeper(lines, i, indent);
                Self::scalar(value)
            };
            entries.push((key, node));
        }
        Yaml::Map(entries)
    }

    /// `key: value` (also a quoted key, or `key:` at the end of the line).
    fn split_key(text: &str) -> Option<(String, &str)> {
        if let Some(quote) = text.chars().next().filter(|c| *c == '"' || *c == '\'') {
            let end = text[1..].find(quote)? + 1;
            let rest = text[end + 1..].strip_prefix(':')?;
            return Some((text[1..end].to_owned(), rest.trim()));
        }
        if let Some(at) = text.find(": ") {
            return Some((text[..at].to_owned(), text[at + 2..].trim()));
        }
        text.strip_suffix(':').map(|k| (k.to_owned(), ""))
    }

    fn scalar(value: &str) -> Yaml {
        let value = value.trim();
        if let Some(rest) = value.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = rest.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => match chars.next() {
                        Some('n') => out.push('\n'),
                        Some('t') => out.push('\t'),
                        Some(other) => out.push(other),
                        None => {}
                    },
                    c => out.push(c),
                }
            }
            return Yaml::Scalar(out);
        }
        if let Some(rest) = value.strip_prefix('\'') {
            let mut out = String::new();
            let mut chars = rest.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\'' {
                    if chars.peek() == Some(&'\'') {
                        chars.next();
                        out.push('\'');
                    } else {
                        break;
                    }
                } else {
                    out.push(c);
                }
            }
            return Yaml::Scalar(out);
        }
        let value = value.find(" #").map_or(value, |at| value[..at].trim_end());
        if let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            return Yaml::List(
                inner
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| match Self::scalar(s) {
                        Yaml::Scalar(s) => Some(s),
                        _ => None,
                    })
                    .collect(),
            );
        }
        if value.starts_with('{') {
            return Yaml::Map(Vec::new());
        }
        if value.starts_with(['|', '>', '&', '*', '!']) {
            return Yaml::Scalar(String::new());
        }
        Yaml::Scalar(value.to_owned())
    }

    /// The value at `path`.
    fn at(&self, path: &[&str]) -> Option<&Yaml> {
        let mut node = self;
        for key in path {
            let Yaml::Map(entries) = node else {
                return None;
            };
            node = &entries.iter().find(|(k, _)| k == key)?.1;
        }
        Some(node)
    }

    fn text(&self) -> Option<&str> {
        match self {
            Yaml::Scalar(s) => Some(s),
            _ => None,
        }
    }

    fn bool(&self) -> Option<bool> {
        match self.text()? {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    }

    /// The value as the log shows it.
    fn describe(&self) -> String {
        match self {
            Yaml::Scalar(s) => s.clone(),
            Yaml::List(items) => format!("[{}]", items.join(", ")),
            Yaml::Map(_) => "{...}".to_owned(),
        }
    }

    /// The dotted paths of every value (lists and empty maps count as one value).
    fn leaves(&self, prefix: &str, out: &mut Vec<String>) {
        match self {
            Yaml::Map(entries) if !entries.is_empty() => {
                for (key, value) in entries {
                    let path = if prefix.is_empty() {
                        key.clone()
                    } else {
                        format!("{prefix}.{key}")
                    };
                    value.leaves(&path, out);
                }
            }
            _ if !prefix.is_empty() => out.push(prefix.to_owned()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
