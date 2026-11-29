//! Extra worlds: loaded from `[extra-worlds]`, created and unloaded through the plugin
//! services, players moved between worlds, folders locked while loaded, the same index and
//! seed after loading again, in both tick modes.

use soulshale_abi::{environment, status, world_flag};
use soulshale_plugin_host::{Location, ServerAccess, WorldCreator};

use super::*;
use crate::dimensions::Environment;

fn start(name: &str, toml: &str) -> (PathBuf, Server) {
    let dir = std::env::temp_dir().join(format!(
        "soulshale-extra-worlds-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
    fs::write(
        dir.join("server.properties"),
        "view-distance=2\nsimulation-distance=2\n",
    )
    .unwrap();
    fs::write(
        dir.join(SOULSHALE_FILE),
        format!("profile = \"vanilla\"\n{toml}"),
    )
    .unwrap();
    let mut builder = ServerBuilder::new(&dir);
    builder.vanilla_pack(VanillaPack::None).network(false);
    builder.harness = true;
    (dir, builder.start().expect("server starts"))
}

impl Server {
    fn step_once(&mut self) {
        self.wait_until_next_tick(0, true);
        self.tick_server();
        self.wait_until_next_tick(0, true);
    }

    /// Ticks until the player `uuid` is in `world`: a move between worlds places the player
    /// once the destination chunks are generated, on the worker threads (in wall-clock time,
    /// not in a fixed number of these unthrottled ticks).
    fn step_until_held(&mut self, world: WorldId, uuid: u128) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !self.holds_player(world, uuid) && Instant::now() < deadline {
            self.step_once();
        }
    }

    /// Ticks until the world `id` is loaded: a new world searches its spawn on its own
    /// thread first.
    fn step_until_loaded(&mut self, id: WorldId) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !self.global.dimensions.is_loaded(id) && Instant::now() < deadline {
            self.step_once();
        }
        assert!(self.global.dimensions.is_loaded(id), "world {id:?} loads");
    }

    fn sync_loads_to_report(&self, id: WorldId) -> (u64, u64) {
        match &self.worlds {
            Worlds::Sequential(worlds) => worlds[id.index()]
                .as_ref()
                .expect("a loaded world")
                .sync_loads_to_report(),
            Worlds::Parallel(_) => unreachable!("sequential test server"),
        }
    }

    fn services(&self) -> crate::plugins::Services {
        crate::plugins::Services::new(
            &self.global,
            &self.compute,
            &self.config,
            &self.dir,
            &self.player_store,
        )
    }

    fn world_of(&self, uuid: u128) -> Option<WorldId> {
        self.global
            .players
            .snapshot()
            .iter()
            .find(|p| p.uuid.0 == uuid)
            .map(|p| p.world)
    }

    fn holds_player(&self, world: WorldId, uuid: u128) -> bool {
        match &self.worlds {
            Worlds::Sequential(worlds) => worlds[world.index()]
                .as_ref()
                .is_some_and(|w| w.entities().player_by_uuid(uuid).is_some()),
            Worlds::Parallel(_) => false,
        }
    }
}

fn to(world: WorldId) -> Location {
    Location {
        world: u32::from(world.0),
        pos: [0.5, 5.0, 0.5],
        yaw: 0.0,
        pitch: 0.0,
    }
}

