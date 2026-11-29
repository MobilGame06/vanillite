//! The generator a world is generated with (#348): the server's own generator (built-in, or the
//! `chunk-generator` slot) or a named plugin generator (`plugin:<name>[:<id>]`,
//! `bukkit:<Plugin>[:<id>]`), with the engine of the built-in generator.
//!
//! The choice is stored in the world's `level.dat` ([`GeneratorRecord`]) when the world is first
//! started and wins on every later start: a changed configuration or profile never switches an
//! existing world, unless `generation.switch` is on (with a warning about the border between
//! the old and the new chunks). A world whose plugin generator is missing does not start.

use std::path::Path;
use std::sync::Arc;

use vanillite_chunk::slots::{ChunkGenerator, ChunkGeneratorProvider, WorldInfo};
use vanillite_config::{GenerationRules, GeneratorEngine, plugin_generator};
use vanillite_plugin_host::PluginHost;
use vanillite_storage::level_dat::GeneratorRecord;

/// What the configuration asks for: an extra world's `generator` when it names a plugin
/// generator, else `generation.generator`, else the plugin generator a Bukkit server gave the
/// world in its `bukkit.yml` (`bukkit`, see [`bukkit_yml`]), with `generation.engine`.
pub(crate) fn configured(
    rules: &GenerationRules,
    extra_generator: Option<&str>,
    bukkit: Option<&str>,
) -> GeneratorRecord {
    let generator = extra_generator
        .filter(|g| plugin_generator(g).is_some())
        .or_else(|| (!rules.generator.is_empty()).then_some(rules.generator.as_str()))
        .or(bukkit)
        .unwrap_or_default();
    GeneratorRecord {
        generator: generator.to_owned(),
        engine: rules.engine.name().to_owned(),
    }
}

/// The plugin generator `worlds.<world>.generator: Plugin[:id]` of the `bukkit.yml` in
/// `server_dir`, as `bukkit:Plugin[:id]`: a world taken over from a Bukkit server keeps the
/// generator it was created with there (Bukkit names the default world's dimensions
/// `<level-name>`, `<level-name>_nether` and `<level-name>_the_end`).
pub(crate) fn bukkit_yml(server_dir: &Path, world: &str) -> Option<String> {
    let text = std::fs::read_to_string(server_dir.join("bukkit.yml")).ok()?;
    let generator = format!("bukkit:{}", bukkit_yml_generator(&text, world)?);
    match plugin_generator(&generator) {
        Some(Ok(_)) => Some(generator),
        _ => {
            log::warn!("bukkit.yml: ignoring the generator {generator:?} of world {world}");
            None
        }
    }
}

/// The Bukkit name of a dimension of the default world `level_name`; `None` for a dimension
/// Bukkit has no world of its own for.
pub(crate) fn bukkit_world_name(level_name: &str, dimension: &str) -> Option<String> {
    match dimension {
        "minecraft:overworld" => Some(level_name.to_owned()),
        "minecraft:the_nether" => Some(format!("{level_name}_nether")),
        "minecraft:the_end" => Some(format!("{level_name}_the_end")),
        _ => None,
    }
}

/// `worlds.<world>.generator` of a `bukkit.yml` text (block style, as Bukkit writes it).
fn bukkit_yml_generator(text: &str, world: &str) -> Option<String> {
    let unquote = |s: &str| {
        let s = s.trim();
        s.strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| s.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(s)
            .to_owned()
    };
    let mut in_worlds = false;
    let mut world_indent = None;
    let mut in_world = false;
    for line in text.lines() {
        let line = line.split(" #").next().unwrap_or_default().trim_end();
        let content = line.trim_start();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        let indent = line.len() - content.len();
        let Some((key, value)) = content.split_once(':') else {
            continue;
        };
        if indent == 0 {
            in_worlds = key == "worlds";
            world_indent = None;
            in_world = false;
            continue;
        }
        if !in_worlds {
            continue;
        }
        let world_level = *world_indent.get_or_insert(indent);
        if indent <= world_level {
            in_world = indent == world_level && unquote(key) == world;
        } else if in_world && unquote(key) == "generator" {
            let generator = unquote(value);
            return (!generator.is_empty()).then_some(generator);
        }
    }
    None
}

/// How a record reads in the log.
fn describe(record: &GeneratorRecord) -> String {
    let generator = if record.generator.is_empty() {
        "the server's generator"
    } else {
        &record.generator
    };
    format!("{generator} (engine {})", record.engine)
}

/// The generator `world` starts with, and whether it has to be stored: the stored choice, the
/// configured one for a new world (`new_world`) or with `switch`. A world without a stored
/// choice that is not new was created by Vanilla, another server or an older Vanillite: it
/// keeps the exact engine and takes the configured generator (a world imported from a Bukkit
/// server names its plugin generator so).
pub(crate) fn resolve(
    world: &str,
    stored: Option<GeneratorRecord>,
    configured: GeneratorRecord,
    new_world: bool,
    switch: bool,
) -> Result<(GeneratorRecord, bool), String> {
    let Some(stored) = stored else {
        if new_world {
            return Ok((configured, true));
        }
        let record = GeneratorRecord {
            engine: GeneratorEngine::Exact.name().to_owned(),
            ..configured
        };
        if !record.generator.is_empty() {
            log::warn!(
                "World {world} was created before its generator was stored: it is generated with \
                 {} from now on; if it was created with another generator, new chunks do not fit \
                 at the border to the old ones",
                record.generator
            );
        }
        return Ok((record, true));
    };
    if GeneratorEngine::parse(&stored.engine).is_none() {
        return Err(format!(
            "world {world} was created with the generator engine {:?}, which this server does \
             not have",
            stored.engine
        ));
    }
    if stored == configured {
        return Ok((stored, false));
    }
    if switch {
        log::warn!(
            "World {world} switches from {} to {} (generation.switch): new chunks come from the \
             new generator, and the terrain does not fit at the border to the chunks generated \
             before (steps, cut caves)",
            describe(&stored),
            describe(&configured)
        );
        return Ok((configured, true));
    }
    log::warn!(
        "World {world} keeps {}, which it was created with; the configured {} only applies to new \
         worlds (generation.switch = true changes it, with a visible border to the old chunks)",
        describe(&stored),
        describe(&configured)
    );
    Ok((stored, false))
}

