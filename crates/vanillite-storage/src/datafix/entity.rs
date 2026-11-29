//! Entities and player data.

use vanillite_nbt::{Compound, Tag};

use super::item::{self, item_field, items};
use super::{
    Ctx, block_entity, block_state, bool_or, compound_mut, double_or, empty, fix_block_pos,
    fix_inline_block_pos, float_or, get_str, id_of, int_or, list_mut, list_of, ns, number, rename,
    rename_and_fix, steps, text,
};

/// An entity with its passengers (`ENTITY_TREE`).
pub(super) fn entity_tree(tag: &mut Tag, cx: Ctx) {
    let Tag::Compound(c) = tag else { return };
    entity(c, cx);
    for passenger in list_mut(c, "Passengers").into_iter().flatten() {
        entity_tree(passenger, cx.child());
    }
}

/// One entity (`ENTITY`). Vanilla's typed fixers do not see entities without an id.
fn entity(c: &mut Compound, cx: Ctx) {
    if get_str(c, "id").is_none() {
        return;
    }
    for key in steps(cx) {
        step(c, key);
        if (4290_0..=4292_0).contains(&key) {
            text::field_step(c, "CustomName", key);
            match id_of(c, "id").as_str() {
                "minecraft:text_display" => text::field_step(c, "text", key),
                "minecraft:command_block_minecart" => text::field_step(c, "LastOutput", key),
                _ => {}
            }
        }
    }
    children(c, cx.child());
}

