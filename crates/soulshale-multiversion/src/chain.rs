//! The adapter of one connection: chained steps, the connection state of each half and the
//! cache of translated shared packets.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use crate::{Result, State, Version};
use soulshale_protocol::SharedPacket;
use soulshale_protocol::codec::Reader;
use soulshale_protocol::ids;

/// One step's clientbound side: newer packets → older packets.
pub(crate) trait ClientboundStep: Send + std::fmt::Debug {
    /// Rewrites one packet body (`id` + fields) of `state` into `out`. `false` drops it.
    fn translate(
        &mut self,
        state: State,
        body: &[u8],
        out: &mut Vec<u8>,
        ctx: &Ctx<'_>,
    ) -> Result<bool>;

    /// Whether the translation of packet `id` (newer version) depends on nothing but its body
    /// (and the entity types, the same for every client), so one translation serves every
    /// receiver of a shared packet.
    fn stateless(&self, state: State, id: i32) -> bool;

    /// The older id of a newer entity type id.
    fn entity_type_older(&self, new: i32) -> Option<i32>;
}

/// Most entities a connection keeps the type of (more than any client sees at once).
const MAX_ENTITIES: usize = 1 << 15;

/// What a step may ask about the connection.
pub(crate) struct Ctx<'a> {
    /// Entity id → entity type id of the server's version.
    entities: &'a HashMap<i32, i32>,
    /// The steps between the server and this step (oldest first).
    newer: &'a [Box<dyn ClientboundStep>],
    /// Packets the step sends after the translated one, in its older version.
    extra: &'a std::cell::RefCell<Vec<Vec<u8>>>,
    /// Serverbound packets the step answers in the client's place, in its newer version.
    replies: &'a std::cell::RefCell<Vec<Vec<u8>>>,
}

impl Ctx<'_> {
    /// Sends `body` (in the step's older version) after the packet being translated.
    pub(crate) fn emit(&self, body: Vec<u8>) {
        self.extra.borrow_mut().push(body);
    }

    /// Sends `body` (serverbound, in the step's newer version) to the server as if the client
    /// had: for packets the server waits for that the older client never sends.
    pub(crate) fn reply(&self, body: Vec<u8>) {
        self.replies.borrow_mut().push(body);
    }

    /// The type of an entity the client knows, in the numbering of the step's newer version.
    pub(crate) fn entity_type(&self, entity: i32) -> Option<i32> {
        let mut t = *self.entities.get(&entity)?;
        for step in self.newer.iter().rev() {
            t = step.entity_type_older(t)?;
        }
        Some(t)
    }
}

/// One step's serverbound side: older packets → newer packets.
pub(crate) trait ServerboundStep: Send + std::fmt::Debug {
    /// Rewrites one packet body of `state` into `out`. `false` drops it. Packets the newer
    /// version expects in addition (after this one) go to `extra`, in the newer version.
    fn translate(
        &mut self,
        state: State,
        body: &[u8],
        out: &mut Vec<u8>,
        extra: &mut Vec<Vec<u8>>,
    ) -> Result<bool>;
}

/// Serverbound packets the clientbound half made in the client's place: the index of the step
/// that made each (it is in that step's newer version) and the body. The serverbound half sends
/// them on; `wake` tells the reader that some are waiting.
#[derive(Default)]
struct Replies {
    queue: Mutex<VecDeque<(usize, Vec<u8>)>>,
    wake: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl std::fmt::Debug for Replies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Replies").finish_non_exhaustive()
    }
}

/// Most replies that may wait (each answers a server packet; the server sends few of them).
const MAX_REPLIES: usize = 256;

/// Both halves of a new connection's adapter.
#[derive(Debug)]
pub struct Adapter {
    pub serverbound: ServerboundHalf,
    pub clientbound: ClientboundHalf,
}

