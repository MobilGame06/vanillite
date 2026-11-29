//! Block entities, spawners and chunks.

use vanillite_nbt::{Compound, Tag};

use super::item::{self, item_field, items};
use super::tables::TRIAL_CHAMBER_CONFIGS;
use super::{
    Ctx, block_name, block_states, bool_or, compound_mut, double_or, dye_color, entity,
    fix_block_pos, get_str, id_of, int_or, list, list_mut, list_of, number, rename, rename_and_fix,
    steps, tag_eq, text,
};

/// One block entity (`BLOCK_ENTITY`). Vanilla's typed fixers do not see block entities without
/// an id (a falling block's `TileEntityData`).
pub(super) fn block_entity(c: &mut Compound, cx: Ctx) {
    if get_str(c, "id").is_none() {
        return;
    }
    for key in steps(cx) {
        step(c, key);
        if let Some(components) = compound_mut(c, "components") {
            item::components_step(components, key);
        }
        if (4290_0..=4292_0).contains(&key) {
            text_step(c, key);
        }
    }
    children(c, cx.child());
}

/// The text fields of a block entity.
fn text_step(c: &mut Compound, key: i32) {
    text::field_step(c, "CustomName", key);
    match id_of(c, "id").as_str() {
        "minecraft:skull" => text::field_step(c, "custom_name", key),
        "minecraft:command_block" => text::field_step(c, "LastOutput", key),
        "minecraft:sign" | "minecraft:hanging_sign" => {
            for side in ["front_text", "back_text"] {
                if let Some(side) = compound_mut(c, side) {
                    text::list_step(side, "messages", key);
                    text::list_step(side, "filtered_messages", key);
                }
            }
        }
        "minecraft:test_instance_block" => {
            if let Some(data) = compound_mut(c, "data") {
                text::field_step(data, "error_message", key);
            }
            for error in list_mut(c, "errors").into_iter().flatten() {
                if let Tag::Compound(error) = error {
                    text::field_step(error, "text", key);
                }
            }
        }
        _ => {}
    }
}