#[test]
fn extra_worlds_load_move_players_and_unload() {
    let (dir, mut server) = start(
        "sequential",
        "[extra-worlds.lobby]\ngenerator = \"flat\"\nseed = \"42\"\n",
    );
    let dims = server.global.dimensions.clone();
    let lobby = dims
        .world("minecraft:lobby")
        .expect("the configured world is loaded");
    assert_eq!(lobby, WorldId(3));
    assert_eq!(dims.seed(lobby), Some(42));
    assert_eq!(dims.extra_environment(lobby), Some(Environment::Normal));
    assert!(dir.join("lobby/level.dat").exists());
    assert!(
        dir.join("lobby/data/minecraft/world_gen_settings.dat")
            .exists()
    );
    assert!(
        lock_world(&dir.join("lobby")).is_err(),
        "a loaded world is locked"
    );

    // A plugin creates a world: its index now, loaded in the next global phase.
    let services = server.services();
    let arena = services
        .create_world(&WorldCreator {
            name: "Arena",
            environment: environment::NETHER,
            generator: "void",
            seed: Some(7),
            structures: true,
        })
        .unwrap();
    let arena = WorldId(u16::try_from(arena).unwrap());
    assert!(!dims.is_loaded(arena));
    server.step_until_loaded(arena);
    assert_eq!(dims.world("minecraft:arena"), Some(arena));
    assert_eq!(dims.extra_environment(arena), Some(Environment::Nether));
    let info = services.world_info(u32::from(arena.0)).unwrap();
    assert_eq!(info.environment, environment::NETHER);
    assert_eq!(info.flags, world_flag::LOADED | world_flag::EXTRA);
    assert_eq!((info.seed, info.folder.as_str()), (7, "Arena"));
    assert_eq!(services.world_count(), 5);

    // A player goes into the lobby and back; a world with players stays loaded.
    let uuid = 0x1234;
    let _inbound = server.join_unread("Traveller", uuid, None);
    for _ in 0..3 {
        server.step_once();
    }
    assert_eq!(server.world_of(uuid), Some(WorldId(0)));
    services.move_player(uuid, to(lobby)).unwrap();
    server.step_until_held(lobby, uuid);
    assert_eq!(server.world_of(uuid), Some(lobby));
    assert!(server.holds_player(lobby, uuid));
    assert!(!server.holds_player(WorldId(0), uuid));
    assert_eq!(
        services.unload_world(u32::from(lobby.0), true),
        Err(status::INVALID_ARGUMENT)
    );
    assert!(server.unload_world(lobby, true).is_err());
    services.move_player(uuid, to(WorldId(0))).unwrap();
    server.step_until_held(WorldId(0), uuid);
    assert!(server.holds_player(WorldId(0), uuid));

    // Unloading releases the folder; loading again keeps the index and the seed.
    assert_eq!(services.unload_world(1, true), Err(status::WRONG_OWNER));
    services.unload_world(u32::from(lobby.0), true).unwrap();
    server.step_once();
    assert!(!dims.is_loaded(lobby));
    assert_eq!(dims.world("minecraft:lobby"), None);
    drop(lock_world(&dir.join("lobby")).expect("an unloaded world's folder is free"));
    assert_eq!(services.load_world("missing"), Err(status::NOT_FOUND));
    assert_eq!(services.load_world("lobby"), Ok(u32::from(lobby.0)));
    server.step_once();
    assert_eq!(dims.world("minecraft:lobby"), Some(lobby));
    assert_eq!(dims.seed(lobby), Some(42));

    server.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn extra_worlds_tick_on_their_own_threads() {
    let (dir, mut server) = start(
        "parallel",
        "[performance.tick]\nparallel-dimensions = true\n\n[extra-worlds.lobby]\ngenerator = \"void\"\n",
    );
    let dims = server.global.dimensions.clone();
    let lobby = dims
        .world("minecraft:lobby")
        .expect("the configured world is loaded");
    for _ in 0..3 {
        server.step_once();
    }
    server.unload_world(lobby, true).unwrap();
    assert!(!dims.is_loaded(lobby));
    server.step_once();
    let spec =
        crate::worlds::WorldSpec::from_config(&soulshale_config::ExtraWorld::new("lobby")).unwrap();
    assert_eq!(server.open_world(&spec, false).unwrap(), lobby);
    server.step_once();
    assert!(dims.is_loaded(lobby));
    server.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn folders_of_the_default_world_are_no_extra_worlds() {
    let (dir, mut server) = start("names", "");
    for name in ["world", "WORLD"] {
        let spec = crate::worlds::WorldSpec::from_config(&soulshale_config::ExtraWorld::new(name))
            .unwrap();
        assert!(server.open_world(&spec, true).is_err(), "{name}");
    }
    assert!(crate::worlds::dimension_key("../up").is_err());
    assert!(crate::worlds::dimension_key("").is_err());
    assert_eq!(
        crate::worlds::dimension_key("Lobby_1").unwrap(),
        "minecraft:lobby_1"
    );
    server.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

/// #344: a world created while the server runs searches its spawn on its own thread, not on
/// the server thread, and the loads of a spawn search (before a world ticks, also the default
/// world's at the first start) are not reported as loads that blocked a tick.
#[test]
fn new_worlds_prepare_off_the_server_thread() {
    let (dir, mut server) = start("prepare", "");
    let (loads, to_report) = server.sync_loads_to_report(WorldId(0));
    assert!(loads > 0, "the first start searched the spawn");
    assert_eq!(to_report, 0, "the spawn search blocked no tick");

    // A void world finds no spawn column: its search loads all 121 chunks of the spiral.
    let spec = crate::worlds::WorldSpec {
        name: "Void".to_owned(),
        environment: Environment::Normal,
        generator: "void".to_owned(),
        seed: Some(1),
        generate_structures: true,
    };
    let void = server.open_world_in_background(&spec, true).unwrap();
    assert!(!server.global.dimensions.is_loaded(void));
    assert_eq!(server.preparing.get("minecraft:void"), Some(&void));
    assert_eq!(
        server.open_world_in_background(&spec, true).unwrap(),
        void,
        "a world being prepared is opened once"
    );
    server.step_until_loaded(void);
    assert!(server.preparing.is_empty());
    let (loads, to_report) = server.sync_loads_to_report(void);
    assert_eq!(loads, 121, "the spawn search ran");
    assert_eq!(to_report, 0, "the spawn search blocked no tick");
    assert!(dir.join("Void/level.dat").exists());

    server.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn global_callbacks_use_every_world_and_open_worlds_at_once() {
    use soulshale_plugin_host::GlobalWorlds;
    for (name, toml) in [
        ("lend-sequential", ""),
        (
            "lend-parallel",
            "[performance.tick]\nparallel-dimensions = true\n",
        ),
    ] {
        let (dir, mut server) = start(name, toml);
        server.step_once();
        let dims = server.global.dimensions.clone();
        let creator = WorldCreator {
            name: "Arena",
            environment: environment::NORMAL,
            generator: "void",
            seed: Some(7),
            structures: true,
        };
        {
            let mut worlds = lent::LentWorlds::new(&mut server);
            worlds.lend();
            for world in 0..3 {
                let mut seen = None;
                let found = worlds.with_world(world, &mut |w| {
                    seen = Some(w.id());
                    status::OK
                });
                assert_eq!((found, seen), (status::OK, Some(world)), "{name}");
            }
            assert_eq!(worlds.with_world(9, &mut |_| status::OK), status::NOT_FOUND);

            // Bukkit's createWorld: loaded and usable before the call returns.
            let arena = worlds.open_world(&creator, true).unwrap();
            assert!(dims.is_loaded(WorldId(u16::try_from(arena).unwrap())));
            let mut spawn = None;
            let found = worlds.with_world(arena, &mut |w| {
                spawn = w.spawn().ok();
                status::OK
            });
            assert_eq!((found, spawn.map(|s| s.world)), (status::OK, Some(arena)));
            assert_eq!(worlds.open_world(&creator, true), Ok(arena));
            let missing = WorldCreator {
                name: "missing",
                ..creator
            };
            assert_eq!(worlds.open_world(&missing, false), Err(status::NOT_FOUND));
        }
        // The worlds tick again after they were given back.
        for _ in 0..2 {
            server.step_once();
        }
        assert_eq!(dims.world("minecraft:arena").map(|w| w.0), Some(3));
        server.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }
}

/// #473: RCON gets the output of commands that find a player in another dimension or run
/// there (`execute in`, `execute as ... at @s`), in both tick modes: like Vanilla, console
/// input runs between the ticks with every level at hand.
#[test]
fn rcon_sees_commands_in_other_dimensions() {
    for (name, toml) in [
        ("rcon-sequential", ""),
        (
            "rcon-parallel",
            "[performance.tick]\nparallel-dimensions = true\n",
        ),
    ] {
        let (dir, mut server) = start(name, toml);
        let rcon = |server: &mut Server, line: &str| {
            let out = Arc::new(Mutex::new(None));
            let sink = Arc::clone(&out);
            server.run_rcon_command(
                line.to_owned(),
                Box::new(move |text| *sink.lock().unwrap() = Some(text)),
            );
            let text = out.lock().unwrap().take();
            text.unwrap_or_else(|| panic!("{name}: `{line}` answered at once"))
        };
        let uuid = 0x4730;
        let _inbound = server.join_unread("Traveller", uuid, None);
        for _ in 0..3 {
            server.step_once();
        }
        let tp = rcon(
            &mut server,
            "execute in minecraft:the_nether run tp Traveller 0 100 0",
        );
        assert!(tp.contains("commands.teleport.success"), "{name}: {tp}");
        let nether = WorldId(1);
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut got = String::new();
        while Instant::now() < deadline {
            server.step_once();
            got = rcon(&mut server, "data get entity Traveller Pos");
            if server.world_of(uuid) == Some(nether) && got.contains("commands.data.entity.query") {
                break;
            }
        }
        assert!(got.contains("commands.data.entity.query"), "{name}: {got}");
        let found = rcon(
            &mut server,
            "execute in minecraft:the_nether if entity @a[name=Traveller,distance=0..]",
        );
        assert!(
            found.contains("commands.execute.conditional.pass"),
            "{name}: {found}"
        );
        let missing = rcon(
            &mut server,
            "execute in minecraft:overworld if entity @a[name=Traveller,distance=0..]",
        );
        assert!(
            missing.contains("commands.execute.conditional.fail"),
            "{name}: {missing}"
        );
        let at = rcon(
            &mut server,
            "execute as Traveller at @s run data get entity @s Pos",
        );
        assert!(at.contains("commands.data.entity.query"), "{name}: {at}");
        server.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }
}
