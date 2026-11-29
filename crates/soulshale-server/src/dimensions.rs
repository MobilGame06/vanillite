//! The dimensions of a server: Vanilla's three and those of the data packs and the world's
//! `world_gen_settings.dat` (`WorldDimensions.bake`), in tick order, then the extra worlds
//! (`[extra-worlds]`, plugins), which come and go while the server runs. A world's index here
//! is its [`WorldId`]; an unloaded extra world keeps its index, and loading it again reuses it.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde_json::Value;
use vanillite_datapack::LoadedPacks;

use crate::level::{DimensionFacts, DimensionTimelines};
use crate::world::WorldId;

/// Worlds per segment of the registry.
const SEGMENT: usize = 16;
/// Segments of the registry: at most `SEGMENT * SEGMENTS` worlds over a server's run.
const SEGMENTS: usize = 64;

/// One dimension: its key (`minecraft:the_nether`), the key of its dimension type and what the
/// server needs of that type.
#[derive(Debug)]
struct Dimension {
    id: String,
    kind: String,
    facts: DimensionFacts,
    /// `DimensionType.defaultClock`: the index of its world clock.
    default_clock: Option<usize>,
    /// The seed of its world (an extra world's is known once its folder is read).
    seed: AtomicI64,
    /// The folder of an extra world (relative to the server folder); `None` for the
    /// dimensions of the default world.
    folder: Option<String>,
    loaded: AtomicBool,
}

type Segment = [OnceLock<Dimension>; SEGMENT];

#[derive(Debug)]
struct Registry {
    segments: [OnceLock<Box<Segment>>; SEGMENTS],
    /// Registered slots.
    len: AtomicUsize,
    /// Serializes registrations.
    adding: Mutex<()>,
}

/// The dimensions of a server in tick order: the overworld, the nether and the end, then the
/// others, then the extra worlds. Cheap to clone; clones share the registry.
#[derive(Clone, Debug)]
pub struct Dimensions(Arc<Registry>);

/// The environment of an extra world: which of Vanilla's dimension types it has (Bukkit's
/// `World.Environment`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Environment {
    /// `minecraft:overworld`.
    Normal,
    /// `minecraft:the_nether`.
    Nether,
    /// `minecraft:the_end`.
    TheEnd,
}

impl Environment {
    /// The dimension type key.
    pub fn kind(self) -> &'static str {
        match self {
            Environment::Normal => "minecraft:overworld",
            Environment::Nether => "minecraft:the_nether",
            Environment::TheEnd => "minecraft:the_end",
        }
    }

    /// The environment of a dimension type key; `None` for other types.
    pub fn of_kind(kind: &str) -> Option<Environment> {
        match kind {
            "minecraft:overworld" => Some(Environment::Normal),
            "minecraft:the_nether" => Some(Environment::Nether),
            "minecraft:the_end" => Some(Environment::TheEnd),
            _ => None,
        }
    }

    /// From its name: `normal`, `nether` or `the_end` (Bukkit's names, any case).
    pub fn parse(name: &str) -> Option<Environment> {
        match name.trim().to_ascii_lowercase().as_str() {
            "normal" | "overworld" => Some(Environment::Normal),
            "nether" | "the_nether" => Some(Environment::Nether),
            "the_end" | "end" => Some(Environment::TheEnd),
            _ => None,
        }
    }

    /// Its name as [`Environment::parse`] reads it.
    pub fn name(self) -> &'static str {
        match self {
            Environment::Normal => "normal",
            Environment::Nether => "nether",
            Environment::TheEnd => "the_end",
        }
    }
}

impl Dimensions {
    /// The dimensions `(key, dimension type)` in tick order, with the facts of their types from
    /// `packs` (Vanilla's overworld values without packs).
    pub(crate) fn new(
        dimensions: Vec<(String, String)>,
        packs: Option<&LoadedPacks>,
        seed: i64,
    ) -> Self {
        let this = Dimensions(Arc::new(Registry {
            segments: std::array::from_fn(|_| OnceLock::new()),
            len: AtomicUsize::new(0),
            adding: Mutex::new(()),
        }));
        for (id, kind) in dimensions {
            let _ = this.register(&id, &kind, None, packs, seed);
        }
        this
    }

