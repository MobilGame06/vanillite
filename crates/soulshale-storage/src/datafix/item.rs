//! Item stacks and data components.

use soulshale_nbt::{Compound, Tag};

use super::tables::{ITEM_TO_BLOCK_ENTITY, ITEM_TO_ENTITY, MODIFIER_IDS};
use super::{
    Ctx, block_entity, bool_or, compound_mut, double_or, dye_color, empty, entity, float_or,
    get_str, id_of, int_or, list, list_mut, list_of, ns, number, rename, steps, tag_eq, text,
    update,
};

/// An item stack value.
pub(super) fn item(tag: &mut Tag, cx: Ctx) {
    if let Tag::Compound(c) = tag {
        item_fields(c, cx);
    }
}

/// The item stacks of a list field.
pub(super) fn items(c: &mut Compound, field: &str, cx: Ctx) {
    if let Some(items) = list_mut(c, field) {
        for tag in items {
            item(tag, cx);
        }
    }
}

/// The item stack of an optional field.
pub(super) fn item_field(c: &mut Compound, field: &str, cx: Ctx) {
    if let Some(tag) = c.get_mut(field) {
        item(tag, cx);
    }
}

/// An item stack compound (`id`, `count`, `components`; before 1.20.5 `id`, `Count`, `tag`).
pub(super) fn item_fields(c: &mut Compound, cx: Ctx) {
    for key in steps(cx) {
        if key < 3818_5 {
            legacy_nested(c, key);
        }
        step(c, key);
        if let Some(components) = compound_mut(c, "components") {
            components_step(components, key);
        }
    }
    if let Some(components) = compound_mut(c, "components") {
        components_children(components, cx.child());
    }
}

/// Until 1.20.5 the block entity and entity in a legacy item tag are typed by the item (the
/// schema hook `V99.addNames`), so their own fixes of each step run with the item's.
fn legacy_nested(c: &mut Compound, key: i32) {
    let id = id_of(c, "id");
    let Some(tag) = compound_mut(c, "tag") else {
        return;
    };
    add_names(&id, tag);
    if let Some(data) = compound_mut(tag, "BlockEntityTag")
        && get_str(data, "id").is_some()
    {
        block_entity::step(data, key);
    }
    if let Some(data) = compound_mut(tag, "EntityTag")
        && get_str(data, "id").is_some()
    {
        entity::step(data, key);
    }
}

/// The fixes of one version step of an item stack's own fields.
fn step(c: &mut Compound, key: i32) {
    match key {
        3568_0 => mob_effects(c),
        3692_0 => rename_item(c, &[("minecraft:grass", "minecraft:short_grass")]),
        3800_0 => rename_item(c, &[("minecraft:scute", "minecraft:turtle_scute")]),
        // `RenameEnchantmentsFix`.
        3803_0 => {
            if let Some(tag) = compound_mut(c, "tag") {
                for field in ["Enchantments", "StoredEnchantments"] {
                    for entry in list_mut(tag, field).into_iter().flatten() {
                        if let Tag::Compound(entry) = entry
                            && let Some(Tag::String(id)) = entry.get_mut("id")
                            && ns(id) == "minecraft:sweeping"
                        {
                            "minecraft:sweeping_edge".clone_into(id);
                        }
                    }
                }
            }
        }
        // `BlockPosFormatAndRenamesFix`: compass targets.
        3813_0 => {
            if id_of(c, "id") == "minecraft:compass"
                && let Some(tag) = compound_mut(c, "tag")
                && let Some(pos) = tag.remove("LodestonePos")
            {
                tag.insert("LodestonePos", super::fix_block_pos(pos));
            }
        }
        // `AttributesRenameLegacy`.
        3814_0 => {
            if let Some(tag) = compound_mut(c, "tag") {
                for modifier in list_mut(tag, "AttributeModifiers").into_iter().flatten() {
                    if let Tag::Compound(modifier) = modifier
                        && let Some(Tag::String(name)) = modifier.get_mut("AttributeName")
                        && ns(name) == "minecraft:horse.jump_strength"
                    {
                        "minecraft:generic.jump_strength".clone_into(name);
                    }
                }
            }
        }
        3818_5 => componentize(c),
        3825_0 => custom_name_to_item_name(c),
        4054_0 => {
            if id_of(c, "id") == "minecraft:white_banner"
                && let Some(components) = compound_mut(c, "components")
            {
                ominous_banner_rarity(components);
            }
        }
        4299_0 => bucket_variants(c),
        // `RemoveBlockEntityTagFix`: beds keep no block entity data.
        4885_0 => {
            if let Some(components) = compound_mut(c, "components")
                && components
                    .get("minecraft:block_entity_data")
                    .and_then(Tag::as_compound)
                    .is_some_and(|data| id_of(data, "id") == "minecraft:bed")
            {
                components.remove("minecraft:block_entity_data");
            }
        }
        5008_0 => explorer_map(c),
        5012_0 => rename_item(
            c,
            &[
                (
                    "minecraft:ocean_explorer_map",
                    "minecraft:ocean_monument_map",
                ),
                ("minecraft:swamp_explorer_map", "minecraft:swamp_hut_map"),
                (
                    "minecraft:trial_explorer_map",
                    "minecraft:buried_trial_chambers_map",
                ),
                (
                    "minecraft:woodland_explorer_map",
                    "minecraft:woodland_mansion_map",
                ),
                (
                    "minecraft:jungle_explorer_map",
                    "minecraft:jungle_pyramid_map",
                ),
            ],
        ),
        5016_0 => {
            if id_of(c, "id") == "minecraft:map"
                && let Some(components) = compound_mut(c, "components")
                && let Some(Tag::Compound(name)) = components.get_mut("minecraft:item_name")
                && text::plain_translation_key(&Tag::Compound(name.clone()))
                    == Some("filled_map.buried_treasure")
            {
                name.insert("translate", "item.minecraft.buried_treasure_map");
            }
        }
        4541_0 => rename_item(c, &[("minecraft:chain", "minecraft:iron_chain")]),
        _ => {}
    }
}

/// `ItemRenameFix` of the stack's id.
fn rename_item(c: &mut Compound, renames: &[(&str, &str)]) {
    if let Some(Tag::String(id)) = c.get_mut("id")
        && let Some((_, new)) = renames.iter().find(|(old, _)| ns(id) == *old)
    {
        (*new).clone_into(id);
    }
}

/// An item name (`ITEM_NAME`, e.g. pot sherds before 26.2).
pub(super) fn rename_item_name(name: &mut String, cx: Ctx) {
    for key in steps(cx) {
        let renames: &[(&str, &str)] = match key {
            3692_0 => &[("minecraft:grass", "minecraft:short_grass")],
            3800_0 => &[("minecraft:scute", "minecraft:turtle_scute")],
            4541_0 => &[("minecraft:chain", "minecraft:iron_chain")],
            _ => &[],
        };
        if let Some((_, new)) = renames.iter().find(|(old, _)| ns(name) == *old) {
            (*new).clone_into(name);
        }
    }
}

