//! What the steps below 1.20.5 (1.20 … 1.20.4 ↔ their successor) need beyond the shared step
//! code ([`crate::step`]), which calls into this module where a format broke:
//!
//! - 1.20.5: item stacks carry data components; before, a stack is an item, a count byte and an
//!   NBT tag (`display.Name`, `Enchantments`, …), into which the portable components
//!   ([`crate::portable`]) are written. The configuration sends one registry codec with every
//!   entry's data instead of data packs and entry names: the step answers the server's known
//!   packs in the client's place, so entries come by name, and fills in the older version's
//!   built-in data. The spawn info names the dimension type.
//! - 1.20.3: text components travel as NBT; before as JSON strings ([`json_text`]).
//! - 1.20.2: the configuration phase. A client before it goes from login straight to play and
//!   gets the registries with the login packet: the step answers the server's configuration in
//!   the client's place and sends what it collected with the server's login packet. Network
//!   NBT has a named root before.

use std::fmt::Write as _;

use crate::Result;
use crate::State;
use crate::chain::Ctx;
use crate::generated::{Cb, Sb};
use crate::io;
use crate::portable::Items;
use crate::table::{Legacy, Tables, similar};
use soulshale_nbt::{Compound, List, Tag};
use soulshale_protocol::Error;
use soulshale_protocol::codec::{Reader, write_str, write_varint};

/// 1.20.2 (configuration phase, nameless network NBT, chunk batches).
pub(crate) const V1_20_2: i32 = 764;
/// 1.20.3 (text components as NBT, scores, resource pack ids, explosion particles).
pub(crate) const V1_20_3: i32 = 765;
/// 1.20.5 (data components, data packs on the network, holders for many registries).
pub(crate) const V1_20_5: i32 = 766;

/// Chunks per tick a client before 1.20.2 asks for (it never answers chunk batches).
const LEGACY_CHUNKS_PER_TICK: f32 = 20.0;

/// The 1.20.5 recipe serializers the shared step sends below 1.21.2, by id.
const RECIPE_SERIALIZERS: &[&str] = &[
    "minecraft:crafting_shaped",
    "minecraft:crafting_shapeless",
    "minecraft:crafting_special_armordye",
    "minecraft:crafting_special_bookcloning",
    "minecraft:crafting_special_mapcloning",
    "minecraft:crafting_special_mapextending",
    "minecraft:crafting_special_firework_rocket",
    "minecraft:crafting_special_firework_star",
    "minecraft:crafting_special_firework_star_fade",
    "minecraft:crafting_special_tippedarrow",
    "minecraft:crafting_special_bannerduplicate",
    "minecraft:crafting_special_shielddecoration",
    "minecraft:crafting_special_shulkerboxcoloring",
    "minecraft:crafting_special_suspiciousstew",
    "minecraft:crafting_special_repairitem",
    "minecraft:smelting",
    "minecraft:blasting",
    "minecraft:smoking",
    "minecraft:campfire_cooking",
    "minecraft:stonecutting",
    "minecraft:smithing_transform",
    "minecraft:smithing_trim",
    "minecraft:crafting_decorated_pot",
];

/// What both halves of a step below 1.20.5 share (in [`crate::common::Registries`]).
#[derive(Debug, Default)]
pub(crate) struct Shared {
    /// Step 1.20.4 ↔ 1.20.5: the synchronised entries by name in the server's order.
    pub sent: Vec<(String, Vec<String>)>,
    /// Step 1.20.4 ↔ 1.20.5: the entries the client was sent, in its order.
    pub kept: Vec<(String, Vec<String>)>,
    /// Step 1.20.2 ↔ 1.20.3: the id of the resource pack pushed last.
    pub pack: [u8; 16],
}

impl Shared {
    fn names<'a>(list: &'a [(String, Vec<String>)], registry: &str) -> Option<&'a [String]> {
        list.iter()
            .find(|(r, _)| r == registry)
            .map(|(_, n)| n.as_slice())
    }

    /// The name of a synchronised entry by the server's id.
    pub(crate) fn sent_name(&self, registry: &str, id: i32) -> Option<&str> {
        Self::names(&self.sent, registry)?
            .get(usize::try_from(id).ok()?)
            .map(String::as_str)
    }

    /// The name of a synchronised entry by the client's id.
    pub(crate) fn kept_name(&self, registry: &str, id: i32) -> Option<&str> {
        Self::names(&self.kept, registry)?
            .get(usize::try_from(id).ok()?)
            .map(String::as_str)
    }
}

/// The clientbound state of a step below 1.20.5.
#[derive(Debug, Default)]
pub(crate) struct State1 {
    /// Step 1.20.4 ↔ 1.20.5: whether the server enforces secure chat (sent with the server
    /// data before 1.20.5).
    pub secure_chat: bool,
    /// Step 1.20.4 ↔ 1.20.5: `registry_data` collected until the next other packet.
    pub registries: Vec<(String, Vec<String>)>,
    /// Step 1.20.1 ↔ 1.20.2: the registry codec (network NBT of 1.20.2) for the login packet.
    pub codec: Option<Vec<u8>>,
    /// Step 1.20.1 ↔ 1.20.2: play packets (1.20.1) to send after the login packet.
    pub after_login: Vec<Vec<u8>>,
}

fn legacy(t: &Tables) -> Result<&'static Legacy> {
    t.legacy.ok_or(Error::Invalid("legacy tables"))
}

fn name_of<'a>(list: &[&'a str], id: i32) -> Option<&'a str> {
    list.get(usize::try_from(id).ok()?).copied()
}

fn budget() -> soulshale_nbt::Budget {
    soulshale_nbt::Budget::new(
        soulshale_nbt::read::NETWORK_QUOTA,
        soulshale_nbt::read::MAX_DEPTH,
    )
}

// ---- NBT ----

/// Reads one network NBT tag (nameless root).
pub(crate) fn read_tag(r: &mut Reader<'_>) -> Result<Option<Tag>> {
    let mut input = r.rest();
    let before = input.len();
    let tag = soulshale_nbt::read::read_network(&mut input, &mut budget())?;
    r.skip(before.saturating_sub(input.len()))?;
    Ok(tag)
}

/// Copies one network NBT tag; with `named` (a client before 1.20.2) it gets the empty root name
/// of the older format (only compounds were sent as roots then).
pub(crate) fn nbt(r: &mut Reader<'_>, out: &mut Vec<u8>, named: bool) -> Result<()> {
    if !named {
        return io::nbt(r, out);
    }
    let ty = r.clone().u8()?;
    let mut tag = Vec::new();
    io::nbt(r, &mut tag)?;
    match (ty, tag.split_first()) {
        (10, Some((_, payload))) => {
            out.extend_from_slice(&[10, 0, 0]);
            out.extend_from_slice(payload);
        }
        _ => out.push(0),
    }
    Ok(())
}

