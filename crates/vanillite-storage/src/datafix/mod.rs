//! Data fixers: records of older Minecraft versions upgraded to this server's data version when
//! they load, like Vanilla's `DataFixers` do at runtime (chunks in `ChunkMap.upgradeChunkTag`,
//! entity chunks in `EntityStorage`, player data in `PlayerDataStorage`).
//!
//! Every fix of Vanilla's fixer list from [`OLDEST_DATA_VERSION`] (1.20) up to this version
//! that changes world data is reimplemented here: entities, block entities, item stacks, data
//! components, text components, block states and chunks. Fixes run in Vanilla's order, one
//! schema version after another, only those newer than the record's `DataVersion`; a record
//! that is already current is not touched (the callers check [`is_old`] first).
//!
//! Vanilla's fixers are typed: each one rewrites a type (an item stack, an entity, …) wherever
//! the schema says that type occurs. Here every kind of object has one walker that runs the
//! object's own fixes of every version step first (moving and creating nested objects like
//! Vanilla's fix of that step does) and then walks the nested objects at their current places,
//! starting from the same data version. Fixes of an object that read nested objects (empty item
//! checks, item ids) accept them in every format they had since 1.20.
//!
//! Not covered here: `level.dat`, saved data (raids, scoreboard, tickets, map data), options,
//! advancements, stats, structure templates and the file layout fixes of 26.1 (moved by
//! [`crate::import`]).

// Version keys are written `<data version>_<sub version>`, like Vanilla's schema numbers.
#![allow(clippy::inconsistent_digit_grouping)]

mod block_entity;
mod entity;
mod item;
mod tables;
mod text;

use std::borrow::Cow;

use vanillite_data::version::DATA_VERSION;
use vanillite_nbt::{Compound, List, Tag};

pub use entity::upgrade_player;

/// Oldest data version upgraded: 1.20 (3463). Chunks of older versions are refused.
pub const OLDEST_DATA_VERSION: i32 = 3463;

/// Whether a record of `data_version` needs the fixers (`DataVersion` missing counts as 0).
#[inline]
pub fn is_old(data_version: i64) -> bool {
    data_version < i64::from(DATA_VERSION)
}

/// The fix context: the version key (`data version * 10 + sub version`, like
/// `DataFixUtils.makeKey`) the data was written with.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ctx {
    from: i32,
    /// The object's own fixes up to this key already ran (nested data of legacy item tags is
    /// fixed together with its item until 1.20.5); its nested objects start at `from` again.
    own_done: i32,
}

impl Ctx {
    /// The context of data written with `data_version`.
    pub(crate) fn new(data_version: i64) -> Ctx {
        let version = i32::try_from(data_version.clamp(0, i64::from(i32::MAX / 10))).unwrap_or(0);
        Ctx {
            from: version * 10,
            own_done: 0,
        }
    }

    /// The context of data that already had the fixes up to the version key `key`.
    fn at_least(self, key: i32) -> Ctx {
        Ctx {
            from: self.from.max(key),
            own_done: 0,
        }
    }

    /// The context of an object whose own fixes up to `key` already ran.
    fn own_done(self, key: i32) -> Ctx {
        Ctx {
            own_done: key,
            ..self
        }
    }

    /// The context of the nested objects.
    fn child(self) -> Ctx {
        Ctx {
            own_done: 0,
            ..self
        }
    }

    /// Whether the fix of the version key `key` (e.g. `3818_5`) runs.
    #[inline]
    fn runs(self, key: i32) -> bool {
        self.from.max(self.own_done) < key
    }
}

