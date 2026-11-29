//! Multi-version layer (architecture 14.3): lets clients of older Minecraft versions join a
//! server that speaks only the newest protocol, like ViaVersion (whose code and mapping files
//! are not used: this is an own implementation).
//!
//! A connection whose handshake names an accepted older protocol gets an [`Adapter`]: a
//! serverbound and a clientbound half that rewrite packet bodies (`id` + fields, uncompressed)
//! between the client's version and the server's. The serverbound half sits between inflate
//! and decode, the clientbound half between encode and compression, so everything behind it
//! (limits, decoders, validation, the world) is unchanged. Each half follows the connection
//! state on its own from the packets it sees.
//!
//! Adapters chain: one [step](generated) per pair of adjacent versions (`X → X+1 → … →
//! current`). Every step's id tables (packets, static registries, block states, the
//! synchronised registry entries the older version knows) are generated at build time
//! (`vanillite-datagen`) from the extracted data of the versions pinned in
//! `data/multiversion/<id>/` and `data/vanilla/`; the packets whose fields changed are
//! rewritten by hand in the step's module.
//!
//! Costs: clients on the current version have no adapter. Translated clients pay for their
//! own translation; packets shared by many receivers (chunks, broadcasts) are translated once
//! per older version and cached on the [`SharedPacket`](vanillite_protocol::SharedPacket).
//!
//! The crate is pure (no I/O) and runs in the server's network pipeline (`vanillite-net`) and
//! in `vanillite-proxy`.

mod chain;
mod chunk;
mod common;
mod entity_data;
/// Tables of the adapter steps, one module per kept version: ids of that version and of its
/// successor (generated into `OUT_DIR` by the build script).
#[rustfmt::skip]
pub mod generated {
    include!(concat!(env!("OUT_DIR"), "/mod.rs"));
}
/// The data directories the tables were generated from: `VANILLA` (current version) and
/// `KEPT` (id, directory) of the kept versions. For tests.
#[doc(hidden)]
pub mod data_paths {
    include!(concat!(env!("OUT_DIR"), "/paths.rs"));

    /// A path in the layout of the former `data/` directory (`data/vanilla/<file>`,
    /// `data/multiversion/<id>[/<file>]`) to the extracted data.
    pub fn file(path: &str) -> String {
        let rel = path.strip_prefix("data/").unwrap_or(path);
        if let Some(f) = rel.strip_prefix("vanilla/") {
            return format!("{VANILLA}/{f}");
        }
        if let Some(rest) = rel.strip_prefix("multiversion/") {
            let (id, f) = rest.split_once('/').unwrap_or((rest, ""));
            if let Some((_, dir)) = KEPT.iter().find(|(k, _)| *k == id) {
                return if f.is_empty() {
                    (*dir).to_owned()
                } else {
                    format!("{dir}/{f}")
                };
            }
        }
        path.to_owned()
    }
}
mod io;
mod items;
mod legacy;
mod portable;
mod recipe;
mod step;
pub mod table;
mod v26_2;

pub use chain::{Adapter, ClientboundHalf, ServerboundHalf};
pub use vanillite_protocol::State;

/// A supported older version: one protocol, possibly several releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    /// Name of the release whose data the step uses (`1.21.8`).
    pub id: &'static str,
    /// Protocol version.
    pub protocol: i32,
    /// Every release with this protocol (`1.21.7`, `1.21.8`).
    pub names: &'static [&'static str],
}

use generated as g;

/// The older versions this build translates, newest first.
pub const SUPPORTED: &[Version] = &[
    version(g::v26_2::ID, g::v26_2::PROTOCOL, &["26.2"]),
    version(
        g::v26_1_2::ID,
        g::v26_1_2::PROTOCOL,
        &["26.1", "26.1.1", "26.1.2"],
    ),
    version(g::v1_21_11::ID, g::v1_21_11::PROTOCOL, &["1.21.11"]),
    version(
        g::v1_21_10::ID,
        g::v1_21_10::PROTOCOL,
        &["1.21.9", "1.21.10"],
    ),
    version(g::v1_21_8::ID, g::v1_21_8::PROTOCOL, &["1.21.7", "1.21.8"]),
    version(g::v1_21_6::ID, g::v1_21_6::PROTOCOL, &["1.21.6"]),
    version(g::v1_21_5::ID, g::v1_21_5::PROTOCOL, &["1.21.5"]),
    version(g::v1_21_4::ID, g::v1_21_4::PROTOCOL, &["1.21.4"]),
    version(g::v1_21_3::ID, g::v1_21_3::PROTOCOL, &["1.21.2", "1.21.3"]),
    version(g::v1_21_1::ID, g::v1_21_1::PROTOCOL, &["1.21", "1.21.1"]),
    version(g::v1_20_6::ID, g::v1_20_6::PROTOCOL, &["1.20.5", "1.20.6"]),
    version(g::v1_20_4::ID, g::v1_20_4::PROTOCOL, &["1.20.3", "1.20.4"]),
    version(g::v1_20_2::ID, g::v1_20_2::PROTOCOL, &["1.20.2"]),
    version(g::v1_20_1::ID, g::v1_20_1::PROTOCOL, &["1.20", "1.20.1"]),
];