/// Copies one NBT tag of a client before 1.20.2 (named root) as a nameless network tag.
pub(crate) fn nbt_from_named(r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    let ty = r.u8()?;
    out.push(ty);
    if ty == 0 {
        return Ok(());
    }
    let name = usize::from(r.u16()?);
    r.skip(name)?;
    let mut typed = Vec::with_capacity(r.remaining().saturating_add(1));
    typed.push(ty);
    typed.extend_from_slice(r.rest());
    let len = soulshale_nbt::read::skip_network(&typed, &mut budget())?;
    io::bytes(r, out, len.saturating_sub(1))
}

fn write_tag(tag: Option<&Compound>, out: &mut Vec<u8>, named: bool) -> Result<()> {
    match tag {
        Some(c) if !c.is_empty() => {
            if named {
                out.extend_from_slice(&[10, 0, 0]);
                let mut t = Vec::new();
                soulshale_nbt::write::write_network_compound(c, &mut t)?;
                out.extend_from_slice(t.get(1..).unwrap_or_default());
            } else {
                soulshale_nbt::write::write_network_compound(c, out)?;
            }
        }
        _ => out.push(0),
    }
    Ok(())
}

// ---- text ----

/// Keys of text components whose values are booleans (bytes in NBT).
const BOOLEAN_KEYS: &[&str] = &[
    "bold",
    "italic",
    "underlined",
    "strikethrough",
    "obfuscated",
    "interpret",
];

/// A text component in NBT (1.20.3) as JSON text (before): a structural conversion that keeps
/// every field, with booleans and UUIDs in their JSON form.
pub(crate) fn json_text(tag: &Tag) -> String {
    let mut s = String::new();
    json_value(tag, None, &mut s);
    s
}

fn json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_number(v: f64, out: &mut String) {
    if v.is_finite() {
        let _ = write!(out, "{v}");
    } else {
        out.push('0');
    }
}

fn json_value(tag: &Tag, key: Option<&str>, out: &mut String) {
    match tag {
        Tag::Byte(b) if key.is_some_and(|k| BOOLEAN_KEYS.contains(&k)) => {
            out.push_str(if *b != 0 { "true" } else { "false" });
        }
        Tag::Byte(v) => {
            let _ = write!(out, "{v}");
        }
        Tag::Short(v) => {
            let _ = write!(out, "{v}");
        }
        Tag::Int(v) => {
            let _ = write!(out, "{v}");
        }
        Tag::Long(v) => {
            let _ = write!(out, "{v}");
        }
        Tag::Float(v) => json_number(f64::from(*v), out),
        Tag::Double(v) => json_number(*v, out),
        Tag::String(s) => json_string(s, out),
        Tag::IntArray(a) if key == Some("id") && a.len() == 4 => {
            let mut v: u128 = 0;
            for p in a {
                v = (v << 32) | u128::from(u32::from_ne_bytes(p.to_ne_bytes()));
            }
            let h = format!("{v:032x}");
            let part = |a: usize, b: usize| h.get(a..b).unwrap_or_default();
            let _ = write!(
                out,
                "\"{}-{}-{}-{}-{}\"",
                part(0, 8),
                part(8, 12),
                part(12, 16),
                part(16, 20),
                part(20, 32)
            );
        }
        Tag::ByteArray(a) => json_array(a.iter().map(|v| i64::from(*v)), out),
        Tag::IntArray(a) => json_array(a.iter().map(|v| i64::from(*v)), out),
        Tag::LongArray(a) => json_array(a.iter().copied(), out),
        Tag::List(l) => {
            out.push('[');
            for (i, e) in l.0.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_value(unwrap_list_element(e), key, out);
            }
            out.push(']');
        }
        Tag::Compound(c) => {
            if let Some(("", v)) = c.iter().next().filter(|_| c.len() == 1) {
                return json_value(v, key, out);
            }
            out.push('{');
            for (i, (k, v)) in c.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_string(k, out);
                out.push(':');
                json_value(v, Some(k), out);
            }
            out.push('}');
        }
    }
}

fn json_array(values: impl Iterator<Item = i64>, out: &mut String) {
    out.push('[');
    for (i, v) in values.enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{v}");
    }
    out.push(']');
}

/// The `{"": value}` wrapper of heterogeneous NBT lists.
fn unwrap_list_element(tag: &Tag) -> &Tag {
    match tag {
        Tag::Compound(c) if c.len() == 1 => match c.iter().next() {
            Some(("", v)) => v,
            _ => tag,
        },
        _ => tag,
    }
}

/// Copies a text component; with `json` (a client before 1.20.3) as a JSON string.
pub(crate) fn component(r: &mut Reader<'_>, out: &mut Vec<u8>, json: bool) -> Result<()> {
    if !json {
        return io::nbt(r, out);
    }
    let text = match read_tag(r)? {
        Some(tag) => json_text(&tag),
        None => "\"\"".to_owned(),
    };
    write_str(out, &text);
    Ok(())
}

/// An optional text component (presence flag, component).
pub(crate) fn optional_component(r: &mut Reader<'_>, out: &mut Vec<u8>, json: bool) -> Result<()> {
    if io::boolean(r, out)? {
        component(r, out, json)?;
    }
    Ok(())
}

/// A JSON text component (from a client before 1.20.3 or an item tag) as NBT.
fn text_from_json(json: &str) -> Tag {
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(v) => soulshale_protocol::text::Component::from_json(&v).to_nbt(),
        Err(_) => Tag::String(json.to_owned()),
    }
}

// ---- item stacks ----

/// `HideFlags` bits of item tags before 1.20.5.
const HIDE_ENCHANTMENTS: i32 = 1;
const HIDE_UNBREAKABLE: i32 = 4;
const HIDE_ADDITIONAL: i32 = 32;
const HIDE_DYE: i32 = 64;
const HIDE_TRIM: i32 = 128;

/// Most container and bundle levels converted (as [`crate::portable`]).
const MAX_NESTING: u8 = 4;

/// A clientbound stack for a version before 1.20.5: a 1.20.5 stack becomes a slot with its
/// portable components as NBT tags; a slot between two older versions keeps its tag.
pub(crate) fn stack(items: &Items<'_>, r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    if items.from() >= V1_20_5 {
        let count = r.varint()?;
        if count <= 0 {
            out.push(0);
            return Ok(());
        }
        let item = r.varint()?;
        let tag = patch_to_nbt(items, r, 0)?;
        let Some(old) = items.t.older("minecraft:item", item) else {
            out.push(0);
            return Ok(());
        };
        out.push(1);
        write_varint(out, old);
        out.push(u8::try_from(count.clamp(1, 127)).unwrap_or(1));
        return write_tag(Some(&tag), out, false);
    }
    slot(items, r, out)
}

