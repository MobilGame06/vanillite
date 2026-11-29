//! Java items <-> Bedrock items (generated `items.bin` per palette, see `data/README.md`) and
//! the Bedrock item stack formats.

use soulshale_data::item::ItemId;
use soulshale_protocol::item::ItemStack;

use soulshale_protocol::components::ids;

use crate::io::{self, Reader, Result};

/// The entries of a little-endian NBT compound (Bedrock item user data), without the end tag.
#[derive(Debug, Default)]
struct Nbt(Vec<u8>);

/// Bedrock NBT strings are length-prefixed with a `u16`.
fn nbt_str(out: &mut Vec<u8>, s: &str) {
    let mut end = s.len().min(usize::from(u16::MAX));
    while !s.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    let s = s.get(..end).unwrap_or("");
    out.extend_from_slice(&u16::try_from(s.len()).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

impl Nbt {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn head(&mut self, kind: u8, name: &str) {
        self.0.push(kind);
        nbt_str(&mut self.0, name);
    }

    fn byte(&mut self, name: &str, v: u8) {
        self.head(1, name);
        self.0.push(v);
    }

    fn int(&mut self, name: &str, v: i32) {
        self.head(3, name);
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn short(&mut self, name: &str, v: i16) {
        self.head(2, name);
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn long(&mut self, name: &str, v: i64) {
        self.head(4, name);
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn string(&mut self, name: &str, v: &str) {
        self.head(8, name);
        nbt_str(&mut self.0, v);
    }

    /// `display`: the shown name and lore lines.
    fn display(&mut self, name: Option<&str>, lore: &[String]) {
        self.head(10, "display");
        let mut inner = Nbt::default();
        if let Some(name) = name {
            inner.string("Name", name);
        }
        if !lore.is_empty() {
            inner.head(9, "Lore");
            inner.0.push(8);
            inner
                .0
                .extend_from_slice(&i32::try_from(lore.len()).unwrap_or(0).to_le_bytes());
            for line in lore {
                nbt_str(&mut inner.0, line);
            }
        }
        self.0.extend_from_slice(&inner.0);
        self.0.push(0);
    }

    fn byte_array(&mut self, name: &str, v: &[u8]) {
        self.head(7, name);
        self.0
            .extend_from_slice(&i32::try_from(v.len()).unwrap_or(0).to_le_bytes());
        self.0.extend_from_slice(v);
    }

    fn compound(&mut self, name: &str, c: &Nbt) {
        self.head(10, name);
        self.0.extend_from_slice(&c.0);
        self.0.push(0);
    }

    fn compounds(&mut self, name: &str, list: &[Nbt]) {
        self.head(9, name);
        self.0.push(10);
        self.0
            .extend_from_slice(&i32::try_from(list.len()).unwrap_or(0).to_le_bytes());
        for c in list {
            self.0.extend_from_slice(&c.0);
            self.0.push(0);
        }
    }

    /// `pages`: a list of `{photoname: "", text}` compounds.
    fn pages<'a>(&mut self, pages: impl ExactSizeIterator<Item = String> + 'a) {
        self.head(9, "pages");
        self.0.push(10);
        self.0
            .extend_from_slice(&i32::try_from(pages.len()).unwrap_or(0).to_le_bytes());
        for text in pages {
            let mut page = Nbt::default();
            page.string("photoname", "");
            page.string("text", &text);
            self.0.extend_from_slice(&page.0);
            self.0.push(0);
        }
    }
}

/// Most pages a book shows on Bedrock (Java written books hold at most 100 pages too).
const MAX_PAGES: usize = 100;

/// Reads a `Filterable<String>` and returns the raw string.
fn filterable_string(r: &mut soulshale_protocol::codec::Reader<'_>) -> Option<String> {
    let raw = r.string(32767).ok()?.to_owned();
    if r.u8().ok()? != 0 {
        r.string(32767).ok()?;
    }
    Some(raw)
}

/// The pages of `writable_book_content` (raw text).
pub fn writable_pages(stack: &ItemStack) -> Vec<String> {
    let Some(value) = stack.component(ids::WRITABLE_BOOK_CONTENT) else {
        return Vec::new();
    };
    let mut r = soulshale_protocol::codec::Reader::new(value);
    let Ok(n) = r.len_prefix("book pages", MAX_PAGES, 2) else {
        return Vec::new();
    };
    (0..n).map_while(|_| filterable_string(&mut r)).collect()
}

/// Bedrock enchantment ids by name (`Enchantment` ids of the Bedrock protocol).
const BEDROCK_ENCHANTMENTS: &[&str] = &[
    "protection",
    "fire_protection",
    "feather_falling",
    "blast_protection",
    "projectile_protection",
    "thorns",
    "respiration",
    "depth_strider",
    "aqua_affinity",
    "sharpness",
    "smite",
    "bane_of_arthropods",
    "knockback",
    "fire_aspect",
    "looting",
    "efficiency",
    "silk_touch",
    "unbreaking",
    "fortune",
    "power",
    "punch",
    "flame",
    "infinity",
    "luck_of_the_sea",
    "lure",
    "frost_walker",
    "mending",
    "binding_curse",
    "vanishing_curse",
    "impaling",
    "riptide",
    "loyalty",
    "channeling",
    "multishot",
    "piercing",
    "quick_charge",
    "soul_speed",
    "swift_sneak",
    "wind_burst",
    "density",
    "breach",
    "lunge",
];

/// The Bedrock enchantment id of a Java enchantment (`minecraft:sharpness`).
pub fn bedrock_enchantment(java: &str) -> Option<u8> {
    let name = java.strip_prefix("minecraft:")?;
    BEDROCK_ENCHANTMENTS
        .iter()
        .position(|&n| n == name)
        .and_then(|i| u8::try_from(i).ok())
}

/// Java enchantment registry ids -> Bedrock enchantment ids, from the synchronised
/// `minecraft:enchantment` registry of the server (data packs may add or reorder entries), and
/// the server's [`Tags`]. Cheap to clone.
#[derive(Debug, Default, Clone)]
pub struct Enchantments {
    ids: std::sync::Arc<[Option<u8>]>,
    tags: std::sync::Arc<Tags>,
}

impl Enchantments {
    pub fn from_names(names: &[String]) -> Self {
        Self::default().with_names(names)
    }

    /// The same tags with the enchantments of a (new) registry.
    pub fn with_names(&self, names: &[String]) -> Self {
        Self {
            ids: names.iter().map(|n| bedrock_enchantment(n)).collect(),
            tags: self.tags.clone(),
        }
    }

    /// The same enchantments with the server's tags.
    pub fn with_tags(&self, tags: std::sync::Arc<Tags>) -> Self {
        Self {
            ids: self.ids.clone(),
            tags,
        }
    }

    pub fn tags(&self) -> &Tags {
        &self.tags
    }

    /// The Bedrock id of a Java enchantment registry id.
    pub fn bedrock(&self, java: i32) -> Option<u8> {
        self.ids.get(usize::try_from(java).ok()?).copied().flatten()
    }

    /// The Java registry id of a Bedrock enchantment id.
    pub fn java(&self, bedrock: u8) -> Option<i32> {
        let i = self.ids.iter().position(|&b| b == Some(bedrock))?;
        i32::try_from(i).ok()
    }
}

/// Most tags and entries per tag kept from `update_tags`.
const MAX_TAGS: usize = 4096;
const MAX_TAG_ENTRIES: usize = 4096;

/// The server's tags the item translation needs (`update_tags`): block tags for the
/// can-place-on and can-break lists and the bundle items (`minecraft:bundles`, their contents
/// are a Bedrock container). One copy is shared by all sessions with the same tags.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tags {
    blocks: rustc_hash::FxHashMap<Box<str>, Box<[u16]>>,
    bundles: Box<[u16]>,
}

impl Tags {
    /// The tags of an `update_tags` packet; `None` if it has no block or item tags.
    pub fn from_update(
        registries: &[soulshale_protocol::packets::common::RegistryTags],
    ) -> Option<Self> {
        let find = |name: &str| registries.iter().find(|r| r.registry.as_str() == name);
        let (blocks, items) = (find("minecraft:block"), find("minecraft:item"));
        if blocks.is_none() && items.is_none() {
            return None;
        }
        let ids = |e: &[i32]| -> Box<[u16]> {
            e.iter()
                .take(MAX_TAG_ENTRIES)
                .filter_map(|&i| u16::try_from(i).ok())
                .collect()
        };
        Some(Self {
            blocks: blocks
                .map(|r| {
                    r.tags
                        .iter()
                        .take(MAX_TAGS)
                        .map(|t| (Box::from(t.name.as_str()), ids(&t.entries.0)))
                        .collect()
                })
                .unwrap_or_default(),
            bundles: items
                .and_then(|r| {
                    r.tags
                        .iter()
                        .find(|t| t.name.as_str() == "minecraft:bundles")
                })
                .map(|t| ids(&t.entries.0))
                .unwrap_or_default(),
        })
    }

    /// Whether a Java item is a bundle.
    pub fn is_bundle(&self, item: u16) -> bool {
        self.bundles.contains(&item)
    }
}

/// Bedrock goat horn metadata -> Java instrument.
const GOAT_HORNS: [&str; 8] = [
    "minecraft:ponder_goat_horn",
    "minecraft:sing_goat_horn",
    "minecraft:seek_goat_horn",
    "minecraft:feel_goat_horn",
    "minecraft:admire_goat_horn",
    "minecraft:call_goat_horn",
    "minecraft:yearn_goat_horn",
    "minecraft:dream_goat_horn",
];

/// The Java components of a creative item variant (`creative_java.bin`, kind and data).
fn creative_components(
    stack: &mut ItemStack,
    kind: u8,
    data: &[u8],
    enchantments: &Enchantments,
) -> Option<()> {
    use soulshale_nbt::{Compound, Tag};
    use soulshale_protocol::codec::write_varint;
    use soulshale_protocol::components_nbt::RegistryNames;
    let mut v = Vec::with_capacity(8);
    let first = i32::from(*data.first()?);
    let component = match kind {
        1 => {
            let name = BEDROCK_POTIONS.get(usize::try_from(first).ok()?)?;
            let id = soulshale_data::registry::POTION.id(&format!("minecraft:{name}"))?;
            v.push(1);
            write_varint(&mut v, i32::from(id));
            v.extend_from_slice(&[0, 0, 0]);
            ids::POTION_CONTENTS
        }
        2 => {
            let pairs: Vec<(i32, i32)> = data
                .get(1..)?
                .as_chunks::<2>()
                .0
                .iter()
                .filter_map(|&[e, l]| Some((enchantments.java(e)?, i32::from(l))))
                .collect();
            write_varint(&mut v, i32::try_from(pairs.len()).ok()?);
            for (e, l) in pairs {
                write_varint(&mut v, e);
                write_varint(&mut v, l);
            }
            ids::STORED_ENCHANTMENTS
        }
        3 if data.len() > 1 => {
            // Flight, explosion count, explosions.
            let mut rest = data.get(2..)?;
            let explosions = (0..*data.get(1)?)
                .map(|_| java_explosion(&mut rest))
                .collect::<Option<Vec<_>>>()?;
            let tag = Tag::Compound(
                Compound::new()
                    .with("flight_duration", i8::try_from(first).ok()?)
                    .with("explosions", soulshale_nbt::List(explosions)),
            );
            return set_java(stack, ids::FIREWORKS, &tag);
        }
        3 => {
            write_varint(&mut v, first);
            v.push(0);
            ids::FIREWORKS
        }
        6 => {
            let tag = java_explosion(&mut &data[..])?;
            return set_java(stack, ids::FIREWORK_EXPLOSION, &tag);
        }
        7 => {
            let (effect, duration) = *STEW_EFFECTS.get(usize::try_from(first).ok()?)?;
            let entry = Compound::new()
                .with("id", format!("minecraft:{effect}"))
                .with("duration", duration);
            let tag = Tag::List(soulshale_nbt::List(vec![Tag::Compound(entry)]));
            return set_java(stack, ids::SUSPICIOUS_STEW_EFFECTS, &tag);
        }
        8 => {
            // The ominous banner (`Raid.getBannerComponentPatch`).
            let layers = OMINOUS_LAYERS
                .iter()
                .map(|(pattern, colour)| {
                    Tag::Compound(
                        Compound::new()
                            .with("pattern", format!("minecraft:{pattern}"))
                            .with("color", *colour),
                    )
                })
                .collect();
            set_java(
                stack,
                ids::BANNER_PATTERNS,
                &Tag::List(soulshale_nbt::List(layers)),
            )?;
            let name = Compound::new().with("translate", "block.minecraft.ominous_banner");
            set_java(stack, ids::ITEM_NAME, &Tag::Compound(name))?;
            return set_java(stack, ids::RARITY, &Tag::from("uncommon"));
        }
        4 => {
            let name = GOAT_HORNS.get(usize::try_from(first).ok()?)?;
            let id = soulshale_protocol::item::InstalledRegistries
                .entry_id("minecraft:instrument", name)?;
            write_varint(&mut v, i32::try_from(id).ok()?.checked_add(1)?);
            ids::INSTRUMENT
        }
        5 => {
            write_varint(&mut v, first);
            ids::OMINOUS_BOTTLE_AMPLIFIER
        }
        _ => return None,
    };
    stack.set_component(component, v.into_boxed_slice());
    Some(())
}

/// Java effects and durations of the Bedrock suspicious stews (by metadata: the flower's
/// `suspiciousStewEffect` and seconds × 20).
const STEW_EFFECTS: [(&str, i32); 13] = [
    ("night_vision", 100),
    ("jump_boost", 100),
    ("weakness", 140),
    ("blindness", 220),
    ("poison", 220),
    ("saturation", 7),
    ("saturation", 7),
    ("wither", 140),
    ("regeneration", 140),
    ("fire_resistance", 60),
    ("night_vision", 100),
    ("blindness", 220),
    ("nausea", 140),
];

/// The layers of the ominous banner.
const OMINOUS_LAYERS: [(&str, &str); 8] = [
    ("rhombus", "cyan"),
    ("stripe_bottom", "light_gray"),
    ("stripe_center", "gray"),
    ("border", "light_gray"),
    ("stripe_middle", "black"),
    ("half_horizontal", "light_gray"),
    ("circle", "light_gray"),
    ("border", "black"),
];

/// Sets a component of `stack` from its Java NBT form.
fn set_java(stack: &mut ItemStack, component: u16, tag: &soulshale_nbt::Tag) -> Option<()> {
    let wire = soulshale_protocol::components_nbt::from_nbt(
        component,
        tag,
        &soulshale_protocol::item::InstalledRegistries,
    )
    .ok()?;
    stack.patch_mut().set(component, wire);
    Some(())
}

/// A firework explosion of `creative_java.bin` (shape, flags: 1 trail, 2 twinkle, then colour
/// and fade counts with Bedrock dye indices) as Java NBT.
fn java_explosion(data: &mut &[u8]) -> Option<soulshale_nbt::Tag> {
    use soulshale_nbt::{Compound, Tag};
    fn next(data: &mut &[u8]) -> Option<u8> {
        let (&b, rest) = data.split_first()?;
        *data = rest;
        Some(b)
    }
    fn colours(data: &mut &[u8]) -> Option<Vec<i32>> {
        let n = next(data)?;
        (0..n)
            .map(|_| {
                let rgb = *FIREWORK_COLOURS.get(usize::from(next(data)?))?;
                i32::try_from(rgb).ok()
            })
            .collect()
    }
    let shape = *SHAPES.get(usize::from(next(data)?))?;
    let flags = next(data)?;
    let main = colours(data)?;
    let fades = colours(data)?;
    Some(Tag::Compound(
        Compound::new()
            .with("shape", shape)
            .with("colors", main)
            .with("fade_colors", fades)
            .with("has_trail", i8::from(flags & 1 != 0))
            .with("has_twinkle", i8::from(flags & 2 != 0)),
    ))
}

/// The Bedrock goat horn metadata of a stack's `instrument`.
fn goat_horn(stack: &ItemStack) -> Option<u16> {
    use soulshale_protocol::components_nbt::RegistryNames;
    let mut r = soulshale_protocol::codec::Reader::new(stack.component(ids::INSTRUMENT)?);
    let id = usize::try_from(r.varint().ok()?.checked_sub(1)?).ok()?;
    let name =
        soulshale_protocol::item::InstalledRegistries.entry_name("minecraft:instrument", id)?;
    let i = GOAT_HORNS.iter().position(|&n| n == name)?;
    u16::try_from(i).ok()
}

/// Bedrock potion ids (item metadata of potions; tipped arrows add one) by Java potion name.
const BEDROCK_POTIONS: &[&str] = &[
    "water",
    "mundane",
    "long_mundane",
    "thick",
    "awkward",
    "night_vision",
    "long_night_vision",
    "invisibility",
    "long_invisibility",
    "leaping",
    "long_leaping",
    "strong_leaping",
    "fire_resistance",
    "long_fire_resistance",
    "swiftness",
    "long_swiftness",
    "strong_swiftness",
    "slowness",
    "long_slowness",
    "water_breathing",
    "long_water_breathing",
    "healing",
    "strong_healing",
    "harming",
    "strong_harming",
    "poison",
    "long_poison",
    "strong_poison",
    "regeneration",
    "long_regeneration",
    "strong_regeneration",
    "strength",
    "long_strength",
    "strong_strength",
    "weakness",
    "long_weakness",
    "wither",
    "turtle_master",
    "long_turtle_master",
    "strong_turtle_master",
    "slow_falling",
    "long_slow_falling",
    "strong_slowness",
    "wind_charged",
    "weaving",
    "oozing",
    "infested",
];

/// The Bedrock potion id of a stack's `potion_contents` (`None`: no base potion).
fn potion(stack: &ItemStack) -> Option<u16> {
    let mut r = soulshale_protocol::codec::Reader::new(stack.component(ids::POTION_CONTENTS)?);
    if r.u8().ok()? == 0 {
        return None;
    }
    let id = u16::try_from(r.varint().ok()?).ok()?;
    let name = soulshale_data::registry::POTION
        .name(id)?
        .strip_prefix("minecraft:")?;
    let i = BEDROCK_POTIONS.iter().position(|&n| n == name)?;
    u16::try_from(i).ok()
}

/// Java `DyeColor.getFireworkColor` in Bedrock dye order (black, red, ..., white): Bedrock
/// firework colours are dye indices.
const FIREWORK_COLOURS: [u32; 16] = [
    0x1E_1B1B, 0xB3_312C, 0x3B_511A, 0x51_301A, 0x25_3192, 0x7B_2FBE, 0x28_7697, 0xAB_ABAB,
    0x43_4343, 0xD8_8198, 0x41_CD34, 0xDE_CF2A, 0x66_89D3, 0xC3_54CD, 0xEB_8844, 0xF0_F0F0,
];

/// Firework explosion shapes in id order (Java and Bedrock agree).
const SHAPES: [&str; 5] = ["small_ball", "large_ball", "star", "creeper", "burst"];

/// Bedrock suspicious stew metadata (the flower) by Java effect.
const STEWS: [(&str, u16); 10] = [
    ("night_vision", 0),
    ("jump_boost", 1),
    ("weakness", 2),
    ("blindness", 3),
    ("poison", 4),
    ("saturation", 5),
    ("wither", 7),
    ("regeneration", 8),
    ("fire_resistance", 9),
    ("nausea", 12),
];

/// The Bedrock dye index of the firework colour nearest to `rgb`.
fn firework_colour(rgb: u32) -> u8 {
    u8::try_from(crate::num::nearest_colour(rgb, &FIREWORK_COLOURS)).unwrap_or(15)
}

/// A component of a stack as Java NBT (as `/data` shows it).
fn java_nbt(stack: &ItemStack, component: u16) -> Option<soulshale_nbt::Tag> {
    soulshale_protocol::components_nbt::to_nbt(
        component,
        stack.component(component)?,
        &soulshale_protocol::item::InstalledRegistries,
    )
    .ok()
}

fn ints(tag: Option<&soulshale_nbt::Tag>) -> Vec<u32> {
    use soulshale_nbt::Tag;
    let as_u32 = |v: i32| u32::from_ne_bytes(v.to_ne_bytes());
    match tag {
        Some(Tag::IntArray(v)) => v.iter().take(64).map(|&v| as_u32(v)).collect(),
        Some(Tag::List(l)) => {
            l.0.iter()
                .take(64)
                .filter_map(|t| t.as_i64().and_then(|v| i32::try_from(v).ok()))
                .map(as_u32)
                .collect()
        }
        _ => Vec::new(),
    }
}

/// A `FireworkExplosion` as Bedrock explosion compound, and its colours.
fn explosion(tag: &soulshale_nbt::Tag) -> Option<(Nbt, Vec<u32>)> {
    let c = tag.as_compound()?;
    let shape = c
        .get("shape")
        .and_then(soulshale_nbt::Tag::as_str)
        .unwrap_or("small_ball");
    let shape = SHAPES.iter().position(|&s| s == shape).unwrap_or(0);
    let colours = ints(c.get("colors"));
    let fades = ints(c.get("fade_colors"));
    let flag = |k: &str| {
        c.get(k)
            .and_then(soulshale_nbt::Tag::as_i64)
            .is_some_and(|v| v != 0)
    };
    let mut e = Nbt::default();
    e.byte("FireworkType", u8::try_from(shape).unwrap_or(0));
    e.byte_array(
        "FireworkColor",
        &colours
            .iter()
            .map(|&c| firework_colour(c))
            .collect::<Vec<_>>(),
    );
    e.byte_array(
        "FireworkFade",
        &fades
            .iter()
            .map(|&c| firework_colour(c))
            .collect::<Vec<_>>(),
    );
    e.byte("FireworkFlicker", u8::from(flag("has_twinkle")));
    e.byte("FireworkTrail", u8::from(flag("has_trail")));
    Some((e, colours))
}

/// Bedrock banner pattern layers (`Patterns`) of a stack's `banner_patterns`.
fn banner_layers(stack: &ItemStack) -> Vec<Nbt> {
    use soulshale_nbt::Tag;
    let Some(Tag::List(list)) = java_nbt(stack, ids::BANNER_PATTERNS) else {
        return Vec::new();
    };
    list.0
        .iter()
        .filter_map(Tag::as_compound)
        .take(16)
        .filter_map(|layer| {
            let pattern = match layer.get("pattern")? {
                Tag::String(name) => name.as_str(),
                Tag::Compound(inline) => inline.get("asset_id").and_then(Tag::as_str)?,
                _ => return None,
            };
            let code = crate::blockentity::bedrock_pattern(pattern)?;
            let colour = crate::blockentity::dye(layer.get("color").and_then(Tag::as_str)?)?;
            let mut l = Nbt::default();
            l.string("Pattern", code);
            l.int("Color", 15i32.saturating_sub(i32::try_from(colour).ok()?));
            Some(l)
        })
        .collect()
}

/// Fireworks, firework stars, banner patterns (banners and shields), armour trims.
fn decoration_tags(nbt: &mut Nbt, stack: &ItemStack, shield: bool) {
    use soulshale_nbt::Tag;
    if let Some(Tag::Compound(f)) = java_nbt(stack, ids::FIREWORKS) {
        let flight = f.get("flight_duration").and_then(Tag::as_i64).unwrap_or(0);
        let explosions: Vec<Nbt> = match f.get("explosions") {
            Some(Tag::List(l)) => {
                l.0.iter()
                    .take(256)
                    .filter_map(|e| Some(explosion(e)?.0))
                    .collect()
            }
            _ => Vec::new(),
        };
        let mut fireworks = Nbt::default();
        fireworks.compounds("Explosions", &explosions);
        fireworks.byte("Flight", u8::try_from(flight.clamp(0, 255)).unwrap_or(1));
        nbt.compound("Fireworks", &fireworks);
    }
    if let Some((e, colours)) = java_nbt(stack, ids::FIREWORK_EXPLOSION)
        .as_ref()
        .and_then(explosion)
    {
        nbt.compound("FireworksItem", &e);
        if !colours.is_empty() {
            // The star's tint: the average colour (`FireworkStarItem` on Java).
            let n = u32::try_from(colours.len()).unwrap_or(1);
            let avg = |s: u32| {
                colours
                    .iter()
                    .map(|c| c >> s & 0xFF)
                    .fold(0u32, u32::saturating_add)
                    .checked_div(n)
                    .unwrap_or(0)
            };
            let rgb = avg(16) << 16 | avg(8) << 8 | avg(0);
            nbt.int(
                "customColor",
                i32::from_ne_bytes((rgb | 0xFF00_0000).to_ne_bytes()),
            );
        }
    }
    let ominous = matches!(
        java_nbt(stack, ids::ITEM_NAME),
        Some(Tag::Compound(c)) if c.get("translate").and_then(Tag::as_str) == Some("block.minecraft.ominous_banner")
    );
    if ominous {
        nbt.int("Type", 1);
    } else {
        let layers = banner_layers(stack);
        if !layers.is_empty() {
            nbt.compounds("Patterns", &layers);
        }
    }
    if shield
        && let Some(base) = java_nbt(stack, ids::BASE_COLOR)
            .as_ref()
            .and_then(Tag::as_str)
            .and_then(crate::blockentity::dye)
    {
        nbt.int(
            "Base",
            15i32.saturating_sub(i32::try_from(base).unwrap_or(0)),
        );
    }
    if let Some(Tag::Compound(t)) = java_nbt(stack, ids::TRIM) {
        let name = |k: &str| match t.get(k) {
            Some(Tag::String(s)) => Some(s.strip_prefix("minecraft:").unwrap_or(s).to_owned()),
            Some(Tag::Compound(c)) => c
                .get("asset_name")
                .or_else(|| c.get("asset_id"))
                .or_else(|| c.get("palette_id"))
                .and_then(Tag::as_str)
                .map(|s| s.rsplit(['/', ':']).next().unwrap_or(s).to_owned()),
            _ => None,
        };
        if let (Some(material), Some(pattern)) = (name("material"), name("pattern")) {
            let mut trim = Nbt::default();
            trim.string("Material", &material);
            trim.string("Pattern", &pattern);
            nbt.compound("Trim", &trim);
        }
    }
}

/// The Bedrock metadata of a suspicious stew (the flower of its first effect).
fn stew(stack: &ItemStack) -> Option<u16> {
    use soulshale_nbt::Tag;
    let Some(Tag::List(effects)) = java_nbt(stack, ids::SUSPICIOUS_STEW_EFFECTS) else {
        return None;
    };
    let first = effects.0.first()?.as_compound()?.get("id")?.as_str()?;
    let name = first.strip_prefix("minecraft:").unwrap_or(first);
    STEWS.iter().find(|(e, _)| *e == name).map(|(_, m)| *m)
}

/// The Bedrock metadata of a firework star (the dye of its first colour).
fn star(stack: &ItemStack) -> Option<u16> {
    let tag = java_nbt(stack, ids::FIREWORK_EXPLOSION)?;
    let first = *ints(tag.as_compound()?.get("colors")).first()?;
    Some(u16::from(firework_colour(first)))
}

/// Most enchantments written per item.
const MAX_ENCHANTMENTS: usize = 64;

/// `ench`: the enchantments (or stored enchantments of a book) of a stack.
fn enchantment_tags(nbt: &mut Nbt, stack: &ItemStack, enchantments: &Enchantments) {
    // `enchantment_glint_override` true: Bedrock shows the glint for an `ench` list, also an
    // empty one. A false override cannot hide it without hiding the enchantments as well.
    let glint = stack
        .component(ids::ENCHANTMENT_GLINT_OVERRIDE)
        .is_some_and(|v| v.first() == Some(&1));
    let mut list = Vec::new();
    if let Some(raw) = stack
        .component(ids::ENCHANTMENTS)
        .filter(|v| v.first().is_some_and(|&n| n != 0))
        .or_else(|| stack.component(ids::STORED_ENCHANTMENTS))
    {
        let mut r = soulshale_protocol::codec::Reader::new(raw);
        let n = r
            .len_prefix("enchantments", MAX_ENCHANTMENTS, 2)
            .unwrap_or(0);
        for _ in 0..n {
            let (Ok(id), Ok(level)) = (r.varint(), r.varint()) else {
                break;
            };
            if let Some(b) = enchantments.bedrock(id) {
                list.push((b, i16::try_from(level).unwrap_or(i16::MAX)));
            }
        }
    }
    if !list.is_empty() || glint {
        ench_list(nbt, &list);
    }
}

/// The Bedrock `ench` list; an empty one shows the glint without enchantments.
fn ench_list(nbt: &mut Nbt, list: &[(u8, i16)]) {
    nbt.head(9, "ench");
    nbt.0.push(10);
    nbt.0
        .extend_from_slice(&i32::try_from(list.len()).unwrap_or(0).to_le_bytes());
    for &(id, lvl) in list {
        let mut e = Nbt::default();
        e.short("id", i16::from(id));
        e.short("lvl", lvl);
        nbt.0.extend_from_slice(&e.0);
        nbt.0.push(0);
    }
}

/// Most lore lines shown (Java allows 256).
const MAX_LORE: usize = 64;

/// The custom name and lore of a stack as Bedrock `display` tags.
fn display_tags(nbt: &mut Nbt, stack: &ItemStack, lore_component: Option<u16>) {
    use soulshale_protocol::codec::DecodeLimited;
    use soulshale_protocol::text::Component;
    let name = stack
        .component(ids::CUSTOM_NAME)
        .and_then(|v| {
            Component::decode_limited(&mut soulshale_protocol::codec::Reader::new(v), 1 << 18).ok()
        })
        .map(|c| c.plain());
    let mut lore = Vec::new();
    if let Some(v) = lore_component.and_then(|c| stack.component(c)) {
        let mut r = soulshale_protocol::codec::Reader::new(v);
        if let Ok(n) = r.len_prefix("lore", 256, 1) {
            for _ in 0..n.min(MAX_LORE) {
                match Component::decode_limited(&mut r, 1 << 18) {
                    Ok(line) => lore.push(line.plain()),
                    Err(_) => break,
                }
            }
        }
    }
    if name.is_some() || !lore.is_empty() {
        nbt.display(name.as_deref(), &lore);
    }
}

/// The Bedrock book tags of a writable or written book.
fn book_tags(nbt: &mut Nbt, stack: &ItemStack) {
    let Some((pages, written)) = book_content(stack) else {
        return;
    };
    nbt.pages(pages.into_iter());
    if let Some((title, author, generation)) = written {
        nbt.string("title", &title);
        nbt.string("author", &author);
        nbt.int("generation", generation);
        nbt.string("xuid", "");
    }
}

/// The pages (plain text) of a writable or written book, with title, author and generation of
/// a written one.
pub fn book_content(stack: &ItemStack) -> Option<BookContent> {
    use soulshale_protocol::codec::DecodeLimited;
    use soulshale_protocol::text::Component;
    if stack.component(ids::WRITABLE_BOOK_CONTENT).is_some() {
        return Some((writable_pages(stack), None));
    }
    let value = stack.component(ids::WRITTEN_BOOK_CONTENT)?;
    // `WrittenBookContent`: filterable title, author, generation, filterable component pages.
    let mut r = soulshale_protocol::codec::Reader::new(value);
    let (Some(title), Ok(author), Ok(generation)) = (
        filterable_string(&mut r),
        r.string(32767).map(str::to_owned),
        r.varint(),
    ) else {
        return None;
    };
    let n = r.len_prefix("book pages", 1 << 16, 2).ok()?;
    let mut pages = Vec::with_capacity(n.min(MAX_PAGES));
    for _ in 0..n {
        let Ok(page) = Component::decode_limited(&mut r, 2_097_152) else {
            break;
        };
        if r.u8().is_ok_and(|f| f != 0) && Component::decode_limited(&mut r, 2_097_152).is_err() {
            break;
        }
        if pages.len() < MAX_PAGES {
            pages.push(page.plain());
        }
    }
    Some((pages, Some((title, author, generation))))
}

/// Pages and, for written books, title, author and generation.
pub type BookContent = (Vec<String>, Option<(String, String, i32)>);

/// The item tables of one palette ([`crate::data::Palette::items`]).
#[derive(Debug)]
pub struct Items {
    /// Bedrock item id and metadata per Java item id.
    to_bedrock: Vec<(i16, u16)>,
    /// Java item per creative item network id - 1, with the kind and data of its components.
    creative: Vec<(u16, u8, Box<[u8]>)>,
    /// Bedrock block runtime id per Java item (0 for items that place no block).
    block: Vec<u32>,
    /// `minecraft:damage` component type id.
    damage_component: Option<u16>,
    /// `minecraft:lore` component type id.
    lore_component: Option<u16>,
    /// Bedrock item names by Bedrock item id (`item_registry`).
    names: rustc_hash::FxHashMap<i16, Box<str>>,
    /// Bedrock id of the shield (its user data carries the blocking tick).
    shield: i16,
    /// Java tipped arrow, potion, splash potion and lingering potion: their metadata is the
    /// Bedrock potion id (plus one for arrows).
    potion_items: [u16; 4],
    /// Bedrock id of `minecraft:lodestone_compass` (a Java compass with a lodestone target).
    lodestone_compass: i16,
}

/// The Bedrock item names of an `item_registry` body.
fn registry_names(body: &[u8]) -> rustc_hash::FxHashMap<i16, Box<str>> {
    let mut r = Reader::new(body);
    let mut names = rustc_hash::FxHashMap::default();
    let Ok(n) = r.len("items", 1 << 16) else {
        return names;
    };
    for _ in 0..n {
        let entry = (|| -> Result<(Box<str>, i16)> {
            let name = Box::from(r.string("item name", 256)?);
            let id = i16::from_le_bytes(r.array::<2>()?);
            r.bool()?;
            r.vari32()?;
            crate::nbt::skip_root(&mut r)?;
            Ok((name, id))
        })();
        match entry {
            Ok((name, id)) => {
                names.insert(id, name);
            }
            Err(_) => break,
        }
    }
    names
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    b.get(i..i.saturating_add(4))
        .and_then(|b| b.try_into().ok())
        .map_or(0, u32::from_le_bytes)
}

impl Items {
    /// Parses `items.bin` and `creative_java.bin` of a palette.
    pub(crate) fn parse(
        items: &[u8],
        creative_java: &[u8],
        registry: &[u8],
        blocks: &crate::data::Blocks,
    ) -> Items {
        let count = usize::try_from(u32_at(items, 0)).unwrap_or(0);
        let to_bedrock: Vec<(i16, u16)> = items
            .get(4..)
            .unwrap_or_default()
            .as_chunks::<4>()
            .0
            .iter()
            .take(count)
            .map(|c| {
                (
                    i16::from_le_bytes([c[0], c[1]]),
                    u16::from_le_bytes([c[2], c[3]]),
                )
            })
            .collect();
        let n = usize::try_from(u32_at(creative_java, 0)).unwrap_or(0);
        let mut creative = Vec::with_capacity(n);
        let mut at = 4usize;
        for _ in 0..n {
            let Some(&[a, b, kind, len]) = creative_java.get(at..at.saturating_add(4)) else {
                break;
            };
            let start = at.saturating_add(4);
            let end = start.saturating_add(usize::from(len));
            let data = creative_java.get(start..end).unwrap_or_default();
            creative.push((u16::from_le_bytes([a, b]), kind, Box::from(data)));
            at = end;
        }
        let block = (0..to_bedrock.len())
            .map(|java| {
                u16::try_from(java)
                    .ok()
                    .filter(|&j| usize::from(j) < soulshale_data::item::ITEMS.len())
                    .and_then(|j| ItemId(j).block())
                    .map_or(0, |b| {
                        let e = blocks.entry(u32::from(b.default_state().0));
                        u32::from(e & !crate::data::WATERLOGGED)
                    })
            })
            .collect();
        let components =
            soulshale_data::registry::Registry::by_name("minecraft:data_component_type");
        let damage_component = components.and_then(|r| r.id("minecraft:damage"));
        let lore_component = components.and_then(|r| r.id("minecraft:lore"));
        let shield = soulshale_data::registry::ITEM
            .id("minecraft:shield")
            .and_then(|j| to_bedrock.get(usize::from(j)))
            .map_or(0, |b| b.0);
        let item = |n: &str| soulshale_data::registry::ITEM.id(n).unwrap_or(u16::MAX);
        let potion_items = [
            item("minecraft:tipped_arrow"),
            item("minecraft:potion"),
            item("minecraft:splash_potion"),
            item("minecraft:lingering_potion"),
        ];
        let names = registry_names(registry);
        let lodestone_compass = names
            .iter()
            .find(|(_, n)| &***n == "minecraft:lodestone_compass")
            .map_or(0, |(&id, _)| id);
        Items {
            potion_items,
            to_bedrock,
            creative,
            block,
            damage_component,
            lore_component,
            names,
            shield,
            lodestone_compass,
        }
    }

    /// Bedrock item id and metadata of a Java item (0 = air for unknown items).
    #[inline]
    pub fn bedrock(&self, java: u16) -> (i16, u16) {
        self.to_bedrock
            .get(usize::from(java))
            .copied()
            .unwrap_or((0, 0))
    }

    /// The Bedrock name and metadata of a Java item.
    pub fn name(&self, java: u16) -> Option<(&str, u16)> {
        let (id, meta) = self.bedrock(java);
        (id != 0).then_some(())?;
        Some((self.names.get(&id)?, meta))
    }

    /// The Java stack (count 1) of a creative item network id, with the components of its
    /// variant (potion, enchanted book, ...).
    pub fn creative(&self, net_id: u32, enchantments: &Enchantments) -> Option<ItemStack> {
        let i = usize::try_from(net_id.checked_sub(1)?).ok()?;
        let (item, kind, data) = self.creative.get(i)?;
        let mut stack = ItemStack::new(*item, 1);
        if *kind != 0 {
            creative_components(&mut stack, *kind, data, enchantments);
        }
        Some(stack)
    }

    /// Number of Java items.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.to_bedrock.len()
    }

    /// Damage of a stack (`minecraft:damage`).
    fn damage(&self, stack: &ItemStack) -> Option<i32> {
        let raw = stack.component(self.damage_component?)?;
        soulshale_protocol::codec::Reader::new(raw).varint().ok()
    }

    /// The user data of a stack: NBT with the damage of tools, the `map_uuid` of filled maps
    /// and the pages, title and author of books.
    fn write_user_data(
        &self,
        out: &mut Vec<u8>,
        stack: &ItemStack,
        shield: bool,
        net_id: i32,
        enchantments: &Enchantments,
    ) {
        let mut nbt = Nbt::default();
        if net_id > 0 && enchantments.tags().is_bundle(stack.item) {
            // The contents are the Bedrock dynamic container of this id (the stack id).
            nbt.int("bundle_id", net_id);
        }
        if let Some(d) = self.damage(stack).filter(|&d| d > 0) {
            nbt.int("Damage", d);
        }
        book_tags(&mut nbt, stack);
        display_tags(&mut nbt, stack, self.lore_component);
        enchantment_tags(&mut nbt, stack, enchantments);
        decoration_tags(&mut nbt, stack, shield);
        if let Some(cost) = stack
            .component(ids::REPAIR_COST)
            .and_then(|v| soulshale_protocol::codec::Reader::new(v).varint().ok())
            .filter(|&c| c > 0)
        {
            nbt.int("RepairCost", cost);
        }
        if let Some(rgb) = stack
            .component(ids::DYED_COLOR)
            .and_then(|v| v.get(..4)?.try_into().ok())
            .map(i32::from_be_bytes)
        {
            nbt.int("customColor", rgb | i32::from_be_bytes([0xff, 0, 0, 0]));
        }
        if let Some(id) = stack
            .component(ids::MAP_ID)
            .and_then(|v| soulshale_protocol::codec::Reader::new(v).varint().ok())
        {
            nbt.long("map_uuid", i64::from(id));
            nbt.int("map_name_index", id);
            nbt.byte("map_display_players", 1);
        }
        if stack.component(ids::UNBREAKABLE).is_some() {
            nbt.byte("Unbreakable", 1);
        }
        self.charged_tags(&mut nbt, stack);
        if let Some(handle) = lodestone_target(stack).map(|(dim, pos)| tracking_handle(dim, pos)) {
            nbt.int("trackingHandle", handle);
        }
        let place_on = stack.component(ids::CAN_PLACE_ON);
        let can_break = stack.component(ids::CAN_BREAK);
        if nbt.is_empty() && place_on.is_none() && can_break.is_none() {
            // No NBT, no can-place-on and can-break lists, and the shield's blocking tick.
            io::write_bytes(out, if shield { &[0; 18] } else { &[0; 10] });
            return;
        }
        let mut user = Vec::with_capacity(nbt.0.len().saturating_add(16));
        if nbt.is_empty() {
            user.extend_from_slice(&0i16.to_le_bytes());
        } else {
            user.extend_from_slice(&(-1i16).to_le_bytes());
            user.push(1);
            user.extend_from_slice(&[0x0a, 0, 0]);
            user.extend_from_slice(&nbt.0);
            user.push(0);
        }
        for list in [place_on, can_break] {
            self.block_list(&mut user, list, enchantments.tags());
        }
        if shield {
            user.extend_from_slice(&[0; 8]);
        }
        io::write_bytes(out, &user);
    }

    /// `chargedItem` of a loaded crossbow (`charged_projectiles`): Bedrock shows it loaded.
    fn charged_tags(&self, nbt: &mut Nbt, stack: &ItemStack) {
        let Some(raw) = stack.component(ids::CHARGED_PROJECTILES) else {
            return;
        };
        let mut r = soulshale_protocol::codec::Reader::new(raw);
        if r.varint().unwrap_or(0) <= 0 {
            return;
        }
        let Ok(projectile) = ItemStack::decode_template(&mut r) else {
            return;
        };
        let Some((name, meta)) = self.name(projectile.item) else {
            return;
        };
        let mut charged = Nbt::default();
        charged.string("Name", name);
        charged.byte(
            "Count",
            u8::try_from(projectile.count.clamp(1, 64)).unwrap_or(1),
        );
        charged.short("Damage", i16::try_from(meta).unwrap_or(0));
        nbt.compound("chargedItem", &charged);
    }

    /// The can-place-on or can-break list of Bedrock block names of an `AdventureModePredicate`
    /// (`can_place_on`, `can_break`): blocks listed by id or by a tag of the server. Bedrock
    /// lists only block names: predicates with state properties allow the whole block (the
    /// Java server still decides), those with NBT or components end the list (as by Geyser).
    fn block_list(&self, out: &mut Vec<u8>, value: Option<&[u8]>, tags: &Tags) {
        let mut names: Vec<&str> = Vec::new();
        if let Some(v) = value {
            let mut r = soulshale_protocol::codec::Reader::new(v);
            let mut add = |block: soulshale_data::block::BlockId| {
                let name = self.block_name(block);
                if names.len() < MAX_BLOCK_LIST && !names.contains(&name) {
                    names.push(name);
                }
            };
            let _ = predicate_blocks(&mut r, |set| match set {
                BlockSet::Block(b) => add(b),
                BlockSet::Tag(tag) => {
                    for &id in tags.blocks.get(tag).map_or(&[][..], |l| l) {
                        if usize::from(id) < soulshale_data::block::BLOCKS.len() {
                            add(soulshale_data::block::BlockId(id));
                        }
                    }
                }
            });
        }
        out.extend_from_slice(&u32::try_from(names.len()).unwrap_or(0).to_le_bytes());
        for n in names {
            nbt_str(out, n);
        }
    }

    /// The Bedrock name of a Java block: the name of its item where it has one.
    fn block_name(&self, block: soulshale_data::block::BlockId) -> &str {
        let java = block.name();
        ItemId::by_name(java)
            .and_then(|i| self.name(i.0))
            .map_or(java, |(n, _)| n)
    }

    /// The Bedrock item of an `item_model` that names another Vanilla item: Bedrock shows that
    /// look (other models need a Bedrock resource pack). Only between items that place no
    /// block and are not eaten or worn, so the client predicts nothing the Java item would not.
    fn model_item(&self, stack: &ItemStack) -> Option<(i16, u16)> {
        let raw = stack.component(ids::ITEM_MODEL)?;
        let name = soulshale_protocol::codec::Reader::new(raw)
            .string(256)
            .ok()?;
        let model = ItemId::by_name(name).filter(|m| m.0 != stack.item)?;
        let plain = |i: ItemId| {
            usize::from(i.0) < soulshale_data::item::ITEMS.len() && {
                let info = i.info();
                info.block == u16::MAX
                    && info.food.is_none()
                    && info.consumable.is_none()
                    && info.equip_slot == 255
            }
        };
        if !plain(model) || !plain(ItemId(stack.item)) {
            return None;
        }
        Some(self.bedrock(model.0)).filter(|b| b.0 != 0)
    }

    /// Bedrock id, metadata and block runtime id of a stack; `None` for empty stacks.
    fn parts(&self, stack: &ItemStack) -> Option<(i16, u16, u32, u16)> {
        if stack.is_empty() {
            return None;
        }
        let count = u16::try_from(stack.count.clamp(0, 255)).unwrap_or(0);
        if let Some((id, meta)) = self.model_item(stack) {
            return Some((id, meta, 0, count));
        }
        let (id, mut meta) = self.bedrock(stack.item);
        if id == 0 {
            return None;
        }
        if let Some(p) = potion(stack) {
            if stack.item == self.potion_items[0] {
                meta = p.saturating_add(1);
            } else if self.potion_items[1..].contains(&stack.item) {
                meta = p;
            }
        } else if stack.item == soulshale_data::item::ids::GOAT_HORN.0 {
            meta = goat_horn(stack).unwrap_or(meta);
        } else if stack.item == soulshale_data::item::ids::OMINOUS_BOTTLE.0
            && let Some(raw) = stack.component(ids::OMINOUS_BOTTLE_AMPLIFIER)
        {
            let amplifier = soulshale_protocol::codec::Reader::new(raw)
                .varint()
                .unwrap_or(0);
            meta = u16::try_from(amplifier.clamp(0, 4)).unwrap_or(0);
        } else if stack.item == soulshale_data::item::ids::SUSPICIOUS_STEW.0 {
            meta = stew(stack).unwrap_or(meta);
        } else if stack.item == soulshale_data::item::ids::FIREWORK_STAR.0 {
            meta = star(stack).unwrap_or(meta);
        }
        let id = if self.lodestone_compass != 0
            && stack.item == soulshale_data::item::ids::COMPASS.0
            && stack.component(ids::LODESTONE_TRACKER).is_some()
        {
            self.lodestone_compass
        } else {
            id
        };
        let block = self
            .block
            .get(usize::from(stack.item))
            .copied()
            .unwrap_or(0);
        Some((id, meta, block, count))
    }

    /// Writes a stack as `ItemInstance` (inventories, equipment) with its stack network id.
    pub fn write_instance(
        &self,
        out: &mut Vec<u8>,
        stack: &ItemStack,
        net_id: i32,
        enchantments: &Enchantments,
    ) {
        let Some((id, meta, block, count)) = self.parts(stack) else {
            out.extend_from_slice(&[0; 8]);
            return;
        };
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        io::write_varu32(out, u32::from(meta));
        if net_id != 0 {
            out.push(1);
            io::write_vari32(out, net_id);
        } else {
            out.push(0);
        }
        io::write_varu32(out, block);
        self.write_user_data(out, stack, id == self.shield, net_id, enchantments);
    }

    /// Writes a stack as `ItemStack` (recipe outputs: no stack network id).
    pub fn write_stack(&self, out: &mut Vec<u8>, stack: &ItemStack) {
        let Some((id, meta, block, count)) = self.parts(stack) else {
            // Id, count, metadata, block runtime id and user data, all zero.
            out.extend_from_slice(&[0; 6]);
            return;
        };
        io::write_vari32(out, i32::from(id));
        out.extend_from_slice(&count.to_le_bytes());
        io::write_varu32(out, u32::from(meta));
        io::write_vari32(out, i32::try_from(block).unwrap_or(0));
        self.write_user_data(out, stack, id == self.shield, 0, &Enchantments::default());
    }
}

/// A block or a block tag of an `AdventureModePredicate`.
enum BlockSet<'a> {
    Block(soulshale_data::block::BlockId),
    Tag(&'a str),
}

/// Most block names of a can-place-on or can-break list.
const MAX_BLOCK_LIST: usize = 256;

/// Calls `f` with every block listed by id in an `AdventureModePredicate` (a list of
/// `BlockPredicate`s); stops at the first predicate with NBT or component matchers.
fn predicate_blocks(
    r: &mut soulshale_protocol::codec::Reader<'_>,
    mut f: impl FnMut(BlockSet<'_>),
) -> Option<()> {
    let n = r.varint().ok()?;
    for _ in 0..n.clamp(0, 64) {
        if r.u8().ok()? != 0 {
            // HolderSet: 0 = a tag, else ids + 1.
            let len = r.varint().ok()?;
            if len == 0 {
                f(BlockSet::Tag(r.string(32_767).ok()?));
            } else {
                for _ in 0..len.saturating_sub(1).clamp(0, 4096) {
                    let id = u16::try_from(r.varint().ok()?).ok()?;
                    let block = soulshale_data::block::BlockId(id);
                    if usize::from(id) < soulshale_data::block::BLOCKS.len() {
                        f(BlockSet::Block(block));
                    }
                }
            }
        }
        if r.u8().ok()? != 0 {
            // State properties: name, then an exact value or a range of optional bounds.
            for _ in 0..r.varint().ok()?.clamp(0, 64) {
                r.string(32_767).ok()?;
                if r.u8().ok()? != 0 {
                    r.string(32_767).ok()?;
                } else {
                    for _ in 0..2 {
                        if r.u8().ok()? != 0 {
                            r.string(32_767).ok()?;
                        }
                    }
                }
            }
        }
        // NBT, exact components and component predicates are not read further.
        if r.u8().ok()? != 0 || r.varint().ok()? != 0 || r.varint().ok()? != 0 {
            return None;
        }
    }
    Some(())
}

/// The target of a lodestone compass (`lodestone_tracker`): Bedrock dimension and position.
pub fn lodestone_target(stack: &ItemStack) -> Option<(i32, [i32; 3])> {
    if stack.item != soulshale_data::item::ids::COMPASS.0 {
        return None;
    }
    let mut r = soulshale_protocol::codec::Reader::new(stack.component(ids::LODESTONE_TRACKER)?);
    if r.u8().ok()? == 0 {
        return None;
    }
    let dim = match r.string(32_767).ok()? {
        "minecraft:the_nether" => 1,
        "minecraft:the_end" => 2,
        _ => 0,
    };
    let v = r.i64().ok()?;
    let x = i32::try_from(v >> 38).ok()?;
    let y = i32::try_from(v.wrapping_shl(52) >> 52).ok()?;
    let z = i32::try_from(v.wrapping_shl(26) >> 38).ok()?;
    Some((dim, [x, y, z]))
}

/// The Bedrock tracking handle of a lodestone target (the client asks for its position by it).
pub fn tracking_handle(dim: i32, pos: [i32; 3]) -> i32 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    (dim, pos).hash(&mut h);
    // Positive and non-zero: 0 is no handle.
    i32::try_from(h.finish() & 0x3fff_ffff).unwrap_or(0) | 1
}

/// An `ItemInstance` as read from the client (user data skipped).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Instance {
    pub id: i16,
    pub count: u16,
    pub meta: u32,
    pub net_id: i32,
}

/// Reads an `ItemInstance`.
pub fn read_instance(r: &mut Reader<'_>) -> Result<Instance> {
    let [a, b] = r.array::<2>()?;
    let id = i16::from_le_bytes([a, b]);
    if id == 0 {
        // Air: count, metadata, no stack id, block runtime id, empty user data.
        let _ = r.array::<2>()?;
        r.varu32()?;
        if r.bool()? {
            r.vari32()?;
        }
        r.varu32()?;
        r.bytes("item user data", 0)?;
        return Ok(Instance::default());
    }
    let count = u16::from_le_bytes(r.array::<2>()?);
    let meta = r.varu32()?;
    let net_id = if r.bool()? { r.vari32()? } else { 0 };
    let _block = r.varu32()?;
    r.bytes("item user data", 1 << 16)?;
    Ok(Instance {
        id,
        count,
        meta,
        net_id,
    })
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
mod tests {
    use super::*;

    fn java(name: &str) -> u16 {
        soulshale_data::registry::ITEM.id(name).unwrap()
    }

    #[test]
    fn potions_enchantments_and_colours_reach_bedrock() {
        let items = crate::Version::latest().palette.items();
        let potion_id = |n: &str| soulshale_data::registry::POTION.id(n).unwrap();
        let with = |item: &str, component: u16, value: Vec<u8>| {
            let mut s = ItemStack::new(java(item), 1);
            s.set_component(component, value.into_boxed_slice());
            s
        };
        // potion_contents: present, the potion id, no colour, no effects, no name.
        let contents = |p: &str| vec![1, u8::try_from(potion_id(p)).unwrap(), 0, 0, 0];
        let healing = with(
            "minecraft:potion",
            ids::POTION_CONTENTS,
            contents("minecraft:strong_healing"),
        );
        assert_eq!(items.parts(&healing).map(|p| p.1), Some(22));
        let arrow = with(
            "minecraft:tipped_arrow",
            ids::POTION_CONTENTS,
            contents("minecraft:poison"),
        );
        assert_eq!(items.parts(&arrow).map(|p| p.1), Some(26));

        // Enchantments through the server's registry order.
        let names: Vec<String> = ["minecraft:aqua_affinity", "minecraft:sharpness"]
            .map(String::from)
            .to_vec();
        let ench = Enchantments::from_names(&names);
        assert_eq!(ench.bedrock(1), Some(9));
        let sword = with("minecraft:diamond_sword", ids::ENCHANTMENTS, vec![1, 1, 5]);
        let mut out = Vec::new();
        items.write_instance(&mut out, &sword, 1, &ench);
        let tag = out.windows(4).position(|w| w == b"ench").expect("ench tag");
        // List of one compound: id 9 (sharpness), lvl 5.
        assert_eq!(out[tag + 4], 10);
        assert_eq!(out[tag + 5..tag + 9], 1i32.to_le_bytes());
        let id = out.windows(2).position(|w| w == b"id").unwrap();
        assert_eq!(out[id + 2..id + 4], 9i16.to_le_bytes());

        let boots = with(
            "minecraft:leather_boots",
            ids::DYED_COLOR,
            vec![0, 0x12, 0x34, 0x56],
        );
        let mut out = Vec::new();
        items.write_instance(&mut out, &boots, 1, &ench);
        let tag = out.windows(11).position(|w| w == b"customColor").unwrap();
        assert_eq!(out[tag + 11..tag + 15], [0x56, 0x34, 0x12, 0xff]);
    }

    #[test]
    fn fireworks_stars_and_stews_reach_bedrock() {
        let items = crate::Version::latest().palette.items();
        let ench = Enchantments::default();
        // A red star with a blue fade and a trail, as the creative entry builds it.
        let mut star = ItemStack::new(java("minecraft:firework_star"), 1);
        let data = [2, 1, 1, 1, 1, 4];
        assert!(creative_components(&mut star, 6, &data, &ench).is_some());
        assert_eq!(items.parts(&star).map(|p| p.1), Some(1));
        let mut out = Vec::new();
        items.write_instance(&mut out, &star, 1, &ench);
        assert!(out.windows(13).any(|w| w == b"FireworksItem"));
        let at = out.windows(13).position(|w| w == b"FireworkColor").unwrap();
        assert_eq!(out[at + 13..at + 18], [1, 0, 0, 0, 1]);

        let mut rocket = ItemStack::new(java("minecraft:firework_rocket"), 1);
        let data = [3, 1, 0, 0, 1, 15, 0];
        assert!(creative_components(&mut rocket, 3, &data, &ench).is_some());
        let mut out = Vec::new();
        items.write_instance(&mut out, &rocket, 1, &ench);
        let at = out.windows(6).position(|w| w == b"Flight").unwrap();
        assert_eq!(out[at + 6], 3);
        assert!(out.windows(10).any(|w| w == b"Explosions"));

        let mut stew = ItemStack::new(java("minecraft:suspicious_stew"), 1);
        assert!(creative_components(&mut stew, 7, &[8], &ench).is_some());
        assert_eq!(items.parts(&stew).map(|p| p.1), Some(8));
    }

    #[test]
    fn every_java_item_maps_to_a_bedrock_item() {
        for palette in [&crate::data::V26_40, &crate::data::V26_50] {
            let items = palette.items();
            for java in 1..items.len() {
                let java = u16::try_from(java).unwrap_or(0);
                assert_ne!(items.bedrock(java).0, 0, "{}", ItemId(java).name());
            }
        }
        let items = crate::data::V26_60.items();
        assert_eq!(items.len(), soulshale_data::item::ITEMS.len());
        for java in 1..items.len() {
            let java = u16::try_from(java).unwrap_or(0);
            let (id, _) = items.bedrock(java);
            assert_ne!(id, 0, "{} has no Bedrock item", ItemId(java).name());
        }
        // Round trips of plain items, block items carry their block.
        let stone = ItemId::by_name("minecraft:stone").map_or(0, |i| i.0);
        let (id, _) = items.bedrock(stone);
        assert_ne!(items.block.get(usize::from(stone)), Some(&0));
        assert!(!items.creative.is_empty());
        assert!(items.creative(1, &Enchantments::default()).is_some());
        // Creative potions and enchanted books carry their Java components.
        let ench = Enchantments::from_names(&["minecraft:protection".to_owned()]);
        let variants: Vec<ItemStack> = (1..=u32::try_from(items.creative.len()).unwrap_or(0))
            .filter_map(|n| items.creative(n, &ench))
            .collect();
        let healing = soulshale_data::registry::POTION
            .id("minecraft:healing")
            .unwrap();
        assert!(variants.iter().any(|s| {
            ItemId(s.item).name() == "minecraft:potion"
                && s.component(ids::POTION_CONTENTS)
                    == Some(&[1, u8::try_from(healing).unwrap(), 0, 0, 0][..])
        }));
        assert!(variants.iter().any(|s| {
            ItemId(s.item).name() == "minecraft:enchanted_book"
                && s.component(ids::STORED_ENCHANTMENTS) == Some(&[1, 0, 4][..])
        }));
        assert!(
            variants
                .iter()
                .any(|s| ItemId(s.item).name() == "minecraft:tipped_arrow")
        );
        let mut out = Vec::new();
        items.write_instance(
            &mut out,
            &ItemStack::new(stone, 5),
            7,
            &Enchantments::default(),
        );
        let i = read_instance(&mut Reader::new(&out)).unwrap_or_default();
        assert_eq!((i.id, i.count, i.net_id), (id, 5, 7));
    }
}
