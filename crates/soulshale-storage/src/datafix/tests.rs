use std::path::Path;

use soulshale_base::ChunkPos;
use soulshale_nbt::{Budget, Compound, Tag};

use super::*;
use crate::region::RegionFile;

/// The records of a region folder by chunk position.
fn records(dir: &Path) -> Vec<(ChunkPos, Compound)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();
        let parts: Vec<&str> = name.split('.').collect();
        let [_, rx, rz, "mca"] = parts[..] else {
            continue;
        };
        let (rx, rz): (i32, i32) = (rx.parse().unwrap(), rz.parse().unwrap());
        let Some(mut region) = RegionFile::open(&path, false).unwrap() else {
            continue;
        };
        for i in 0..1024 {
            let pos = ChunkPos::new(rx * 32 + i % 32, rz * 32 + i / 32);
            // Damaged records are left out.
            if let Ok(Some((compression, data))) = region.read(pos)
                && let Ok(bytes) = compression.decompress(&data)
                && let Ok(root) =
                    soulshale_nbt::read::read_named(&mut bytes.as_slice(), &mut Budget::file())
            {
                out.push((pos, root));
            }
        }
    }
    out
}

/// The differences of two values, one line per differing path.
fn diff(path: &str, a: &Tag, b: &Tag, out: &mut Vec<String>) {
    match (a, b) {
        (Tag::Compound(a), Tag::Compound(b)) => {
            for (name, value) in a.iter() {
                match b.get(name) {
                    Some(other) => diff(&format!("{path}.{name}"), value, other, out),
                    None => out.push(format!("{path}.{name}: only ours {}", short(value))),
                }
            }
            for (name, value) in b.iter() {
                if a.get(name).is_none() {
                    out.push(format!("{path}.{name}: only Vanilla's {}", short(value)));
                }
            }
        }
        (Tag::List(a), Tag::List(b)) if a.0.len() == b.0.len() => {
            for (i, (a, b)) in a.0.iter().zip(&b.0).enumerate() {
                diff(&format!("{path}[{i}]"), a, b, out);
            }
        }
        _ if tag_eq(a, b) => {}
        _ => out.push(format!("{path}: ours {} Vanilla's {}", short(a), short(b))),
    }
}

fn short(tag: &Tag) -> String {
    let s = soulshale_nbt::snbt::to_string(tag);
    if s.len() > 300 {
        format!("{}…", &s[..s.floor_char_boundary(300)])
    } else {
        s
    }
}

/// Our upgrade of a world against Vanilla's `--forceUpgrade` of it: `SOULSHALE_DATAFIX_REFERENCE`
/// names a folder with the old world in `original/` and Vanilla's upgrade of a copy in
/// `run/world/` (the current server jar run once with `--forceUpgrade`, without the world's chunk
/// tickets in `data/chunks.dat`, so no chunk is saved again at runtime). Records Vanilla left at
/// their old version are skipped. Writes the differences to `diff.txt` there.
#[test]
#[ignore = "needs SOULSHALE_DATAFIX_REFERENCE"]
fn matches_vanilla_force_upgrade() {
    let reference =
        std::env::var("SOULSHALE_DATAFIX_REFERENCE").expect("SOULSHALE_DATAFIX_REFERENCE");
    let reference = Path::new(&reference);
    let mut lines = Vec::new();
    let mut compared = 0;
    for (old, new, dimension) in [
        ("", "dimensions/minecraft/overworld", "minecraft:overworld"),
        (
            "DIM-1",
            "dimensions/minecraft/the_nether",
            "minecraft:the_nether",
        ),
        ("DIM1", "dimensions/minecraft/the_end", "minecraft:the_end"),
    ] {
        for kind in ["entities", "region"] {
            let ours = records(&reference.join("original").join(old).join(kind));
            let theirs = records(&reference.join("run/world").join(new).join(kind));
            for (pos, mut root) in ours {
                let Some((_, vanilla)) = theirs.iter().find(|(p, _)| *p == pos) else {
                    continue;
                };
                if data_version(vanilla) != i64::from(DATA_VERSION)
                    || data_version(&root) < i64::from(OLDEST_DATA_VERSION)
                {
                    continue;
                }
                if kind == "entities" {
                    upgrade_entity_chunk(&mut root);
                } else {
                    upgrade_chunk(&mut root, dimension);
                }
                compared += 1;
                let mut out = Vec::new();
                diff(
                    "",
                    &Tag::Compound(root),
                    &Tag::Compound(vanilla.clone()),
                    &mut out,
                );
                for line in out {
                    lines.push(format!("{dimension} {kind} {pos:?}{line}"));
                }
            }
        }
    }
    eprintln!("{compared} records compared");
    let path = reference.join("diff.txt");
    std::fs::write(&path, lines.join("\n")).unwrap();
    assert!(
        lines.is_empty(),
        "{} differences, see {}",
        lines.len(),
        path.display()
    );
}