/// A slot between two versions before 1.20.5: the item id follows the step, the tag is copied
/// (into or out of 1.20.1's named root).
pub(crate) fn slot(items: &Items<'_>, r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    if !io::boolean(r, &mut Vec::new())? {
        out.push(0);
        return Ok(());
    }
    let item = r.varint()?;
    let count = r.u8()?;
    let mut tag = Vec::new();
    let older_named = items.t.protocol < V1_20_2;
    if !items.clientbound && older_named {
        nbt_from_named(r, &mut tag)?;
    } else {
        nbt(r, &mut tag, items.clientbound && older_named)?;
    }
    match items.id("minecraft:item", item) {
        Some(item) => {
            out.push(1);
            write_varint(out, item);
            out.push(count);
            out.extend_from_slice(&tag);
        }
        None => out.push(0),
    }
    Ok(())
}

/// A stack a client before 1.20.5 sends (creative inventory, `components`; container clicks
/// only compare the item and count): a slot, for a newer version.
pub(crate) fn client_stack(
    items: &Items<'_>,
    r: &mut Reader<'_>,
    out: &mut Vec<u8>,
    components: bool,
) -> Result<()> {
    if items.to() < V1_20_5 {
        return slot(items, r, out);
    }
    if r.u8()? == 0 {
        write_varint(out, 0);
        return Ok(());
    }
    let item = r.varint()?;
    let count = i32::from(r.i8()?);
    let tag = read_tag(r)?;
    let item = items
        .id("minecraft:item", item)
        .ok_or(Error::Invalid("item unknown to the newer version"))?;
    if count <= 0 {
        write_varint(out, 0);
        return Ok(());
    }
    write_varint(out, count);
    write_varint(out, item);
    match tag {
        Some(Tag::Compound(c)) if components => nbt_to_patch(items, &c, out),
        _ => {
            out.extend_from_slice(&[0, 0]);
            Ok(())
        }
    }
}