impl Adapter {
    /// Steps from `version` up to the current version, starting in `state`.
    pub(crate) fn new(version: Version, state: State) -> Self {
        let mut cbs = Vec::new();
        let mut sbs = Vec::new();
        for t in crate::LEGACY_STEPS.iter().chain(crate::STEPS) {
            if t.protocol >= version.protocol {
                let (cb, sb) = crate::step::open(t);
                cbs.push(cb);
                sbs.push(sb);
            }
        }
        // The newest step keeps every item component for its own clients; below it only the
        // ones the older steps translate survive.
        let (cb, sb) = crate::v26_2::open(!cbs.is_empty());
        cbs.push(cb);
        sbs.push(sb);
        let replies = Arc::new(Replies::default());
        Self {
            serverbound: ServerboundHalf {
                version,
                state,
                replies: Arc::clone(&replies),
                steps: sbs,
                bufs: [Vec::new(), Vec::new()],
                last: 0,
                held: Vec::new(),
                deferred: Vec::new(),
                extra: Vec::new(),
                pending: std::collections::VecDeque::new(),
            },
            clientbound: ClientboundHalf {
                version,
                state,
                steps: cbs,
                bufs: [Vec::new(), Vec::new()],
                entities: HashMap::new(),
                extra: std::cell::RefCell::new(Vec::new()),
                replies,
                replied: std::cell::RefCell::new(Vec::new()),
                pending: std::collections::VecDeque::new(),
                held: Vec::new(),
            },
        }
    }

    /// Splits into the halves for the reader and the writer.
    pub fn split(self) -> (ServerboundHalf, ClientboundHalf) {
        (self.serverbound, self.clientbound)
    }
}

fn packet_id(body: &[u8]) -> Result<i32> {
    Reader::new(body).varint()
}

/// Translates what the client sends.
#[derive(Debug)]
pub struct ServerboundHalf {
    version: Version,
    state: State,
    /// What the clientbound half answered in the client's place.
    replies: Arc<Replies>,
    /// Oldest step first.
    steps: Vec<Box<dyn ServerboundStep>>,
    bufs: [Vec<u8>; 2],
    /// Which buffer holds the last translation (`HELD`: `held`).
    last: usize,
    held: Vec<u8>,
    /// Packets steps added: the step to continue at and the body.
    deferred: Vec<(usize, Vec<u8>)>,
    extra: Vec<Vec<u8>>,
    /// Added packets, translated, waiting to be read.
    pending: std::collections::VecDeque<Vec<u8>>,
}

impl ServerboundHalf {
    /// The client's version.
    pub fn version(&self) -> Version {
        self.version
    }

    /// Translates one packet body from the client into the server's version. `None` drops it.
    /// Packets the translation adds come from [`pending`](Self::pending) afterwards.
    pub fn translate<'s>(&'s mut self, body: &[u8]) -> Result<Option<&'s [u8]>> {
        let ok = self.run(0, body)?;
        if self.deferred.is_empty() {
            return Ok(ok.then(|| self.translated()));
        }
        // Rare: a step added packets. They follow the translated one.
        let main = ok.then(|| self.translated().to_vec());
        while let Some((from, extra)) = self.deferred.pop() {
            if self.run(from, &extra)? {
                let t = self.translated().to_vec();
                self.pending.push_back(t);
            }
        }
        match main {
            Some(main) => {
                self.held = main;
                self.last = HELD;
                Ok(Some(self.translated()))
            }
            None => Ok(self.pending()),
        }
    }

    /// The next packet a translation added or the clientbound half answered in the client's
    /// place, if any. Call before reading the next packet.
    pub fn pending(&mut self) -> Option<&[u8]> {
        if let Some(p) = self.pending.pop_front() {
            self.held = p;
            self.last = HELD;
            return Some(self.translated());
        }
        loop {
            let (step, body) = self
                .replies
                .queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()?;
            match self.run(step.saturating_add(1), &body) {
                Ok(true) => {
                    let main = self.translated().to_vec();
                    // Packets the translation added follow the reply.
                    while let Some((from, extra)) = self.deferred.pop() {
                        if self.run(from, &extra).unwrap_or(false) {
                            let t = self.translated().to_vec();
                            self.pending.push_back(t);
                        }
                    }
                    self.held = main;
                    self.last = HELD;
                    return Some(self.translated());
                }
                Ok(false) => {}
                Err(e) => log::debug!("multiversion: dropped an untranslatable reply: {e}"),
            }
        }
    }

    /// Calls `wake` whenever the clientbound half answered a server packet in the client's
    /// place: the reader then takes the answer from [`pending`](Self::pending). The reader
    /// must be woken for it, because the client sends nothing the answer could follow.
    pub fn on_reply(&self, wake: impl Fn() + Send + 'static) {
        *self
            .replies
            .wake
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(wake));
    }

    /// Runs `body` through the steps from `from`; the result is [`translated`](Self::translated).
    fn run(&mut self, from: usize, body: &[u8]) -> Result<bool> {
        let [a, b] = &mut self.bufs;
        let (mut input, mut output) = (a, b);
        input.clear();
        input.extend_from_slice(body);
        let mut in_a = true;
        for (k, step) in self.steps.iter_mut().enumerate().skip(from) {
            output.clear();
            let keep = step.translate(self.state, input, output, &mut self.extra)?;
            for e in self.extra.drain(..).rev() {
                self.deferred.push((k.saturating_add(1), e));
            }
            if !keep {
                return Ok(false);
            }
            std::mem::swap(&mut input, &mut output);
            in_a = !in_a;
        }
        let id = packet_id(input)?;
        self.state = match (self.state, id) {
            (State::Login, ids::login::serverbound::LOGIN_ACKNOWLEDGED)
            | (State::Play, ids::play::serverbound::CONFIGURATION_ACKNOWLEDGED) => {
                State::Configuration
            }
            (State::Configuration, ids::configuration::serverbound::FINISH_CONFIGURATION) => {
                State::Play
            }
            (s, _) => s,
        };
        self.last = usize::from(!in_a);
        Ok(true)
    }

    /// The result of the last successful [`translate`](Self::translate).
    pub fn translated(&self) -> &[u8] {
        match self.last {
            HELD => &self.held,
            i => self.bufs.get(i).map_or(&[], Vec::as_slice),
        }
    }
}