/// The fixes of one version step of an entity's own fields.
pub(super) fn step(c: &mut Compound, key: i32) {
    let id = id_of(c, "id");
    match key {
        3568_0 => {
            match id.as_str() {
                "minecraft:mooshroom" => {
                    let mut entry = Compound::new();
                    if let Some(effect) = c.get("EffectId").and_then(effect_name) {
                        entry.insert("id", effect);
                    }
                    if let Some(duration) = c.get("EffectDuration") {
                        entry.insert("duration", duration.clone());
                    }
                    if !entry.is_empty() {
                        c.insert("stew_effects", list_of(vec![Tag::Compound(entry)]));
                    }
                    c.remove("EffectId");
                    c.remove("EffectDuration");
                }
                "minecraft:arrow" => effect_list(c, "CustomPotionEffects", "custom_potion_effects"),
                "minecraft:area_effect_cloud" => effect_list(c, "Effects", "effects"),
                _ => {}
            }
            effect_list(c, "ActiveEffects", "active_effects");
        }
        // `PrimedTntBlockStateFixer`.
        3683_0 => {
            if id == "minecraft:tnt" {
                let mut state = Compound::new();
                state.insert("Name", "minecraft:tnt");
                c.insert("block_state", state);
                if let Some(fuse) = c.get("Fuse").cloned() {
                    c.insert("fuse", fuse);
                }
            }
        }
        // `FixProjectileStoredItem`.
        3685_0 => {
            let item = match id.as_str() {
                "minecraft:arrow" => {
                    let plain = c
                        .get("Potion")
                        .and_then(Tag::as_str)
                        .is_none_or(|p| p == "minecraft:empty");
                    Some(if plain {
                        "minecraft:arrow"
                    } else {
                        "minecraft:tipped_arrow"
                    })
                }
                "minecraft:spectral_arrow" => Some("minecraft:spectral_arrow"),
                _ => None,
            };
            if let Some(item) = item {
                let mut stack = Compound::new();
                stack.insert("id", item);
                stack.insert("Count", 1);
                c.insert("item", stack);
            }
        }
        3808_0 if id == "minecraft:horse" => body_armor(c, "ArmorItem", true),
        3808_1 if id == "minecraft:llama" => body_armor(c, "DecorItem", false),
        3808_2 if id == "minecraft:trader_llama" => body_armor(c, "DecorItem", false),
        // `ChestedHorsesInventoryZeroIndexingFix`.
        3809_0 => {
            if matches!(
                id.as_str(),
                "minecraft:llama"
                    | "minecraft:trader_llama"
                    | "minecraft:mule"
                    | "minecraft:donkey"
            ) {
                for stack in list_mut(c, "Items").into_iter().flatten() {
                    if let Tag::Compound(stack) = stack
                        && let Some(slot) = stack.get("Slot")
                    {
                        #[allow(clippy::cast_possible_truncation)] // `(byte)`.
                        let slot = (int_or(Some(slot), 2) - 2) as i8;
                        stack.insert("Slot", slot);
                    }
                }
            }
        }
        // `FixWolfHealth`.
        3812_0 => {
            if id == "minecraft:wolf" {
                let mut adjusted = false;
                for attribute in list_mut(c, "Attributes").into_iter().flatten() {
                    if let Tag::Compound(attribute) = attribute
                        && ns(get_str(attribute, "Name").unwrap_or(""))
                            == "minecraft:generic.max_health"
                        && let Some(base) = attribute.get("Base")
                        && double_or(Some(base), 0.0) == 20.0
                    {
                        attribute.insert("Base", 40.0f64);
                        adjusted = true;
                    }
                }
                if adjusted && let Some(health) = c.get("Health") {
                    let health = float_or(Some(health), 0.0) * 2.0;
                    c.insert("Health", health);
                }
            }
        }
        // `BlockPosFormatAndRenamesFix`.
        3813_0 => {
            let fields: &[(&str, &str)] = match id.as_str() {
                "minecraft:bee" => &[("HivePos", "hive_pos"), ("FlowerPos", "flower_pos")],
                "minecraft:end_crystal" => &[("BeamTarget", "beam_target")],
                "minecraft:wandering_trader" => &[("WanderTarget", "wander_target")],
                "minecraft:witch"
                | "minecraft:ravager"
                | "minecraft:pillager"
                | "minecraft:illusioner"
                | "minecraft:evoker"
                | "minecraft:vindicator" => &[("PatrolTarget", "patrol_target")],
                _ => &[],
            };
            for (from, to) in fields {
                rename_and_fix(c, from, to, fix_block_pos);
            }
            rename_and_fix(c, "Leash", "leash", fix_block_pos);
        }
        3814_0 => legacy_attribute_names(c),
        // `TippedArrowPotionToItemFix`.
        3818_2 => {
            if id == "minecraft:arrow" {
                let potion = c.remove("Potion");
                let effects = c.remove("custom_potion_effects");
                let color = c.remove("Color");
                if (potion.is_some() || effects.is_some() || color.is_some())
                    && let Some(Tag::Compound(stack)) = c.get_mut("item")
                {
                    let mut tag = match stack.remove("tag") {
                        Some(Tag::Compound(tag)) => tag,
                        _ => Compound::new(),
                    };
                    for (field, value) in [
                        ("Potion", potion),
                        ("custom_potion_effects", effects),
                        ("CustomPotionColor", color),
                    ] {
                        if let Some(value) = value {
                            tag.insert(field, value);
                        }
                    }
                    stack.insert("tag", tag);
                }
            }
        }
        // `ParticleUnflatteningFix`; the typed particle moves to `custom_particle` in 1.21.5 and
        // Vanilla leaves the old `Particle` as it was.
        3818_4 => {
            if id == "minecraft:area_effect_cloud"
                && let Some(mut fixed) = c.get("Particle").cloned()
            {
                particle(&mut fixed);
                c.insert("custom_particle", fixed);
            }
        }
        4420_0 => {
            if id == "minecraft:area_effect_cloud"
                && c.get("custom_particle").is_none()
                && let Some(particle) = c.get("Particle").cloned()
            {
                c.insert("custom_particle", particle);
            }
        }
        // `AreaEffectCloudPotionFix`.
        3818_6 => {
            if id == "minecraft:area_effect_cloud" {
                let color = c.remove("Color");
                let effects = c.remove("effects");
                let potion = c.remove("Potion");
                if color.is_some() || effects.is_some() || potion.is_some() {
                    let mut contents = Compound::new();
                    for (field, value) in [
                        ("custom_color", color),
                        ("custom_effects", effects),
                        ("potion", potion),
                    ] {
                        if let Some(value) = value {
                            contents.insert(field, value);
                        }
                    }
                    c.insert("potion_contents", contents);
                }
            }
        }
        // `EmptyItemInVillagerTradeFix`.
        3828_0 => {
            if let Some(offers) = compound_mut(c, "Offers") {
                for trade in list_mut(offers, "Recipes").into_iter().flatten() {
                    if let Tag::Compound(trade) = trade {
                        let buy_b = trade.get("buyB").and_then(Tag::as_compound);
                        let id = buy_b.map_or_else(
                            || "minecraft:air".to_owned(),
                            |b| ns(get_str(b, "id").unwrap_or("minecraft:air")).into_owned(),
                        );
                        if id == "minecraft:air" || buy_b.is_none_or(|b| stack_count(b) == 0) {
                            trade.remove("buyB");
                        }
                    }
                }
            }
        }
        3945_0 => attribute_ids(c),
        4055_0 => attribute_renames(c, item::attribute_prefix),
        4067_0 => boat_split(c, &id),
        // `EntitySalmonSizeFix`.
        4081_0 => {
            if id == "minecraft:salmon" && get_str(c, "type") != Some("large") {
                c.insert("type", "medium");
            }
        }
        4173_0 => {
            if id == "minecraft:tnt_minecart" {
                rename(c, "TNTFuse", "fuse");
            }
        }
        // `EntityAttributeBaseValueFix` (follow range).
        4187_0 => {
            let (old, new) = match id.as_str() {
                "minecraft:villager" | "minecraft:bee" | "minecraft:allay" => (48.0, 16.0),
                "minecraft:llama" => (40.0, 16.0),
                "minecraft:piglin_brute" => (16.0, 12.0),
                "minecraft:warden" => (16.0, 24.0),
                _ => return,
            };
            if let Some(Tag::List(attributes)) = c.get_mut("attributes") {
                for attribute in &mut attributes.0 {
                    if let Tag::Compound(attribute) = attribute
                        && ns(get_str(attribute, "id").unwrap_or("")) == "minecraft:follow_range"
                    {
                        let base = double_or(attribute.get("base"), 0.0);
                        attribute.insert("base", if base == old { new } else { base });
                    }
                }
            }
        }
        4293_0 => drop_chances(c),
        4296_0 => {
            if id == "minecraft:area_effect_cloud" {
                c.insert("potion_duration_scale", 0.25f32);
            }
        }
        4300_0 => saddle(c, &id),
        4301_0 => equipment(c),
        4303_0 => fall_distance(c),
        // `ThrownPotionSplitFix`.
        4306_0 => {
            if id == "minecraft:potion" {
                let item = c
                    .get("Item")
                    .and_then(Tag::as_compound)
                    .map(|i| id_of(i, "id"))
                    .unwrap_or_default();
                let new = if item == "minecraft:lingering_potion" {
                    "minecraft:lingering_potion"
                } else {
                    "minecraft:splash_potion"
                };
                c.insert("id", new);
            }
        }
        // `InlineBlockPosFormatFix`.
        4314_0 => {
            fix_inline_block_pos(c, "SleepingX", "SleepingY", "SleepingZ", "sleeping_pos");
            match id.as_str() {
                "minecraft:vex" => {
                    rename(c, "LifeTicks", "life_ticks");
                    fix_inline_block_pos(c, "BoundX", "BoundY", "BoundZ", "bound_pos");
                }
                "minecraft:phantom" => {
                    rename(c, "Size", "size");
                    fix_inline_block_pos(c, "AX", "AY", "AZ", "anchor_pos");
                }
                "minecraft:turtle" => {
                    for key in ["TravelPosX", "TravelPosY", "TravelPosZ"] {
                        c.remove(key);
                    }
                    fix_inline_block_pos(c, "HomePosX", "HomePosY", "HomePosZ", "home_pos");
                    rename(c, "HasEgg", "has_egg");
                }
                "minecraft:item_frame"
                | "minecraft:glow_item_frame"
                | "minecraft:painting"
                | "minecraft:leash_knot" => {
                    fix_inline_block_pos(c, "TileX", "TileY", "TileZ", "block_pos");
                }
                _ => {}
            }
        }
        4424_0 => locator_bar_style(c),
        // `CopperGolemWeatherStateFix`.
        4535_0 => {
            if id == "minecraft:copper_golem"
                && let Some(state) = c.get_mut("weather_state")
            {
                *state = Tag::String(
                    match int_or(Some(state), 0) {
                        1 => "exposed",
                        2 => "weathered",
                        3 => "oxidized",
                        _ => "unaffected",
                    }
                    .to_owned(),
                );
            }
        }
        4763_0 => {
            if id == "minecraft:villager" || id == "minecraft:zombie_villager" {
                c.insert("VillagerDataFinalized", true);
            }
        }
        // `RemoveBlockEntityTagFix`: falling beds keep no block entity.
        4885_0 => {
            if id == "minecraft:falling_block"
                && c.get("TileEntityData")
                    .and_then(Tag::as_compound)
                    .is_some_and(|data| id_of(data, "id") == "minecraft:bed")
            {
                c.remove("TileEntityData");
            }
        }
        4888_0 => attribute_renames(c, item::nameplate),
        _ => {}
    }
}