/// The 1.20.5 name of a component type id.
fn component_name(items: &Items<'_>, t: i32) -> Result<&'static str> {
    name_of(items.t.new_data_component_types, t).ok_or(Error::Invalid("component type"))
}

/// A 1.20.5 component patch (portable components) as the tag of an older stack.
fn patch_to_nbt(items: &Items<'_>, r: &mut Reader<'_>, depth: u8) -> Result<Compound> {
    let added = io::len(r, 256, 1)?;
    let removed = io::len(r, 256, 1)?;
    let mut tag = Compound::new();
    let mut out = Nbt::default();
    for _ in 0..added {
        let t = r.varint()?;
        let name = component_name(items, t)?;
        component_to_nbt(items, name, r, &mut tag, &mut out, depth)?;
    }
    for _ in 0..removed {
        r.varint()?;
    }
    out.finish(&mut tag);
    Ok(tag)
}

/// What several components of a stack write into one older tag.
#[derive(Default)]
struct Nbt {
    display: Compound,
    /// The item name (1.20.5), shown when there is no custom name.
    item_name: Option<String>,
    hide: i32,
}

impl Nbt {
    fn finish(mut self, tag: &mut Compound) {
        if self.display.get("Name").is_none()
            && let Some(name) = self.item_name.take()
        {
            self.display.insert("Name", name);
        }
        if !self.display.is_empty() {
            tag.insert("display", self.display);
        }
        if self.hide != 0 {
            tag.insert("HideFlags", self.hide);
        }
    }
}

/// A text component value (network NBT) as the JSON string item tags hold.
fn text_tag(r: &mut Reader<'_>) -> Result<Tag> {
    Ok(Tag::String(match read_tag(r)? {
        Some(t) => json_text(&t),
        None => "\"\"".to_owned(),
    }))
}

fn show(r: &mut Reader<'_>, nbt: &mut Nbt, bit: i32) -> Result<()> {
    if r.u8()? == 0 {
        nbt.hide |= bit;
    }
    Ok(())
}

fn enchantment_list(items: &Items<'_>, r: &mut Reader<'_>) -> Result<List> {
    let l = legacy(items.t)?;
    let n = io::len(r, 1024, 2)?;
    let mut list = Vec::with_capacity(n);
    for _ in 0..n {
        let id = r.varint()?;
        let level = r.varint()?;
        if let Some(name) = name_of(l.new_enchantments, id) {
            let level = i16::try_from(level.clamp(0, i32::from(i16::MAX))).unwrap_or(1);
            list.push(Tag::Compound(
                Compound::new().with("id", name).with("lvl", level),
            ));
        }
    }
    Ok(List(list))
}

#[allow(clippy::too_many_lines)]
fn component_to_nbt(
    items: &Items<'_>,
    name: &str,
    r: &mut Reader<'_>,
    tag: &mut Compound,
    nbt: &mut Nbt,
    depth: u8,
) -> Result<()> {
    let l = legacy(items.t)?;
    match name.trim_start_matches("minecraft:") {
        "damage" => tag.insert("Damage", r.varint()?),
        "repair_cost" => tag.insert("RepairCost", r.varint()?),
        "map_id" => tag.insert("map", r.varint()?),
        "custom_model_data" => tag.insert("CustomModelData", r.varint()?),
        "max_stack_size" | "max_damage" | "rarity" => {
            r.varint()?;
        }
        "base_color" => {
            let color = r.varint()?;
            let mut entity = match tag.remove("BlockEntityTag") {
                Some(Tag::Compound(c)) => c,
                _ => Compound::new(),
            };
            entity.insert("Base", color);
            tag.insert("BlockEntityTag", entity);
        }
        "enchantment_glint_override" => {
            // A glint without enchantments: one empty enchantment entry, hidden.
            if r.u8()? != 0 && tag.get("Enchantments").is_none() {
                tag.insert("Enchantments", List(vec![Tag::Compound(Compound::new())]));
                nbt.hide |= HIDE_ENCHANTMENTS;
            }
        }
        "custom_name" => {
            let text = text_tag(r)?;
            nbt.display.insert("Name", text);
        }
        "item_name" => {
            if let Some(t) = read_tag(r)? {
                let inner = json_text(&t);
                nbt.item_name = Some(format!(
                    "{{\"text\":\"\",\"italic\":false,\"extra\":[{inner}]}}"
                ));
            }
        }
        "lore" => {
            let n = io::len(r, 256, 1)?;
            let mut lines = Vec::with_capacity(n);
            for _ in 0..n {
                lines.push(text_tag(r)?);
            }
            nbt.display.insert("Lore", List(lines));
        }
        "unbreakable" => {
            tag.insert("Unbreakable", 1i8);
            show(r, nbt, HIDE_UNBREAKABLE)?;
        }
        "dyed_color" => {
            let rgb = r.i32()?;
            nbt.display.insert("color", rgb);
            show(r, nbt, HIDE_DYE)?;
        }
        "enchantments" => {
            let list = enchantment_list(items, r)?;
            if !list.0.is_empty() || tag.get("Enchantments").is_none() {
                tag.insert("Enchantments", list);
            }
            show(r, nbt, HIDE_ENCHANTMENTS)?;
        }
        "stored_enchantments" => {
            let list = enchantment_list(items, r)?;
            tag.insert("StoredEnchantments", list);
            show(r, nbt, HIDE_ADDITIONAL)?;
        }
        "potion_contents" => {
            if r.u8()? != 0
                && let Some(potion) = name_of(l.new_potions, r.varint()?)
            {
                tag.insert("Potion", potion);
            }
            if r.u8()? != 0 {
                tag.insert("CustomPotionColor", r.i32()?);
            }
            let n = io::len(r, 256, 2)?;
            let mut effects = Vec::new();
            for _ in 0..n {
                let effect = r.varint()?;
                let mut e = Compound::new();
                effect_details(r, &mut e, 0)?;
                if let Some(name) = name_of(l.new_mob_effects, effect) {
                    e.insert("id", name);
                    effects.push(Tag::Compound(e));
                }
            }
            if !effects.is_empty() {
                tag.insert("custom_potion_effects", List(effects));
            }
        }
        "trim" => {
            let mut trim = Compound::new();
            for (registry, key) in [
                ("minecraft:trim_material", "material"),
                ("minecraft:trim_pattern", "pattern"),
            ] {
                let id = r.varint()?;
                if id == 0 {
                    return Err(Error::Invalid("inline trim"));
                }
                if let Some(name) = items.regs.legacy.sent_name(registry, id.saturating_sub(1)) {
                    trim.insert(key, name);
                }
            }
            show(r, nbt, HIDE_TRIM)?;
            if trim.len() == 2 {
                tag.insert("Trim", trim);
            }
        }
        "container" | "bundle_contents" if depth >= MAX_NESTING => {
            return Err(Error::Invalid("item nesting"));
        }
        "container" => {
            let n = io::len(r, 256, 1)?;
            let mut list = Vec::new();
            for slot in 0..n {
                if let Some(mut stack) = nested_stack(items, r, depth)? {
                    stack.insert("Slot", i8::try_from(slot).unwrap_or(0));
                    list.push(Tag::Compound(stack));
                }
            }
            let mut entity = match tag.remove("BlockEntityTag") {
                Some(Tag::Compound(c)) => c,
                _ => Compound::new(),
            };
            entity.insert("Items", List(list));
            tag.insert("BlockEntityTag", entity);
        }
        "bundle_contents" => {
            let n = io::len(r, 1024, 3)?;
            let mut list = Vec::new();
            for _ in 0..n {
                if let Some(stack) = nested_stack(items, r, depth)? {
                    list.push(Tag::Compound(stack));
                }
            }
            tag.insert("Items", List(list));
        }
        "writable_book_content" => {
            let n = io::len(r, 1024, 2)?;
            let mut pages = Vec::with_capacity(n);
            for _ in 0..n {
                pages.push(Tag::String(r.string(io::MAX_STRING)?.to_owned()));
                if r.u8()? != 0 {
                    r.string(io::MAX_STRING)?;
                }
            }
            tag.insert("pages", List(pages));
        }
        "written_book_content" => {
            tag.insert("title", r.string(io::MAX_STRING)?.to_owned());
            if r.u8()? != 0 {
                r.string(io::MAX_STRING)?;
            }
            tag.insert("author", r.string(io::MAX_STRING)?.to_owned());
            tag.insert("generation", r.varint()?);
            let n = io::len(r, 1024, 2)?;
            let mut pages = Vec::with_capacity(n);
            for _ in 0..n {
                pages.push(text_tag(r)?);
                if r.u8()? != 0 {
                    read_tag(r)?;
                }
            }
            tag.insert("pages", List(pages));
            tag.insert("resolved", i8::try_from(r.u8()?).unwrap_or(1));
        }
        _ => return Err(Error::Invalid("data component")),
    }
    Ok(())
}

/// `MobEffectInstance.Details` (1.20.5) as the fields of an older effect tag.
fn effect_details(r: &mut Reader<'_>, e: &mut Compound, depth: u8) -> Result<()> {
    if depth > 16 {
        return Err(Error::Invalid("effect details too deep"));
    }
    e.insert(
        "amplifier",
        i8::try_from(r.varint()?.clamp(0, 127)).unwrap_or(0),
    );
    e.insert("duration", r.varint()?);
    e.insert("ambient", r.i8()?);
    e.insert("show_particles", r.i8()?);
    e.insert("show_icon", r.i8()?);
    if r.u8()? != 0 {
        let mut hidden = Compound::new();
        effect_details(r, &mut hidden, depth.saturating_add(1))?;
        e.insert("hidden_effect", hidden);
    }
    Ok(())
}

/// A stack inside a container or bundle (1.20.5) as an older item tag (`id`, `Count`, `tag`).
fn nested_stack(items: &Items<'_>, r: &mut Reader<'_>, depth: u8) -> Result<Option<Compound>> {
    let count = r.varint()?;
    if count <= 0 {
        return Ok(None);
    }
    let item = r.varint()?;
    let tag = patch_to_nbt(items, r, depth.saturating_add(1))?;
    let l = legacy(items.t)?;
    let Some(name) = items
        .t
        .older("minecraft:item", item)
        .and_then(|old| name_of(l.old_items, old))
    else {
        return Ok(None);
    };
    let mut c = Compound::new()
        .with("id", name)
        .with("Count", i8::try_from(count.clamp(1, 127)).unwrap_or(1));
    if !tag.is_empty() {
        c.insert("tag", tag);
    }
    Ok(Some(c))
}

/// The tag of a stack from a client before 1.20.5 as a 1.20.5 component patch: the portable
/// components a creative inventory can hold (names, lore, damage, enchantments, colours,
/// potions, model data).
fn nbt_to_patch(items: &Items<'_>, tag: &Compound, out: &mut Vec<u8>) -> Result<()> {
    let l = legacy(items.t)?;
    let type_id = |name: &str| {
        items
            .t
            .new_data_component_types
            .iter()
            .position(|n| *n == name)
            .and_then(|i| i32::try_from(i).ok())
    };
    let hide = tag.get("HideFlags").and_then(Tag::as_i64).unwrap_or(0);
    let shown = |bit: i32| u8::from(hide & i64::from(bit) == 0);
    let int = |key: &str| {
        tag.get(key)
            .and_then(Tag::as_i64)
            .and_then(|v| i32::try_from(v).ok())
    };
    let mut values: Vec<(i32, Vec<u8>)> = Vec::new();
    let mut add = |name: &str, value: Vec<u8>| {
        if let Some(t) = type_id(name) {
            values.push((t, value));
        }
    };
    for (key, component) in [
        ("Damage", "minecraft:damage"),
        ("RepairCost", "minecraft:repair_cost"),
        ("CustomModelData", "minecraft:custom_model_data"),
    ] {
        if let Some(v) = int(key) {
            let mut b = Vec::new();
            write_varint(&mut b, v);
            add(component, b);
        }
    }
    if int("Unbreakable").is_some_and(|v| v != 0) {
        add("minecraft:unbreakable", vec![shown(HIDE_UNBREAKABLE)]);
    }
    for (key, component, bit) in [
        ("Enchantments", "minecraft:enchantments", HIDE_ENCHANTMENTS),
        (
            "StoredEnchantments",
            "minecraft:stored_enchantments",
            HIDE_ADDITIONAL,
        ),
    ] {
        let Some(Tag::List(list)) = tag.get(key) else {
            continue;
        };
        let mut body = Vec::new();
        let mut n = 0usize;
        for e in &list.0 {
            let Some(e) = e.as_compound() else { continue };
            let Some(id) = e
                .get("id")
                .and_then(Tag::as_str)
                .and_then(|name| l.new_enchantments.iter().position(|n| *n == name))
                .and_then(|i| i32::try_from(i).ok())
            else {
                continue;
            };
            let level = e.get("lvl").and_then(Tag::as_i64).unwrap_or(1);
            write_varint(&mut body, id);
            write_varint(&mut body, i32::try_from(level.clamp(1, 255)).unwrap_or(1));
            n = n.saturating_add(1);
        }
        let mut b = Vec::new();
        io::write_len(&mut b, n);
        b.extend_from_slice(&body);
        b.push(shown(bit));
        add(component, b);
    }
    if let Some(Tag::Compound(d)) = tag.get("display") {
        if let Some(name) = d.get("Name").and_then(Tag::as_str) {
            let mut b = Vec::new();
            soulshale_nbt::write::write_network(&text_from_json(name), &mut b)?;
            add("minecraft:custom_name", b);
        }
        if let Some(Tag::List(lore)) = d.get("Lore") {
            let lines: Vec<&str> = lore.0.iter().filter_map(Tag::as_str).take(256).collect();
            let mut b = Vec::new();
            io::write_len(&mut b, lines.len());
            for line in lines {
                soulshale_nbt::write::write_network(&text_from_json(line), &mut b)?;
            }
            add("minecraft:lore", b);
        }
        if let Some(rgb) = d
            .get("color")
            .and_then(Tag::as_i64)
            .and_then(|v| i32::try_from(v).ok())
        {
            let mut b = rgb.to_be_bytes().to_vec();
            b.push(shown(HIDE_DYE));
            add("minecraft:dyed_color", b);
        }
    }
    let potion = tag
        .get("Potion")
        .and_then(Tag::as_str)
        .and_then(|p| l.new_potions.iter().position(|n| *n == p))
        .and_then(|i| i32::try_from(i).ok());
    let color = int("CustomPotionColor");
    if potion.is_some() || color.is_some() {
        let mut b = Vec::new();
        match potion {
            Some(p) => {
                b.push(1);
                write_varint(&mut b, p);
            }
            None => b.push(0),
        }
        match color {
            Some(c) => {
                b.push(1);
                b.extend_from_slice(&c.to_be_bytes());
            }
            None => b.push(0),
        }
        b.push(0);
        add("minecraft:potion_contents", b);
    }
    io::write_len(out, values.len());
    out.push(0);
    for (t, v) in values {
        write_varint(out, t);
        out.extend_from_slice(&v);
    }
    Ok(())
}

// ---- configuration ----

/// The serverbound packet `kind` of state `state` in the step's newer version.
fn sb_body(t: &Tables, state: State, kind: Sb) -> Result<Vec<u8>> {
    let id = t
        .new_serverbound(state, kind)
        .ok_or(Error::Invalid("packet the newer version lacks"))?;
    let mut b = Vec::with_capacity(16);
    write_varint(&mut b, id);
    Ok(b)
}

/// Step 1.20.4 ↔ 1.20.5, configuration: the client has no data packs, so the step answers the
/// server's `select_known_packs` with the core pack of 1.20.5 (the entries then come by name),
/// collects the `registry_data` and sends their built-in data in one codec before the next
/// other packet. `None`: not one of them.
pub(crate) fn configuration_1_20_4(
    t: &Tables,
    st: &mut State1,
    kind: Cb,
    r: &mut Reader<'_>,
    ctx: &Ctx<'_>,
) -> Result<Option<bool>> {
    match kind {
        Cb::SelectKnownPacks => {
            let mut b = sb_body(t, State::Configuration, Sb::SelectKnownPacks)?;
            io::write_len(&mut b, 1);
            write_str(&mut b, "minecraft");
            write_str(&mut b, "core");
            write_str(
                &mut b,
                crate::names(t.next_protocol).first().copied().unwrap_or(""),
            );
            ctx.reply(b);
            Ok(Some(false))
        }
        Cb::RegistryData => {
            let registry = r.string(io::MAX_STRING)?.to_owned();
            let n = io::len(r, 1 << 16, 2)?;
            let mut names = Vec::with_capacity(n);
            for _ in 0..n {
                names.push(r.string(io::MAX_STRING)?.to_owned());
                if r.u8()? != 0 {
                    io::nbt(r, &mut Vec::new())?;
                }
            }
            st.registries.retain(|(reg, _)| *reg != registry);
            st.registries.push((registry, names));
            Ok(Some(false))
        }
        _ => Ok(None),
    }
}

/// Step 1.20.4 ↔ 1.20.5: the registry codec of the collected `registry_data` (packet body of
/// the older version) with the older version's built-in data; the shared registry state
/// learns the id mappings. `None` if nothing was collected.
pub(crate) fn registry_codec(
    t: &Tables,
    st: &mut State1,
    regs: &mut crate::common::Registries,
) -> Result<Option<Vec<u8>>> {
    if st.registries.is_empty() {
        return Ok(None);
    }
    let l = legacy(t)?;
    let id = t
        .old_clientbound(State::Configuration, Cb::RegistryData)
        .ok_or(Error::Invalid("registry_data"))?;
    let mut out = Vec::new();
    write_varint(&mut out, id);
    out.push(10);
    for (registry, names) in std::mem::take(&mut st.registries) {
        let Some((_, data)) = l.registry_data.iter().find(|(r, _)| *r == registry) else {
            regs.dropped.retain(|d| d.0 != registry);
            regs.dropped.push((registry, names));
            continue;
        };
        let known = |n: &str| data.iter().find(|(e, _)| *e == n).map(|(_, d)| *d);
        let kept: Vec<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|n| known(n).is_some())
            .collect();
        let mut to_old = Vec::with_capacity(names.len());
        let mut next = 0i32;
        for name in &names {
            if known(name).is_some() {
                to_old.push(next);
                next = next.saturating_add(1);
            } else {
                let fallback = similar(name, kept.iter().copied())
                    .and_then(|s| kept.iter().position(|k| *k == s))
                    .and_then(|i| i32::try_from(i).ok())
                    .unwrap_or(0);
                to_old.push(fallback);
            }
        }
        // `{type, value: [{name, id, element}]}` under the registry's name.
        out.push(10);
        nbt_name(&mut out, &registry);
        out.push(8);
        nbt_name(&mut out, "type");
        nbt_name(&mut out, &registry);
        out.push(9);
        nbt_name(&mut out, "value");
        out.push(10);
        out.extend_from_slice(&i32::try_from(kept.len()).unwrap_or(0).to_be_bytes());
        for (i, name) in kept.iter().enumerate() {
            out.push(8);
            nbt_name(&mut out, "name");
            nbt_name(&mut out, name);
            out.push(3);
            nbt_name(&mut out, "id");
            out.extend_from_slice(&i32::try_from(i).unwrap_or(0).to_be_bytes());
            let element = known(name).unwrap_or(&[10, 0]);
            let (ty, payload) = element.split_first().unwrap_or((&10, &[0]));
            out.push(*ty);
            nbt_name(&mut out, "element");
            out.extend_from_slice(payload);
            out.push(0);
        }
        out.push(0);
        let kept_names: Vec<String> = kept.iter().map(|k| (*k).to_owned()).collect();
        let old_len = kept_names.len();
        regs.legacy.kept.retain(|(r, _)| *r != registry);
        regs.legacy.kept.push((registry.clone(), kept_names));
        regs.legacy.sent.retain(|(r, _)| *r != registry);
        regs.legacy.sent.push((registry.clone(), names));
        regs.dynamic.retain(|d| d.registry != registry);
        regs.dynamic.push(crate::common::Dynamic {
            registry,
            to_old,
            old_len,
        });
    }
    out.push(0);
    Ok(Some(out))
}