/// Every version key of a fix, in order. Each walker runs its own fixes of these keys.
const STEPS: &[i32] = &[
    3564_0, 3564_1, 3568_0, 3683_0, 3685_0, 3692_0, 3800_0, 3803_0, 3808_0, 3808_1, 3808_2, 3809_0,
    3812_0, 3813_0, 3814_0, 3818_0, 3818_1, 3818_2, 3818_4, 3818_5, 3818_6, 3820_0, 3825_0, 3828_0,
    3833_0, 3945_0, 4054_0, 4055_0, 4059_0, 4061_0, 4064_0, 4067_0, 4068_0, 4081_0, 4173_0, 4175_0,
    4176_0, 4181_0, 4187_0, 4290_0, 4291_0, 4292_0, 4293_0, 4294_0, 4296_0, 4299_0, 4300_0, 4301_0,
    4303_0, 4305_0, 4306_0, 4307_0, 4312_0, 4314_0, 4420_0, 4424_0, 4535_0, 4537_0, 4541_0, 4548_0,
    4649_0, 4763_0, 4885_0, 4888_0, 4996_0, 4996_1, 4997_0, 5002_0, 5006_0, 5007_0, 5008_0, 5009_0,
    5012_0, 5013_0, 5014_0, 5016_0,
];

/// The steps that run for data of `cx`.
fn steps(cx: Ctx) -> impl Iterator<Item = i32> {
    STEPS.iter().copied().filter(move |&key| cx.runs(key))
}

/// Upgrades an entity chunk record (`entities/`: `DataVersion`, `Position`, `Entities`) of an
/// older version in place and sets the current `DataVersion`.
pub fn upgrade_entity_chunk(root: &mut Compound) {
    let cx = Ctx::new(data_version(root));
    if let Some(entities) = list_mut(root, "Entities") {
        for entity in entities {
            entity::entity_tree(entity, cx);
        }
    }
    root.insert("DataVersion", DATA_VERSION);
}

/// Upgrades a chunk record of an older version in place (`dimension` is the chunk's dimension
/// key, Vanilla's datafixing context) and sets the current `DataVersion`.
pub fn upgrade_chunk(root: &mut Compound, dimension: &str) {
    let cx = Ctx::new(data_version(root));
    block_entity::chunk(root, dimension, cx);
    root.insert("DataVersion", DATA_VERSION);
}

/// The `DataVersion` of a record, 0 without one.
pub fn data_version(root: &Compound) -> i64 {
    root.get("DataVersion").and_then(Tag::as_i64).unwrap_or(0)
}

// Helpers on NBT values, with the semantics of DataFixerUpper's `Dynamic` on `NbtOps`.

/// `NamespacedSchema.ensureNamespaced`: `minecraft:` for ids without a namespace.
fn ns(id: &str) -> Cow<'_, str> {
    if id.contains(':') || !valid_path(id) {
        Cow::Borrowed(id)
    } else {
        Cow::Owned(format!("minecraft:{id}"))
    }
}

fn valid_path(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'.' | b'/'))
}

fn get_str<'a>(c: &'a Compound, key: &str) -> Option<&'a str> {
    c.get(key).and_then(Tag::as_str)
}

/// The namespaced string id of `key`, empty if there is none.
fn id_of(c: &Compound, key: &str) -> String {
    get_str(c, key).map_or_else(String::new, |id| ns(id).into_owned())
}

fn compound_mut<'a>(c: &'a mut Compound, key: &str) -> Option<&'a mut Compound> {
    match c.get_mut(key) {
        Some(Tag::Compound(inner)) => Some(inner),
        _ => None,
    }
}

fn list_mut<'a>(c: &'a mut Compound, key: &str) -> Option<&'a mut Vec<Tag>> {
    match c.get_mut(key) {
        Some(Tag::List(list)) => Some(&mut list.0),
        _ => None,
    }
}

fn list<'a>(c: &'a Compound, key: &str) -> &'a [Tag] {
    match c.get(key) {
        Some(Tag::List(list)) => &list.0,
        _ => &[],
    }
}

/// `Dynamic.renameField`.
fn rename(c: &mut Compound, from: &str, to: &str) {
    if let Some(value) = c.remove(from) {
        c.insert(to, value);
    }
}