/// The nested objects of an entity, at their current places.
fn children(c: &mut Compound, cx: Ctx) {
    let id = id_of(c, "id");
    if let Some(equipment) = compound_mut(c, "equipment") {
        for slot in [
            "mainhand", "offhand", "feet", "legs", "chest", "head", "body", "saddle",
        ] {
            item_field(equipment, slot, cx);
        }
    }
    // The fields `equipment` replaced stay as Vanilla's fix left them.
    for field in ["Items", "Inventory"] {
        items(c, field, cx);
    }
    if let Some(offers) = compound_mut(c, "Offers") {
        for trade in list_mut(offers, "Recipes").into_iter().flatten() {
            if let Tag::Compound(trade) = trade {
                for field in ["buy", "buyB", "sell"] {
                    item_field(trade, field, cx);
                }
            }
        }
    }
    match id.as_str() {
        "minecraft:item"
        | "minecraft:item_frame"
        | "minecraft:glow_item_frame"
        | "minecraft:potion"
        | "minecraft:splash_potion"
        | "minecraft:lingering_potion" => {
            item_field(c, "Item", cx);
        }
        "minecraft:arrow" | "minecraft:spectral_arrow" => {
            item_field(c, "item", cx);
            item_field(c, "weapon", cx);
        }
        "minecraft:trident" | "minecraft:item_display" | "minecraft:ominous_item_spawner" => {
            item_field(c, "item", cx);
        }
        "minecraft:firework_rocket" => item_field(c, "FireworksItem", cx),
        "minecraft:falling_block" => {
            if let Some(Tag::Compound(data)) = c.get_mut("TileEntityData") {
                block_entity::block_entity(data, cx);
            }
        }
        "minecraft:spawner_minecart" => block_entity::spawner(c, cx),
        "minecraft:area_effect_cloud" => {
            if let Some(Tag::Compound(particle)) = c.get_mut("custom_particle") {
                item_field(particle, "item", cx);
                if let Some(Tag::Compound(state)) = particle.get_mut("block_state") {
                    block_state(state, cx);
                }
            }
        }
        _ => {}
    }
    for field in [
        "BlockState",
        "carriedBlockState",
        "DisplayState",
        "block_state",
        "inBlockState",
    ] {
        if let Some(Tag::Compound(state)) = c.get_mut(field) {
            block_state(state, cx);
        }
    }
    for field in ["CustomName", "text", "LastOutput"] {
        if let Some(tag) = c.get_mut(field) {
            text::children(tag, cx);
        }
    }
}