/// An NBT name or string payload (Java's modified UTF-8 equals UTF-8 for these names).
fn nbt_name(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&u16::try_from(s.len()).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

/// Step 1.20.1 ↔ 1.20.2: a configuration packet, which a client before 1.20.2 never gets. The
/// step answers what the server waits for and keeps what the client gets with its login.
pub(crate) fn configuration_1_20_1(
    t: &Tables,
    st: &mut State1,
    regs: &crate::common::Registries,
    kind: Cb,
    r: &mut Reader<'_>,
    out: &mut Vec<u8>,
    ctx: &Ctx<'_>,
) -> Result<bool> {
    let play = |kind: Cb| t.old_clientbound(State::Play, kind);
    match kind {
        Cb::FinishConfiguration => {
            ctx.reply(sb_body(t, State::Configuration, Sb::FinishConfiguration)?);
        }
        Cb::KeepAlive => {
            let mut b = sb_body(t, State::Configuration, Sb::KeepAlive)?;
            io::bytes(r, &mut b, 8)?;
            ctx.reply(b);
        }
        Cb::Ping => {
            let mut b = sb_body(t, State::Configuration, Sb::Pong)?;
            io::bytes(r, &mut b, 4)?;
            ctx.reply(b);
        }
        Cb::ResourcePack => {
            // The client cannot answer in this phase: as loaded.
            let mut b = sb_body(t, State::Configuration, Sb::ResourcePack)?;
            write_varint(&mut b, 0);
            ctx.reply(b);
        }
        Cb::RegistryData => {
            let mut codec = Vec::new();
            nbt(r, &mut codec, true)?;
            st.codec = Some(codec);
        }
        Cb::UpdateTags | Cb::UpdateEnabledFeatures | Cb::CustomPayload => {
            if let Some(id) = play(kind) {
                let mut b = Vec::new();
                write_varint(&mut b, id);
                if kind == Cb::UpdateTags {
                    regs.tags(t, r, &mut b)?;
                } else {
                    b.extend_from_slice(r.take_rest());
                }
                if kind == Cb::UpdateTags {
                    st.after_login.push(b);
                } else {
                    st.after_login.insert(0, b);
                }
            }
        }
        Cb::Disconnect => {
            if let Some(id) = play(Cb::Disconnect) {
                write_varint(out, id);
                out.extend_from_slice(r.take_rest());
                return Ok(true);
            }
        }
        _ => {}
    }
    Ok(false)
}

/// Step 1.20.1 ↔ 1.20.2: the server's login packet (1.20.2) as a client before 1.20.2 gets it,
/// with the registry codec of the configuration; what the configuration sent besides follows.
pub(crate) fn login_1_20_1(
    st: &mut State1,
    r: &mut Reader<'_>,
    out: &mut Vec<u8>,
    ctx: &Ctx<'_>,
) -> Result<()> {
    let head = r.take(5)?;
    let n = io::len(r, 1024, 1)?;
    let mut dims = Vec::new();
    io::write_len(&mut dims, n);
    for _ in 0..n {
        io::string(r, &mut dims)?;
    }
    let counts = r.take_rest();
    let mut cr = Reader::new(counts);
    let mut numbers = Vec::new();
    for _ in 0..3 {
        io::varint(&mut cr, &mut numbers)?;
    }
    let flags = cr.take(3)?;
    // Spawn info: dimension type, dimension, seed, game modes, debug, flat, death, cooldown.
    let mut dim_type = Vec::new();
    io::string(&mut cr, &mut dim_type)?;
    let mut dim = Vec::new();
    io::string(&mut cr, &mut dim)?;
    let seed = cr.take(8)?;
    let modes = cr.take(2)?;
    let world = cr.take(2)?;
    let rest = cr.take_rest();
    out.extend_from_slice(head);
    out.extend_from_slice(modes);
    out.extend_from_slice(&dims);
    match &st.codec {
        Some(codec) => out.extend_from_slice(codec),
        None => out.extend_from_slice(&[10, 0, 0, 0]),
    }
    out.extend_from_slice(&dim_type);
    out.extend_from_slice(&dim);
    out.extend_from_slice(seed);
    out.extend_from_slice(&numbers);
    out.extend_from_slice(flags.get(..2).ok_or(Error::UnexpectedEnd)?);
    out.extend_from_slice(world);
    out.extend_from_slice(rest);
    for b in std::mem::take(&mut st.after_login) {
        ctx.emit(b);
    }
    Ok(())
}

/// Step 1.20.1 ↔ 1.20.2: `respawn` (spawn info, data kept → the data kept before the death
/// location).
pub(crate) fn respawn_1_20_1(r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    io::string(r, out)?;
    io::string(r, out)?;
    io::bytes(r, out, 8 + 2 + 2)?;
    let mut death = Vec::new();
    if io::boolean(r, &mut death)? {
        io::string(r, &mut death)?;
        io::bytes(r, &mut death, 8)?;
    }
    let mut cooldown = Vec::new();
    io::varint(r, &mut cooldown)?;
    io::bytes(r, out, 1)?;
    out.extend_from_slice(&death);
    out.extend_from_slice(&cooldown);
    Ok(())
}

/// Step 1.20.1 ↔ 1.20.2: answers the end of a chunk batch, which the server waits for before
/// sending more chunks.
pub(crate) fn chunk_batch_received(t: &Tables, ctx: &Ctx<'_>) -> Result<()> {
    let mut b = sb_body(t, State::Play, Sb::ChunkBatchReceived)?;
    b.extend_from_slice(&LEGACY_CHUNKS_PER_TICK.to_be_bytes());
    ctx.reply(b);
    Ok(())
}

/// Step 1.20.1 ↔ 1.20.2: answers `start_configuration` (a reconfiguration).
pub(crate) fn configuration_acknowledged(t: &Tables, ctx: &Ctx<'_>) -> Result<()> {
    ctx.reply(sb_body(t, State::Play, Sb::ConfigurationAcknowledged)?);
    Ok(())
}

/// Step 1.20.1 ↔ 1.20.2: answers the login (`login_acknowledged`), which a client before 1.20.2
/// never sends: it goes to play right away.
pub(crate) fn login_acknowledged(ctx: &Ctx<'_>) {
    let mut b = Vec::with_capacity(1);
    write_varint(
        &mut b,
        crate::generated::v1_20_1::new_login_serverbound::LOGIN_ACKNOWLEDGED,
    );
    ctx.reply(b);
}

/// Step 1.20.1 ↔ 1.20.2: `hello` with an optional profile id → with one (Vanilla's offline id
/// when the client sent none).
pub(crate) fn hello_1_20_1(r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    let name = r.string(16)?;
    write_str(out, name);
    if r.u8()? != 0 {
        io::bytes(r, out, 16)?;
    } else {
        out.extend_from_slice(
            &soulshale_protocol::types::Uuid::offline(name)
                .0
                .to_be_bytes(),
        );
    }
    Ok(())
}

// ---- play ----

/// Recipes for a version before 1.20.5: the header names the serializer (1.20.5: id, then the
/// serializer's id), stacks follow [`stack`], shaped recipes put the size first before 1.20.3.
pub(crate) fn recipes(items: &Items<'_>, r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    let (from, to) = (items.from(), items.to());
    let n = io::len(r, 1 << 16, 3)?;
    io::write_len(out, n);
    for _ in 0..n {
        let (serializer, id) = if from >= V1_20_5 {
            let id = r.string(io::MAX_STRING)?;
            let s = name_of(RECIPE_SERIALIZERS, r.varint()?)
                .ok_or(Error::Invalid("recipe serializer"))?;
            (s, id)
        } else {
            (r.string(io::MAX_STRING)?, r.string(io::MAX_STRING)?)
        };
        write_str(out, serializer);
        write_str(out, id);
        let ingredient = |r: &mut Reader<'_>, out: &mut Vec<u8>| -> Result<()> {
            let n = io::len(r, 1 << 12, 1)?;
            io::write_len(out, n);
            for _ in 0..n {
                stack(items, r, out)?;
            }
            Ok(())
        };
        match serializer.trim_start_matches("minecraft:") {
            "crafting_shaped" => {
                let mut group = Vec::new();
                let (w, h);
                if from >= V1_20_3 {
                    io::string(r, &mut group)?;
                    io::varint(r, &mut group)?;
                    w = r.varint()?;
                    h = r.varint()?;
                } else {
                    w = r.varint()?;
                    h = r.varint()?;
                    io::string(r, &mut group)?;
                    io::varint(r, &mut group)?;
                }
                let mut size = Vec::new();
                write_varint(&mut size, w);
                write_varint(&mut size, h);
                if to >= V1_20_3 {
                    out.extend_from_slice(&group);
                    out.extend_from_slice(&size);
                } else {
                    out.extend_from_slice(&size);
                    out.extend_from_slice(&group);
                }
                let cells = usize::try_from(w.saturating_mul(h))
                    .ok()
                    .filter(|c| *c <= 9)
                    .ok_or(Error::Invalid("recipe size"))?;
                for _ in 0..cells {
                    ingredient(r, out)?;
                }
                stack(items, r, out)?;
                io::bytes(r, out, 1)?;
            }
            "crafting_shapeless" => {
                io::string(r, out)?;
                io::varint(r, out)?;
                let n = io::len(r, 9, 1)?;
                io::write_len(out, n);
                for _ in 0..n {
                    ingredient(r, out)?;
                }
                stack(items, r, out)?;
            }
            "smelting" | "blasting" | "smoking" | "campfire_cooking" => {
                io::string(r, out)?;
                io::varint(r, out)?;
                ingredient(r, out)?;
                stack(items, r, out)?;
                io::bytes(r, out, 4)?;
                io::varint(r, out)?;
            }
            "stonecutting" => {
                io::string(r, out)?;
                ingredient(r, out)?;
                stack(items, r, out)?;
            }
            "smithing_transform" => {
                for _ in 0..3 {
                    ingredient(r, out)?;
                }
                stack(items, r, out)?;
            }
            "smithing_trim" => {
                for _ in 0..3 {
                    ingredient(r, out)?;
                }
            }
            _ => {
                io::varint(r, out)?;
            }
        }
    }
    Ok(())
}