    /// Vanilla's three dimensions with their own dimension types.
    pub fn vanilla() -> Self {
        Self::new(
            crate::server::VANILLA_DIMENSIONS
                .iter()
                .map(|d| ((*d).to_owned(), (*d).to_owned()))
                .collect(),
            None,
            0,
        )
    }

    fn slot(&self, index: usize) -> Option<&Dimension> {
        self.0.segments.get(index / SEGMENT)?.get()?[index % SEGMENT].get()
    }

    fn get(&self, world: WorldId) -> Option<&Dimension> {
        self.slot(world.index())
    }

    /// Adds a dimension (not yet loaded unless it belongs to the default world, `folder`
    /// `None`) or finds the unloaded slot of an extra world with this key again. Fails when
    /// the key is loaded, its slot has another dimension type, or the registry is full.
    pub(crate) fn register(
        &self,
        id: &str,
        kind: &str,
        folder: Option<&str>,
        packs: Option<&LoadedPacks>,
        seed: i64,
    ) -> Result<WorldId, String> {
        let _adding = self.0.adding.lock().unwrap_or_else(PoisonError::into_inner);
        let len = self.0.len.load(Ordering::Acquire);
        if let Some(index) = (0..len).find(|&i| self.slot(i).is_some_and(|d| d.id == id)) {
            let world = WorldId(u16::try_from(index).map_err(|e| e.to_string())?);
            let existing = self.get(world).ok_or("missing slot")?;
            if existing.loaded.load(Ordering::Acquire) || existing.folder.is_none() {
                return Err(format!("world {id} is already loaded"));
            }
            if existing.kind != kind || existing.folder.as_deref() != folder {
                return Err(format!(
                    "world {id} was loaded before as {} in {}; restart the server to load it \
                     differently",
                    existing.kind,
                    existing.folder.as_deref().unwrap_or("?")
                ));
            }
            existing.seed.store(seed, Ordering::Relaxed);
            return Ok(world);
        }
        if len >= SEGMENT * SEGMENTS {
            return Err(format!("no more than {} worlds", SEGMENT * SEGMENTS));
        }
        let world = WorldId(u16::try_from(len).map_err(|e| e.to_string())?);
        let (facts, default_clock) = type_facts(packs, kind);
        let segment = self.0.segments[len / SEGMENT]
            .get_or_init(|| Box::new(std::array::from_fn(|_| OnceLock::new())));
        let _ = segment[len % SEGMENT].set(Dimension {
            id: id.to_owned(),
            kind: kind.to_owned(),
            facts,
            default_clock,
            seed: AtomicI64::new(seed),
            folder: folder.map(str::to_owned),
            loaded: AtomicBool::new(folder.is_none()),
        });
        self.0.len.store(len + 1, Ordering::Release);
        Ok(world)
    }

    /// Marks an extra world loaded or unloaded.
    pub(crate) fn set_loaded(&self, world: WorldId, loaded: bool) {
        if let Some(d) = self.get(world) {
            d.loaded.store(loaded, Ordering::Release);
        }
    }

    /// The number of slots, loaded or not: every [`WorldId`] is below it.
    pub fn len(&self) -> usize {
        self.0.len.load(Ordering::Acquire)
    }

    /// Whether there are none (never on a running server).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether a world is loaded.
    pub fn is_loaded(&self, world: WorldId) -> bool {
        self.get(world)
            .is_some_and(|d| d.loaded.load(Ordering::Acquire))
    }

    /// The key of a world's dimension (also of an unloaded extra world).
    pub fn name(&self, world: WorldId) -> Option<&str> {
        self.get(world).map(|d| d.id.as_str())
    }

    /// The key of a world's dimension, the overworld's for an unknown world.
    pub fn name_or_overworld(&self, world: WorldId) -> &str {
        self.name(world).unwrap_or("minecraft:overworld")
    }

    /// The key of a world's dimension type.
    pub fn kind(&self, world: WorldId) -> Option<&str> {
        self.get(world).map(|d| d.kind.as_str())
    }