/// Upgrades player data (`players/data/<uuid>.dat`) of an older version in place and sets the
/// current `DataVersion`.
pub fn upgrade_player(root: &mut Compound) {
    let cx = Ctx::new(super::data_version(root));
    for key in steps(cx) {
        match key {
            3568_0 => effect_list(root, "ActiveEffects", "active_effects"),
            3814_0 => legacy_attribute_names(root),
            3945_0 => attribute_ids(root),
            4055_0 => attribute_renames(root, item::attribute_prefix),
            4303_0 => fall_distance(root),
            // `PlayerEquipmentFix`.
            4312_0 => {
                let mut equipment = Compound::new();
                if let Some(inventory) = list_mut(root, "Inventory") {
                    inventory.retain(|stack| {
                        let slot = stack
                            .as_compound()
                            .map_or(-1, |s| int_or(s.get("Slot"), -1));
                        let name = match slot {
                            100 => "feet",
                            101 => "legs",
                            102 => "chest",
                            103 => "head",
                            -106 => "offhand",
                            _ => return true,
                        };
                        if let Some(stack) = stack.as_compound() {
                            let mut stack = stack.clone();
                            stack.remove("Slot");
                            equipment.insert(name, stack);
                        }
                        false
                    });
                }
                root.insert("equipment", equipment);
            }
            4314_0 => {
                fix_inline_block_pos(root, "SleepingX", "SleepingY", "SleepingZ", "sleeping_pos");
                if let (Some(x), Some(y), Some(z)) = (
                    root.get("SpawnX").and_then(number),
                    root.get("SpawnY").and_then(number),
                    root.get("SpawnZ").and_then(number),
                ) {
                    let mut respawn = Compound::new();
                    #[allow(clippy::cast_possible_truncation)]
                    respawn.insert("pos", Tag::IntArray(vec![x as i32, y as i32, z as i32]));
                    for (from, to) in [
                        ("SpawnAngle", "angle"),
                        ("SpawnDimension", "dimension"),
                        ("SpawnForced", "forced"),
                    ] {
                        if let Some(value) = root.get(from) {
                            respawn.insert(to, value.clone());
                        }
                    }
                    for key in [
                        "SpawnX",
                        "SpawnY",
                        "SpawnZ",
                        "SpawnAngle",
                        "SpawnDimension",
                        "SpawnForced",
                    ] {
                        root.remove(key);
                    }
                    root.insert("respawn", respawn);
                }
                if let Some(Tag::Compound(pos)) = root.remove("enteredNetherPosition") {
                    let pos =
                        ["x", "y", "z"].map(|axis| Tag::Double(double_or(pos.get(axis), 0.0)));
                    root.insert("entered_nether_pos", list_of(pos.into()));
                }
            }
            4424_0 => locator_bar_style(root),
            // `PlayerRespawnDataFix`.
            4548_0 => {
                if let Some(Tag::Compound(respawn)) = root.get_mut("respawn") {
                    let dimension = get_str(respawn, "dimension")
                        .unwrap_or("minecraft:overworld")
                        .to_owned();
                    respawn.insert("dimension", dimension);
                    let yaw = float_or(respawn.get("angle"), 0.0);
                    respawn.insert("yaw", yaw);
                    respawn.insert("pitch", 0.0f32);
                    respawn.remove("angle");
                }
            }
            4888_0 => attribute_renames(root, item::nameplate),
            _ => {}
        }
    }
    items(root, "Inventory", cx);
    items(root, "EnderItems", cx);
    if let Some(equipment) = compound_mut(root, "equipment") {
        for slot in [
            "mainhand", "offhand", "feet", "legs", "chest", "head", "body", "saddle",
        ] {
            item_field(equipment, slot, cx);
        }
    }
    if let Some(vehicle) = compound_mut(root, "RootVehicle")
        && let Some(entity) = vehicle.get_mut("Entity")
    {
        entity_tree(entity, cx);
    }
    for field in ["ShoulderEntityLeft", "ShoulderEntityRight"] {
        if let Some(entity) = root.get_mut(field) {
            entity_tree(entity, cx);
        }
    }
    for pearl in list_mut(root, "ender_pearls").into_iter().flatten() {
        entity_tree(pearl, cx);
    }
    root.insert("DataVersion", vanillite_data::version::DATA_VERSION);
}