/// `merchant_offers` for a version before 1.20.5: item costs (item, count, exact components)
/// become stacks, the optional second cost an empty stack when absent.
pub(crate) fn merchant_offers(
    items: &Items<'_>,
    r: &mut Reader<'_>,
    out: &mut Vec<u8>,
) -> Result<()> {
    io::varint(r, out)?;
    let n = io::len(r, 1024, 4)?;
    io::write_len(out, n);
    let cost = |r: &mut Reader<'_>, out: &mut Vec<u8>| -> Result<()> {
        let item = r.varint()?;
        let count = r.varint()?;
        let k = io::len(r, 256, 1)?;
        let mut tag = Compound::new();
        let mut nbt = Nbt::default();
        for _ in 0..k {
            let t = r.varint()?;
            let name = component_name(items, t)?;
            component_to_nbt(items, name, r, &mut tag, &mut nbt, 0)?;
        }
        nbt.finish(&mut tag);
        match items.t.older("minecraft:item", item) {
            Some(old) if count > 0 => {
                out.push(1);
                write_varint(out, old);
                out.push(u8::try_from(count.clamp(1, 127)).unwrap_or(1));
                write_tag(Some(&tag), out, false)
            }
            _ => {
                out.push(0);
                Ok(())
            }
        }
    };
    for _ in 0..n {
        cost(r, out)?;
        stack(items, r, out)?;
        if r.u8()? != 0 {
            cost(r, out)?;
        } else {
            out.push(0);
        }
        io::bytes(r, out, 1 + 4 * 6)?;
    }
    out.extend_from_slice(r.take_rest());
    Ok(())
}

