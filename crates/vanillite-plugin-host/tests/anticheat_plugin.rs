//! Builds the anti-cheat example plugin (`examples/anticheat-plugin`) as a real `cdylib` and
//! drives the anti-cheat interface of ABI 1.27 through the C ABI: transactions put around a
//! knockback for the pushed player only and answered through the packet tap (and never seen
//! by anyone else), the timer check on movement packets as they arrive, a ground claim in the
//! air caught with `collide_move`, and a hit beyond the reach caught with `player_state`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use vanillite_abi::{self as abi, entity_prop, move_flag};
use vanillite_plugin_host::{
    BlockBox, ClientFacts, GameEvent, Location, PlayerInfo, PluginHost, Sender, ServerAccess,
    SetMode, Settings, Text, WorldAccess, loader,
};
use vanillite_protocol::frame::encode_body;
use vanillite_protocol::packets::play::clientbound::{Ping, SetEntityMotion};
use vanillite_protocol::packets::play::serverbound::{MoveFlags, MovePlayerPos, Pong};
use vanillite_protocol::tap::{Around, Peer, Verdict};
use vanillite_protocol::types::LpVec3;
use vanillite_protocol::{Decode, Direction, Packet, Reader, State};

const ALEX: u128 = 0x069a_79f4_44e9_4726_a5be_fca9_0e38_aaf5;
const STEVE: u128 = 0x8667_ba71_b85a_4004_af54_457a_9734_eed7;
/// Alex's entity id on its client.
const ALEX_ID: i32 = 42;

#[derive(Default)]
struct FakeServer {
    messages: Mutex<Vec<String>>,
    kicks: Mutex<Vec<u128>>,
}