    /// `logicalHeight` of the dimension type of the world with dimension key `dimension`
    /// (384, the overworld's, for an unknown key).
    pub fn logical_height_of(&self, dimension: &str) -> i32 {
        (0..self.len())
            .filter_map(|i| self.slot(i))
            .find(|d| d.id == dimension)
            .map_or(384, |d| d.facts.logical_height)
    }

    /// What the server needs of a world's dimension type.
    pub fn facts(&self, world: WorldId) -> Option<DimensionFacts> {
        self.get(world).map(|d| d.facts)
    }

    /// The default clock of a world's dimension type (`getDefaultClock`).
    pub fn default_clock(&self, world: WorldId) -> Option<usize> {
        self.get(world).and_then(|d| d.default_clock)
    }

    /// The seed of a world.
    pub fn seed(&self, world: WorldId) -> Option<i64> {
        self.get(world).map(|d| d.seed.load(Ordering::Relaxed))
    }

    /// The folder of an extra world; `None` for the default world's dimensions.
    pub fn folder(&self, world: WorldId) -> Option<&str> {
        self.get(world).and_then(|d| d.folder.as_deref())
    }

    /// The environment of an extra world (Bukkit portals and respawns go by it); `None` for
    /// the default world's dimensions.
    pub fn extra_environment(&self, world: WorldId) -> Option<Environment> {
        let d = self.get(world)?;
        d.folder.as_ref()?;
        Environment::of_kind(&d.kind)
    }

    /// The loaded world of a dimension key.
    pub fn world(&self, dimension: &str) -> Option<WorldId> {
        self.all()
            .find(|&w| self.name(w) == Some(dimension))
            .filter(|&w| self.is_loaded(w))
    }

    /// Every slot, loaded or not.
    fn all(&self) -> impl Iterator<Item = WorldId> + '_ {
        (0..self.len())
            .filter_map(|i| u16::try_from(i).ok())
            .map(WorldId)
    }

    /// The loaded worlds in tick order.
    pub fn worlds(&self) -> impl Iterator<Item = WorldId> + '_ {
        self.all().filter(|&w| self.is_loaded(w))
    }

    /// The dimension keys of the loaded worlds in tick order.
    pub fn names(&self) -> impl Iterator<Item = &str> + '_ {
        self.worlds().filter_map(|w| self.name(w))
    }

    /// `(world, key, dimension type)` of every loaded world in tick order.
    pub fn iter(&self) -> impl Iterator<Item = (WorldId, &str, &str)> + '_ {
        self.worlds()
            .filter_map(|w| self.get(w).map(|d| (w, d.id.as_str(), d.kind.as_str())))
    }
}

/// What the server needs of the dimension type `kind` and the index of its default clock.
fn type_facts(packs: Option<&LoadedPacks>, kind: &str) -> (DimensionFacts, Option<usize>) {
    let json: Option<Value> = packs
        .and_then(|p| p.registry("minecraft:dimension_type"))
        .and_then(|r| r.get(kind))
        .and_then(|e| serde_json::from_str(e.json.get()).ok());
    let field = |key: &str| json.as_ref().and_then(|v| v.get(key));
    let flag = |key: &str| field(key).and_then(Value::as_bool).unwrap_or(false);
    let facts = DimensionFacts {
        coordinate_scale: field("coordinate_scale")
            .and_then(Value::as_f64)
            .unwrap_or(1.0),
        logical_height: field("logical_height")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            // Without the registry: the Vanilla dimension types' heights.
            .unwrap_or(match kind {
                "minecraft:the_nether" => 128,
                "minecraft:the_end" => 256,
                _ => 384,
            }),
        has_ceiling: flag("has_ceiling"),
        has_ender_dragon_fight: flag("has_ender_dragon_fight"),
        ..environment_facts(packs, kind, json.as_ref())
    };
    // A clock's index is its position in the world clock registry (`Clocks::index`).
    let clock = field("default_clock")
        .and_then(Value::as_str)
        .and_then(|c| {
            packs?
                .registry("minecraft:world_clock")?
                .entries()
                .iter()
                .position(|e| e.id == c)
        });
    (facts, clock)
}