/// [`ServerboundHalf::last`]: the translation is in `held`.
const HELD: usize = 2;

/// Hands the replies step `k` made to the serverbound half and wakes its reader.
fn queue_replies(replied: &std::cell::RefCell<Vec<Vec<u8>>>, replies: &Replies, k: usize) {
    let mut replied = replied.borrow_mut();
    if replied.is_empty() {
        return;
    }
    {
        let mut queue = replies.queue.lock().unwrap_or_else(PoisonError::into_inner);
        for body in replied.drain(..) {
            if queue.len() < MAX_REPLIES {
                queue.push_back((k, body));
            }
        }
    }
    if let Some(wake) = replies
        .wake
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        wake();
    }
}

/// Translates what the server sends.
#[derive(Debug)]
pub struct ClientboundHalf {
    version: Version,
    state: State,
    /// Oldest step first; clientbound packets run through them newest first.
    steps: Vec<Box<dyn ClientboundStep>>,
    bufs: [Vec<u8>; 2],
    /// Entity id → type (server's version) of the entities the client was sent.
    entities: HashMap<i32, i32>,
    /// Packets steps sent in addition, with the index of the step that sent them.
    extra: std::cell::RefCell<Vec<Vec<u8>>>,
    /// Shared with the serverbound half.
    replies: Arc<Replies>,
    /// Replies of the step being run.
    replied: std::cell::RefCell<Vec<Vec<u8>>>,
    /// Translated additional packets not yet taken ([`Self::pending`]).
    pending: std::collections::VecDeque<Vec<u8>>,
    /// The last packet [`Self::pending`] returned.
    held: Vec<u8>,
}

impl ClientboundHalf {
    /// The client's version.
    pub fn version(&self) -> Version {
        self.version
    }