fn snbt(s: &str) -> Compound {
    soulshale_nbt::snbt::parse_compound(s).unwrap()
}

#[track_caller]
fn assert_same(got: &Compound, expected: &str) {
    let expected = snbt(expected);
    let mut out = Vec::new();
    diff(
        "",
        &Tag::Compound(got.clone()),
        &Tag::Compound(expected),
        &mut out,
    );
    assert!(out.is_empty(), "{}", out.join("\n"));
}

/// An item stack of `version` upgraded.
fn item(version: i64, stack: &str) -> Compound {
    let mut c = snbt(stack);
    item::item_fields(&mut c, Ctx::new(version));
    c
}

fn entity(version: i64, data: &str) -> Compound {
    let mut tag = Tag::Compound(snbt(data));
    entity::entity_tree(&mut tag, Ctx::new(version));
    let Tag::Compound(c) = tag else {
        unreachable!()
    };
    c
}

fn block_entity(version: i64, data: &str) -> Compound {
    let mut c = snbt(data);
    block_entity::block_entity(&mut c, Ctx::new(version));
    c
}

#[test]
fn current_records_need_no_fixes() {
    assert!(!is_old(i64::from(DATA_VERSION)));
    assert!(is_old(3955));
    assert!(is_old(0));
}

#[test]
fn legacy_item_tags_become_components() {
    assert_same(
        &item(
            3700,
            r#"{id:"minecraft:diamond_sword",Count:1b,Slot:3b,tag:{Damage:5,RepairCost:0,
                Enchantments:[{id:"minecraft:sweeping",lvl:2s},{id:"minecraft:unbreaking",lvl:0s}],
                display:{Name:'{"text":"A"}',Lore:['"x"','no json']},HideFlags:5,Unbreakable:1b,
                custom:1b}}"#,
        ),
        r#"{id:"minecraft:diamond_sword",count:1,Slot:3b,components:{
            "minecraft:damage":5,
            "minecraft:enchantments":{"minecraft:sweeping_edge":2},
            "minecraft:custom_name":{text:"A"},
            "minecraft:lore":["x"],
            "minecraft:unbreakable":{},
            "minecraft:tooltip_display":{hide_tooltip:0b,
                hidden_components:["minecraft:enchantments","minecraft:unbreakable"]},
            "minecraft:custom_data":{custom:1b}}}"#,
    );
}

#[test]
fn legacy_block_entity_tags_become_components() {
    assert_same(
        &item(
            3600,
            r#"{id:"minecraft:shulker_box",Count:1b,tag:{BlockEntityTag:{Lock:"k",
                Items:[{Slot:5b,id:"minecraft:grass",Count:2b}]}}}"#,
        ),
        r#"{id:"minecraft:shulker_box",count:1,components:{
            "minecraft:lock":{components:{"minecraft:custom_name":'"k"'}},
            "minecraft:container":[{slot:5,item:{id:"minecraft:short_grass",count:2}}]}}"#,
    );
    // An entity tag without id gets the spawn egg's entity.
    assert_same(
        &item(
            3700,
            r#"{id:"minecraft:pig_spawn_egg",Count:1b,tag:{EntityTag:{CustomName:'"P"'}}}"#,
        ),
        r#"{id:"minecraft:pig_spawn_egg",count:1,components:{
            "minecraft:entity_data":{id:"minecraft:pig",CustomName:"P"}}}"#,
    );
}