/// A 1.20.5 sound holder as the direct sound event of 1.20.4 (name, optional range).
pub(crate) fn direct_sound(t: &Tables, r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    let id = r.varint()?;
    if id == 0 {
        io::string(r, out)?;
        if io::boolean(r, out)? {
            io::bytes(r, out, 4)?;
        }
        return Ok(());
    }
    let l = legacy(t)?;
    let name = name_of(l.new_sound_events, id.saturating_sub(1))
        .unwrap_or("minecraft:intentionally_empty");
    write_str(out, name);
    out.push(0);
    Ok(())
}

/// The name of a 1.20.5 attribute id.
pub(crate) fn attribute_name(t: &Tables, id: i32) -> Result<&'static str> {
    name_of(legacy(t)?.new_attributes, id).ok_or(Error::Invalid("attribute"))
}

/// `set_score` (1.20.3: owner, objective, score, display, number format) for 1.20.2 (owner,
/// change, objective, score).
pub(crate) fn set_score_1_20_2(r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    io::string(r, out)?;
    let mut objective = Vec::new();
    io::string(r, &mut objective)?;
    write_varint(out, 0);
    out.extend_from_slice(&objective);
    io::varint(r, out)?;
    Ok(())
}

/// `reset_score` (1.20.3) as `set_score` with the remove method of 1.20.2.
pub(crate) fn reset_score_1_20_2(r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    io::string(r, out)?;
    write_varint(out, 1);
    if r.u8()? != 0 {
        io::string(r, out)?;
    } else {
        write_str(out, "");
    }
    Ok(())
}

