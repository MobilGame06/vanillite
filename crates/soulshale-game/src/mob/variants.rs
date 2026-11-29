//! The mob variant and sound variant registries (`minecraft:*_variant`,
//! `minecraft:*_sound_variant`), compiled from the data packs at load: the spawn conditions of
//! `VariantUtils.selectVariantToSpawn` and the sound events of every sound variant.
//!
//! Entries keep their registry (network id) order, so a variant is its registry id. Without
//! data packs (unit tests) the registries are empty: no variant is picked and the callers keep
//! their defaults, like Vanilla with an empty registry.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock, PoisonError};

use serde_json::Value;
use soulshale_base::random::{LegacyRandom, RandomSource};

use crate::mob::fam::SpawnContext;

/// A variant registry with spawn conditions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Cat,
    Chicken,
    Cow,
    Frog,
    Pig,
    Wolf,
    ZombieNautilus,
}

impl Variant {
    pub const ALL: [Variant; 7] = [
        Variant::Cat,
        Variant::Chicken,
        Variant::Cow,
        Variant::Frog,
        Variant::Pig,
        Variant::Wolf,
        Variant::ZombieNautilus,
    ];

    /// The registry id.
    pub fn registry(self) -> &'static str {
        match self {
            Variant::Cat => "minecraft:cat_variant",
            Variant::Chicken => "minecraft:chicken_variant",
            Variant::Cow => "minecraft:cow_variant",
            Variant::Frog => "minecraft:frog_variant",
            Variant::Pig => "minecraft:pig_variant",
            Variant::Wolf => "minecraft:wolf_variant",
            Variant::ZombieNautilus => "minecraft:zombie_nautilus_variant",
        }
    }
}

/// A sound variant registry and the sound keys of its entries (`<key>_sound`), in the order the
/// lookups use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundVariant {
    Cat,
    Chicken,
    Cow,
    Pig,
    Wolf,
}

impl SoundVariant {
    pub const ALL: [SoundVariant; 5] = [
        SoundVariant::Cat,
        SoundVariant::Chicken,
        SoundVariant::Cow,
        SoundVariant::Pig,
        SoundVariant::Wolf,
    ];

    /// The registry id.
    pub fn registry(self) -> &'static str {
        match self {
            SoundVariant::Cat => "minecraft:cat_sound_variant",
            SoundVariant::Chicken => "minecraft:chicken_sound_variant",
            SoundVariant::Cow => "minecraft:cow_sound_variant",
            SoundVariant::Pig => "minecraft:pig_sound_variant",
            SoundVariant::Wolf => "minecraft:wolf_sound_variant",
        }
    }

    /// The sound keys of an entry (without `_sound`).
    pub fn keys(self) -> &'static [&'static str] {
        match self {
            SoundVariant::Cat => &[
                "ambient",
                "beg_for_food",
                "death",
                "eat",
                "hiss",
                "hurt",
                "purr",
                "purreow",
                "stray_ambient",
            ],
            SoundVariant::Chicken | SoundVariant::Cow => &["ambient", "death", "hurt", "step"],
            SoundVariant::Pig => &["ambient", "death", "eat", "hurt", "step"],
            SoundVariant::Wolf => &["ambient", "death", "growl", "hurt", "pant", "step", "whine"],
        }
    }
}

/// A spawn condition (`SpawnCondition`).
#[derive(Clone, Debug, PartialEq)]
enum Condition {
    /// `minecraft:biome`: biome ids and biome tags (without `#`).
    Biome {
        ids: Box<[Box<str>]>,
        tags: Box<[Box<str>]>,
    },
    /// `minecraft:structure`: the structure ids (tags resolved at load).
    Structure(Box<[Box<str>]>),
    /// `minecraft:moon_brightness`: the inclusive range.
    MoonBrightness { min: f64, max: f64 },
}

/// One unpacked `spawn_conditions` entry (`PriorityProvider.UnpackedEntry`).
#[derive(Clone, Debug, PartialEq)]
struct Selector {
    entry: i32,
    priority: i32,
    condition: Option<Condition>,
}