/// The fixes of one version step of a data component map (items and block entities).
pub(super) fn components_step(m: &mut Compound, key: i32) {
    match key {
        // `LodestoneCompassComponentFix`.
        3820_0 => {
            if let Some(Tag::Compound(mut tracker)) = m.remove("minecraft:lodestone_target") {
                let pos = tracker.remove("pos");
                let dimension = tracker.remove("dimension");
                if let (Some(pos), Some(dimension)) = (pos, dimension) {
                    let mut target = Compound::new();
                    target.insert("pos", pos);
                    target.insert("dimension", dimension);
                    tracker.insert("target", target);
                }
                m.insert("minecraft:lodestone_tracker", tracker);
            }
        }
        3945_0 => {
            if let Some(Tag::Compound(modifiers)) = m.get_mut("minecraft:attribute_modifiers") {
                update(modifiers, "modifiers", |list| {
                    if let Tag::List(list) = list {
                        list.0 = modifier_ids(std::mem::take(&mut list.0));
                    }
                });
            }
        }
        4055_0 => {
            if let Some(Tag::Compound(modifiers)) = m.get_mut("minecraft:attribute_modifiers") {
                for modifier in list_mut(modifiers, "modifiers").into_iter().flatten() {
                    fix_string_field(modifier, "type", attribute_prefix);
                }
            }
        }
        4059_0 => food_to_consumable(m),
        // `FireResistantToDamageResistantComponentFix`.
        4064_0 => {
            if m.remove("minecraft:fire_resistant").is_some() {
                let mut resistant = Compound::new();
                resistant.insert("types", "#minecraft:is_fire");
                m.insert("minecraft:damage_resistant", resistant);
            }
        }
        4068_0 => {
            if let Some(lock) = m.remove("minecraft:lock")
                && let Some(lock) = lock_predicate(&lock)
            {
                m.insert("minecraft:lock", lock);
            }
        }
        4175_0 => {
            if let Some(Tag::Compound(equippable)) = m.get_mut("minecraft:equippable") {
                rename(equippable, "model", "asset_id");
            }
            if let Some(data) = m.get_mut("minecraft:custom_model_data") {
                let value = data
                    .as_compound()
                    .map_or_else(|| float_or(Some(data), 0.0), |_| 0.0);
                let mut expanded = Compound::new();
                expanded.insert("floats", list_of(vec![Tag::Float(value)]));
                *data = Tag::Compound(expanded);
            }
        }
        4176_0 => {
            if m.get("minecraft:lock").is_some_and(is_broken_lock) {
                m.remove("minecraft:lock");
            }
        }
        4290_0..=4292_0 => {
            for field in ["minecraft:custom_name", "minecraft:item_name"] {
                text::field_step(m, field, key);
            }
            text::list_step(m, "minecraft:lore", key);
            if let Some(book) = compound_mut(m, "minecraft:written_book_content") {
                for page in list_mut(book, "pages").into_iter().flatten() {
                    match page {
                        Tag::Compound(page) => {
                            text::field_step(page, "raw", key);
                            text::field_step(page, "filtered", key);
                        }
                        page => text::step(page, key),
                    }
                }
            }
        }
        4307_0 => tooltip_display(m),
        4541_0 => {
            for field in ["minecraft:can_break", "minecraft:can_place_on"] {
                if let Some(Tag::Compound(component)) = m.get_mut(field)
                    && let Some(predicates) = list_mut(component, "predicates")
                {
                    predicates.iter_mut().for_each(rename_predicate_blocks);
                } else if let Some(predicates) = m.get_mut(field) {
                    match predicates {
                        Tag::List(list) => list.0.iter_mut().for_each(rename_predicate_blocks),
                        predicate => rename_predicate_blocks(predicate),
                    }
                }
            }
        }
        // `TridentAnimationFix`.
        4649_0 => {
            if let Some(Tag::Compound(consumable)) = m.get_mut("minecraft:consumable")
                && get_str(consumable, "animation") == Some("spear")
            {
                consumable.insert("animation", "trident");
            }
        }
        // `RenameNameplateToNameTagFix` (components in the list format of 1.21.5).
        4888_0 => {
            for modifier in list_mut(m, "minecraft:attribute_modifiers")
                .into_iter()
                .flatten()
            {
                fix_string_field(modifier, "type", nameplate);
            }
        }
        4996_0 => update(m, "minecraft:pot_decorations", unpack_pot_decorations),
        // `SwingAnimationComponentSplitFix`.
        5007_0 => {
            if let Some(swing) = m.remove("minecraft:swing_animation") {
                m.insert("minecraft:attack_animation", swing.clone());
                m.insert("minecraft:interact_animation", swing);
            }
        }
        5008_0 => {
            m.remove("minecraft:map_color");
        }
        5014_0 => {
            m.remove("minecraft:block_transformer");
        }
        _ => {}
    }
}

/// The nested objects of a data component map, at their current places.
pub(super) fn components_children(m: &mut Compound, cx: Ctx) {
    for entry in list_mut(m, "minecraft:container").into_iter().flatten() {
        if let Tag::Compound(entry) = entry {
            item_field(entry, "item", cx);
        }
    }
    items(m, "minecraft:bundle_contents", cx);
    items(m, "minecraft:charged_projectiles", cx);
    item_field(m, "minecraft:use_remainder", cx);
    item_field(m, "minecraft:sulfur_cube_content", cx);
    if let Some(decorations) = compound_mut(m, "minecraft:pot_decorations") {
        for side in ["back", "left", "right", "front"] {
            item_field(decorations, side, cx);
        }
    }
    // The own fixes before 1.20.5 ran with the legacy item tag they came from.
    if let Some(data) = m.get_mut("minecraft:entity_data") {
        entity::entity_tree(data, cx.own_done(3818_4));
    }
    if let Some(Tag::Compound(data)) = m.get_mut("minecraft:block_entity_data") {
        block_entity::block_entity(data, cx.own_done(3818_4));
    }
    for bee in list_mut(m, "minecraft:bees").into_iter().flatten() {
        if let Tag::Compound(bee) = bee
            && let Some(data) = bee.get_mut("entity_data")
        {
            entity::entity_tree(data, cx);
        }
    }
    for field in ["minecraft:custom_name", "minecraft:item_name"] {
        if let Some(name) = m.get_mut(field) {
            text::children(name, cx);
        }
    }
    for line in list_mut(m, "minecraft:lore").into_iter().flatten() {
        text::children(line, cx);
    }
}

/// `ExtraDataFixUtils.fixStringField`.
fn fix_string_field(tag: &mut Tag, field: &str, fix: fn(&str) -> Option<String>) {
    if let Tag::Compound(c) = tag
        && let Some(Tag::String(value)) = c.get_mut(field)
        && let Some(new) = fix(value)
    {
        *value = new;
    }
}

/// `AttributeIdPrefixFix.replaceId`.
pub(super) fn attribute_prefix(id: &str) -> Option<String> {
    let namespaced = ns(id);
    ["generic.", "horse.", "player.", "zombie."]
        .iter()
        .find_map(|prefix| {
            namespaced
                .strip_prefix("minecraft:")
                .and_then(|path| path.strip_prefix(prefix))
                .map(|rest| format!("minecraft:{rest}"))
        })
}

/// `RenameNameplateToNameTagFix.rename`.
pub(super) fn nameplate(id: &str) -> Option<String> {
    (id == "minecraft:nameplate_distance").then(|| "minecraft:name_tag_distance".to_owned())
}