/// `Dynamic.renameAndFixField`.
fn rename_and_fix(c: &mut Compound, from: &str, to: &str, fix: impl FnOnce(Tag) -> Tag) {
    if let Some(value) = c.remove(from) {
        c.insert(to, fix(value));
    }
}

/// `Dynamic.update`: `fix` the value of `key` if there is one.
fn update(c: &mut Compound, key: &str, fix: impl FnOnce(&mut Tag)) {
    if let Some(value) = c.get_mut(key) {
        fix(value);
    }
}

/// A number as `f64` (`Dynamic.asNumber`).
fn number(tag: &Tag) -> Option<f64> {
    match *tag {
        Tag::Byte(v) => Some(f64::from(v)),
        Tag::Short(v) => Some(f64::from(v)),
        Tag::Int(v) => Some(f64::from(v)),
        #[allow(clippy::cast_precision_loss)] // Java's `Number.doubleValue`.
        Tag::Long(v) => Some(v as f64),
        Tag::Float(v) => Some(f64::from(v)),
        Tag::Double(v) => Some(v),
        _ => None,
    }
}

/// `Dynamic.asInt(default)`: Java's `Number.intValue` of any number.
fn int_or(tag: Option<&Tag>, default: i32) -> i32 {
    match tag {
        #[allow(clippy::cast_possible_truncation)] // Java's narrowing `intValue`.
        Some(Tag::Long(v)) => *v as i32,
        #[allow(clippy::cast_possible_truncation)] // Java's `(int)` of a double: saturating.
        Some(tag) => number(tag).map_or(default, |v| v as i32),
        None => default,
    }
}

/// `Dynamic.asFloat(default)`.
#[allow(clippy::cast_possible_truncation)] // Java's `floatValue`.
fn float_or(tag: Option<&Tag>, default: f32) -> f32 {
    match tag {
        Some(Tag::Float(v)) => *v,
        Some(tag) => number(tag).map_or(default, |v| v as f32),
        None => default,
    }
}

/// `Dynamic.asDouble(default)`.
fn double_or(tag: Option<&Tag>, default: f64) -> f64 {
    tag.and_then(number).unwrap_or(default)
}

/// `Dynamic.asBoolean(default)`: a number is true unless it is 0.
fn bool_or(tag: Option<&Tag>, default: bool) -> bool {
    tag.and_then(number).map_or(default, |v| v != 0.0)
}

/// `ExtraDataFixUtils.fixBlockPos`: `{X, Y, Z}` to an int array, other values unchanged.
fn fix_block_pos(tag: Tag) -> Tag {
    let Tag::Compound(c) = &tag else { return tag };
    match (
        c.get("X").and_then(number),
        c.get("Y").and_then(number),
        c.get("Z").and_then(number),
    ) {
        #[allow(clippy::cast_possible_truncation)]
        (Some(x), Some(y), Some(z)) => Tag::IntArray(vec![x as i32, y as i32, z as i32]),
        _ => tag,
    }
}

/// `ExtraDataFixUtils.fixInlineBlockPos`.
fn fix_inline_block_pos(c: &mut Compound, x: &str, y: &str, z: &str, to: &str) {
    if let (Some(px), Some(py), Some(pz)) = (
        c.get(x).and_then(number),
        c.get(y).and_then(number),
        c.get(z).and_then(number),
    ) {
        for key in [x, y, z] {
            c.remove(key);
        }
        #[allow(clippy::cast_possible_truncation)]
        c.insert(to, Tag::IntArray(vec![px as i32, py as i32, pz as i32]));
    }
}

/// `ExtraDataFixUtils.dyeColorIdToName`.
fn dye_color(id: i32) -> &'static str {
    const COLORS: [&str; 16] = [
        "white",
        "orange",
        "magenta",
        "light_blue",
        "yellow",
        "lime",
        "pink",
        "gray",
        "light_gray",
        "cyan",
        "purple",
        "blue",
        "brown",
        "green",
        "red",
        "black",
    ];
    usize::try_from(id)
        .ok()
        .and_then(|i| COLORS.get(i))
        .copied()
        .unwrap_or("white")
}

