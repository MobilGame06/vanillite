use std::path::PathBuf;

use super::*;
use crate::{AntiXrayMode, Config, VanillaOr};

/// A fresh folder below the system's temporary folder.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("soulshale-migrate-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn yaml_reads_what_bukkit_and_paper_write() {
    let yml = Yaml::parse(
        "# comment\n_version: 31\nanti-xray:\n  enabled: false # off\n  hidden-blocks:\n  - copper_ore\n  - 'gold_ore'\n  \
         empty: []\n  flow: [a, \"b\"]\nmessages:\n  long: <red>first line\n    second: line\n  next: \"x: y\"\n\
         minecraft:overworld:\n  read-only:\n    environment: nether\n  meta: {}\n",
    );
    assert_eq!(yml.at(&["_version"]), Some(&Yaml::Scalar("31".into())));
    assert_eq!(
        yml.at(&["anti-xray", "enabled"]).and_then(Yaml::bool),
        Some(false)
    );
    assert_eq!(
        yml.at(&["anti-xray", "hidden-blocks"]),
        Some(&Yaml::List(vec!["copper_ore".into(), "gold_ore".into()]))
    );
    assert_eq!(yml.at(&["anti-xray", "empty"]), Some(&Yaml::List(vec![])));
    assert_eq!(
        yml.at(&["anti-xray", "flow"]),
        Some(&Yaml::List(vec!["a".into(), "b".into()]))
    );
    assert_eq!(
        yml.at(&["messages", "long"]).and_then(Yaml::text),
        Some("<red>first line")
    );
    assert_eq!(
        yml.at(&["messages", "next"]).and_then(Yaml::text),
        Some("x: y")
    );
    assert_eq!(
        yml.at(&["minecraft:overworld", "read-only", "environment"])
            .and_then(Yaml::text),
        Some("nether")
    );
    let mut leaves = Vec::new();
    yml.leaves("", &mut leaves);
    assert!(
        leaves.contains(&"minecraft:overworld.meta".to_owned()),
        "{leaves:?}"
    );
    assert!(!leaves.iter().any(|l| l.contains("second")), "{leaves:?}");
}

#[test]
fn durations_and_conversions() {
    assert_eq!(ticks("10s"), Some(200));
    assert_eq!(ticks("5t"), Some(5));
    assert_eq!(ticks("1m"), Some(1200));
    assert_eq!(ticks("x"), None);
    let s = |v: &str| Yaml::Scalar(v.to_owned());
    let vanilla = toml::Value::String("vanilla".into());
    assert_eq!(
        convert(&s("default"), Conv::OrVanilla),
        Ok(Some(vanilla.clone()))
    );
    assert_eq!(
        convert(&s("70"), Conv::OrVanillaAt(70)),
        Ok(Some(vanilla.clone()))
    );
    assert_eq!(convert(&s("-1"), Conv::PositiveOrVanillaAt(70)), Ok(None));
    assert_eq!(
        convert(&s("50"), Conv::PositiveOrVanillaAt(70)),
        Ok(Some(toml::Value::Integer(50)))
    );
    assert_eq!(
        convert(&s("-1.0"), Conv::Radius),
        Ok(Some(toml::Value::Float(0.5)))
    );
    assert_eq!(
        convert(&s("10000"), Conv::Seconds),
        Ok(Some(toml::Value::Integer(10)))
    );
    assert!(convert(&s("EIGENCRAFT"), Conv::Redstone).is_err());
}