impl Version {
    /// Whether the client knows `code_of_conduct` (1.21.9 on). An older client never answers
    /// it, so the server must not wait for its acceptance.
    pub fn has_code_of_conduct(&self) -> bool {
        self.protocol >= step::V1_21_9
    }
}

const fn version(id: &'static str, protocol: i32, names: &'static [&'static str]) -> Version {
    Version {
        id,
        protocol,
        names,
    }
}

/// The steps below 1.20.5, oldest first: the shared step code with the older formats of
/// [`legacy`].
pub(crate) const LEGACY_STEPS: &[&table::Tables] = &[
    &g::v1_20_1::TABLES,
    &g::v1_20_2::TABLES,
    &g::v1_20_4::TABLES,
];

/// The steps from 1.20.5 below the newest one (26.2 ↔ 26.3, [`v26_2`]), oldest first. Each
/// translates between its version and the next with the shared step code ([`step`]).
pub(crate) const STEPS: &[&table::Tables] = &[
    &g::v1_20_6::TABLES,
    &g::v1_21_1::TABLES,
    &g::v1_21_3::TABLES,
    &g::v1_21_4::TABLES,
    &g::v1_21_5::TABLES,
    &g::v1_21_6::TABLES,
    &g::v1_21_8::TABLES,
    &g::v1_21_10::TABLES,
    &g::v1_21_11::TABLES,
    &g::v26_1_2::TABLES,
];

// The newest step must end at the server's version: after a version switch the build fails
// here until the step from the previous version (kept by `version update --final`) is written.
const _: () = assert!(g::v26_2::NEXT_PROTOCOL == vanillite_protocol::PROTOCOL_VERSION);
// The steps must chain without gaps.
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)] // Compile time.
const _: () = {
    let mut i = 0;
    while i < LEGACY_STEPS.len() {
        let next = match i + 1 < LEGACY_STEPS.len() {
            true => LEGACY_STEPS[i + 1].protocol,
            false => STEPS[0].protocol,
        };
        assert!(LEGACY_STEPS[i].next_protocol == next);
        i += 1;
    }
    let mut i = 0;
    while i < STEPS.len() {
        let next = match i + 1 < STEPS.len() {
            true => STEPS[i + 1].protocol,
            false => g::v26_2::PROTOCOL,
        };
        assert!(STEPS[i].next_protocol == next);
        i += 1;
    }
};

/// The release names of a protocol: the supported older ones, or the server's own.
pub(crate) fn names(protocol: i32) -> &'static [&'static str] {
    match SUPPORTED.iter().find(|v| v.protocol == protocol) {
        Some(v) => v.names,
        None => &[g::v26_2::NEXT_ID],
    }
}

/// The server's entity type id of players.
pub(crate) fn player_type() -> i32 {
    g::v26_2::NEW_ENTITY_TYPES
        .iter()
        .position(|n| *n == "minecraft:player")
        .and_then(|i| i32::try_from(i).ok())
        .unwrap_or(0)
}

/// Errors of a translation: the input was malformed. The connection is closed.
pub type Error = vanillite_protocol::Error;
/// Result of a translation.
pub type Result<T> = std::result::Result<T, Error>;

/// The older versions a server or proxy accepts (config `multiversion.versions`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Accepted(Vec<Version>);

impl Accepted {
    /// Parses the setting: `all` (every supported version), `none` or empty (off), or a
    /// comma-separated list of release names (`1.21.4`; a release accepts every release with
    /// its protocol).
    pub fn parse(setting: &str) -> std::result::Result<Self, String> {
        let setting = setting.trim();
        match setting {
            "" | "none" => return Ok(Self::default()),
            "all" => return Ok(Self(SUPPORTED.to_vec())),
            _ => {}
        }
        let mut out = Vec::new();
        for name in setting.split(',').map(str::trim) {
            let v = SUPPORTED
                .iter()
                .find(|v| v.names.contains(&name))
                .ok_or_else(|| {
                    format!(
                        "unsupported version `{name}`; supported: {}",
                        SUPPORTED
                            .iter()
                            .flat_map(|v| v.names.iter().copied())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?;
            if !out.contains(v) {
                out.push(*v);
            }
        }
        Ok(Self(out))
    }

    /// Every supported version.
    pub fn all() -> Self {
        Self(SUPPORTED.to_vec())
    }

    /// Whether no older version is accepted.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The accepted version of a protocol number.
    pub fn version(&self, protocol: i32) -> Option<Version> {
        self.0.iter().copied().find(|v| v.protocol == protocol)
    }

    /// An adapter for a client of `protocol` that starts in `state` (login or configuration),
    /// if that version is accepted.
    pub fn adapter(&self, protocol: i32, state: State) -> Option<Adapter> {
        self.version(protocol).map(|v| Adapter::new(v, state))
    }

    /// The accepted versions.
    pub fn versions(&self) -> &[Version] {
        &self.0
    }
}

/// A status response (`status_response` JSON) for a client of an accepted older `protocol`:
/// the version shown matches the client, so it lists the server as compatible.
pub fn status_json(json: &str, protocol: i32) -> String {
    let current = format!("\"protocol\":{}", vanillite_protocol::PROTOCOL_VERSION);
    json.replacen(&current, &format!("\"protocol\":{protocol}"), 1)
}