/// The sound events of one sound variant entry: adult then baby, in [`SoundVariant::keys`]
/// order (a missing baby set repeats the adult one).
type SoundSet = Box<[&'static str]>;

/// The compiled variant registries.
#[derive(Clone, Debug, Default)]
pub struct Variants {
    /// The selectors of each [`Variant`], highest priority first (stable, so entries of one
    /// priority stay in registry order).
    selectors: [Box<[Selector]>; 7],
    /// The entries of each [`SoundVariant`].
    sounds: [Box<[SoundSet]>; 5],
}

impl Variants {
    /// Compiles the registries: `entries(registry)` gives the entries in registry order and
    /// `structure_tag(tag)` the structure ids of a `minecraft:worldgen/structure` tag.
    pub fn load(
        entries: &dyn Fn(&str) -> Vec<(String, Value)>,
        structure_tag: &dyn Fn(&str) -> Vec<String>,
    ) -> Variants {
        let mut out = Variants::default();
        for (slot, v) in out.selectors.iter_mut().zip(Variant::ALL) {
            let mut selectors = Vec::new();
            for (i, (_, json)) in entries(v.registry()).iter().enumerate() {
                let entry = i32::try_from(i).unwrap_or(i32::MAX);
                for s in json
                    .get("spawn_conditions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let priority = s
                        .get("priority")
                        .and_then(Value::as_i64)
                        .and_then(|p| i32::try_from(p).ok())
                        .unwrap_or(0);
                    let condition = s
                        .get("condition")
                        .and_then(|c| parse_condition(c, structure_tag));
                    selectors.push(Selector {
                        entry,
                        priority,
                        condition,
                    });
                }
            }
            selectors.sort_by_key(|s| std::cmp::Reverse(s.priority));
            *slot = selectors.into_boxed_slice();
        }
        for (slot, v) in out.sounds.iter_mut().zip(SoundVariant::ALL) {
            *slot = entries(v.registry())
                .iter()
                .map(|(_, json)| sound_set(v, json))
                .collect();
        }
        out
    }

    /// `VariantUtils.selectVariantToSpawn`: the entries of the highest priority whose
    /// condition holds at the spawn, one of them drawn with `random` (`Util.getRandomSafe`:
    /// no draw when none holds, then `None`).
    pub fn pick(
        &self,
        v: Variant,
        ctx: &SpawnContext<'_>,
        random: &mut LegacyRandom,
    ) -> Option<i32> {
        let selectors = &self.selectors[v as usize];
        let mut best = i32::MIN;
        let mut matched: Vec<i32> = Vec::new();
        for s in selectors.iter() {
            if s.priority < best {
                break;
            }
            if s.condition.as_ref().is_none_or(|c| holds(c, ctx)) {
                best = s.priority;
                matched.push(s.entry);
            }
        }
        if matched.is_empty() {
            return None;
        }
        let n = i32::try_from(matched.len()).unwrap_or(i32::MAX);
        let i = usize::try_from(random.next_int_bounded(n)).unwrap_or(0);
        matched.get(i).copied()
    }

    /// The number of entries of a sound variant registry (`None` without data).
    pub fn sound_count(&self, v: SoundVariant) -> Option<usize> {
        let n = self.sounds[v as usize].len();
        (n > 0).then_some(n)
    }

    /// `*SoundVariants.pickRandomSoundVariant` (`Registry.getRandom`): any entry.
    pub fn random_sound(&self, v: SoundVariant, random: &mut LegacyRandom) -> Option<u8> {
        let n = i32::try_from(self.sound_count(v)?).ok()?;
        u8::try_from(random.next_int_bounded(n)).ok()
    }

    /// The sound event `key` (see [`SoundVariant::keys`]) of sound variant `index`.
    pub fn sound(&self, v: SoundVariant, index: u8, baby: bool, key: &str) -> Option<&'static str> {
        let keys = v.keys();
        let k = keys.iter().position(|x| *x == key)?;
        let set = self.sounds[v as usize].get(usize::from(index))?;
        set.get(usize::from(baby) * keys.len() + k).copied()
    }
}

