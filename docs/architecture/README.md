# Architecture overview

Soulshale is one Cargo workspace. Crates live in `crates/`, developer tools in `tools/` and
`xtask/`, the example plugin in `examples/`. This page is the map; the pages next to it go into
detail:

- [Server, configuration and tick loop](server-and-config.md)
- [World access: reads, writes and chunk loads](world-access.md)
- [Worlds: formats, layouts, saving and backups](../worlds.md)
- [Plugin development](../plugins.md)

## Crates

```mermaid
flowchart BT
    base[soulshale-base] --> data[soulshale-data]
    base --> nbt[soulshale-nbt]
    data --> protocol[soulshale-protocol]
    nbt --> protocol
    data --> chunk[soulshale-chunk]
    data --> datapack[soulshale-datapack]
    chunk --> world[soulshale-world]
    datapack --> world
    chunk --> worldgen[soulshale-worldgen]
    chunk --> light[soulshale-light]
    chunk --> storage[soulshale-storage]
    world --> game[soulshale-game]
    worldgen --> game
    protocol --> command[soulshale-command]
    command --> game
    protocol --> multiversion[soulshale-multiversion]
    multiversion --> net[soulshale-net]
    net --> bedrock[soulshale-bedrock]
    abi[soulshale-abi] --> host[soulshale-plugin-host]
    abi --> sdk[soulshale-plugin]
    game --> server[soulshale-server]
    net --> server
    light --> server
    storage --> server
    bedrock --> server
    host --> server
    config[soulshale-config] --> server
    server --> bin[soulshale]
    bedrock --> proxy[soulshale-proxy]
```

| Crate | Role |
|---|---|
| `soulshale-base` | Java-exact maths and random generators, positions, bounding boxes, slot maps, bit sets, the per-tick arena. |
| `soulshale-data` | Tables generated at build time from Mojang's data (`soulshale-datagen`: extracted from the server jar pinned in `data/vanilla/version.toml` into a per-machine cache): block states and their facts, shapes, registries, protocol ids, entity and item facts. |
| `soulshale-nbt` | NBT and SNBT with a budgeted streaming reader and writer. |
| `soulshale-macros` | `#[derive(Packet)]`, the rule catalogue and behaviour tables. |
| `soulshale-protocol` | The Java protocol without I/O: primitives, framing, packets, text components. |
| `soulshale-config` | `server.properties`, `soulshale.toml`, profiles and the rule catalogue. |
| `soulshale-chunk` | The in-memory chunk: paletted sections, light, heightmaps, chunk packet encoding; the storage slot contract. |
| `soulshale-datapack` | Data packs: dynamic registries, tags, recipes, loot tables, advancements, world generation settings. |
| `soulshale-world` | World runtime without gameplay: chunk map, tickets, chunk scheduler, block access and updates, scheduled ticks, entity store. |
| `soulshale-worldgen` | Vanilla world generation: noise, biomes, surface rules, carvers, features, structures. |
| `soulshale-light` | The light engine. |
| `soulshale-command` | Brigadier-compatible command tree, argument parsers and suggestions. |
| `soulshale-game` | Gameplay: the level tick, block behaviours, entities and mob AI, physics, items, inventories, players and commands. |
| `soulshale-storage` | Persistence: the own world format and Anvil, entities, POI, player data, `level.dat`, layouts, conversion, backups. |
| `soulshale-net` | The network pipeline: listener, I/O threads, connection states, authentication, compression, encryption, rate limits. |
| `soulshale-multiversion` | Translation of older clients' packets to the server's version and back. |
| `soulshale-bedrock` | The Bedrock frontend: RakNet, Xbox Live login and Bedrock ↔ Java translation over virtual connections. |
| `soulshale-abi`, `soulshale-plugin-host`, `soulshale-plugin` | The plugin C ABI, its host in the server, and the Rust SDK. |
| `soulshale-server` | Startup, slot wiring, tick loop, world threads, worker pool, autosave, shutdown, watchdog. |
| `soulshale` | The binary: a thin command line over `soulshale-server`. |
| `soulshale-proxy` | The Velocity-compatible proxy. |
| `soulshale-test` | Test harness: headless worlds, parity scenarios against Vanilla, goldens. |

## Principles

- **Vanilla parity in game, freedom inside.** Everything a player can observe follows Vanilla:
  the same random calls in the same order, the same tick order. How the server gets there
  (data layout, threads, storage) is free. Parity is enforced by tests that run the same
  scenario in Mojang's server and in Soulshale and compare every tick
  ([development guide](../development.md#parity-tests)).
- **Deviations are rules.** Every behaviour that differs from Vanilla, and every setting, is one
  declaration in the rule catalogue of `soulshale-config`, with a value per profile. The
  `vanilla` profile deviates only to close security holes.
- **Replaceable systems (slots).** The scheduler, chunk storage, chunk generator, light engine
  and entity tracker are slots: traits with one built-in implementation that a plugin or an
  embedding program can replace at startup. The server calls the filled implementation
  directly; there is no extra indirection on hot paths.
- **No global state, no main thread.** State lives with the world (and below it with chunks
  and sections) that owns it. Code takes the owner it works on, so worlds can tick on their
  own threads.
- **Batches and fan-out.** Work is done once and shared: a chunk or entity update is encoded
  once and sent to every viewer; storage reads and writes go in batches.
- **Untrusted input is bounded.** Packets, NBT and stored files are decoded under size and
  depth budgets; errors are reported per connection or per chunk instead of panicking.

## Threads

```mermaid
flowchart LR
    io[Network I/O threads] -- decoded packets --> wt
    st[Server thread: tick loop] -- tick --> wt[World threads, one per dimension]
    wt -- generation, light, encoding --> pool[Worker pool]
    wt -- save rounds --> disk[Disk I/O threads]
    wt -- encoded packets --> io
```

- The **server thread** runs Vanilla's tick loop (50 ms per tick, catch-up, tick rate commands)
  and the server-wide phases of a tick.
- Each **world** is owned by one thread. With `performance.tick.parallel-dimensions` the worlds
  tick in parallel; in the `vanilla` and `technical` profiles they tick one after another in
  Vanilla's order.
- The **worker pool** (`performance.threads.compute`) runs world generation, light, chunk
  encoding, compression and parallel parts of a tick. On a machine with fewer than two cores
  background work runs only between ticks, so the tick stays smooth.
- **Network I/O threads** read, decode, encode and write packets; **disk I/O threads**
  (`storage.io-threads`) only read and write files.

## A chunk's way to the player

1. A player's view creates chunk tickets; the chunk scheduler (`soulshale-world`) asks the
   storage slot for the chunk and generates it with the generator slot when it does not exist.
2. Generation and light run on the worker pool; the finished chunk joins its world.
3. The chunk packet is encoded once and sent to every player who sees the chunk; clients of
   older versions and Bedrock clients get it through their translation layer.
4. Changed chunks are saved in save rounds after the world tick and on unload, and written by
   the disk I/O threads.