/// The environment of a dimension type: its light rules, `gameplay` attributes and timelines.
/// Without the registry: the values of Vanilla's dimension types.
fn environment_facts(
    packs: Option<&LoadedPacks>,
    kind: &str,
    json: Option<&Value>,
) -> DimensionFacts {
    let mut facts = vanilla_environment(kind);
    let Some(json) = json else {
        return facts;
    };
    let field = |key: &str| json.get(key);
    let attribute = |name: &str| field("attributes").and_then(|a| a.get(name));
    let int = |v: &Value| v.as_i64().and_then(|v| i32::try_from(v).ok());
    facts.has_sky_light = field("has_skylight")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    facts.has_fixed_time = field("has_fixed_time")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    #[allow(clippy::cast_possible_truncation)]
    {
        facts.ambient_light = field("ambient_light")
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as f32;
        facts.sky_light_level = attribute("minecraft:gameplay/sky_light_level")
            .and_then(Value::as_f64)
            .map_or(15.0, |v| v.clamp(0.0, 15.0) as f32);
    }
    facts.monster_block_light_limit = field("monster_spawn_block_light_limit")
        .and_then(int)
        .unwrap_or(0);
    facts.monster_light_test = match field("monster_spawn_light_level") {
        Some(Value::Number(n)) => {
            let v = int(&Value::Number(n.clone())).unwrap_or(0);
            (v, v)
        }
        Some(p) => {
            let p = p.get("value").unwrap_or(p);
            (
                p.get("min_inclusive").and_then(int).unwrap_or(0),
                p.get("max_inclusive").and_then(int).unwrap_or(0),
            )
        }
        None => (0, 0),
    };
    let flag =
        |name: &str, default: bool| attribute(name).and_then(Value::as_bool).unwrap_or(default);
    facts.nether_portal_spawns_piglins =
        flag("minecraft:gameplay/nether_portal_spawns_piglin", false);
    facts.can_start_raid = flag("minecraft:gameplay/can_start_raid", true);
    facts.piglins_zombify = flag("minecraft:gameplay/piglins_zombify", true);
    let mut timelines = DimensionTimelines::default();
    let mut add = |id: &str| match id {
        "minecraft:day" => timelines.day = true,
        "minecraft:moon" => timelines.moon = true,
        "minecraft:early_game" => timelines.early_game = true,
        _ => {}
    };
    let mut entry = |s: &str| match s.strip_prefix('#') {
        Some(tag) => packs
            .and_then(|p| p.tags("minecraft:timeline"))
            .and_then(|t| t.get(tag))
            .into_iter()
            .flatten()
            .for_each(|id| add(id)),
        None => add(s),
    };
    match field("timelines") {
        Some(Value::String(s)) => entry(s),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).for_each(&mut entry),
        _ => {}
    }
    facts.timelines = timelines;
    facts
}

/// The environment of Vanilla's dimension types, for servers without data packs.
fn vanilla_environment(kind: &str) -> DimensionFacts {
    let overworld = DimensionFacts {
        coordinate_scale: 1.0,
        logical_height: 384,
        has_ceiling: false,
        has_ender_dragon_fight: false,
        has_sky_light: true,
        has_fixed_time: false,
        ambient_light: 0.0,
        monster_block_light_limit: 0,
        monster_light_test: (0, 7),
        sky_light_level: 15.0,
        nether_portal_spawns_piglins: true,
        can_start_raid: true,
        piglins_zombify: true,
        timelines: DimensionTimelines {
            day: true,
            moon: true,
            early_game: true,
        },
    };
    match kind {
        "minecraft:the_nether" => DimensionFacts {
            has_sky_light: false,
            has_fixed_time: true,
            ambient_light: 0.1,
            monster_block_light_limit: 15,
            monster_light_test: (7, 7),
            sky_light_level: 4.0,
            nether_portal_spawns_piglins: false,
            can_start_raid: false,
            piglins_zombify: false,
            timelines: DimensionTimelines::default(),
            ..overworld
        },
        "minecraft:the_end" => DimensionFacts {
            has_fixed_time: true,
            ambient_light: 0.25,
            monster_light_test: (15, 15),
            nether_portal_spawns_piglins: false,
            timelines: DimensionTimelines::default(),
            ..overworld
        },
        _ => overworld,
    }
}