#[test]
fn item_renames() {
    assert_same(
        &item(3600, r#"{id:"minecraft:grass",Count:2b}"#),
        r#"{id:"minecraft:short_grass",count:2}"#,
    );
    assert_same(
        &item(3700, r#"{id:"minecraft:scute",Count:1b}"#),
        r#"{id:"minecraft:turtle_scute",count:1}"#,
    );
    assert_same(
        &item(4500, r#"{id:"minecraft:chain",count:1}"#),
        r#"{id:"minecraft:iron_chain",count:1}"#,
    );
    assert_same(
        &item(
            5000,
            r#"{id:"minecraft:filled_map",count:1,components:{
                "minecraft:map_decorations":{"+":{type:"minecraft:mansion",x:0d,z:0d,rotation:0f}},
                "minecraft:item_name":{translate:"filled_map.mansion"}}}"#,
        ),
        r#"{id:"minecraft:woodland_mansion_map",count:1,components:{
            "minecraft:map_decorations":{"+":{type:"minecraft:mansion",x:0d,z:0d,rotation:0f}}}}"#,
    );
}

#[test]
fn component_fixes() {
    assert_same(
        &item(
            4000,
            r##"{id:"minecraft:stone",count:1,components:{
                "minecraft:food":{nutrition:4,eat_seconds:2f,using_converts_to:{id:"minecraft:bowl",count:1}},
                "minecraft:custom_model_data":7,
                "minecraft:fire_resistant":{},
                "minecraft:lock":"",
                "minecraft:pot_decorations":["minecraft:brick","minecraft:angler_pottery_sherd"],
                "minecraft:dyed_color":{rgb:5,show_in_tooltip:0b},
                "minecraft:hide_additional_tooltip":{},
                "minecraft:container":[]}}"##,
        ),
        r##"{id:"minecraft:stone",count:1,components:{
            "minecraft:food":{nutrition:4},
            "minecraft:consumable":{consume_seconds:2f,on_consume_effects:[]},
            "minecraft:use_remainder":{id:"minecraft:bowl",count:1},
            "minecraft:custom_model_data":{floats:[7f]},
            "minecraft:damage_resistant":{types:"#minecraft:is_fire"},
            "minecraft:pot_decorations":{back:{id:"minecraft:brick"},left:{id:"minecraft:angler_pottery_sherd"},
                right:{id:"minecraft:brick"},front:{id:"minecraft:brick"}},
            "minecraft:dyed_color":5,
            "minecraft:container":[],
            "minecraft:tooltip_display":{hide_tooltip:0b,
                hidden_components:["minecraft:container","minecraft:pot_decorations",
                    "minecraft:dyed_color"]}}}"##,
    );
}

#[test]
fn text_components_become_nbt() {
    assert_same(
        &entity(
            4200,
            r#"{id:"minecraft:pig",CustomName:'{"text":"a","bold":"true","extra":[{"text":"b",
                "clickEvent":{"action":"run_command","value":"/say"},
                "hoverEvent":{"action":"show_text","contents":"t"}}]}'}"#,
        ),
        r#"{id:"minecraft:pig",CustomName:{text:"a",bold:1b,extra:[{text:"b",
            click_event:{action:"run_command",command:"/say"},
            hover_event:{action:"show_text",value:"t"}}]}}"#,
    );
    assert_same(
        &entity(4200, r#"{id:"minecraft:pig",CustomName:"not json"}"#),
        r#"{id:"minecraft:pig",CustomName:"not json"}"#,
    );
}