/// The fixes of one version step of a block entity's own fields.
pub(super) fn step(c: &mut Compound, key: i32) {
    let id = id_of(c, "id");
    match key {
        3564_0 if id == "minecraft:sign" => invalid_sign_data(c),
        3564_1 if id == "minecraft:hanging_sign" => invalid_sign_data(c),
        // `MobEffectIdFix` of beacons.
        3568_0 if id == "minecraft:beacon" => {
            for (from, to) in [
                ("Primary", "primary_effect"),
                ("Secondary", "secondary_effect"),
            ] {
                if let Some(old) = c.remove(from)
                    && let Some(name) = entity::effect_name(&old)
                {
                    c.insert(to, name);
                }
            }
        }
        3813_0 => match id.as_str() {
            "minecraft:beehive" => rename_and_fix(c, "FlowerPos", "flower_pos", fix_block_pos),
            "minecraft:end_gateway" => {
                rename_and_fix(c, "ExitPortal", "exit_portal", fix_block_pos)
            }
            _ => {}
        },
        // `BeehiveFieldRenameFix`.
        3818_0 if id == "minecraft:beehive" => {
            rename(c, "Bees", "bees");
            for bee in list_mut(c, "bees").into_iter().flatten() {
                if let Tag::Compound(bee) = bee {
                    rename(bee, "EntityData", "entity_data");
                    rename(bee, "TicksInHive", "ticks_in_hive");
                    rename(bee, "MinOccupationTicks", "min_ticks_in_hive");
                }
            }
        }
        // `BannerPatternFormatFix`.
        3818_1 if id == "minecraft:banner" => {
            if let Some(Tag::List(mut patterns)) = c.remove("Patterns") {
                for layer in &mut patterns.0 {
                    if let Tag::Compound(layer) = layer {
                        banner_layer(layer);
                    }
                }
                c.insert("patterns", patterns);
            } else if let Some(other) = c.remove("Patterns") {
                c.insert("patterns", other);
            }
        }
        // `PlayerHeadBlockProfileFix`.
        3820_0 if id == "minecraft:skull" => {
            let owner = c.remove("SkullOwner");
            let extra = c.remove("ExtraType");
            if let Some(owner) = owner.or(extra) {
                c.insert("profile", item::profile(&owner));
            }
        }
        3825_0 => match id.as_str() {
            // `BannerEntityCustomNameToOverrideComponentFix`.
            "minecraft:banner" => {
                if let Some(name) = get_str(c, "CustomName").map(str::to_owned)
                    && text::translation_key(&name)
                        .is_some_and(|k| k == "block.minecraft.ominous_banner")
                {
                    let mut components = Compound::new();
                    components.insert("minecraft:item_name", name);
                    components.insert("minecraft:hide_additional_tooltip", Compound::new());
                    c.insert("components", components);
                    c.remove("CustomName");
                }
            }
            // `TrialSpawnerConfigFix`.
            "minecraft:trial_spawner" => {
                let mut config = Compound::new();
                for key in [
                    "spawn_range",
                    "total_mobs",
                    "simultaneous_mobs",
                    "total_mobs_added_per_player",
                    "simultaneous_mobs_added_per_player",
                    "ticks_between_spawn",
                    "spawn_potentials",
                    "loot_tables_to_eject",
                    "items_to_drop_when_ominous",
                ] {
                    if let Some(value) = c.remove(key) {
                        config.insert(key, value);
                    }
                }
                if !config.is_empty() {
                    c.insert("normal_config", config);
                }
            }
            _ => {}
        },
        // `RemoveEmptyItemInBrushableBlockFix`.
        3833_0 if id == "minecraft:brushable_block" => {
            if let Some(Tag::Compound(stack)) = c.get("item") {
                let stack_id =
                    super::ns(get_str(stack, "id").unwrap_or("minecraft:air")).into_owned();
                let count = int_or(stack.get("count").or_else(|| stack.get("Count")), 0);
                if stack_id == "minecraft:air" || count == 0 {
                    c.remove("item");
                }
            }
        }
        // `JukeboxTicksSinceSongStartedFix`.
        3945_0 if id == "minecraft:jukebox" => {
            let long = |c: &Compound, k: &str| c.get(k).and_then(Tag::as_i64).unwrap_or(0);
            let ticks = long(c, "TickCount").wrapping_sub(long(c, "RecordStartTick"));
            for key in ["IsPlaying", "TickCount", "RecordStartTick"] {
                c.remove(key);
            }
            if ticks > 0 {
                c.insert("ticks_since_song_started", ticks);
            }
        }
        4054_0 if id == "minecraft:banner" => {
            if let Some(components) = compound_mut(c, "components") {
                item::ominous_banner_rarity(components);
            }
        }
        4061_0 if id == "minecraft:trial_spawner" => trial_spawner_registry(c),
        // `ContainerBlockEntityLockPredicateFix`.
        4068_0 => {
            if let Some(lock) = c.remove("Lock")
                && let Some(lock) = item::lock_predicate(&lock)
            {
                c.insert("lock", lock);
            }
        }
        // `InvalidBlockEntityLockFix`.
        4176_0 => {
            if c.get("lock").is_some_and(item::is_broken_lock) {
                c.remove("lock");
            }
        }
        // `BlockEntityFurnaceBurnTimeFix`.
        4181_0 => {
            if matches!(
                id.as_str(),
                "minecraft:furnace" | "minecraft:smoker" | "minecraft:blast_furnace"
            ) {
                rename(c, "CookTime", "cooking_time_spent");
                rename(c, "CookTimeTotal", "cooking_total_time");
                rename(c, "BurnTime", "lit_time_remaining");
                if let Some(remaining) = c.get("lit_time_remaining").cloned() {
                    c.insert("lit_total_time", remaining);
                }
            }
        }
        // `PotDecorationsBlockEntityUnflatteningFix`.
        4996_1 if id == "minecraft:decorated_pot" => {
            let mut sherds = c.remove("sherds").unwrap_or_else(|| list_of(Vec::new()));
            item::unpack_pot_decorations(&mut sherds);
            c.insert("sherds", sherds);
        }
        // `SignsOpFlagFix`.
        5002_0 if id == "minecraft:sign" || id == "minecraft:hanging_sign" => {
            c.insert("allow_op_features", true);
        }
        _ => {}
    }
}