/// A Paper 26 folder as Paper and Multiverse leave it: the migrated `soulshale.toml` loads and
/// carries the changed settings, the generators and the extra worlds.
#[test]
fn a_paper_folder_becomes_a_soulshale_toml() {
    let dir = folder("paper");
    write(
        &dir,
        "server.properties",
        "level-name=world\nview-distance=8\n",
    );
    write(
        &dir,
        BUKKIT_YML,
        "settings:\n  allow-end: true\nspawn-limits:\n  monsters: 50\n  animals: 10\nticks-per:\n  autosave: 6000\n\
         worlds:\n  world:\n    generator: PlotMe\n",
    );
    write(
        &dir,
        SPIGOT_YML,
        "settings:\n  bungeecord: false\nworld-settings:\n  default:\n    view-distance: default\n    \
         entity-activation-range:\n      animals: 24\n      monsters: 32\n    seed-village: 10387312\n  \
         world_nether:\n    view-distance: 6\n",
    );
    write(
        &dir,
        PAPER_GLOBAL,
        "_version: 31\nproxies:\n  velocity:\n    enabled: true\n    online-mode: true\n    secret: s3cret\n\
         misc:\n  max-joins-per-tick: 5\n",
    );
    write(
        &dir,
        PAPER_WORLD_DEFAULTS,
        "_version: 31\nanticheat:\n  anti-xray:\n    enabled: false\n    engine-mode: 1\n    hidden-blocks:\n    \
         - copper_ore\nentities:\n  behavior:\n    inactive-mob-goal-selector-throttle-rate: disabled\n\
         misc:\n  redstone-implementation: EIGENCRAFT\n",
    );
    write(
        &dir,
        "world/dimensions/minecraft/the_nether/paper-world.yml",
        "_version: 31\nanticheat:\n  anti-xray:\n    enabled: true\n",
    );
    for world in ["overworld", "voidw", "skylands"] {
        write(
            &dir,
            &format!("world/dimensions/minecraft/{world}/data/minecraft/world_gen_settings.dat"),
            "",
        );
    }
    write(
        &dir,
        MULTIVERSE_WORLDS,
        "minecraft:overworld:\n  generator: ''\n  read-only:\n    environment: normal\n    legacy-world-name: world\n\
         minecraft:voidw:\n  auto-load: true\n  generator: VoidWorldGenerator\n  read-only:\n    environment: normal\n    \
         legacy-world-name: voidw\nminecraft:skylands:\n  generator: ''\n  read-only:\n    environment: nether\n    \
         legacy-world-name: skylands\nminecraft:gone:\n  read-only:\n    environment: normal\n    legacy-world-name: gone\n",
    );
    let config = Config::load(&dir).unwrap();
    let text = fs::read_to_string(dir.join(crate::SOULSHALE_FILE)).unwrap();
    assert!(
        text.contains(
            "# Migrated from spigot.yml world-settings.default.entity-activation-range.animals: 24."
        ),
        "{text}"
    );
    assert_eq!(config.profile, Profile::Paper);
    let overworld = config.world_rules("minecraft:overworld");
    assert_eq!(overworld.activation.animals, 24);
    assert_eq!(overworld.spawning.monster_cap, VanillaOr::Value(50));
    assert_eq!(overworld.anti_xray.engine_mode, AntiXrayMode::Disabled);
    assert_eq!(overworld.generation.generator, "bukkit:PlotMe");
    let nether = config.world_rules("minecraft:the_nether");
    assert_eq!(nether.distances.view_distance, VanillaOr::Value(6));
    assert_eq!(nether.anti_xray.engine_mode, AntiXrayMode::Hide);
    assert_eq!(
        nether.anti_xray.hidden_blocks,
        vec!["minecraft:copper_ore".to_owned()]
    );
    assert_eq!(config.server.proxy.velocity_secret, "s3cret");
    let worlds: Vec<(&str, &str, &str)> = config
        .extra_worlds
        .iter()
        .map(|w| {
            (
                w.name.as_str(),
                w.environment.as_str(),
                w.generator.as_str(),
            )
        })
        .collect();
    assert_eq!(
        worlds,
        [
            ("skylands", "nether", "normal"),
            ("voidw", "normal", "bukkit:VoidWorldGenerator")
        ]
    );
    let migration = migrate(&dir, &config.properties).unwrap();
    let log = migration.log.join("\n");
    assert!(
        log.contains("spigot.yml: 2 setting(s) have no Soulshale equivalent"),
        "{log}"
    );
    assert!(log.contains("seed-village"), "{log}");
    assert!(log.contains("EIGENCRAFT has no equivalent"), "{log}");
    assert!(
        log.contains("Multiverse world gone is not on disk"),
        "{log}"
    );
    assert!(dir.join(BACKUP_DIR).join("server.properties").is_file());
    let _ = fs::remove_dir_all(&dir);
}

/// A Spigot folder keeps its Nether and End where Spigot put them, and its extra world folders
/// are found by their files.
#[test]
fn a_spigot_folder_keeps_its_layout_and_worlds() {
    let dir = folder("spigot");
    write(
        &dir,
        SPIGOT_YML,
        "world-settings:\n  default:\n    view-distance: default\n",
    );
    write(&dir, "world/level.dat", "");
    write(&dir, "world_nether/level.dat", "");
    write(
        &dir,
        "world_nether/dimensions/minecraft/the_nether/region/r.0.0.mca",
        "",
    );
    write(&dir, "caves/level.dat", "");
    write(
        &dir,
        "caves/dimensions/minecraft/the_nether/region/r.0.0.mca",
        "",
    );
    let properties = ServerProperties::from_map(&Default::default());
    let migration = migrate(&dir, &properties).unwrap();
    let table: toml::Table = migration.toml.parse().unwrap();
    let config = Config::from_parts(properties, table, &EnvOverrides::default()).unwrap();
    assert_eq!(config.profile, Profile::Spigot);
    assert_eq!(config.server.storage.layout, crate::StorageLayout::Spigot);
    assert_eq!(config.extra_worlds.len(), 1);
    assert_eq!(config.extra_worlds[0].name, "caves");
    assert_eq!(config.extra_worlds[0].environment, "nether");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_vanilla_folder_is_not_migrated() {
    let dir = folder("vanilla");
    write(&dir, "server.properties", "");
    let properties = ServerProperties::from_map(&Default::default());
    assert!(migrate(&dir, &properties).is_none());
    let _ = fs::remove_dir_all(&dir);
}