#[test]
fn boats_split_by_wood() {
    // Vanilla's fix keeps `Type`.
    assert_same(
        &entity(
            3955,
            r#"{id:"minecraft:chest_boat",Type:"birch",Items:[{Slot:0b,id:"minecraft:wheat",count:1}]}"#,
        ),
        r#"{id:"minecraft:birch_chest_boat",Type:"birch",Items:[{Slot:0b,id:"minecraft:wheat",count:1}]}"#,
    );
    assert_same(
        &entity(3955, r#"{id:"minecraft:boat",Type:"bamboo"}"#),
        r#"{id:"minecraft:bamboo_raft",Type:"bamboo"}"#,
    );
    assert_same(
        &entity(3955, r#"{id:"minecraft:boat"}"#),
        r#"{id:"minecraft:oak_boat"}"#,
    );
}

#[test]
fn mob_equipment_and_effects() {
    assert_same(
        &entity(
            3500,
            r#"{id:"minecraft:zombie",ArmorItems:[{},{},{},{id:"minecraft:carved_pumpkin",Count:1b}],
                HandItems:[{id:"minecraft:iron_sword",Count:1b},{}],
                ArmorDropChances:[0.085f,0.085f,0.085f,1f],HandDropChances:[0.5f,0.085f],
                ActiveEffects:[{Id:1,Amplifier:0b,Duration:5}],FallDistance:2f,
                Attributes:[{Name:"minecraft:generic.max_health",Base:20d,Modifiers:[
                    {Name:"Random spawn bonus",Amount:0.1d,Operation:1,UUID:[I;1,2,3,4]}]}]}"#,
        ),
        r#"{id:"minecraft:zombie",
            ArmorItems:[{},{},{},{id:"minecraft:carved_pumpkin",Count:1b}],
            HandItems:[{id:"minecraft:iron_sword",Count:1b},{}],
            equipment:{head:{id:"minecraft:carved_pumpkin",count:1},mainhand:{id:"minecraft:iron_sword",count:1}},
            drop_chances:{head:1f,mainhand:0.5f},
            active_effects:[{id:"minecraft:speed",amplifier:0b,duration:5}],
            fall_distance:2d,
            attributes:[{id:"minecraft:max_health",base:20d,modifiers:[
                {id:"minecraft:random_spawn_bonus",amount:0.1d,operation:"add_multiplied_base"}]}]}"#,
    );
    assert_same(
        &entity(4200, r#"{id:"minecraft:pig",Saddle:1b}"#),
        r#"{id:"minecraft:pig",saddle:{id:"minecraft:saddle",count:1},
            equipment:{saddle:{id:"minecraft:saddle",count:1}},drop_chances:{saddle:2f}}"#,
    );
    assert_same(
        &entity(
            4300,
            r#"{id:"minecraft:potion",Item:{id:"minecraft:lingering_potion",count:1}}"#,
        ),
        r#"{id:"minecraft:lingering_potion",Item:{id:"minecraft:lingering_potion",count:1}}"#,
    );
    assert_same(
        &entity(
            3800,
            r#"{id:"minecraft:villager",Offers:{Recipes:[{buy:{id:"minecraft:emerald",Count:1b},
                buyB:{id:"minecraft:air",Count:0b},sell:{id:"minecraft:grass",Count:1b}}]}}"#,
        ),
        r#"{id:"minecraft:villager",VillagerDataFinalized:1b,Offers:{Recipes:[{
            buy:{id:"minecraft:emerald",count:1},sell:{id:"minecraft:grass",count:1}}]}}"#,
    );
}

#[test]
fn block_entity_fixes() {
    assert_same(
        &block_entity(
            3800,
            r#"{id:"minecraft:banner",Patterns:[{Pattern:"bs",Color:3}]}"#,
        ),
        r#"{id:"minecraft:banner",patterns:[{pattern:"minecraft:stripe_bottom",color:"light_blue"}]}"#,
    );
    assert_same(
        &block_entity(
            4100,
            r#"{id:"minecraft:furnace",BurnTime:100s,CookTime:5s,CookTimeTotal:200s}"#,
        ),
        r#"{id:"minecraft:furnace",lit_time_remaining:100s,lit_total_time:100s,cooking_time_spent:5s,
            cooking_total_time:200s}"#,
    );
    assert_same(
        &block_entity(
            3900,
            r#"{id:"minecraft:jukebox",IsPlaying:1b,TickCount:500L,RecordStartTick:100L}"#,
        ),
        r#"{id:"minecraft:jukebox",ticks_since_song_started:400L}"#,
    );
    assert_same(
        &block_entity(
            4000,
            r#"{id:"minecraft:chest",Lock:"k",Items:[{Slot:0b,id:"minecraft:chain",count:1}]}"#,
        ),
        r#"{id:"minecraft:chest",lock:{components:{"minecraft:custom_name":'"k"'}},
            Items:[{Slot:0b,id:"minecraft:iron_chain",count:1}]}"#,
    );
    assert_same(
        &block_entity(
            4200,
            r#"{id:"minecraft:sign",front_text:{messages:['"a"','""','""','""']}}"#,
        ),
        r#"{id:"minecraft:sign",front_text:{messages:["a","","",""]},allow_op_features:1b}"#,
    );
}