/// The nested objects of a block entity, at their current places.
fn children(c: &mut Compound, cx: Ctx) {
    let id = id_of(c, "id");
    items(c, "Items", cx);
    match id.as_str() {
        "minecraft:brushable_block" => item_field(c, "item", cx),
        "minecraft:decorated_pot" => {
            item_field(c, "item", cx);
            if let Some(sherds) = compound_mut(c, "sherds") {
                for side in ["back", "left", "right", "front"] {
                    item_field(sherds, side, cx);
                }
            } else if let Some(sherds) = list_mut(c, "sherds") {
                for sherd in sherds {
                    if let Tag::String(name) = sherd {
                        item::rename_item_name(name, cx);
                    }
                }
            }
        }
        "minecraft:jukebox" => item_field(c, "RecordItem", cx),
        "minecraft:lectern" => item_field(c, "Book", cx),
        "minecraft:vault" => {
            if let Some(config) = compound_mut(c, "config") {
                item_field(config, "key_item", cx);
            }
            if let Some(data) = compound_mut(c, "server_data") {
                items(data, "items_to_eject", cx);
            }
            if let Some(data) = compound_mut(c, "shared_data") {
                item_field(data, "display_item", cx);
            }
        }
        "minecraft:beehive" => {
            for bee in list_mut(c, "bees").into_iter().flatten() {
                if let Tag::Compound(bee) = bee
                    && let Some(data) = bee.get_mut("entity_data")
                {
                    entity::entity_tree(data, cx);
                }
            }
        }
        "minecraft:mob_spawner" => spawner(c, cx),
        "minecraft:trial_spawner" => {
            // Only these are typed; the configs moved into `normal_config` are not.
            for potential in list_mut(c, "spawn_potentials").into_iter().flatten() {
                spawn_potential(potential, cx);
            }
            if let Some(data) = compound_mut(c, "spawn_data")
                && let Some(entity) = data.get_mut("entity")
            {
                entity::entity_tree(entity, cx);
            }
        }
        "minecraft:piston" => {
            if let Some(Tag::Compound(state)) = c.get_mut("blockState") {
                super::block_state(state, cx);
            }
        }
        _ => {}
    }
    if let Some(components) = compound_mut(c, "components") {
        item::components_children(components, cx);
    }
    for field in ["CustomName", "custom_name", "LastOutput"] {
        if let Some(tag) = c.get_mut(field) {
            text::children(tag, cx);
        }
    }
    for side in ["front_text", "back_text"] {
        if let Some(side) = compound_mut(c, side) {
            for field in ["messages", "filtered_messages"] {
                for line in list_mut(side, field).into_iter().flatten() {
                    text::children(line, cx);
                }
            }
        }
    }
}

/// The entities of a spawner (`UNTAGGED_SPAWNER`: spawners and spawner minecarts).
pub(super) fn spawner(c: &mut Compound, cx: Ctx) {
    for potential in list_mut(c, "SpawnPotentials").into_iter().flatten() {
        spawn_potential(potential, cx);
    }
    if let Some(data) = compound_mut(c, "SpawnData")
        && let Some(entity) = data.get_mut("entity")
    {
        entity::entity_tree(entity, cx);
    }
}