/// The facts of dimension type `kind` (Vanilla's values without data packs).
pub(crate) fn facts_of(packs: Option<&LoadedPacks>, kind: &str) -> DimensionFacts {
    type_facts(packs, kind).0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The environment follows the dimension type's data, not its key (#316): a custom type
    /// with the day timeline and its own light rules, and Vanilla's End without data packs.
    #[test]
    fn environment_from_the_dimension_type() {
        let json: Value = serde_json::json!({
            "ambient_light": 0.5,
            "has_skylight": true,
            "monster_spawn_block_light_limit": 3,
            "monster_spawn_light_level": {"type": "minecraft:uniform", "min_inclusive": 2, "max_inclusive": 9},
            "attributes": {
                "minecraft:gameplay/sky_light_level": 10.0,
                "minecraft:gameplay/can_start_raid": false,
                "minecraft:gameplay/nether_portal_spawns_piglin": true
            },
            "timelines": ["minecraft:day"]
        });
        let f = environment_facts(None, "example:lobby", Some(&json));
        assert_eq!(f.ambient_light, 0.5);
        assert_eq!(f.monster_block_light_limit, 3);
        assert_eq!(f.monster_light_test, (2, 9));
        assert_eq!(f.sky_light_level, 10.0);
        assert!(!f.can_start_raid && f.nether_portal_spawns_piglins && f.piglins_zombify);
        assert!(f.timelines.day && !f.timelines.moon);
        let end = facts_of(None, "minecraft:the_end");
        assert!(end.has_sky_light && !end.timelines.day);
        assert_eq!(
            (end.ambient_light, end.monster_light_test),
            (0.25, (15, 15))
        );
    }

    /// `logicalHeight` comes from the dimension type (chorus fruit clamp, I1-04 of #272).
    #[test]
    fn logical_height_by_dimension_type() {
        let dims = Dimensions::vanilla();
        assert_eq!(dims.logical_height_of("minecraft:overworld"), 384);
        assert_eq!(dims.logical_height_of("minecraft:the_nether"), 128);
        assert_eq!(dims.logical_height_of("minecraft:the_end"), 256);
        dims.register(
            "minecraft:caves",
            "minecraft:the_nether",
            Some("caves"),
            None,
            0,
        )
        .unwrap();
        assert_eq!(dims.logical_height_of("minecraft:caves"), 128);
    }

    #[test]
    fn extra_worlds_keep_their_index() {
        let dims = Dimensions::vanilla();
        assert_eq!(dims.worlds().count(), 3);
        let lobby = dims
            .register(
                "minecraft:lobby",
                "minecraft:overworld",
                Some("lobby"),
                None,
                0,
            )
            .unwrap();
        assert_eq!(lobby, WorldId(3));
        assert!(!dims.is_loaded(lobby));
        assert_eq!(dims.world("minecraft:lobby"), None);
        dims.set_loaded(lobby, true);
        assert_eq!(dims.world("minecraft:lobby"), Some(lobby));
        assert_eq!(dims.extra_environment(lobby), Some(Environment::Normal));
        assert!(
            dims.register(
                "minecraft:lobby",
                "minecraft:overworld",
                Some("lobby"),
                None,
                0
            )
            .is_err()
        );
        dims.set_loaded(lobby, false);
        assert_eq!(dims.names().count(), 3);
        assert_eq!(
            dims.register(
                "minecraft:lobby",
                "minecraft:overworld",
                Some("lobby"),
                None,
                0
            ),
            Ok(lobby)
        );
        assert!(
            dims.register(
                "minecraft:lobby",
                "minecraft:the_nether",
                Some("lobby"),
                None,
                0
            )
            .is_err()
        );
        assert!(
            dims.register("minecraft:overworld", "minecraft:overworld", None, None, 0)
                .is_err()
        );
        let more: Vec<WorldId> = (0..40)
            .map(|i| {
                dims.register(
                    &format!("minecraft:w{i}"),
                    "minecraft:the_end",
                    Some("w"),
                    None,
                    0,
                )
                .unwrap()
            })
            .collect();
        assert_eq!(more.last(), Some(&WorldId(43)));
        assert_eq!(dims.name(WorldId(43)), Some("minecraft:w39"));
    }
}