fn rename_predicate_blocks(predicate: &mut Tag) {
    let Tag::Compound(predicate) = predicate else {
        return;
    };
    let rename = |name: &mut String| {
        if ns(name) == "minecraft:chain" {
            "minecraft:iron_chain".clone_into(name);
        }
    };
    match predicate.get_mut("blocks") {
        Some(Tag::String(name)) => rename(name),
        Some(Tag::List(names)) => {
            for name in &mut names.0 {
                if let Tag::String(name) = name {
                    rename(name);
                }
            }
        }
        _ => {}
    }
}

/// `AttributeModifierIdFix.fixModifiers`: modifier ids from their UUIDs or names, modifiers of
/// one id merged.
pub(super) fn modifier_ids(modifiers: Vec<Tag>) -> Vec<Tag> {
    const NAMES: &[(&str, &str)] = &[
        ("Random spawn bonus", "minecraft:random_spawn_bonus"),
        (
            "Random zombie-spawn bonus",
            "minecraft:zombie_random_spawn_bonus",
        ),
        ("Leader zombie bonus", "minecraft:leader_zombie_bonus"),
        (
            "Zombie reinforcement callee charge",
            "minecraft:reinforcement_callee_charge",
        ),
        (
            "Zombie reinforcement caller charge",
            "minecraft:reinforcement_caller_charge",
        ),
    ];
    let mut converted: Vec<(String, Compound)> = Vec::new();
    for modifier in modifiers {
        let Tag::Compound(modifier) = modifier else {
            continue;
        };
        let uuid = match modifier.get("uuid") {
            Some(Tag::IntArray(ints)) if ints.len() == 4 => Some(
                ints.iter()
                    .fold(0u128, |acc, &i| acc << 32 | u128::from(i.cast_unsigned())),
            ),
            _ => None,
        };
        let name = get_str(&modifier, "name").unwrap_or("").to_owned();
        let by_uuid = uuid.and_then(|u| MODIFIER_IDS.iter().find(|(id, _)| *id == u));
        let by_name = NAMES.iter().find(|(n, _)| *n == name).map(|(_, id)| *id);
        let put = |converted: &mut Vec<(String, Compound)>, id: String, mut modifier: Compound| {
            modifier.insert("id", id.clone());
            modifier.remove("uuid");
            modifier.remove("name");
            match converted.iter_mut().find(|(existing, _)| *existing == id) {
                Some(slot) => slot.1 = modifier,
                None => converted.push((id, modifier)),
            }
        };
        if let Some((_, id)) = by_uuid {
            put(&mut converted, (*id).to_owned(), modifier);
        } else if let Some(id) = by_name {
            if let Some((_, existing)) = converted.iter_mut().find(|(e, _)| e == id) {
                let amount =
                    double_or(existing.get("amount"), 0.0) + double_or(modifier.get("amount"), 0.0);
                existing.insert("amount", amount);
            } else {
                put(&mut converted, id.to_owned(), modifier);
            }
        } else {
            let id = match uuid {
                Some(u) => format!(
                    "minecraft:{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
                    u >> 96,
                    (u >> 80) & 0xffff,
                    (u >> 64) & 0xffff,
                    (u >> 48) & 0xffff,
                    u & 0xffff_ffff_ffff
                ),
                None => "minecraft:unknown".to_owned(),
            };
            put(&mut converted, id, modifier);
        }
    }
    converted
        .into_iter()
        .map(|(_, m)| Tag::Compound(m))
        .collect()
}

/// `MobEffectIdFix` of an item stack.
fn mob_effects(c: &mut Compound) {
    let id = id_of(c, "id");
    let Some(tag) = compound_mut(c, "tag") else {
        return;
    };
    if id == "minecraft:suspicious_stew" {
        if let Some(Tag::List(mut effects)) = tag.remove("Effects") {
            for effect in &mut effects.0 {
                if let Tag::Compound(effect) = effect {
                    entity::stew_entry(effect);
                }
            }
            tag.insert("effects", effects);
        }
    } else if matches!(
        id.as_str(),
        "minecraft:potion"
            | "minecraft:splash_potion"
            | "minecraft:lingering_potion"
            | "minecraft:tipped_arrow"
    ) {
        entity::effect_list(tag, "CustomPotionEffects", "custom_potion_effects");
    }
}

/// `ItemStackComponentizationFix`: the stack's `tag` becomes data components (1.20.5).
fn componentize(c: &mut Compound) {
    let (Some(id), Some(count)) = (
        get_str(c, "id").map(|id| ns(id).into_owned()),
        c.get("Count").and_then(number),
    ) else {
        return;
    };
    #[allow(clippy::cast_possible_truncation)] // `Number.intValue`.
    let count = count as i32;
    c.remove("id");
    c.remove("Count");
    let mut tag = match c.remove("tag") {
        Some(Tag::Compound(tag)) => tag,
        _ => Compound::new(),
    };
    add_names(&id, &mut tag);
    let mut stack = Stack {
        id,
        tag,
        components: Compound::new(),
    };
    stack.fix();
    let Stack {
        id,
        tag,
        mut components,
    } = stack;
    c.insert("id", id);
    c.insert("count", count);
    if !tag.is_empty() {
        components.insert("minecraft:custom_data", tag);
    }
    if !components.is_empty() {
        c.insert("components", components);
    }
}

/// `V99.addNames` (the item stack hook of the schemas before 1.20.5): the block entity id of a
/// `BlockEntityTag`, the entity id of an `EntityTag` without one.
fn add_names(item: &str, tag: &mut Compound) {
    if item != "minecraft:air"
        && let Some(Tag::Compound(block_entity)) = tag.get_mut("BlockEntityTag")
        && let Some((_, id)) = ITEM_TO_BLOCK_ENTITY.iter().find(|(i, _)| *i == item)
    {
        block_entity.insert("id", *id);
    }
    if let Some(Tag::Compound(entity)) = tag.get_mut("EntityTag")
        && entity.get("id").is_none()
        && let Some((_, id)) = ITEM_TO_ENTITY.iter().find(|(i, _)| *i == item)
    {
        entity.insert("id", *id);
    }
}

/// `ItemStackComponentizationFix.ItemStackData`.
struct Stack {
    id: String,
    tag: Compound,
    components: Compound,
}

const BOOLEAN_PROPERTIES: &[&str] = &[
    "attached",
    "bottom",
    "conditional",
    "disarmed",
    "drag",
    "enabled",
    "extended",
    "eye",
    "falling",
    "hanging",
    "has_bottle_0",
    "has_bottle_1",
    "has_bottle_2",
    "has_record",
    "has_book",
    "inverted",
    "in_wall",
    "lit",
    "locked",
    "occupied",
    "open",
    "persistent",
    "powered",
    "short",
    "signal_fire",
    "snowy",
    "triggered",
    "unstable",
    "waterlogged",
    "berries",
    "bloom",
    "shrieking",
    "can_summon",
    "up",
    "down",
    "north",
    "east",
    "south",
    "west",
    "slot_0_occupied",
    "slot_1_occupied",
    "slot_2_occupied",
    "slot_3_occupied",
    "slot_4_occupied",
    "slot_5_occupied",
    "cracked",
    "crafting",
];

const BUCKETED_MOB_TAGS: &[&str] = &[
    "NoAI",
    "Silent",
    "NoGravity",
    "Glowing",
    "Invulnerable",
    "Health",
    "Age",
    "Variant",
    "HuntingCooldown",
    "BucketVariantTag",
];