/// Equality of NBT values like Java's `Tag.equals`: compounds regardless of entry order.
fn tag_eq(a: &Tag, b: &Tag) -> bool {
    match (a, b) {
        (Tag::Compound(a), Tag::Compound(b)) => compound_eq(a, b),
        (Tag::List(a), Tag::List(b)) => {
            a.0.len() == b.0.len() && a.0.iter().zip(&b.0).all(|(a, b)| tag_eq(a, b))
        }
        _ => a == b,
    }
}

fn compound_eq(a: &Compound, b: &Compound) -> bool {
    let distinct = |c: &Compound| {
        let mut names: Vec<&str> = c.iter().map(|(n, _)| n).collect();
        names.sort_unstable();
        names.dedup();
        names.len()
    };
    distinct(a) == distinct(b)
        && a.iter().all(|(name, value)| {
            b.get(name)
                .is_some_and(|other| tag_eq(a.get(name).unwrap_or(value), other))
        })
}

/// An empty compound value.
fn empty() -> Tag {
    Tag::Compound(Compound::new())
}

/// A list value.
fn list_of(items: Vec<Tag>) -> Tag {
    Tag::List(List(items))
}

/// Walks the block state compounds of a list (`palette`).
fn block_states(tags: &mut [Tag], cx: Ctx) {
    for tag in tags {
        if let Tag::Compound(state) = tag {
            block_state(state, cx);
        }
    }
}

/// A block state (`{Name, Properties}`, since 26.2 `{id, properties}`).
fn block_state(c: &mut Compound, cx: Ctx) {
    for key in steps(cx) {
        match key {
            3692_0 => rename_block_state(c, |name| {
                (name == "minecraft:grass").then_some("minecraft:short_grass")
            }),
            4294_0 => block_property(
                c,
                "minecraft:creaking_heart",
                "active",
                "creaking_heart_state",
                |v| if v == "true" { "awake" } else { "uprooted" }.to_owned(),
            ),
            4305_0 => block_property(
                c,
                "minecraft:test_block",
                "test_block_mode",
                "mode",
                str::to_owned,
            ),
            4541_0 => rename_block_state(c, |name| {
                (name == "minecraft:chain").then_some("minecraft:iron_chain")
            }),
            // `BlockStateFieldNamesFix`.
            5006_0 => {
                rename(c, "Name", "id");
                rename(c, "Properties", "properties");
            }
            _ => {}
        }
    }
}

/// `LegacyBlockRenameFix` of a block state: the namespaced `Name`.
fn rename_block_state(c: &mut Compound, renames: impl Fn(&str) -> Option<&'static str>) {
    if let Some(Tag::String(name)) = c.get_mut("Name")
        && let Some(new) = renames(&ns(name))
    {
        *name = new.to_owned();
    }
}

/// A block name (`BLOCK_NAME`): `LegacyBlockRenameFix` of the steps that rename blocks.
fn block_name(name: &mut String, cx: Ctx) {
    for key in steps(cx) {
        let new = match key {
            3692_0 => (ns(name) == "minecraft:grass").then_some("minecraft:short_grass"),
            4541_0 => (ns(name) == "minecraft:chain").then_some("minecraft:iron_chain"),
            _ => None,
        };
        if let Some(new) = new {
            new.clone_into(name);
        }
    }
}

/// `LegacyBlockPropertyRenameAndFix`.
fn block_property(
    c: &mut Compound,
    block: &str,
    from: &str,
    to: &str,
    fix: impl FnOnce(&str) -> String,
) {
    if get_str(c, "Name").is_some_and(|name| ns(name) == block)
        && let Some(properties) = compound_mut(c, "Properties")
        && let Some(value) = properties.remove(from)
    {
        let value = fix(value.as_str().unwrap_or(""));
        properties.insert(to, value);
    }
}

#[cfg(test)]
mod tests;