/// `MobEffectIdFix.ID_MAP`: the effect of a legacy numeric id.
pub(super) fn effect_name(id: &Tag) -> Option<&'static str> {
    const EFFECTS: [&str; 33] = [
        "minecraft:speed",
        "minecraft:slowness",
        "minecraft:haste",
        "minecraft:mining_fatigue",
        "minecraft:strength",
        "minecraft:instant_health",
        "minecraft:instant_damage",
        "minecraft:jump_boost",
        "minecraft:nausea",
        "minecraft:regeneration",
        "minecraft:resistance",
        "minecraft:fire_resistance",
        "minecraft:water_breathing",
        "minecraft:invisibility",
        "minecraft:blindness",
        "minecraft:night_vision",
        "minecraft:hunger",
        "minecraft:weakness",
        "minecraft:poison",
        "minecraft:wither",
        "minecraft:health_boost",
        "minecraft:absorption",
        "minecraft:saturation",
        "minecraft:glowing",
        "minecraft:levitation",
        "minecraft:luck",
        "minecraft:unluck",
        "minecraft:slow_falling",
        "minecraft:conduit_power",
        "minecraft:dolphins_grace",
        "minecraft:bad_omen",
        "minecraft:hero_of_the_village",
        "minecraft:darkness",
    ];
    number(id)?;
    let index = usize::try_from(int_or(Some(id), 0)).ok()?.checked_sub(1)?;
    EFFECTS.get(index).copied()
}

/// `MobEffectIdFix.updateMobEffectInstance`.
fn effect_instance(effect: &mut Compound) {
    let id = effect.remove("Id");
    if let Some(name) = id.as_ref().and_then(effect_name) {
        effect.insert("id", name);
    }
    rename(effect, "Ambient", "ambient");
    rename(effect, "Amplifier", "amplifier");
    rename(effect, "Duration", "duration");
    rename(effect, "ShowParticles", "show_particles");
    rename(effect, "ShowIcon", "show_icon");
    if let Some(hidden) = effect.remove("HiddenEffect") {
        let mut hidden = hidden;
        if let Tag::Compound(inner) = &mut hidden {
            effect_instance(inner);
        }
        effect.insert("hidden_effect", hidden);
    }
}

/// `MobEffectIdFix.updateMobEffectInstanceList`.
pub(super) fn effect_list(c: &mut Compound, from: &str, to: &str) {
    if let Some(Tag::List(mut effects)) = c.remove(from) {
        for effect in &mut effects.0 {
            if let Tag::Compound(effect) = effect {
                effect_instance(effect);
            }
        }
        c.insert(to, effects);
    }
}

/// `MobEffectIdFix.updateSuspiciousStewEntry`.
pub(super) fn stew_entry(entry: &mut Compound) {
    let id = entry.remove("EffectId");
    if let Some(name) = id.as_ref().and_then(effect_name) {
        entry.insert("id", name);
    }
    if let Some(duration) = entry.remove("EffectDuration") {
        entry.insert("duration", duration);
    }
}