/// Whether a condition holds at a spawn.
fn holds(c: &Condition, ctx: &SpawnContext<'_>) -> bool {
    match c {
        Condition::Biome { ids, tags } => ctx
            .biome
            .is_some_and(|b| ids.contains(&b.name) || tags.iter().any(|t| b.is(t))),
        Condition::Structure(ids) => {
            let Some(level) = ctx.level else {
                return false;
            };
            let mut index = crate::mob::structures::StructureIndex::default();
            let mut found = false;
            index.structures_at_of(
                level,
                ctx.pos,
                |name| ids.iter().any(|i| **i == *name),
                |_, in_piece, _| found |= in_piece,
            );
            found
        }
        Condition::MoonBrightness { min, max } => ctx.level.is_some_and(|l| {
            let b = f64::from(l.settings.moon_brightness);
            *min <= b && b <= *max
        }),
    }
}

/// A holder set (`"id"`, `"#tag"` or a list of ids) as ids and tags (without `#`).
fn holder_set(v: &Value) -> (Vec<Box<str>>, Vec<Box<str>>) {
    let (mut ids, mut tags) = (Vec::new(), Vec::new());
    let mut add = |s: &str| match s.strip_prefix('#') {
        Some(t) => tags.push(full_id(t)),
        None => ids.push(full_id(s)),
    };
    match v {
        Value::String(s) => add(s),
        Value::Array(a) => a.iter().filter_map(Value::as_str).for_each(add),
        _ => {}
    }
    (ids, tags)
}

fn full_id(s: &str) -> Box<str> {
    if s.contains(':') {
        s.into()
    } else {
        format!("minecraft:{s}").into()
    }
}

fn parse_condition(c: &Value, structure_tag: &dyn Fn(&str) -> Vec<String>) -> Option<Condition> {
    let kind = c.get("type").and_then(Value::as_str)?;
    match kind.strip_prefix("minecraft:").unwrap_or(kind) {
        "biome" => {
            let (ids, tags) = holder_set(c.get("biomes")?);
            Some(Condition::Biome {
                ids: ids.into(),
                tags: tags.into(),
            })
        }
        "structure" => {
            let (mut ids, tags) = holder_set(c.get("structures")?);
            for t in tags {
                ids.extend(structure_tag(&t).into_iter().map(String::into_boxed_str));
            }
            Some(Condition::Structure(ids.into()))
        }
        "moon_brightness" => {
            let (min, max) = match c.get("range")? {
                Value::Number(n) => {
                    let v = n.as_f64()?;
                    (v, v)
                }
                r => (
                    r.get("min")
                        .and_then(Value::as_f64)
                        .unwrap_or(f64::NEG_INFINITY),
                    r.get("max")
                        .and_then(Value::as_f64)
                        .unwrap_or(f64::INFINITY),
                ),
            };
            Some(Condition::MoonBrightness { min, max })
        }
        _ => None,
    }
}

/// The sounds of one sound variant entry (`adult_sounds`/`baby_sounds`, or the flat entry of
/// cow sound variants).
fn sound_set(v: SoundVariant, json: &Value) -> SoundSet {
    let adult = json.get("adult_sounds").unwrap_or(json);
    let baby = json.get("baby_sounds").unwrap_or(adult);
    let mut out = Vec::with_capacity(v.keys().len() * 2);
    for set in [adult, baby] {
        for k in v.keys() {
            let s = set
                .get(format!("{k}_sound"))
                .and_then(sound_id)
                .unwrap_or("");
            out.push(intern(s));
        }
    }
    out.into_boxed_slice()
}

/// A sound event holder: an id or an inline event (`sound_id`).
fn sound_id(v: &Value) -> Option<&str> {
    v.as_str()
        .or_else(|| v.get("sound_id").and_then(Value::as_str))
}

/// Interns a sound event id: sound lookups hand out `&'static str` like the built-in events.
/// The set only grows by ids that data packs name, once each (reloads reuse them).
fn intern(s: &str) -> &'static str {
    static SET: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut set = SET
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(&s) = set.get(s) {
        return s;
    }
    let s: &'static str = Box::leak(s.to_owned().into_boxed_str());
    set.insert(s);
    s
}