fn spawn_potential(potential: &mut Tag, cx: Ctx) {
    if let Tag::Compound(potential) = potential
        && let Some(data) = compound_mut(potential, "data")
        && let Some(entity) = data.get_mut("entity")
    {
        entity::entity_tree(entity, cx);
    }
}

/// `DropInvalidSignDataFix`.
fn invalid_sign_data(c: &mut Compound) {
    if bool_or(c.get("_filtered_correct"), false) {
        c.remove("_filtered_correct");
        return;
    }
    for side in ["front_text", "back_text"] {
        if let Some(side) = compound_mut(c, side) {
            sign_text(side);
        }
    }
    for field in [
        "Text1",
        "Text2",
        "Text3",
        "Text4",
        "FilteredText1",
        "FilteredText2",
        "FilteredText3",
        "FilteredText4",
        "Color",
        "GlowingText",
    ] {
        c.remove(field);
    }
}

fn sign_text(side: &mut Compound) {
    let Some(Tag::List(filtered)) = side.get("filtered_messages") else {
        return;
    };
    let empty = Tag::String("{\"text\":\"\"}".to_owned());
    let lines = list(side, "messages");
    let fixed: Vec<Tag> = filtered
        .0
        .iter()
        .enumerate()
        .map(|(i, line)| {
            if tag_eq(line, &empty) {
                lines.get(i).cloned().unwrap_or_else(|| empty.clone())
            } else {
                line.clone()
            }
        })
        .collect();
    let same = fixed.len() == lines.len() && fixed.iter().zip(lines).all(|(a, b)| tag_eq(a, b));
    if same {
        side.remove("filtered_messages");
    } else {
        side.insert("filtered_messages", list_of(fixed));
    }
}

/// One banner pattern layer (`BannerPatternFormatFix.fixLayer`).
fn banner_layer(layer: &mut Compound) {
    const PATTERNS: &[(&str, &str)] = &[
        ("b", "base"),
        ("bl", "square_bottom_left"),
        ("br", "square_bottom_right"),
        ("tl", "square_top_left"),
        ("tr", "square_top_right"),
        ("bs", "stripe_bottom"),
        ("ts", "stripe_top"),
        ("ls", "stripe_left"),
        ("rs", "stripe_right"),
        ("cs", "stripe_center"),
        ("ms", "stripe_middle"),
        ("drs", "stripe_downright"),
        ("dls", "stripe_downleft"),
        ("ss", "small_stripes"),
        ("cr", "cross"),
        ("sc", "straight_cross"),
        ("bt", "triangle_bottom"),
        ("tt", "triangle_top"),
        ("bts", "triangles_bottom"),
        ("tts", "triangles_top"),
        ("ld", "diagonal_left"),
        ("rd", "diagonal_up_right"),
        ("lud", "diagonal_up_left"),
        ("rud", "diagonal_right"),
        ("mc", "circle"),
        ("mr", "rhombus"),
        ("vh", "half_vertical"),
        ("hh", "half_horizontal"),
        ("vhr", "half_vertical_right"),
        ("hhb", "half_horizontal_bottom"),
        ("bo", "border"),
        ("cbo", "curly_border"),
        ("gra", "gradient"),
        ("gru", "gradient_up"),
        ("bri", "bricks"),
        ("glb", "globe"),
        ("cre", "creeper"),
        ("sku", "skull"),
        ("flo", "flower"),
        ("moj", "mojang"),
        ("pig", "piglin"),
    ];
    rename_and_fix(layer, "Pattern", "pattern", |pattern| match pattern {
        Tag::String(code) => match PATTERNS.iter().find(|(c, _)| *c == code) {
            Some((_, name)) => Tag::String(format!("minecraft:{name}")),
            None => Tag::String(code),
        },
        other => other,
    });
    let color = dye_color(int_or(layer.get("Color"), 0));
    layer.insert("color", color);
    layer.remove("Color");
}