/// `HorseBodyArmorItemFix`.
fn body_armor(c: &mut Compound, field: &str, clear_armor_items: bool) {
    let Some(armor) = c.remove(field) else {
        return;
    };
    if clear_armor_items {
        if let Some(armor_items) = c.get_mut("ArmorItems") {
            let mut entries = match std::mem::replace(armor_items, empty()) {
                Tag::List(list) => list.0,
                _ => Vec::new(),
            };
            if let Some(entry) = entries.get_mut(2) {
                *entry = empty();
            }
            *armor_items = list_of(entries);
        }
        if let Some(chances) = c.get_mut("ArmorDropChances") {
            let mut entries = match std::mem::replace(chances, empty()) {
                Tag::List(list) => list.0,
                _ => Vec::new(),
            };
            if let Some(entry) = entries.get_mut(2) {
                *entry = Tag::Float(0.085);
            }
            *chances = list_of(entries);
        }
    }
    c.insert("body_armor_item", armor);
    c.insert("body_armor_drop_chance", 2.0f32);
}

/// `AttributesRenameLegacy` (jump strength) of `Attributes`.
fn legacy_attribute_names(c: &mut Compound) {
    for attribute in list_mut(c, "Attributes").into_iter().flatten() {
        if let Tag::Compound(attribute) = attribute
            && let Some(Tag::String(name)) = attribute.get_mut("Name")
            && ns(name) == "minecraft:horse.jump_strength"
        {
            "minecraft:generic.jump_strength".clone_into(name);
        }
    }
}

/// `AttributeModifierIdFix` of an entity or player.
fn attribute_ids(c: &mut Compound) {
    let Some(Tag::List(mut attributes)) = c.remove("Attributes") else {
        return;
    };
    for attribute in &mut attributes.0 {
        let Tag::Compound(attribute) = attribute else {
            continue;
        };
        rename(attribute, "Name", "id");
        rename(attribute, "Base", "base");
        if let Some(Tag::List(mut modifiers)) = attribute.remove("Modifiers") {
            for modifier in &mut modifiers.0 {
                if let Tag::Compound(modifier) = modifier {
                    rename(modifier, "UUID", "uuid");
                    rename(modifier, "Name", "name");
                    rename(modifier, "Amount", "amount");
                    if let Some(operation) = modifier.remove("Operation") {
                        let name = match int_or(Some(&operation), 0) {
                            0 => "add_value",
                            1 => "add_multiplied_base",
                            2 => "add_multiplied_total",
                            _ => "invalid",
                        };
                        modifier.insert("operation", name);
                    }
                }
            }
            attribute.insert("modifiers", list_of(item::modifier_ids(modifiers.0)));
        }
    }
    c.insert("attributes", attributes);
}

/// `AttributesRenameFix` of `attributes`.
fn attribute_renames(c: &mut Compound, fix: fn(&str) -> Option<String>) {
    for attribute in list_mut(c, "attributes").into_iter().flatten() {
        if let Tag::Compound(attribute) = attribute
            && let Some(Tag::String(id)) = attribute.get_mut("id")
            && let Some(new) = fix(id)
        {
            *id = new;
        }
    }
}

/// `BoatSplitFix`: one entity type per boat kind (1.21.2).
fn boat_split(c: &mut Compound, id: &str) {
    let chest = match id {
        "minecraft:boat" => false,
        "minecraft:chest_boat" => true,
        _ => return,
    };
    let kind = get_str(c, "Type").unwrap_or("oak");
    let wood = match kind {
        "spruce" | "birch" | "jungle" | "acacia" | "cherry" | "dark_oak" | "mangrove" => kind,
        "bamboo" => "bamboo",
        _ => "oak",
    };
    let new = match (wood, chest) {
        ("bamboo", false) => "minecraft:bamboo_raft".to_owned(),
        ("bamboo", true) => "minecraft:bamboo_chest_raft".to_owned(),
        (wood, false) => format!("minecraft:{wood}_boat"),
        (wood, true) => format!("minecraft:{wood}_chest_boat"),
    };
    // Vanilla's fix keeps `Type` (its removal does not reach the written data).
    c.insert("id", new);
}

/// `DropChancesFormatFix`.
fn drop_chances(c: &mut Compound) {
    let parse = |tag: Option<Tag>| -> Vec<f32> {
        match tag {
            Some(Tag::List(list)) => list.0.iter().map(|t| float_or(Some(t), 0.085)).collect(),
            _ => Vec::new(),
        }
    };
    let armor = parse(c.remove("ArmorDropChances"));
    let hands = parse(c.remove("HandDropChances"));
    let body = c.remove("body_armor_drop_chance").as_ref().and_then(number);
    #[allow(clippy::cast_possible_truncation)]
    let body = body.map_or(0.085, |b| b as f32);
    let mut chances = Compound::new();
    for (names, values) in [
        (&["feet", "legs", "chest", "head"][..], &armor),
        (&["mainhand", "offhand"][..], &hands),
    ] {
        for (name, &chance) in names.iter().zip(values) {
            if chance != 0.085 {
                chances.insert(*name, chance);
            }
        }
    }
    if body != 0.085 {
        chances.insert("body", body);
    }
    if !chances.is_empty() {
        c.insert("drop_chances", chances);
    }
}