/// The generator of the world `name` with the choice `record`: the named plugin generator, or
/// `built_in` (the `chunk-generator` slot) with the record's engine. An error when the plugin
/// generator is missing or creates none: the world is never generated with another one.
pub(crate) fn create(
    plugins: &PluginHost,
    built_in: &dyn ChunkGeneratorProvider,
    info: &WorldInfo,
    name: &str,
    record: &GeneratorRecord,
) -> Result<Arc<dyn ChunkGenerator>, String> {
    match plugin_generator(&record.generator) {
        Some(Ok((generator, id))) => {
            let Some(named) = plugins.named_generator(generator) else {
                let registered = plugins.generator_names();
                let registered = if registered.is_empty() {
                    "none".to_owned()
                } else {
                    registered.join(", ")
                };
                let by = if generator == "bukkit" {
                    "the Bukkit layer (plugins.bukkit)"
                } else {
                    "no plugin"
                };
                return Err(format!(
                    "generator {} is missing: {by} registered the generator {generator:?} \
                     (registered: {registered}); the world is not generated with another \
                     generator",
                    record.generator
                ));
            };
            named.create(info, name, id, built_in)
        }
        Some(Err(e)) => Err(e),
        None if !record.generator.is_empty() => Err(format!(
            "unknown generator {:?} in level.dat",
            record.generator
        )),
        None => match GeneratorEngine::parse(&record.engine).unwrap_or_default() {
            // A faster engine that is not bit-exact docks here: the built-in generator then
            // gets the engine to build its terrain with.
            GeneratorEngine::Exact => built_in.create(info),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(generator: &str) -> GeneratorRecord {
        GeneratorRecord {
            generator: generator.to_owned(),
            engine: "exact".to_owned(),
        }
    }

    #[test]
    fn new_worlds_take_the_configuration() {
        let (choice, store) = resolve("w", None, record("plugin:terra"), true, false).unwrap();
        assert_eq!((choice, store), (record("plugin:terra"), true));
    }

    #[test]
    fn the_stored_choice_wins_unless_switched() {
        let stored = Some(record("plugin:terra"));
        assert_eq!(
            resolve("w", stored.clone(), record(""), false, false).unwrap(),
            (record("plugin:terra"), false)
        );
        assert_eq!(
            resolve("w", stored.clone(), record("plugin:terra"), false, true).unwrap(),
            (record("plugin:terra"), false)
        );
        assert_eq!(
            resolve("w", stored, record("bukkit:Iris"), false, true).unwrap(),
            (record("bukkit:Iris"), true)
        );
    }

    #[test]
    fn worlds_from_before_keep_the_exact_engine_and_take_the_generator() {
        let configured = GeneratorRecord {
            generator: "bukkit:Iris".to_owned(),
            engine: "later".to_owned(),
        };
        assert_eq!(
            resolve("w", None, configured, false, false).unwrap(),
            (record("bukkit:Iris"), true)
        );
    }

    #[test]
    fn an_unknown_stored_engine_stops_the_world() {
        let stored = GeneratorRecord {
            generator: String::new(),
            engine: "fast".to_owned(),
        };
        assert!(resolve("w", Some(stored), record(""), false, true).is_err());
    }

    #[test]
    fn extra_worlds_name_plugin_generators_directly() {
        let rules = GenerationRules {
            generator: "plugin:a".to_owned(),
            ..<vanillite_config::WorldRules as vanillite_config::RuleSet>::for_profile(
                vanillite_config::Profile::Vanilla,
            )
            .generation
        };
        assert_eq!(configured(&rules, Some("flat"), None), record("plugin:a"));
        assert_eq!(
            configured(&rules, Some("plugin:b:x"), None),
            record("plugin:b:x")
        );
        assert_eq!(configured(&rules, None, None), record("plugin:a"));
        assert_eq!(
            configured(&rules, None, Some("bukkit:VoidGen")),
            record("plugin:a")
        );
        let unset = GenerationRules {
            generator: String::new(),
            ..rules
        };
        assert_eq!(
            configured(&unset, None, Some("bukkit:VoidGen")),
            record("bukkit:VoidGen")
        );
    }

    #[test]
    fn bukkit_yml_names_the_generator_of_a_world() {
        let yml = "settings:\n  allow-end: true\nworlds:\n  world:\n    generator: Terra:OVERWORLD # pack\n  \
                   world_nether:\n    other: 1\n  'void':\n    generator: \"VoidGen\"\naliases: now-in-commands.yml\n";
        assert_eq!(
            bukkit_yml_generator(yml, "world").as_deref(),
            Some("Terra:OVERWORLD")
        );
        assert_eq!(bukkit_yml_generator(yml, "world_nether"), None);
        assert_eq!(
            bukkit_yml_generator(yml, "void").as_deref(),
            Some("VoidGen")
        );
        assert_eq!(bukkit_yml_generator(yml, "aliases"), None);
        assert_eq!(
            bukkit_world_name("survival", "minecraft:the_nether").as_deref(),
            Some("survival_nether")
        );
    }
}