/// `TrialSpawnerConfigInRegistryFix`: the configs of Vanilla's trial chambers become references
/// into the `trial_spawner` registry.
fn trial_spawner_registry(c: &mut Compound) {
    let (Some(normal), Some(ominous)) = (c.get("normal_config"), c.get("ominous_config")) else {
        return;
    };
    for (key, normal_snbt, ominous_snbt) in TRIAL_CHAMBER_CONFIGS {
        let (Ok(normal_tag), Ok(ominous_tag)) = (
            vanillite_nbt::snbt::parse(normal_snbt),
            vanillite_nbt::snbt::parse(ominous_snbt),
        ) else {
            continue;
        };
        if !tag_eq(normal, &normal_tag) {
            continue;
        }
        let merged = merge(&normal_tag, &ominous_tag);
        let without_defaults = remove_defaults(&merged);
        if [ominous_tag, merged, without_defaults]
            .iter()
            .any(|candidate| tag_eq(ominous, candidate))
        {
            c.insert("normal_config", format!("{key}/normal"));
            c.insert("ominous_config", format!("{key}/ominous"));
            return;
        }
    }
}

/// `CompoundTag.merge`: `b` over a copy of `a`, compounds merged deeply.
fn merge(a: &Tag, b: &Tag) -> Tag {
    match (a, b) {
        (Tag::Compound(a), Tag::Compound(b)) => {
            let mut out = a.clone();
            for (name, value) in b.iter() {
                let merged = match out.get(name) {
                    Some(existing @ Tag::Compound(_)) if matches!(value, Tag::Compound(_)) => {
                        merge(existing, value)
                    }
                    _ => value.clone(),
                };
                out.insert(name, merged);
            }
            Tag::Compound(out)
        }
        _ => b.clone(),
    }
}

/// `VanillaTrialChambers.removeDefaults`.
fn remove_defaults(tag: &Tag) -> Tag {
    let Tag::Compound(c) = tag else {
        return tag.clone();
    };
    let mut c = c.clone();
    for (key, default, int) in [
        ("spawn_range", 4.0, true),
        ("total_mobs", 6.0, false),
        ("simultaneous_mobs", 2.0, false),
        ("total_mobs_added_per_player", 2.0, false),
        ("simultaneous_mobs_added_per_player", 1.0, false),
        ("ticks_between_spawn", 40.0, true),
    ] {
        // `getIntOr`/`getFloatOr`: only numeric tags count.
        let value = c.get(key).and_then(number);
        let matches = value.is_some_and(|v| {
            if int {
                v.trunc() == default
            } else {
                #[allow(clippy::cast_possible_truncation)]
                let f = v as f32;
                f64::from(f) == default
            }
        });
        if matches {
            c.remove(key);
        }
    }
    Tag::Compound(c)
}

/// A chunk record (`SerializableChunkData`).
pub(super) fn chunk(root: &mut Compound, dimension: &str, cx: Ctx) {
    for key in steps(cx) {
        match key {
            // `ChunkDeleteLightFix`.
            4537_0 => {
                root.remove("isLightOn");
                for section in list_mut(root, "sections").into_iter().flatten() {
                    if let Tag::Compound(section) = section {
                        section.remove("BlockLight");
                        section.remove("SkyLight");
                    }
                }
            }
            // `RemoveBlockEntityTagFix`: beds keep no block entity.
            4885_0 => {
                if let Some(block_entities) = list_mut(root, "block_entities") {
                    block_entities.retain(|be| {
                        be.as_compound()
                            .is_none_or(|be| id_of(be, "id") != "minecraft:bed")
                    });
                }
            }
            4997_0 => blending_data(root, dimension),
            // `BlendingDataNoValueHeightFix`.
            5009_0 => {
                if let Some(blending) = compound_mut(root, "blending_data")
                    && let Some(heights) = list_mut(blending, "heights")
                {
                    for height in heights {
                        let value = double_or(Some(height), f64::MAX);
                        #[allow(clippy::cast_possible_truncation)]
                        let value = if value == f64::MAX {
                            f32::MAX
                        } else {
                            value as f32
                        };
                        *height = Tag::Float(value);
                    }
                }
            }
            5013_0 => merge_terrain_status(root),
            _ => {}
        }
    }
    for section in list_mut(root, "sections").into_iter().flatten() {
        if let Tag::Compound(section) = section
            && let Some(states) = compound_mut(section, "block_states")
            && let Some(palette) = list_mut(states, "palette")
        {
            block_states(palette, cx);
        }
    }
    for tick in list_mut(root, "block_ticks").into_iter().flatten() {
        if let Tag::Compound(tick) = tick
            && let Some(Tag::String(name)) = tick.get_mut("i")
        {
            block_name(name, cx);
        }
    }
    for be in list_mut(root, "block_entities").into_iter().flatten() {
        if let Tag::Compound(be) = be {
            block_entity(be, cx);
        }
    }
    for entity in list_mut(root, "entities").into_iter().flatten() {
        entity::entity_tree(entity, cx);
    }
}