/// `SaddleEquipmentSlotFix`.
fn saddle(c: &mut Compound, id: &str) {
    let saddled = match id {
        "minecraft:horse"
        | "minecraft:skeleton_horse"
        | "minecraft:zombie_horse"
        | "minecraft:donkey"
        | "minecraft:mule"
        | "minecraft:camel"
        | "minecraft:llama"
        | "minecraft:trader_llama" => {
            if c.get("SaddleItem").is_none() {
                return;
            }
            rename(c, "SaddleItem", "saddle");
            true
        }
        "minecraft:pig" | "minecraft:strider" => {
            let saddled = bool_or(c.get("Saddle"), false);
            c.remove("Saddle");
            if saddled {
                let mut stack = Compound::new();
                stack.insert("id", "minecraft:saddle");
                stack.insert("count", 1);
                c.insert("saddle", stack);
            }
            saddled
        }
        _ => false,
    };
    if saddled {
        let mut chances = match c.remove("drop_chances") {
            Some(Tag::Compound(chances)) => chances,
            _ => Compound::new(),
        };
        chances.insert("saddle", 2.0f32);
        c.insert("drop_chances", chances);
    }
}

/// `EquipmentFormatFix`: armor, hand, body and saddle items in one `equipment` map. Vanilla's
/// fix leaves the old fields in the data as they were (its schema reads them twice); the game
/// ignores them.
fn equipment(c: &mut Compound) {
    let stacks = |field: &str| match c.get(field) {
        Some(Tag::List(list)) => list.0.clone(),
        _ => Vec::new(),
    };
    let mut armor = stacks("ArmorItems").into_iter();
    let mut hands = stacks("HandItems").into_iter();
    // Placeholders (empty stacks) have no id.
    let real =
        |tag: Option<Tag>| tag.filter(|t| t.as_compound().is_some_and(|s| s.get("id").is_some()));
    let slots = [
        ("mainhand", real(hands.next())),
        ("offhand", real(hands.next())),
        ("feet", real(armor.next())),
        ("legs", real(armor.next())),
        ("chest", real(armor.next())),
        ("head", real(armor.next())),
        ("body", real(c.get("body_armor_item").cloned())),
        ("saddle", real(c.get("saddle").cloned())),
    ];
    let mut equipment = Compound::new();
    for (slot, stack) in slots {
        if let Some(stack) = stack {
            equipment.insert(slot, stack);
        }
    }
    if !equipment.is_empty() {
        c.insert("equipment", equipment);
    }
}

/// `EntityFallDistanceFloatToDoubleFix`.
fn fall_distance(c: &mut Compound) {
    if let Some(distance) = c.remove("FallDistance") {
        c.insert("fall_distance", f64::from(float_or(Some(&distance), 0.0)));
    }
}

/// `AddFieldFix` of `locator_bar_icon.style`.
fn locator_bar_style(c: &mut Compound) {
    if let Some(icon) = compound_mut(c, "locator_bar_icon") {
        icon.insert("style", "minecraft:default");
    }
}

/// The count of an item stack in any format (`count` since 1.20.5, `Count` before).
fn stack_count(stack: &Compound) -> i32 {
    int_or(stack.get("count").or_else(|| stack.get("Count")), 0)
}