#[test]
fn chunk_fixes() {
    let mut root = snbt(
        r#"{DataVersion:3600,Status:"minecraft:carvers",isLightOn:1b,
            sections:[{Y:0b,BlockLight:[B;1],block_states:{palette:[{Name:"minecraft:grass"},
                {Name:"minecraft:chain",Properties:{axis:"x"}}]}}],
            block_ticks:[{i:"minecraft:grass",x:0,y:0,z:0,t:1,p:0}],
            block_entities:[{id:"minecraft:bed",x:0,y:0,z:0},{id:"minecraft:hopper",x:1,y:0,z:0}]}"#,
    );
    upgrade_chunk(&mut root, "minecraft:overworld");
    let expected = format!(
        r#"{{DataVersion:{DATA_VERSION},Status:"minecraft:terrain",blending_data:{{min_section:-4,max_section:20}},
            sections:[{{Y:0b,block_states:{{palette:[{{id:"minecraft:short_grass"}},
                {{id:"minecraft:iron_chain",properties:{{axis:"x"}}}}]}}}}],
            block_ticks:[{{i:"minecraft:short_grass",x:0,y:0,z:0,t:1,p:0}}],
            block_entities:[{{id:"minecraft:hopper",x:1,y:0,z:0}}]}}"#
    );
    assert_same(&root, &expected);
}

#[test]
fn player_fixes() {
    let mut root = snbt(
        r#"{DataVersion:4000,Inventory:[{Slot:100b,id:"minecraft:iron_boots",count:1},
            {Slot:0b,id:"minecraft:chain",count:1}],SpawnX:1,SpawnY:2,SpawnZ:3,SpawnAngle:90f,
            SpawnDimension:"minecraft:the_nether",FallDistance:1f}"#,
    );
    upgrade_player(&mut root);
    let expected = format!(
        r#"{{DataVersion:{DATA_VERSION},Inventory:[{{Slot:0b,id:"minecraft:iron_chain",count:1}}],
            equipment:{{feet:{{id:"minecraft:iron_boots",count:1}}}},
            respawn:{{pos:[I;1,2,3],yaw:90f,pitch:0f,dimension:"minecraft:the_nether"}},fall_distance:1d}}"#
    );
    assert_same(&root, &expected);
}

/// A chunk of 1.21.1 decodes through the data fixers.
#[test]
fn old_chunks_decode() {
    let chunks = crate::chunk_nbt::tests::golden();
    let codec = crate::chunk_nbt::tests::codec(&chunks);
    for (pos, _, mut root) in chunks {
        root.insert("DataVersion", 3955);
        codec.read(pos, root).unwrap();
    }
}

/// The entity chunks of a 1.21.1 world (escape_room of the parity corpus, from its download
/// cache when present) load with every boat of the old single type split by wood.
#[test]
fn escape_room_entities_upgrade() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let zip = Path::new(&home)
        .join(".cache/soulshale/parity-worlds/escape_room/download/escape_room.zip");
    let Ok(file) = std::fs::File::open(&zip) else {
        eprintln!("skipped: {} is not there", zip.display());
        return;
    };
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let dir = std::env::temp_dir().join(format!("soulshale-datafix-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).unwrap();
        let name = entry.name().map(|n| n.into_owned()).unwrap_or_default();
        if let Some(region) = name.strip_prefix("Escape/entities/")
            && region.ends_with(".mca")
        {
            let mut out = std::fs::File::create(dir.join(region)).unwrap();
            std::io::copy(&mut entry, &mut out).unwrap();
        }
    }
    let records = records(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!records.is_empty());
    let mut boats = 0;
    for (pos, mut root) in records {
        assert_eq!(data_version(&root), 3955);
        let entities = crate::chunk_nbt::read_entities(pos, &root).unwrap();
        upgrade_entity_chunk(&mut root);
        assert_eq!(entities.len(), list(&root, "Entities").len());
        for entity in list(&root, "Entities").iter().filter_map(Tag::as_compound) {
            let id = get_str(entity, "id").unwrap_or("");
            assert!(
                !matches!(id, "minecraft:boat" | "minecraft:chest_boat"),
                "{pos:?}: {id}"
            );
            if id == "minecraft:birch_chest_boat" {
                boats += 1;
                assert!(
                    matches!(entity.get("CustomName"), Some(Tag::String(name)) if name == "Web")
                );
            }
        }
    }
    assert!(boats > 0);
}