impl Stack {
    fn is(&self, id: &str) -> bool {
        self.id == id
    }

    fn set(&mut self, component: &str, value: impl Into<Tag>) {
        self.components.insert(component, value);
    }

    fn set_opt(&mut self, component: &str, value: Option<Tag>) {
        if let Some(value) = value {
            self.components.insert(component, value);
        }
    }

    /// `moveTagToComponent` with a default that is not stored.
    fn move_default(&mut self, key: &str, component: &str, default: &Tag) {
        if let Some(value) = self.tag.remove(key)
            && !tag_eq(&value, default)
        {
            self.set(component, value);
        }
    }

    fn move_to(&mut self, key: &str, component: &str) {
        let value = self.tag.remove(key);
        self.set_opt(component, value);
    }

    /// `moveTagInto`.
    fn move_into(&mut self, key: &str, target: &mut Compound, to: &str) {
        if let Some(value) = self.tag.remove(key) {
            target.insert(to, value);
        }
    }

    /// `fixSubTag`: `fix` the compound `key` (an empty one if missing and `when_missing`), drop
    /// it if it ends up empty.
    fn fix_sub_tag(
        &mut self,
        key: &str,
        when_missing: bool,
        fix: impl FnOnce(&mut Self, &mut Compound),
    ) {
        let value = self.tag.remove(key);
        if value.is_none() && !when_missing {
            return;
        }
        let mut map = match value {
            Some(Tag::Compound(map)) => map,
            Some(other) => {
                self.tag.insert(key, other);
                return;
            }
            None => Compound::new(),
        };
        fix(self, &mut map);
        if !map.is_empty() {
            self.tag.insert(key, map);
        }
    }

    fn fix(&mut self) {
        let hide = int_or(self.tag.remove("HideFlags").as_ref(), 0);
        self.move_default("Damage", "minecraft:damage", &Tag::Int(0));
        self.move_default("RepairCost", "minecraft:repair_cost", &Tag::Int(0));
        self.move_to("CustomModelData", "minecraft:custom_model_data");
        if let Some(state) = self.tag.remove("BlockStateTag") {
            self.set("minecraft:block_state", block_state_tag(state));
        }
        self.move_to("EntityTag", "minecraft:entity_data");
        self.fix_sub_tag("BlockEntityTag", true, |stack, data| {
            let id = id_of(data, "id");
            stack.block_entity_tag(data, &id);
            if data.len() == 1 && data.get("id").is_some() {
                data.remove("id");
            }
        });
        self.move_to("BlockEntityTag", "minecraft:block_entity_data");
        if bool_or(self.tag.remove("Unbreakable").as_ref(), false) {
            let mut component = Compound::new();
            if hide & 4 != 0 {
                component.insert("show_in_tooltip", false);
            }
            self.set("minecraft:unbreakable", component);
        }
        self.enchantments("Enchantments", "minecraft:enchantments", hide & 1 != 0);
        if self.is("minecraft:enchanted_book") {
            self.enchantments(
                "StoredEnchantments",
                "minecraft:stored_enchantments",
                hide & 32 != 0,
            );
        }
        self.fix_sub_tag("display", true, |stack, display| {
            stack.display(display, hide)
        });
        self.block_predicates("CanDestroy", "minecraft:can_break", hide & 8 != 0);
        self.block_predicates("CanPlaceOn", "minecraft:can_place_on", hide & 16 != 0);
        self.attribute_modifiers(hide & 2 != 0);
        if let Some(mut trim) = self.tag.remove("Trim") {
            if hide & 128 != 0
                && let Tag::Compound(trim) = &mut trim
            {
                trim.insert("show_in_tooltip", false);
            }
            self.set("minecraft:trim", trim);
        }
        if hide & 32 != 0 {
            self.set("minecraft:hide_additional_tooltip", empty());
        }
        if self.is("minecraft:crossbow") {
            self.tag.remove("Charged");
            self.move_default(
                "ChargedProjectiles",
                "minecraft:charged_projectiles",
                &list_of(Vec::new()),
            );
        }
        if self.is("minecraft:bundle") {
            self.move_default("Items", "minecraft:bundle_contents", &list_of(Vec::new()));
        }
        if self.is("minecraft:filled_map") {
            self.move_to("map", "minecraft:map_id");
            let mut decorations = Compound::new();
            if let Some(Tag::List(list)) = self.tag.remove("Decorations") {
                for decoration in &list.0 {
                    let Tag::Compound(decoration) = decoration else {
                        continue;
                    };
                    let id = get_str(decoration, "id").unwrap_or("").to_owned();
                    if decorations.get(&id).is_some() {
                        continue;
                    }
                    let mut value = Compound::new();
                    value.insert("type", map_decoration(int_or(decoration.get("type"), 0)));
                    value.insert("x", double_or(decoration.get("x"), 0.0));
                    value.insert("z", double_or(decoration.get("z"), 0.0));
                    #[allow(clippy::cast_possible_truncation)]
                    value.insert("rotation", double_or(decoration.get("rot"), 0.0) as f32);
                    decorations.insert(id, value);
                }
            }
            if !decorations.is_empty() {
                self.set("minecraft:map_decorations", decorations);
            }
        }
        if matches!(
            self.id.as_str(),
            "minecraft:potion"
                | "minecraft:splash_potion"
                | "minecraft:lingering_potion"
                | "minecraft:tipped_arrow"
        ) {
            let mut contents = Compound::new();
            if let Some(Tag::String(potion)) = self.tag.remove("Potion")
                && potion != "minecraft:empty"
            {
                contents.insert("potion", potion);
            }
            self.move_into("CustomPotionColor", &mut contents, "custom_color");
            self.move_into("custom_potion_effects", &mut contents, "custom_effects");
            if !contents.is_empty() {
                self.set("minecraft:potion_contents", contents);
            }
        }
        if self.is("minecraft:writable_book")
            && let Some(pages) = self.book_pages()
        {
            let mut content = Compound::new();
            content.insert("pages", pages);
            self.set("minecraft:writable_book_content", content);
        }
        if self.is("minecraft:written_book") {
            let pages = self.book_pages();
            let title = match self.tag.remove("title") {
                Some(Tag::String(title)) => title,
                _ => String::new(),
            };
            let filtered = match self.tag.remove("filtered_title") {
                Some(Tag::String(title)) => Some(title),
                _ => None,
            };
            let mut content = Compound::new();
            content.insert("title", filtered_text(title, filtered));
            self.move_into("author", &mut content, "author");
            self.move_into("resolved", &mut content, "resolved");
            self.move_into("generation", &mut content, "generation");
            if let Some(pages) = pages {
                content.insert("pages", pages);
            }
            self.set("minecraft:written_book_content", content);
        }
        if self.is("minecraft:suspicious_stew") {
            self.move_to("effects", "minecraft:suspicious_stew_effects");
        }
        if self.is("minecraft:debug_stick") {
            self.move_to("DebugProperty", "minecraft:debug_stick_state");
        }
        if matches!(
            self.id.as_str(),
            "minecraft:pufferfish_bucket"
                | "minecraft:salmon_bucket"
                | "minecraft:cod_bucket"
                | "minecraft:tropical_fish_bucket"
                | "minecraft:axolotl_bucket"
                | "minecraft:tadpole_bucket"
        ) {
            let mut data = Compound::new();
            for key in BUCKETED_MOB_TAGS {
                self.move_into(key, &mut data, key);
            }
            if !data.is_empty() {
                self.set("minecraft:bucket_entity_data", data);
            }
        }
        if self.is("minecraft:goat_horn") {
            self.move_to("instrument", "minecraft:instrument");
        }
        if self.is("minecraft:knowledge_book") {
            self.move_to("Recipes", "minecraft:recipes");
        }
        if self.is("minecraft:compass") {
            self.lodestone_tracker();
        }
        if self.is("minecraft:firework_rocket") {
            self.fix_sub_tag("Fireworks", false, |stack, fireworks| {
                let explosions = match fireworks.remove("Explosions") {
                    Some(Tag::List(list)) => list.0.into_iter().map(firework_explosion).collect(),
                    _ => Vec::new(),
                };
                #[allow(clippy::cast_possible_truncation)] // `(byte)` of an int.
                let flight = int_or(fireworks.remove("Flight").as_ref(), 0) as i8;
                let mut component = Compound::new();
                component.insert("explosions", list_of(explosions));
                component.insert("flight_duration", flight);
                stack.set("minecraft:fireworks", component);
            });
        }
        if self.is("minecraft:firework_star") {
            self.fix_sub_tag("Explosion", false, |stack, explosion| {
                stack.set(
                    "minecraft:firework_explosion",
                    firework_explosion(Tag::Compound(explosion.clone())),
                );
                for key in ["Type", "Colors", "FadeColors", "Trail", "Flicker"] {
                    explosion.remove(key);
                }
            });
        }
        if self.is("minecraft:player_head")
            && let Some(owner) = self.tag.remove("SkullOwner")
        {
            self.set("minecraft:profile", profile(&owner));
        }
    }