/// `ParticleUnflatteningFix`: a particle string (`minecraft:dust 1 0 0 1`) as a compound.
fn particle(tag: &mut Tag) {
    let Tag::String(description) = tag else {
        return;
    };
    let (name, args) = match description.split_once(' ') {
        Some((name, args)) => (name, Some(args)),
        None => (description.as_str(), None),
    };
    let id = ns(name).into_owned();
    let mut result = Compound::new();
    result.insert("type", id.as_str());
    if let Some(args) = args {
        let mut reader = Reader { s: args, pos: 0 };
        match id.as_str() {
            "minecraft:item" => {
                let mut stack = Compound::new();
                stack.insert("Count", 1);
                match args.find('{') {
                    None => stack.insert("id", args),
                    Some(start) => {
                        stack.insert("id", &args[..start]);
                        if let Ok(Tag::Compound(tag)) = vanillite_nbt::snbt::parse(&args[start..]) {
                            stack.insert("tag", tag);
                        }
                    }
                }
                result.insert("item", stack);
            }
            "minecraft:block"
            | "minecraft:block_marker"
            | "minecraft:falling_dust"
            | "minecraft:dust_pillar" => {
                let mut state = Compound::new();
                match args.find('[') {
                    None => state.insert("Name", ns(args).as_ref()),
                    Some(start) => {
                        state.insert("Name", ns(&args[..start]).as_ref());
                        let properties = block_properties(&args[start..]);
                        if !properties.is_empty() {
                            state.insert("Properties", properties);
                        }
                    }
                }
                result.insert("block_state", state);
            }
            "minecraft:dust" => {
                if let Some((color, scale)) = (|| {
                    let color = reader.vector()?;
                    reader.expect(' ')?;
                    Some((color, reader.float()?))
                })() {
                    result.insert("color", color);
                    result.insert("scale", scale);
                }
            }
            "minecraft:dust_color_transition" => {
                if let Some((from, scale, to)) = (|| {
                    let from = reader.vector()?;
                    reader.expect(' ')?;
                    let scale = reader.float()?;
                    reader.expect(' ')?;
                    Some((from, scale, reader.vector()?))
                })() {
                    result.insert("from_color", from);
                    result.insert("to_color", to);
                    result.insert("scale", scale);
                }
            }
            "minecraft:sculk_charge" => {
                if let Some(roll) = reader.float() {
                    result.insert("roll", roll);
                }
            }
            "minecraft:vibration" => {
                if let Some((x, y, z, ticks)) = (|| {
                    let x = reader.double()?;
                    reader.expect(' ')?;
                    let y = reader.double()?;
                    reader.expect(' ')?;
                    let z = reader.double()?;
                    reader.expect(' ')?;
                    Some((x, y, z, reader.int()?))
                })() {
                    #[allow(clippy::cast_possible_truncation)]
                    let floor = |v: f64| (v as f32).floor() as i32;
                    let mut destination = Compound::new();
                    destination.insert("type", "minecraft:block");
                    destination.insert("pos", Tag::IntArray(vec![floor(x), floor(y), floor(z)]));
                    result.insert("destination", destination);
                    result.insert("arrival_in_ticks", ticks);
                }
            }
            "minecraft:shriek" => {
                if let Some(delay) = reader.int() {
                    result.insert("delay", delay);
                }
            }
            _ => {}
        }
    }
    *tag = Tag::Compound(result);
}

/// `ParticleUnflatteningFix.parseBlockProperties`: `[key=value,…]`, nothing if malformed.
fn block_properties(s: &str) -> Compound {
    let mut reader = Reader { s, pos: 0 };
    let mut properties = Compound::new();
    let parsed = (|| {
        reader.expect('[')?;
        reader.skip_ws();
        while reader.peek().is_some_and(|c| c != ']') {
            reader.skip_ws();
            let key = reader.string()?;
            reader.skip_ws();
            reader.expect('=')?;
            reader.skip_ws();
            let value = reader.string()?;
            reader.skip_ws();
            properties.insert(key, value);
            match reader.peek() {
                Some(',') => reader.pos += 1,
                Some(_) => break,
                None => {}
            }
        }
        reader.expect(']')
    })();
    if parsed.is_some() {
        properties
    } else {
        Compound::new()
    }
}

/// Brigadier's `StringReader` for the particle arguments.
struct Reader<'a> {
    s: &'a str,
    pos: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<char> {
        self.s[self.pos..].chars().next()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, c: char) -> Option<()> {
        (self.peek() == Some(c)).then(|| self.pos += c.len_utf8())
    }

    /// A number token: digits, `.` and `-`.
    fn number_token(&mut self) -> &str {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_digit() || c == '.' || c == '-')
        {
            self.pos += 1;
        }
        &self.s[start..self.pos]
    }

    fn float(&mut self) -> Option<f32> {
        self.number_token().parse().ok()
    }

    fn double(&mut self) -> Option<f64> {
        self.number_token().parse().ok()
    }

    fn int(&mut self) -> Option<i32> {
        self.number_token().parse().ok()
    }

    fn vector(&mut self) -> Option<Tag> {
        let x = self.float()?;
        self.expect(' ')?;
        let y = self.float()?;
        self.expect(' ')?;
        let z = self.float()?;
        Some(list_of(vec![Tag::Float(x), Tag::Float(y), Tag::Float(z)]))
    }

    /// `readString`: a quoted string or an unquoted one (`0-9A-Za-z_-.+`).
    fn string(&mut self) -> Option<String> {
        match self.peek()? {
            quote @ ('"' | '\'') => {
                self.pos += 1;
                let mut out = String::new();
                let mut escaped = false;
                for c in self.s[self.pos..].chars() {
                    self.pos += c.len_utf8();
                    if escaped {
                        out.push(c);
                        escaped = false;
                    } else if c == '\\' {
                        escaped = true;
                    } else if c == quote {
                        return Some(out);
                    } else {
                        out.push(c);
                    }
                }
                None
            }
            _ => {
                let start = self.pos;
                while self.peek().is_some_and(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+')
                }) {
                    self.pos += 1;
                }
                Some(self.s[start..self.pos].to_owned())
            }
        }
    }
}