/// `set_objective` for 1.20.2: the display name as JSON, without the number format.
pub(crate) fn set_objective_1_20_2(r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    io::string(r, out)?;
    let method = r.u8()?;
    out.push(method);
    if method == 0 || method == 2 {
        component(r, out, true)?;
        io::varint(r, out)?;
    }
    Ok(())
}

/// `resource_pack_push` (1.20.3) as the `resource_pack` of 1.20.2; the pack id is kept for the
/// client's answer.
pub(crate) fn resource_pack_1_20_2(
    shared: &mut Shared,
    r: &mut Reader<'_>,
    out: &mut Vec<u8>,
) -> Result<()> {
    shared.pack = r.array()?;
    io::string(r, out)?;
    io::string(r, out)?;
    io::bytes(r, out, 1)?;
    optional_component(r, out, true)
}

/// `boss_event` for 1.20.2: names as JSON.
pub(crate) fn boss_event_1_20_2(r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    io::bytes(r, out, 16)?;
    let op = io::varint(r, out)?;
    if op == 0 || op == 3 {
        component(r, out, true)?;
    }
    out.extend_from_slice(r.take_rest());
    Ok(())
}

/// `command_suggestions` for 1.20.2: tooltips as JSON.
pub(crate) fn suggestions_1_20_2(r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    for _ in 0..3 {
        io::varint(r, out)?;
    }
    let n = io::len(r, 1 << 16, 2)?;
    io::write_len(out, n);
    for _ in 0..n {
        io::string(r, out)?;
        optional_component(r, out, true)?;
    }
    Ok(())
}

/// `map_item_data` decorations for 1.20.2: names as JSON.
pub(crate) fn map_data_1_20_2(r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    io::varint(r, out)?;
    io::bytes(r, out, 2)?;
    if io::boolean(r, out)? {
        let n = io::len(r, 1024, 5)?;
        io::write_len(out, n);
        for _ in 0..n {
            io::varint(r, out)?;
            io::bytes(r, out, 3)?;
            optional_component(r, out, true)?;
        }
    }
    out.extend_from_slice(r.take_rest());
    Ok(())
}

/// `update_advancements` requirements; before 1.20.2 the criteria names (every name in the
/// requirements) come first.
pub(crate) fn requirements(r: &mut Reader<'_>, out: &mut Vec<u8>, criteria: bool) -> Result<()> {
    let groups = io::len(r, 1 << 16, 1)?;
    let mut body = Vec::new();
    io::write_len(&mut body, groups);
    let mut names: Vec<&str> = Vec::new();
    for _ in 0..groups {
        let k = io::len(r, 1 << 16, 1)?;
        io::write_len(&mut body, k);
        for _ in 0..k {
            let name = r.string(io::MAX_STRING)?;
            write_str(&mut body, name);
            if criteria && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    if criteria {
        io::write_len(out, names.len());
        for name in names {
            write_str(out, name);
        }
    }
    out.extend_from_slice(&body);
    Ok(())
}

/// Serverbound `chat_command` of 1.20.4 (command, time, salt, argument signatures, last seen)
/// as 1.20.5's `chat_command` (unsigned: the command only) or `chat_command_signed`.
pub(crate) fn chat_command_1_20_4(t: &Tables, r: &mut Reader<'_>, out: &mut Vec<u8>) -> Result<()> {
    let command = r.string(256)?;
    let head = r.take(16)?;
    let n = io::len(r, 8, 257)?;
    let signed = n > 0;
    let kind = if signed {
        Sb::ChatCommandSigned
    } else {
        Sb::ChatCommand
    };
    write_varint(
        out,
        t.new_serverbound(State::Play, kind)
            .ok_or(Error::Invalid("chat command"))?,
    );
    write_str(out, command);
    if signed {
        out.extend_from_slice(head);
        io::write_len(out, n);
        out.extend_from_slice(r.take_rest());
    }
    Ok(())
}