    /// `fixBlockEntityTag`.
    fn block_entity_tag(&mut self, data: &mut Compound, id: &str) {
        let lock = data.remove("Lock");
        self.set_opt("minecraft:lock", lock);
        if let Some(loot_table) = data.remove("LootTable") {
            let mut loot = Compound::new();
            loot.insert("loot_table", loot_table);
            let seed = data
                .remove("LootTableSeed")
                .as_ref()
                .and_then(Tag::as_i64)
                .unwrap_or(0);
            if seed != 0 {
                loot.insert("seed", seed);
            }
            self.set("minecraft:container_loot", loot);
        } else {
            data.remove("LootTableSeed");
        }
        match id {
            "minecraft:skull" => {
                let sound = data.remove("note_block_sound");
                self.set_opt("minecraft:note_block_sound", sound);
            }
            "minecraft:decorated_pot" => {
                let sherds = data.remove("sherds");
                self.set_opt("minecraft:pot_decorations", sherds);
                if let Some(item) = data.remove("item") {
                    let mut entry = Compound::new();
                    entry.insert("slot", 0);
                    entry.insert("item", item);
                    self.set("minecraft:container", list_of(vec![Tag::Compound(entry)]));
                }
            }
            "minecraft:banner" => {
                let patterns = data.remove("patterns");
                self.set_opt("minecraft:banner_patterns", patterns);
                if let Some(base) = data.remove("Base").as_ref().and_then(number) {
                    #[allow(clippy::cast_possible_truncation)]
                    self.set("minecraft:base_color", dye_color(base as i32));
                }
            }
            "minecraft:shulker_box"
            | "minecraft:chest"
            | "minecraft:trapped_chest"
            | "minecraft:furnace"
            | "minecraft:ender_chest"
            | "minecraft:dispenser"
            | "minecraft:dropper"
            | "minecraft:brewing_stand"
            | "minecraft:hopper"
            | "minecraft:barrel"
            | "minecraft:smoker"
            | "minecraft:blast_furnace"
            | "minecraft:campfire"
            | "minecraft:chiseled_bookshelf"
            | "minecraft:crafter" => {
                let items: Vec<Tag> = match data.remove("Items") {
                    Some(Tag::List(list)) => list
                        .0
                        .into_iter()
                        .map(|item| {
                            let mut entry = Compound::new();
                            let mut item = match item {
                                Tag::Compound(item) => item,
                                _ => Compound::new(),
                            };
                            #[allow(clippy::cast_possible_truncation)] // `asByte` & 255.
                            let slot = i32::from(int_or(item.get("Slot"), 0) as i8 as u8);
                            item.remove("Slot");
                            entry.insert("slot", slot);
                            entry.insert("item", item);
                            Tag::Compound(entry)
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                if !items.is_empty() {
                    self.set("minecraft:container", list_of(items));
                }
            }
            "minecraft:beehive" => {
                let bees = data.remove("bees");
                self.set_opt("minecraft:bees", bees);
            }
            _ => {}
        }
    }

    fn enchantments(&mut self, key: &str, component: &str, hide: bool) {
        let raw = self.tag.remove(key);
        let mut levels = Compound::new();
        let mut any = false;
        for entry in raw
            .as_ref()
            .and_then(|t| match t {
                Tag::List(list) => Some(&list.0),
                _ => None,
            })
            .into_iter()
            .flatten()
        {
            let Tag::Compound(entry) = entry else {
                continue;
            };
            let (Some(id), Some(level)) = (get_str(entry, "id"), entry.get("lvl").and_then(number))
            else {
                continue;
            };
            #[allow(clippy::cast_possible_truncation)]
            let level = (level as i32).clamp(0, 255);
            if level > 0 {
                levels.insert(id, level);
                any = true;
            }
        }
        if any || hide {
            let mut value = Compound::new();
            value.insert("levels", levels);
            if hide {
                value.insert("show_in_tooltip", false);
            }
            self.set(component, value);
        }
        if raw.is_some() && !any {
            self.set("minecraft:enchantment_glint_override", true);
        }
    }

    fn display(&mut self, display: &mut Compound, hide: i32) {
        if let Some(name) = display.get("Name").filter(|n| text::is_strict_json(n)) {
            self.set("minecraft:custom_name", name.clone());
        }
        if let Some(lore) = display.get("Lore") {
            let lines = match lore {
                Tag::List(list) => list
                    .0
                    .iter()
                    .filter(|l| text::is_strict_json(l))
                    .cloned()
                    .collect(),
                _ => Vec::new(),
            };
            self.set("minecraft:lore", list_of(lines));
        }
        let color = display.get("color").and_then(number);
        let hide_dye = hide & 64 != 0;
        if color.is_some() || hide_dye {
            let mut dyed = Compound::new();
            #[allow(clippy::cast_possible_truncation)]
            dyed.insert("rgb", color.map_or(10_511_680, |c| c as i32));
            if hide_dye {
                dyed.insert("show_in_tooltip", false);
            }
            self.set("minecraft:dyed_color", dyed);
        }
        if let Some(key) = get_str(display, "LocName") {
            self.set("minecraft:item_name", text::translatable_json(key));
        }
        if self.is("minecraft:filled_map") {
            let color = display.remove("MapColor");
            self.set_opt("minecraft:map_color", color);
        }
        for key in ["Name", "Lore", "color", "LocName"] {
            display.remove(key);
        }
    }

    fn block_predicates(&mut self, key: &str, component: &str, hide: bool) {
        let Some(old) = self.tag.remove(key) else {
            return;
        };
        let predicates = match old {
            Tag::List(list) => list
                .0
                .into_iter()
                .map(|value| match value {
                    Tag::String(s) => block_predicate(&s),
                    other => other,
                })
                .collect(),
            _ => Vec::new(),
        };
        let mut value = Compound::new();
        value.insert("predicates", list_of(predicates));
        if hide {
            value.insert("show_in_tooltip", false);
        }
        self.set(component, value);
    }

    fn attribute_modifiers(&mut self, hide: bool) {
        let Some(old) = self.tag.remove("AttributeModifiers") else {
            return;
        };
        let modifiers = match old {
            Tag::List(list) => list.0.iter().map(attribute_modifier).collect(),
            _ => Vec::new(),
        };
        let mut value = Compound::new();
        value.insert("modifiers", list_of(modifiers));
        if hide {
            value.insert("show_in_tooltip", false);
        }
        self.set("minecraft:attribute_modifiers", value);
    }

    /// `fixBookPages`.
    fn book_pages(&mut self) -> Option<Tag> {
        let pages: Vec<String> = match self.tag.remove("pages") {
            Some(Tag::List(list)) => list
                .0
                .into_iter()
                .map(|p| match p {
                    Tag::String(s) => s,
                    _ => String::new(),
                })
                .collect(),
            _ => Vec::new(),
        };
        let filtered = match self.tag.remove("filtered_pages") {
            Some(Tag::Compound(map)) => map,
            _ => Compound::new(),
        };
        if pages.is_empty() {
            return None;
        }
        let pages = pages
            .into_iter()
            .enumerate()
            .map(|(i, page)| {
                let filtered = get_str(&filtered, &i.to_string()).map(str::to_owned);
                Tag::Compound(filtered_text(page, filtered))
            })
            .collect();
        Some(list_of(pages))
    }

    fn lodestone_tracker(&mut self) {
        let pos = self.tag.remove("LodestonePos");
        let dimension = self.tag.remove("LodestoneDimension");
        if pos.is_none() && dimension.is_none() {
            return;
        }
        let tracked = bool_or(self.tag.remove("LodestoneTracked").as_ref(), true);
        let mut component = Compound::new();
        if let (Some(pos), Some(dimension)) = (pos, dimension) {
            let mut target = Compound::new();
            target.insert("pos", pos);
            target.insert("dimension", dimension);
            component.insert("target", target);
        }
        if !tracked {
            component.insert("tracked", false);
        }
        self.set("minecraft:lodestone_tracker", component);
    }
}

/// `fixBlockStateTag`: property values as strings.
fn block_state_tag(state: Tag) -> Tag {
    let Tag::Compound(state) = state else {
        return state;
    };
    let mut fixed = Compound::with_capacity(state.len());
    for (key, value) in state.iter() {
        let value = match value {
            Tag::Byte(b) if BOOLEAN_PROPERTIES.contains(&key) => Tag::String((*b != 0).to_string()),
            Tag::Byte(v) => Tag::String(v.to_string()),
            Tag::Short(v) => Tag::String(v.to_string()),
            Tag::Int(v) => Tag::String(v.to_string()),
            Tag::Long(v) => Tag::String(v.to_string()),
            Tag::Float(v) => Tag::String(java_float(f64::from(*v))),
            Tag::Double(v) => Tag::String(java_float(*v)),
            other => other.clone(),
        };
        fixed.insert(key, value);
    }
    Tag::Compound(fixed)
}

/// Java's `Double.toString` for the plain cases (`1.0`, `0.5`).
fn java_float(v: f64) -> String {
    format!("{v:?}")
}

/// `fixBlockStatePredicate`.
fn block_predicate(s: &str) -> Tag {
    let start_properties = s.find('[');
    let start_nbt = s.find('{');
    let mut name_end = s.len();
    if let Some(p) = start_properties {
        name_end = p;
    }
    if let Some(n) = start_nbt {
        name_end = name_end.min(n);
    }
    let mut predicate = Compound::new();
    predicate.insert("blocks", s[..name_end].trim());
    if let (Some(start), Some(end)) = (start_properties, s.find(']'))
        && end > start
    {
        let mut properties = Compound::new();
        for property in s[start + 1..end].split(',') {
            if let Some((key, value)) = property.split_once('=') {
                properties.insert(key.trim(), value.trim());
            }
        }
        predicate.insert("state", properties);
    }
    if let (Some(start), Some(end)) = (start_nbt, s.find('}'))
        && end >= start
    {
        predicate.insert("nbt", &s[start..=end]);
    }
    Tag::Compound(predicate)
}

/// `fixAttributeModifier`.
fn attribute_modifier(input: &Tag) -> Tag {
    let mut result = Compound::new();
    result.insert("name", "");
    result.insert("amount", 0.0f64);
    result.insert("operation", "add_value");
    if let Tag::Compound(input) = input {
        for (from, to) in [
            ("AttributeName", "type"),
            ("Slot", "slot"),
            ("UUID", "uuid"),
            ("Name", "name"),
            ("Amount", "amount"),
        ] {
            if let Some(value) = input.get(from) {
                result.insert(to, value.clone());
            }
        }
        if let Some(operation) = input.get("Operation") {
            result.insert(
                "operation",
                match int_or(Some(operation), 0) {
                    1 => "add_multiplied_base",
                    2 => "add_multiplied_total",
                    _ => "add_value",
                },
            );
        }
    }
    Tag::Compound(result)
}

fn map_decoration(id: i32) -> &'static str {
    const TYPES: [&str; 34] = [
        "player",
        "frame",
        "red_marker",
        "blue_marker",
        "target_x",
        "target_point",
        "player_off_map",
        "player_off_limits",
        "mansion",
        "monument",
        "banner_white",
        "banner_orange",
        "banner_magenta",
        "banner_light_blue",
        "banner_yellow",
        "banner_lime",
        "banner_pink",
        "banner_gray",
        "banner_light_gray",
        "banner_cyan",
        "banner_purple",
        "banner_blue",
        "banner_brown",
        "banner_green",
        "banner_red",
        "banner_black",
        "red_x",
        "village_desert",
        "village_plains",
        "village_savanna",
        "village_snowy",
        "village_taiga",
        "jungle_temple",
        "swamp_hut",
    ];
    usize::try_from(id)
        .ok()
        .and_then(|i| TYPES.get(i))
        .copied()
        .unwrap_or("player")
}

fn filtered_text(raw: String, filtered: Option<String>) -> Compound {
    let mut text = Compound::new();
    text.insert("raw", raw);
    if let Some(filtered) = filtered {
        text.insert("filtered", filtered);
    }
    text
}

/// `fixFireworkExplosion`.
fn firework_explosion(explosion: Tag) -> Tag {
    let Tag::Compound(mut explosion) = explosion else {
        return explosion;
    };
    let shape = match int_or(explosion.get("Type"), 0) {
        1 => "large_ball",
        2 => "star",
        3 => "creeper",
        4 => "burst",
        _ => "small_ball",
    };
    explosion.insert("shape", shape);
    explosion.remove("Type");
    rename(&mut explosion, "Colors", "colors");
    rename(&mut explosion, "FadeColors", "fade_colors");
    rename(&mut explosion, "Trail", "has_trail");
    rename(&mut explosion, "Flicker", "has_twinkle");
    Tag::Compound(explosion)
}

/// `ItemStackComponentizationFix.fixProfile`.
pub(super) fn profile(owner: &Tag) -> Tag {
    let valid = |name: &str| {
        name.encode_utf16().count() <= 16 && name.chars().all(|c| c > ' ' && c < '\u{7f}')
    };
    let mut profile = Compound::new();
    match owner {
        Tag::String(name) => {
            if valid(name) {
                profile.insert("name", name.as_str());
            }
        }
        Tag::Compound(owner) => {
            let name = get_str(owner, "Name").unwrap_or("");
            if valid(name) {
                profile.insert("name", name);
            }
            if let Some(id) = owner.get("Id") {
                profile.insert("id", id.clone());
            }
            let mut properties = Vec::new();
            if let Some(Tag::Compound(map)) = owner.get("Properties") {
                for (name, values) in map.iter() {
                    for value in list_values(values) {
                        let Tag::Compound(value) = value else {
                            continue;
                        };
                        let mut property = Compound::new();
                        property.insert("name", name);
                        property.insert("value", get_str(value, "Value").unwrap_or(""));
                        if let Some(signature) = get_str(value, "Signature") {
                            property.insert("signature", signature);
                        }
                        properties.push(Tag::Compound(property));
                    }
                }
            }
            if !properties.is_empty() {
                profile.insert("properties", list_of(properties));
            }
        }
        _ => {}
    }
    Tag::Compound(profile)
}

fn list_values(tag: &Tag) -> &[Tag] {
    match tag {
        Tag::List(list) => &list.0,
        _ => &[],
    }
}

/// `ItemStackCustomNameToOverrideComponentFix`.
fn custom_name_to_item_name(c: &mut Compound) {
    const MAP_NAMES: &[&str] = &[
        "filled_map.buried_treasure",
        "filled_map.explorer_jungle",
        "filled_map.explorer_swamp",
        "filled_map.mansion",
        "filled_map.monument",
        "filled_map.trial_chambers",
        "filled_map.village_desert",
        "filled_map.village_plains",
        "filled_map.village_savanna",
        "filled_map.village_snowy",
        "filled_map.village_taiga",
    ];
    let id = id_of(c, "id");
    let expected: &dyn Fn(&str) -> bool = match id.as_str() {
        "minecraft:white_banner" => &|key| key == "block.minecraft.ominous_banner",
        "minecraft:filled_map" => &|key| MAP_NAMES.contains(&key),
        _ => return,
    };
    if let Some(components) = compound_mut(c, "components")
        && get_str(components, "minecraft:custom_name")
            .and_then(text::translation_key)
            .is_some_and(|key| expected(&key))
    {
        rename(components, "minecraft:custom_name", "minecraft:item_name");
    }
}

/// `OminousBannerRarityFix` of a component map.
pub(super) fn ominous_banner_rarity(components: &mut Compound) {
    if get_str(components, "minecraft:item_name")
        .and_then(text::translation_key)
        .is_some_and(|key| key == "block.minecraft.ominous_banner")
    {
        components.insert(
            "minecraft:item_name",
            text::translatable_json("block.minecraft.ominous_banner"),
        );
        components.insert("minecraft:rarity", "uncommon");
    }
}

/// `EntitySpawnerItemVariantComponentFix`.
fn bucket_variants(c: &mut Compound) {
    let id = id_of(c, "id");
    let Some(components) = compound_mut(c, "components") else {
        return;
    };
    if id == "minecraft:painting" {
        painting_variant(components);
        return;
    }
    let Some(Tag::Compound(data)) = components.get_mut("minecraft:bucket_entity_data") else {
        return;
    };
    match id.as_str() {
        "minecraft:salmon_bucket" => {
            if let Some(kind) = data.remove("type") {
                components.insert("minecraft:salmon/size", kind);
            }
        }
        "minecraft:axolotl_bucket" => {
            if let Some(variant) = data.get("Variant").and_then(number) {
                data.remove("Variant");
                #[allow(clippy::cast_possible_truncation)]
                let name = match variant as i32 {
                    1 => "wild",
                    2 => "gold",
                    3 => "cyan",
                    4 => "blue",
                    _ => "lucy",
                };
                components.insert("minecraft:axolotl/variant", name);
            }
        }
        "minecraft:tropical_fish_bucket" => {
            if let Some(variant) = data.get("BucketVariantTag").and_then(number) {
                data.remove("BucketVariantTag");
                #[allow(clippy::cast_possible_truncation)]
                let packed = variant as i32;
                let pattern = match packed & 0xffff {
                    1 => "flopper",
                    256 => "sunstreak",
                    257 => "stripey",
                    512 => "snooper",
                    513 => "glitter",
                    768 => "dasher",
                    769 => "blockfish",
                    1024 => "brinely",
                    1025 => "betty",
                    1280 => "spotty",
                    1281 => "clayfish",
                    _ => "kob",
                };
                components.insert("minecraft:tropical_fish/pattern", pattern);
                components.insert(
                    "minecraft:tropical_fish/base_color",
                    dye_color(packed >> 16 & 0xff),
                );
                components.insert(
                    "minecraft:tropical_fish/pattern_color",
                    dye_color(packed >> 24 & 0xff),
                );
            }
        }
        _ => {}
    }
}

fn painting_variant(components: &mut Compound) {
    let Some(Tag::Compound(data)) = components.get("minecraft:entity_data") else {
        return;
    };
    if get_str(data, "id") != Some("minecraft:painting") {
        return;
    }
    let mut data = data.clone();
    let variant = data.remove("variant");
    let only_id = data.len() == 1 && data.get("id").is_some() || data.is_empty();
    if only_id {
        components.remove("minecraft:entity_data");
    } else {
        components.insert("minecraft:entity_data", data);
    }
    if let Some(variant) = variant {
        components.insert("minecraft:painting/variant", variant);
    }
}

/// `ExplorerMapItemFix`.
fn explorer_map(c: &mut Compound) {
    const TYPES: &[(&str, &str, &str)] = &[
        (
            "minecraft:mansion",
            "minecraft:woodland_explorer_map",
            "filled_map.mansion",
        ),
        (
            "minecraft:monument",
            "minecraft:ocean_explorer_map",
            "filled_map.monument",
        ),
        (
            "minecraft:trial_chambers",
            "minecraft:trial_explorer_map",
            "filled_map.trial_chambers",
        ),
        (
            "minecraft:jungle_temple",
            "minecraft:jungle_explorer_map",
            "filled_map.explorer_jungle",
        ),
        (
            "minecraft:swamp_hut",
            "minecraft:swamp_explorer_map",
            "filled_map.explorer_swamp",
        ),
        (
            "minecraft:village_desert",
            "minecraft:desert_village_map",
            "filled_map.village_desert",
        ),
        (
            "minecraft:village_plains",
            "minecraft:plains_village_map",
            "filled_map.village_plains",
        ),
        (
            "minecraft:village_savanna",
            "minecraft:savanna_village_map",
            "filled_map.village_savanna",
        ),
        (
            "minecraft:village_snowy",
            "minecraft:snowy_village_map",
            "filled_map.village_snowy",
        ),
        (
            "minecraft:village_taiga",
            "minecraft:taiga_village_map",
            "filled_map.village_taiga",
        ),
        (
            "minecraft:red_x",
            "minecraft:buried_treasure_map",
            "filled_map.buried_treasure",
        ),
    ];
    if id_of(c, "id") != "minecraft:filled_map" {
        return;
    }
    let Some(components) = compound_mut(c, "components") else {
        return;
    };
    let Some(kind) = components
        .get("minecraft:map_decorations")
        .and_then(Tag::as_compound)
        .and_then(|d| d.get("+"))
        .and_then(Tag::as_compound)
        .map(|d| id_of(d, "type"))
    else {
        return;
    };
    let Some((_, item, legacy)) = TYPES.iter().find(|(t, _, _)| *t == kind) else {
        return;
    };
    if components
        .get("minecraft:item_name")
        .and_then(text::plain_translation_key)
        == Some(*legacy)
    {
        components.remove("minecraft:item_name");
    }
    c.insert("id", *item);
}

/// `FoodToConsumableFix`.
fn food_to_consumable(m: &mut Compound) {
    let Some(Tag::Compound(mut food)) = m.remove("minecraft:food") else {
        return;
    };
    let eat_seconds = float_or(food.get("eat_seconds"), 1.6);
    let effects: Vec<Tag> = list(&food, "effects")
        .iter()
        .map(|effect| {
            let mut out = Compound::new();
            out.insert("type", "minecraft:apply_effects");
            let inner = effect.as_compound().and_then(|e| e.get("effect")).cloned();
            out.insert("effects", list_of(inner.into_iter().collect()));
            out.insert(
                "probability",
                float_or(effect.as_compound().and_then(|e| e.get("probability")), 1.0),
            );
            Tag::Compound(out)
        })
        .collect();
    if let Some(remainder) = food.get("using_converts_to") {
        m.insert("minecraft:use_remainder", remainder.clone());
    }
    for key in ["eat_seconds", "effects", "using_converts_to"] {
        food.remove(key);
    }
    m.insert("minecraft:food", food);
    let mut consumable = Compound::new();
    consumable.insert("consume_seconds", eat_seconds);
    consumable.insert("on_consume_effects", list_of(effects));
    m.insert("minecraft:consumable", consumable);
}

/// `LockComponentPredicateFix.fixLock`: a lock name becomes an item predicate on the custom
/// name; `None` drops the lock.
pub(super) fn lock_predicate(lock: &Tag) -> Option<Tag> {
    let name = lock.as_str().filter(|n| !n.is_empty())?;
    let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
    let mut components = Compound::new();
    components.insert("minecraft:custom_name", format!("\"{escaped}\""));
    let mut predicate = Compound::new();
    predicate.insert("components", components);
    Some(Tag::Compound(predicate))
}

/// `InvalidLockComponentFix.isBrokenLock`.
pub(super) fn is_broken_lock(lock: &Tag) -> bool {
    lock.as_compound()
        .filter(|c| c.len() == 1)
        .and_then(|c| c.get("components"))
        .and_then(Tag::as_compound)
        .filter(|c| c.len() == 1)
        .and_then(|c| get_str(c, "minecraft:custom_name"))
        == Some("\"\"")
}

/// `TooltipDisplayComponentFix`.
fn tooltip_display(m: &mut Compound) {
    const ADDITIONAL: &[&str] = &[
        "minecraft:banner_patterns",
        "minecraft:bees",
        "minecraft:block_entity_data",
        "minecraft:block_state",
        "minecraft:bundle_contents",
        "minecraft:charged_projectiles",
        "minecraft:container",
        "minecraft:container_loot",
        "minecraft:firework_explosion",
        "minecraft:fireworks",
        "minecraft:instrument",
        "minecraft:map_id",
        "minecraft:painting/variant",
        "minecraft:pot_decorations",
        "minecraft:potion_contents",
        "minecraft:tropical_fish/pattern",
        "minecraft:written_book_content",
    ];
    fn hide(hidden: &mut Vec<&'static str>, id: &'static str) {
        if !hidden.contains(&id) {
            hidden.push(id);
        }
    }
    let mut hidden: Vec<&'static str> = Vec::new();
    for id in ["minecraft:can_place_on", "minecraft:can_break"] {
        if let Some(Tag::Compound(component)) = m.get_mut(id)
            && let Some(predicates) = component.get("predicates").cloned()
        {
            if !bool_or(component.get("show_in_tooltip"), true) {
                hide(&mut hidden, id);
            }
            m.insert(id, predicates);
        }
    }
    for (id, unwrap) in [
        ("minecraft:trim", None),
        ("minecraft:unbreakable", None),
        ("minecraft:dyed_color", Some("rgb")),
        ("minecraft:attribute_modifiers", Some("modifiers")),
        ("minecraft:enchantments", Some("levels")),
        ("minecraft:stored_enchantments", Some("levels")),
        ("minecraft:jukebox_playable", Some("song")),
    ] {
        let Some(Tag::Compound(component)) = m.get_mut(id) else {
            continue;
        };
        if !bool_or(component.get("show_in_tooltip"), true) {
            hide(&mut hidden, id);
        }
        component.remove("show_in_tooltip");
        if let Some(field) = unwrap
            && let Some(inner) = component.get(field).cloned()
        {
            m.insert(id, inner);
        }
    }
    let hide_tooltip = m.remove("minecraft:hide_tooltip").is_some();
    if m.remove("minecraft:hide_additional_tooltip").is_some() {
        for id in ADDITIONAL {
            if m.get(id).is_some() {
                hide(&mut hidden, id);
            }
        }
    }
    if !hidden.is_empty() || hide_tooltip {
        java_hash_set_order(&mut hidden);
        let mut display = Compound::new();
        display.insert("hide_tooltip", hide_tooltip);
        display.insert(
            "hidden_components",
            list_of(
                hidden
                    .into_iter()
                    .map(|id| Tag::String(id.to_owned()))
                    .collect(),
            ),
        );
        m.insert("minecraft:tooltip_display", display);
    }
}

/// `PotDecorationsComponentUnflatteningFix.unpackList`: four sherds as a map of item stacks.
pub(super) fn unpack_pot_decorations(original: &mut Tag) {
    let Tag::List(ids) = original else {
        return;
    };
    let mut result = Compound::new();
    for (i, side) in ["back", "left", "right", "front"].into_iter().enumerate() {
        let id = match ids.0.get(i) {
            Some(Tag::String(id)) => id.as_str(),
            _ => "minecraft:brick",
        };
        if id.is_empty() {
            return;
        }
        let mut stack = Compound::new();
        stack.insert("id", id);
        result.insert(side, stack);
    }
    *original = Tag::Compound(result);
}

/// Reorders strings into the iteration order of a `java.util.HashSet` that got them in this
/// order (Vanilla writes the hidden components from one).
fn java_hash_set_order(items: &mut [&str]) {
    let mut capacity: usize = 16;
    while items.len() > capacity / 4 * 3 {
        capacity *= 2;
    }
    let mask = u32::try_from(capacity - 1).unwrap_or(u32::MAX);
    items.sort_by_key(|s| {
        let h = s.encode_utf16().fold(0u32, |h, unit| {
            h.wrapping_mul(31).wrapping_add(u32::from(unit))
        });
        (h ^ (h >> 16)) & mask
    });
}