/// `BlendingDataFix` (26.2): old overworld terrain blends into newly generated terrain.
fn blending_data(root: &mut Compound, dimension: &str) {
    const SKIP: &[&str] = &[
        "minecraft:empty",
        "minecraft:structure_starts",
        "minecraft:structure_references",
        "minecraft:biomes",
    ];
    root.remove("blending_data");
    if dimension != "minecraft:overworld" {
        return;
    }
    let Some(status) = root.get("Status") else {
        return;
    };
    let status = super::ns(status.as_str().unwrap_or("empty")).into_owned();
    let sections = if !SKIP.contains(&status.as_str()) {
        Some((-4, 20))
    } else {
        root.get("below_zero_retrogen")
            .and_then(Tag::as_compound)
            .map(|retrogen| {
                super::ns(get_str(retrogen, "target_status").unwrap_or("empty")).into_owned()
            })
            .filter(|target| !SKIP.contains(&target.as_str()))
            .map(|_| (0, 16))
    };
    if let Some((min, max)) = sections {
        let mut blending = Compound::new();
        blending.insert("min_section", min);
        blending.insert("max_section", max);
        root.insert("blending_data", blending);
    }
}

/// `MergeTerrainChunkStatusFix` (26.2): `noise`, `surface` and `carvers` merged into `terrain`.
fn merge_terrain_status(root: &mut Compound) {
    let fix = |status: &str| match status {
        "minecraft:carvers" => "minecraft:terrain".to_owned(),
        "minecraft:noise" | "minecraft:surface" => "minecraft:biomes".to_owned(),
        other => other.to_owned(),
    };
    let intermediate = |status: &str| matches!(status, "minecraft:noise" | "minecraft:surface");
    let status = super::ns(get_str(root, "Status").unwrap_or("minecraft:empty")).into_owned();
    root.insert("Status", fix(&status));
    let mut target = None;
    if let Some(retrogen) = compound_mut(root, "below_zero_retrogen") {
        let old =
            super::ns(get_str(retrogen, "target_status").unwrap_or("minecraft:empty")).into_owned();
        retrogen.insert("target_status", fix(&old));
        target = Some(old);
    }
    let target_intermediate = target.as_deref().is_some_and(intermediate);
    if intermediate(&status) || target_intermediate {
        let only_below_zero = target.is_some() && !target_intermediate;
        root.remove("Heightmaps");
        root.remove("blending_data");
        for section in list_mut(root, "sections").into_iter().flatten() {
            if let Tag::Compound(section) = section {
                #[allow(clippy::cast_possible_truncation)] // `asByte`.
                let y = int_or(section.get("Y"), 0) as i8;
                if !(y >= 0 && only_below_zero) {
                    section.remove("block_states");
                }
            }
        }
    }
}
