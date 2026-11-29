//! Session recording on a world in the own format (#376): a player joins and walks, the
//! snapshot ends up as verified Anvil files, and the recording replays as a scenario.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{self, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use soulshale_protocol::client::TestClient;
use soulshale_protocol::codec::write_varint;
use soulshale_protocol::packets::handshake::Intent;
use soulshale_protocol::packets::play::serverbound::{
    AcceptTeleportation, ClientTickEnd, MoveFlags, MovePlayerPos, PlayerLoaded,
};
use soulshale_protocol::sets::ClientboundPlay;
use soulshale_protocol::types::{GameProfile, Uuid};
use soulshale_server::{ServerBuilder, VirtualConnection};
use soulshale_test::scenario::Scenario;
use soulshale_test::world::Execution;

const TIMEOUT: Duration = Duration::from_secs(30);

/// A virtual connection as a byte stream with uncompressed length-prefixed frames.
struct Mem {
    conn: VirtualConnection,
    input: Vec<u8>,
    pos: usize,
    output: Vec<u8>,
}

impl Read for Mem {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.input.len() {
            let deadline = Instant::now() + TIMEOUT;
            let body = loop {
                match self.conn.from_server.try_recv() {
                    Ok(body) => break body,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return Ok(0),
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                        if Instant::now() > deadline {
                            return Err(io::ErrorKind::TimedOut.into());
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            };
            self.input.clear();
            self.pos = 0;
            write_varint(&mut self.input, i32::try_from(body.len()).unwrap());
            self.input.extend_from_slice(&body);
        }
        let n = buf.len().min(self.input.len() - self.pos);
        buf[..n].copy_from_slice(&self.input[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Write for Mem {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.output.extend_from_slice(buf);
        loop {
            let (mut len, mut shift, mut header, mut complete) = (0usize, 0, 0, false);
            for &b in self.output.iter().take(5) {
                len |= usize::from(b & 0x7F) << shift;
                shift += 7;
                header += 1;
                if b & 0x80 == 0 {
                    complete = true;
                    break;
                }
            }
            if !complete || self.output.len() < header + len {
                return Ok(buf.len());
            }
            let body = self.output[header..header + len].to_vec();
            self.output.drain(..header + len);
            self.conn
                .to_server
                .blocking_send(body)
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn files(dir: &Path, ext: &str) -> usize {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == ext))
        .count()
}

#[test]
fn own_format_session_is_recorded_as_anvil_and_replays() {
    let dir = std::env::temp_dir().join(format!("soulshale-session-own-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("server.properties"), "view-distance=2\n").unwrap();
    std::fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
    std::fs::write(
        dir.join("soulshale.toml"),
        "profile = \"vanilla\"\n[storage]\nworld-format = \"soulshale\"\n\
         [debug]\nsession-recording = true\n",
    )
    .unwrap();
    let mut builder = ServerBuilder::new(&dir);
    builder.network(false);
    let server = builder.start().expect("server starts");
    let opener = server.virtual_opener().expect("network");
    let handle = server.handle();
    let thread = std::thread::spawn(move || server.run());

    // A remote client (not a test bot): it starts the session. A remote virtual connection is
    // a Bedrock player of the frontend to the server (#434).
    let name = "Walker";
    let conn = opener.open_remote(
        GameProfile {
            id: Uuid::offline(name),
            name: name.to_owned(),
            properties: Vec::new(),
        },
        ([127, 0, 0, 1], 0).into(),
    );
    let mut client = TestClient::new(Mem {
        conn,
        input: Vec::new(),
        pos: 0,
        output: Vec::new(),
    });
    client.handshake("localhost", 25565, Intent::Login).unwrap();
    client.login(name, None).unwrap();
    client.configure().unwrap();
    let recv = |client: &mut TestClient<Mem>| {
        ClientboundPlay::decode(&client.recv_raw().expect("receive")).expect("decode")
    };
    let teleport = loop {
        if let ClientboundPlay::PlayerPosition(t) = recv(&mut client) {
            break t;
        }
    };
    let pos = teleport.change.position;
    client
        .send(&AcceptTeleportation {
            id: teleport.teleport_id,
            x: pos.x,
            y: pos.y,
            z: pos.z,
            y_rot: teleport.change.y_rot,
            x_rot: teleport.change.x_rot,
        })
        .unwrap();
    while !matches!(recv(&mut client), ClientboundPlay::LevelChunkWithLight(_)) {}
    client.send(&PlayerLoaded).unwrap();
    for step in 1..=10 {
        let flags = MoveFlags {
            on_ground: true,
            horizontal_collision: false,
        };
        let x = pos.x + f64::from(step) * 0.1;
        client
            .send(&MovePlayerPos {
                x,
                y: pos.y,
                z: pos.z,
                flags,
            })
            .unwrap();
        client.send(&ClientTickEnd).unwrap();
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(client);
    std::thread::sleep(Duration::from_millis(300));
    handle.stop();
    thread.join().unwrap();

    let recordings: Vec<_> = std::fs::read_dir(dir.join("recordings"))
        .expect("a recording")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    assert_eq!(recordings.len(), 1, "{recordings:?}");
    let session = &recordings[0];
    assert!(
        files(
            &dir.join("world/dimensions/minecraft/overworld/region"),
            "vwr"
        ) > 0,
        "the world is not in the own format"
    );
    // The conversion runs beside the server; it is done when `world/` exists.
    let deadline = Instant::now() + TIMEOUT;
    while !session.join("world").is_dir() {
        assert!(Instant::now() < deadline, "the snapshot was not converted");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!session.join("world-own").exists());
    let region = session.join("world/region");
    assert!(files(&region, "mca") > 0, "no Anvil region files");
    assert_eq!(files(&region, "vwr"), 0);
    // The player's chunk is in the snapshot.
    let (cx, cz) = ((pos.x.floor() as i32) >> 4, (pos.z.floor() as i32) >> 4);
    let path = region.join(format!("r.{}.{}.mca", cx >> 5, cz >> 5));
    let file = soulshale_storage::region::RegionFile::open(&path, false)
        .unwrap()
        .expect("the player's region file");
    assert!(
        file.read_record(soulshale_base::ChunkPos::new(cx, cz))
            .unwrap()
            .is_some(),
        "the player's chunk is not in the snapshot"
    );

    // Recorded as a Bedrock player, which the parity replay does not compare (#434); as a Java
    // player it replays.
    let packets = session.join("packets.jsonl");
    let text = std::fs::read_to_string(&packets).unwrap();
    assert!(
        text.contains("\"edition\":\"bedrock\""),
        "not marked as Bedrock"
    );
    let rejected = soulshale_test::session::scenario(session, None, None).unwrap_err();
    assert!(
        rejected.starts_with(soulshale_test::session::ONLY_BEDROCK),
        "{rejected}"
    );
    std::fs::write(
        &packets,
        text.replace("\"edition\":\"bedrock\"", "\"edition\":\"java\""),
    )
    .unwrap();
    let json = soulshale_test::session::scenario(session, None, None).expect("session scenario");
    let scenario = Scenario::parse("session_own_format", &json.to_string()).expect("scenario");
    let trace = soulshale_test::runner::record(
        &scenario,
        soulshale_test::server_world::factory,
        Execution::Serial,
    )
    .expect("the session replays");
    assert!(trace.frames.len() > 1, "{} frames", trace.frames.len());
    let _ = std::fs::remove_dir_all(&dir);
}