/// The registry name of entry `id` of `registry` (an installed dynamic registry), else
/// `fallback(id)`.
pub fn entry_name(registry: &str, id: i32, fallback: impl FnOnce() -> String) -> String {
    use soulshale_protocol::components_nbt::RegistryNames;
    usize::try_from(id)
        .ok()
        .and_then(|i| {
            soulshale_protocol::item::InstalledRegistries
                .entry_name(registry, i)
                .map(str::to_owned)
        })
        .unwrap_or_else(fallback)
}

/// The registry id of `name` (with or without `minecraft:`) in an installed dynamic registry,
/// else `fallback(name without namespace)`.
pub fn entry_id(
    registry: &str,
    name: &str,
    fallback: impl FnOnce(&str) -> Option<usize>,
) -> Option<usize> {
    use soulshale_protocol::components::Registries;
    use soulshale_protocol::components_nbt::RegistryNames;
    let full = full_id(name);
    let installed = soulshale_protocol::item::InstalledRegistries;
    if installed.size(registry).is_some_and(|n| n > 0) {
        return installed.entry_id(registry, &full);
    }
    fallback(full.strip_prefix("minecraft:").unwrap_or(&full))
}

/// [`Variants::pick`] of the installed game data (`None` without data packs).
pub fn pick(v: Variant, ctx: &SpawnContext<'_>, random: &mut LegacyRandom) -> Option<i32> {
    crate::player::play::game_data()?
        .variants
        .pick(v, ctx, random)
}

/// [`Variants::random_sound`] of the installed game data; without data packs one of
/// `built_in` entries.
pub fn random_sound(v: SoundVariant, random: &mut LegacyRandom, built_in: usize) -> u8 {
    let n = crate::player::play::game_data()
        .and_then(|d| d.variants.sound_count(v))
        .unwrap_or(built_in);
    u8::try_from(random.next_int_bounded(i32::try_from(n).unwrap_or(1))).unwrap_or(0)
}