    /// Translates one packet body from the server into the client's version. `None` drops it.
    /// Packets the client needs in addition follow from [`Self::pending`].
    pub fn translate<'s>(&'s mut self, body: &[u8]) -> Result<Option<&'s [u8]>> {
        self.track(body);
        self.run(body)
    }

    /// The next packet a translation produced in addition (after the translated one); call
    /// until `None` after each translation.
    pub fn pending(&mut self) -> Option<&[u8]> {
        self.held = self.pending.pop_front()?;
        Some(&self.held)
    }

    /// Runs packets steps sent in addition through the steps below the one that sent them.
    fn run_extra(&mut self, state: State, mut queue: Vec<(usize, Vec<u8>)>) -> Result<()> {
        while let Some((from, body)) = queue.pop() {
            let mut input = body;
            let mut kept = true;
            for k in (0..from).rev() {
                let (lower, newer) = self.steps.split_at_mut(k.saturating_add(1));
                let Some(step) = lower.last_mut() else { break };
                let ctx = Ctx {
                    entities: &self.entities,
                    newer,
                    extra: &self.extra,
                    replies: &self.replied,
                };
                let mut output = Vec::with_capacity(input.len());
                kept = step.translate(state, &input, &mut output, &ctx)?;
                for e in self.extra.borrow_mut().drain(..).rev() {
                    queue.push((k, e));
                }
                queue_replies(&self.replied, &self.replies, k);
                if !kept {
                    break;
                }
                input = output;
            }
            if kept {
                self.pending.push_back(input);
            }
        }
        Ok(())
    }

    /// Follows the entity types the client knows.
    fn track(&mut self, body: &[u8]) {
        use ids::play::clientbound as cb;
        if self.state != State::Play {
            return;
        }
        let mut r = Reader::new(body);
        let Ok(id) = r.varint() else { return };
        let _ = (|| -> Result<()> {
            match id {
                cb::ADD_ENTITY => {
                    let entity = r.varint()?;
                    r.skip(16)?;
                    let kind = r.varint()?;
                    if self.entities.len() >= MAX_ENTITIES {
                        self.entities.clear();
                    }
                    self.entities.insert(entity, kind);
                }
                cb::REMOVE_ENTITIES => {
                    let n = r.len_prefix("entities", 1 << 16, 1)?;
                    for _ in 0..n {
                        self.entities.remove(&r.varint()?);
                    }
                }
                cb::LOGIN => {
                    let entity = r.i32()?;
                    self.entities.clear();
                    self.entities.insert(entity, crate::player_type());
                }
                _ => {}
            }
            Ok(())
        })();
    }

    fn run<'s>(&'s mut self, body: &[u8]) -> Result<Option<&'s [u8]>> {
        let state = self.state;
        if let Ok(id) = packet_id(body) {
            self.state = match (state, id) {
                (State::Login, ids::login::clientbound::LOGIN_FINISHED)
                | (State::Play, ids::play::clientbound::START_CONFIGURATION) => {
                    State::Configuration
                }
                (State::Configuration, ids::configuration::clientbound::FINISH_CONFIGURATION) => {
                    State::Play
                }
                (s, _) => s,
            };
        }
        self.pending.clear();
        let mut extra = Vec::new();
        let mut kept = true;
        // The translation is in `bufs[0]` after an even number of steps.
        let mut in_a = true;
        {
            let [a, b] = &mut self.bufs;
            let (mut input, mut output) = (a, b);
            input.clear();
            input.extend_from_slice(body);
            for k in (0..self.steps.len()).rev() {
                let (lower, newer) = self.steps.split_at_mut(k.saturating_add(1));
                let Some(step) = lower.last_mut() else { break };
                let ctx = Ctx {
                    entities: &self.entities,
                    newer,
                    extra: &self.extra,
                    replies: &self.replied,
                };
                output.clear();
                kept = step.translate(state, input, output, &ctx)?;
                for e in self.extra.borrow_mut().drain(..).rev() {
                    extra.push((k, e));
                }
                queue_replies(&self.replied, &self.replies, k);
                if !kept {
                    break;
                }
                std::mem::swap(&mut input, &mut output);
                in_a = !in_a;
            }
        }
        if !extra.is_empty() {
            self.run_extra(state, extra)?;
        }
        let out = self
            .bufs
            .get(usize::from(!in_a))
            .map_or(&[][..], Vec::as_slice);
        Ok(kept.then_some(out))
    }

    /// Translates a shared packet: once for all receivers of this version when the translation
    /// is stateless, else for this connection. Packets that fail to translate are dropped.
    pub fn translate_shared<'s>(&'s mut self, packet: &'s SharedPacket) -> Option<&'s [u8]> {
        let body = packet.body();
        let cacheable = self.state == State::Play
            && packet_id(body)
                .is_ok_and(|id| self.steps.iter().all(|s| s.stateless(State::Play, id)));
        self.track(body);
        if cacheable {
            let protocol = self.version.protocol;
            if let Some(cached) = packet.translated(protocol, |body| match self.run(body) {
                Ok(out) => out.map(<[u8]>::to_vec),
                Err(e) => {
                    log::debug!(
                        "multiversion: dropped an untranslatable packet {:#04x} for {}: {e}",
                        packet_id(body).unwrap_or(-1),
                        self.version.id
                    );
                    None
                }
            }) {
                return cached;
            }
        }
        let version = self.version.id;
        match self.run(body) {
            Ok(out) => out,
            Err(e) => {
                log::debug!(
                    "multiversion: dropped an untranslatable packet {:#04x} for {version}: {e}",
                    packet_id(body).unwrap_or(-1),
                );
                None
            }
        }
    }
}