impl ServerAccess for FakeServer {
    fn online_players(&self) -> Vec<u128> {
        vec![ALEX, STEVE]
    }
    fn player_name(&self, player: u128) -> Option<String> {
        (player == ALEX).then(|| "Alex".to_owned())
    }
    fn player_world(&self, _: u128) -> Option<u32> {
        Some(0)
    }
    fn send_message(&self, _: u128, text: Text<'_>) -> bool {
        let (Text::Plain(s) | Text::Json(s)) = text;
        self.messages.lock().unwrap().push(s.to_owned());
        true
    }
    fn kick(&self, player: u128, _: Text<'_>) -> bool {
        self.kicks.lock().unwrap().push(player);
        true
    }
    fn set_tab_list(&self, _: u128, _: Text<'_>, _: Text<'_>) -> bool {
        true
    }
    fn broadcast(&self, _: Text<'_>) {}
    fn is_operator(&self, _: u128) -> bool {
        true
    }
    fn world_name(&self, _: u32) -> Option<String> {
        Some("minecraft:overworld".to_owned())
    }
    fn block_state_id(&self, _: &str) -> Option<u32> {
        None
    }
    fn block_state_name(&self, _: u32) -> Option<String> {
        None
    }
    fn rule(&self, _: &str) -> Option<String> {
        None
    }
    fn run_command(&self, _: &str) {}
    fn spawn_background(&self, job: Box<dyn FnOnce() + Send>) {
        job();
    }
    fn shutdown(&self, reason: &str) {
        panic!("unexpected shutdown: {reason}");
    }
    fn player_info(&self, _: u128) -> Option<PlayerInfo> {
        Some(PlayerInfo {
            world: 0,
            game_mode: abi::game_mode::SURVIVAL,
            op_level: 4,
            ping: 0,
            address: String::new(),
        })
    }
    fn client_info(&self, _: u128) -> Option<ClientFacts> {
        Some(ClientFacts {
            protocol: vanillite_protocol::PROTOCOL_VERSION,
            version: vanillite_protocol::VERSION_ID.to_owned(),
            brand: "vanilla".to_owned(),
            ..ClientFacts::default()
        })
    }
}

/// A world of air above a floor at y = 64: Alex stands at the origin, Steve 5 blocks away.
struct FakeWorld;

impl WorldAccess for FakeWorld {
    fn id(&self) -> u32 {
        0
    }
    fn block(&self, _: [i32; 3]) -> Option<String> {
        Some("minecraft:air".to_owned())
    }
    fn set_block(&mut self, _: [i32; 3], _: &str) -> Result<(), i32> {
        Ok(())
    }
    fn player_position(&self, _: u128) -> Option<[f64; 3]> {
        None
    }
    fn has_entity(&self, _: u128) -> bool {
        true
    }
    fn block_id(&self, _: [i32; 3]) -> Option<u32> {
        None
    }
    fn set_block_id(&mut self, _: [i32; 3], _: u32, _: SetMode) -> Result<bool, i32> {
        Ok(false)
    }
    fn set_blocks(&mut self, _: BlockBox, _: &[u32], _: SetMode) -> Result<usize, i32> {
        Ok(0)
    }
    fn entity_get(&self, entity: u128, prop: u32) -> Result<f64, i32> {
        match (entity, prop) {
            (ALEX, entity_prop::NETWORK_ID) => Ok(f64::from(ALEX_ID)),
            (_, entity_prop::WIDTH) => Ok(0.6),
            (_, entity_prop::HEIGHT) => Ok(1.8),
            _ => Err(abi::status::NOT_FOUND),
        }
    }
    fn entity_location(&self, entity: u128) -> Result<Location, i32> {
        let x = if entity == STEVE { 5.0 } else { 0.0 };
        Ok(Location {
            world: 0,
            pos: [x, 64.0, 0.0],
            yaw: 0.0,
            pitch: 0.0,
        })
    }
    fn box_check(&self, _: [f64; 6], _: bool) -> Result<u32, i32> {
        Ok(0)
    }
    fn collide_move(
        &self,
        bounds: [f64; 6],
        [x, y, z]: [f64; 3],
        _: f32,
        _: bool,
    ) -> Result<([f64; 3], u32), i32> {
        // The floor's top is y = 64.
        if bounds[1] + y < 64.0 {
            return Ok((
                [x, 64.0 - bounds[1], z],
                move_flag::COLLIDED_Y | move_flag::ON_GROUND,
            ));
        }
        Ok(([x, y, z], 0))
    }
    fn player_state(&self, _: u128) -> Result<abi::PlayerState, i32> {
        let v = |x, y, z| abi::Vec3 { x, y, z };
        Ok(abi::PlayerState {
            size: abi::size_of::<abi::PlayerState>(),
            flags: abi::player_flag::ON_GROUND,
            pos: v(0.0, 64.0, 0.0),
            bounds: abi::Aabb {
                min: v(-0.3, 64.0, -0.3),
                max: v(0.3, 65.8, 0.3),
            },
            velocity: v(0.0, 0.0, 0.0),
            // Looking towards +X, at Steve.
            yaw: -90.0,
            pitch: 0.0,
            fall_distance: 0.0,
            attack_strength: 1.0,
            input: 0,
            teleport_id: -1,
        })
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Builds the example in its own target directory (the outer cargo holds the workspace's).
fn build_example() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| root().join("target"), PathBuf::from)
        .join("plugin-tests");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(root())
        .args([
            "build",
            "-q",
            "-p",
            "vanillite-example-anticheat",
            "--target-dir",
        ])
        .arg(&target)
        .status()
        .expect("run cargo");
    assert!(status.success(), "building the example plugin failed");
    target
        .join("debug")
        .join(loader::library_file("vanillite_example_anticheat"))
}

fn peer(player: u128) -> Peer {
    Peer {
        connection: 7,
        player,
        address: None,
    }
}

fn ping_id(body: &[u8]) -> i32 {
    let mut reader = Reader::new(body);
    assert_eq!(reader.varint().unwrap(), Ping::ID, "a ping");
    Ping::decode(&mut reader).unwrap().id
}

fn place(x: f64, y: f64) -> Location {
    Location {
        world: 0,
        pos: [x, y, 0.0],
        yaw: -90.0,
        pitch: 0.0,
    }
}

fn event(kind: u32, from: Location, to: Location, flags: u32) -> GameEvent<'static> {
    GameEvent {
        kind,
        cancelled: false,
        world: 0,
        entity: ALEX,
        entity_type: "minecraft:player",
        other: 0,
        other_type: "",
        source: 0,
        player: ALEX,
        cause: 0,
        key: "",
        pos: [0; 3],
        state: "",
        from,
        to,
        item: "",
        other_item: "",
        text: "",
        amount: 0.0,
        value: 0,
        extra: 0,
        flags,
        item_out: None,
        text_out: None,
    }
}

#[test]
fn anticheat_plugin_uses_transactions_and_the_servers_physics() {
    let library = build_example();
    let dir = std::env::temp_dir().join(format!("vanillite-anticheat-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let package = dir.join("plugins/anticheat");
    std::fs::create_dir_all(&package).unwrap();
    for file in ["plugin.toml", "config.toml"] {
        std::fs::copy(
            root().join("examples/anticheat-plugin").join(file),
            package.join(file),
        )
        .unwrap();
    }
    std::fs::copy(&library, package.join(library.file_name().unwrap())).unwrap();
    let host = PluginHost::load(
        &dir.join("plugins"),
        Settings {
            enabled: true,
            safe_mode_after_crash: true,
            development: true,
            pins: String::new(),
            data_version: 1,
            server_jar: None,
        },
    );
    assert_eq!(host.plugins(), ["anticheat"]);
    let server = Arc::new(FakeServer::default());
    host.set_server(Arc::clone(&server) as Arc<dyn ServerAccess>);
    let mut dispatcher = vanillite_command::Dispatcher::<u32>::new();
    host.register_commands(&mut dispatcher, |n| n);
    let status = dispatcher
        .find(&["anticheat"])
        .and_then(|node| dispatcher.node(node).unwrap().command)
        .expect("/anticheat exists");
    host.enable_all(&mut vanillite_plugin_host::NoWorlds);
    let tap = Arc::clone(host.packet_tap());
    host.player_join(&mut FakeWorld, ALEX, "Alex", "\"Alex joined the game\"");

    // With a transaction handler the tap looks at pings and pongs; at nothing else new.
    assert!(tap.wants(Direction::Clientbound, State::Play, Ping::ID));
    assert!(tap.wants(Direction::Serverbound, State::Play, Pong::ID));
    assert!(tap.wants(Direction::Clientbound, State::Play, SetEntityMotion::ID));

    // A knockback for Alex is put between two transactions, for Alex only.
    let push = encode_body(&SetEntityMotion {
        entity_id: ALEX_ID,
        movement: LpVec3::default(),
    });
    let mut around = Around::default();
    assert_eq!(
        tap.clientbound_around(peer(ALEX), State::Play, &push, true, &mut around),
        Verdict::Pass
    );
    let ([before], [after]) = (around.before.as_slice(), around.after.as_slice()) else {
        panic!("one transaction on each side, got {around:?}");
    };
    let (before, after) = (ping_id(before), ping_id(after));
    assert!(before >= abi::transaction_id::FIRST && after > before);
    let mut around = Around::default();
    let push_other = encode_body(&SetEntityMotion {
        entity_id: ALEX_ID + 1,
        movement: LpVec3::default(),
    });
    tap.clientbound_around(peer(ALEX), State::Play, &push_other, true, &mut around);
    assert!(around.is_empty(), "another entity's velocity stays alone");
    // A transaction passes the tap on its way out: the connection times it there.
    let ping = encode_body(&Ping { id: after });
    assert_eq!(
        tap.clientbound(peer(ALEX), State::Play, &ping, true),
        Verdict::Pass
    );

    // The answers go to the plugin and nowhere else; a pong of another id passes.
    for id in [before, after] {
        let pong = encode_body(&Pong { id });
        assert_eq!(
            tap.serverbound(peer(ALEX), State::Play, &pong),
            Verdict::Drop
        );
    }
    let foreign = encode_body(&Pong { id: 5 });
    assert_eq!(
        tap.serverbound(peer(ALEX), State::Play, &foreign),
        Verdict::Pass
    );
    let alex = Sender {
        kind: abi::sender::PLAYER,
        player: Some(ALEX),
        world: Some(0),
        pos: [0.0; 3],
    };
    assert_eq!(
        host.execute_command(status, &alex, "anticheat", &[], None),
        Some(1)
    );
    {
        let messages = server.messages.lock().unwrap();
        assert!(
            messages
                .iter()
                .any(|m| m.contains("Alex: Java") && m.contains(" ms,") && m.contains("timer 0")),
            "the round trip arrived: {messages:?}"
        );
    }

    // Timer: 30 movement packets at once, far faster than one per 50 ms.
    let step = encode_body(&MovePlayerPos {
        x: 0.0,
        y: 64.0,
        z: 0.0,
        flags: MoveFlags {
            on_ground: true,
            horizontal_collision: false,
        },
    });
    let cancelled = (0..30)
        .filter(|_| tap.serverbound(peer(ALEX), State::Play, &step) == Verdict::Drop)
        .count();
    assert!(
        cancelled >= 20,
        "the timer check cancels the burst: {cancelled}"
    );

    // The knockback's moves are over: a ground claim two blocks above the floor is set back.
    for _ in 0..40 {
        let mut walk = event(
            abi::event::PLAYER_MOVE,
            place(0.0, 64.0),
            place(0.1, 64.0),
            move_flag::ON_GROUND,
        );
        host.game_event(Some(&mut FakeWorld), &mut walk);
        assert!(!walk.cancelled, "walking on the floor passes");
    }
    let mut spoof = event(
        abi::event::PLAYER_MOVE,
        place(0.0, 66.5),
        place(0.0, 66.0),
        move_flag::ON_GROUND,
    );
    host.game_event(Some(&mut FakeWorld), &mut spoof);
    assert!(spoof.cancelled, "the ground claim in the air is set back");

    // Steve's box is 4.7 blocks from Alex's eyes: beyond the reach.
    let mut hit = event(
        abi::event::PLAYER_ATTACK_ENTITY,
        place(0.0, 64.0),
        place(0.0, 64.0),
        0,
    );
    hit.other = STEVE;
    host.game_event(Some(&mut FakeWorld), &mut hit);
    assert!(hit.cancelled, "the hit beyond the reach is cancelled");
    assert!(
        server.kicks.lock().unwrap().is_empty(),
        "kick-at 0 never kicks"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