/// [`Variants::sound`] of the installed game data (`None` without data packs).
pub fn sound(v: SoundVariant, index: u8, baby: bool, key: &str) -> Option<&'static str> {
    crate::player::play::game_data()?
        .variants
        .sound(v, index, baby, key)
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::mob::fam::SpawnReason;
    use crate::mob::spawn::BiomeSpawns;
    use crate::survival::rules::Difficulty;

    fn vanilla_pack() -> PathBuf {
        let cache = std::env::var_os("SOULSHALE_CACHE").map_or_else(
            || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/vanilla-cache"),
            PathBuf::from,
        );
        let jar = std::env::var_os("SOULSHALE_SERVER_JAR").map(PathBuf::from);
        soulshale_datapack::vanilla::ensure_vanilla_pack(&cache, jar.as_deref())
            .expect("Vanilla data pack (set SOULSHALE_SERVER_JAR for an offline copy)")
    }

    fn compile(packs: &[&std::path::Path]) -> (Variants, Vec<String>) {
        let packs = soulshale_datapack::load(packs).expect("load data packs");
        let entries = |registry: &str| -> Vec<(String, Value)> {
            packs
                .registry(registry)
                .map(|r| {
                    r.entries()
                        .iter()
                        .map(|e| (e.id.clone(), serde_json::from_str(e.json.get()).unwrap()))
                        .collect()
                })
                .unwrap_or_default()
        };
        let wolves = entries("minecraft:wolf_variant")
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let structure_tag = |tag: &str| {
            packs
                .tags("minecraft:worldgen/structure")
                .and_then(|t| t.get(tag))
                .cloned()
                .unwrap_or_default()
        };
        (Variants::load(&entries, &structure_tag), wolves)
    }

    fn biome(name: &str, tags: &[&str]) -> BiomeSpawns {
        BiomeSpawns {
            name: name.into(),
            tags: tags.iter().map(|t| (*t).into()).collect(),
            ..Default::default()
        }
    }

    fn pick_in(v: &Variants, kind: Variant, b: Option<&BiomeSpawns>) -> Option<i32> {
        let mut ctx = SpawnContext::simple(Difficulty::Normal, SpawnReason::Natural);
        ctx.biome = b;
        v.pick(kind, &ctx, &mut LegacyRandom::new(7))
    }

    fn id(names: &[String], name: &str) -> Option<i32> {
        names
            .iter()
            .position(|n| n == name)
            .and_then(|i| i32::try_from(i).ok())
    }

    #[test]
    fn vanilla_spawn_conditions() {
        let pack = vanilla_pack();
        let (v, wolves) = compile(&[pack.as_path()]);
        let forest = biome("minecraft:forest", &[]);
        assert_eq!(
            pick_in(&v, Variant::Wolf, Some(&forest)),
            id(&wolves, "minecraft:woods")
        );
        let savanna = biome("minecraft:savanna", &["minecraft:is_savanna"]);
        assert_eq!(
            pick_in(&v, Variant::Wolf, Some(&savanna)),
            id(&wolves, "minecraft:spotted")
        );
        assert_eq!(
            pick_in(&v, Variant::Wolf, None),
            id(&wolves, "minecraft:pale")
        );
        // Frogs: cold, temperate, warm.
        let swamp = biome("minecraft:swamp", &["minecraft:spawns_warm_variant_frogs"]);
        assert_eq!(pick_in(&v, Variant::Frog, Some(&swamp)), Some(2));
        assert_eq!(pick_in(&v, Variant::Frog, None), Some(1));
        // Cats without a structure or a full moon: any but all_black.
        for seed in 0..50 {
            let ctx = SpawnContext::simple(Difficulty::Normal, SpawnReason::Natural);
            let c = v.pick(Variant::Cat, &ctx, &mut LegacyRandom::new(seed));
            assert!(c.is_some_and(|c| (1..=10).contains(&c)), "{c:?}");
        }
        // Sound variants: big wolves step like classic ones.
        let big = 1;
        assert_eq!(
            v.sound(SoundVariant::Wolf, big, false, "step"),
            Some("minecraft:entity.wolf.step")
        );
        assert_eq!(
            v.sound(SoundVariant::Wolf, big, false, "growl"),
            Some("minecraft:entity.wolf_big.growl")
        );
        assert_eq!(v.sound_count(SoundVariant::Pig), Some(3));
    }

    #[test]
    fn data_pack_changes_take_effect() {
        let pack = vanilla_pack();
        let custom =
            std::env::temp_dir().join(format!("soulshale-variants-{}", std::process::id()));
        let dir = custom.join("data/minecraft/wolf_variant");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("black.json"),
            r#"{"assets":{"angry":"a","tame":"t","wild":"w"},"baby_assets":{"angry":"a","tame":"t","wild":"w"},
               "spawn_conditions":[{"condition":{"type":"minecraft:biome","biomes":["minecraft:plains"]},"priority":5}]}"#,
        )
        .unwrap();
        let sounds = custom.join("data/minecraft/pig_sound_variant");
        std::fs::create_dir_all(&sounds).unwrap();
        std::fs::write(
            sounds.join("zz_custom.json"),
            r#"{"adult_sounds":{"ambient_sound":"minecraft:entity.cat.ambient","death_sound":"d","eat_sound":"e","hurt_sound":"h","step_sound":{"sound_id":"minecraft:block.stone.step"}},
               "baby_sounds":{"ambient_sound":"a","death_sound":"d","eat_sound":"e","hurt_sound":"h","step_sound":"s"}}"#,
        )
        .unwrap();
        let (v, wolves) = compile(&[pack.as_path(), custom.as_path()]);
        std::fs::remove_dir_all(&custom).ok();
        let plains = biome("minecraft:plains", &[]);
        assert_eq!(
            pick_in(&v, Variant::Wolf, Some(&plains)),
            id(&wolves, "minecraft:black")
        );
        let forest = biome("minecraft:forest", &[]);
        assert_eq!(
            pick_in(&v, Variant::Wolf, Some(&forest)),
            id(&wolves, "minecraft:woods")
        );
        // The new pig sound variant is drawn and plays its own events.
        assert_eq!(v.sound_count(SoundVariant::Pig), Some(4));
        assert_eq!(
            v.sound(SoundVariant::Pig, 3, false, "ambient"),
            Some("minecraft:entity.cat.ambient")
        );
        assert_eq!(
            v.sound(SoundVariant::Pig, 3, false, "step"),
            Some("minecraft:block.stone.step")
        );
    }
}
