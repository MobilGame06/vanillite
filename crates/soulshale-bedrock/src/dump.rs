//! Debug dump of one Bedrock session's packets, to check exactly what a real client was sent.
//!
//! Set `SOULSHALE_BEDROCK_DUMP` to a directory and every Bedrock session writes
//! `<unix ms>-<peer>.bin` there: the header `VLBD1\n`, then one record per packet: direction
//! (`0` server to client, `1` client to server, `2` session info as JSON), milliseconds since the
//! session started (u32), packet id (u32), body length (u32) and the body, numbers little endian.
//! The client's login is recorded without its body (it carries the player's identity tokens).
//! A session stops recording after [`MAX_BYTES`] or [`MAX_TIME`].
//! `go run ./tools/bedrock-strict -dump <file>` decodes and checks a dump.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Environment variable naming the dump directory.
pub const ENV: &str = "SOULSHALE_BEDROCK_DUMP";
const MAX_BYTES: u64 = 256 << 20;
const MAX_TIME: Duration = Duration::from_secs(300);

/// Record kinds.
pub const CLIENTBOUND: u8 = 0;
pub const SERVERBOUND: u8 = 1;
pub const INFO: u8 = 2;

/// The dump directory from [`ENV`], if set.
pub fn dir_from_env() -> Option<PathBuf> {
    std::env::var_os(ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// An open session dump.
#[derive(Debug)]
pub struct Dump {
    out: BufWriter<File>,
    started: Instant,
    written: u64,
}

impl Dump {
    /// Opens the dump of a new session in `dir` (`None`, logged, if the file cannot be made).
    pub fn open(dir: &Path, peer: SocketAddr, now: Instant) -> Option<Self> {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let name = format!("{ms}-{peer}.bin").replace([':', '[', ']'], "_");
        let path = dir.join(name);
        let file = std::fs::create_dir_all(dir).and_then(|()| File::create(&path));
        match file {
            Ok(f) => {
                log::info!("Bedrock packet dump of {peer}: {}", path.display());
                let mut out = BufWriter::with_capacity(256 << 10, f);
                let _ = out.write_all(b"VLBD1\n");
                Some(Self {
                    out,
                    started: now,
                    written: 6,
                })
            }
            Err(e) => {
                log::warn!("Bedrock packet dump {} not written: {e}", path.display());
                None
            }
        }
    }

    /// Records one packet; `false` once the dump is full (the caller drops it).
    pub fn record(&mut self, kind: u8, id: u32, body: &[u8]) -> bool {
        let elapsed = self.started.elapsed();
        if self.written >= MAX_BYTES || elapsed >= MAX_TIME {
            let _ = self.out.flush();
            return false;
        }
        let ms = u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX);
        let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
        let mut head = [0u8; 13];
        head[0] = kind;
        head[1..5].copy_from_slice(&ms.to_le_bytes());
        head[5..9].copy_from_slice(&id.to_le_bytes());
        head[9..13].copy_from_slice(&len.to_le_bytes());
        let ok = self
            .out
            .write_all(&head)
            .and_then(|()| self.out.write_all(body));
        self.written = self
            .written
            .saturating_add(13)
            .saturating_add(u64::from(len));
        ok.is_ok()
    }
}
