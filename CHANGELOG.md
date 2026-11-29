# Changelog

The changes of each Soulshale release for players and server owners; the GitHub release of a
version shows its section.

## 0.1.0-beta.6

Minecraft Java Edition 26.3.

### New name: Soulshale

- The project is now called Soulshale (formerly Vanillite): binary `soulshale` (`soulshale.exe`),
  Docker image `thoenehannes/soulshale`, website https://soulshale.org, docs
  https://docs.soulshale.org, source https://github.com/hthoene/soulshale. This is the first
  Soulshale release.
- Existing servers keep working without any change: `vanillite.toml` is renamed to
  `soulshale.toml` on the first start, `VANILLITE_<KEY>` environment variables (also
  `VANILLITE_EULA`) still work next to the new `SOULSHALE_<KEY>`, worlds, `level.dat` and
  session recordings of the old name are read and moved to the new names, `/vanillite` and
  `/vl` stay aliases of `/soulshale` (`/ss`), `vanillite.command.*` permissions are still
  honoured, and plugins built with the old SDK still load. Plugin developers use the new SDK
  crates `soulshale-plugin` and `soulshale-abi`.

### Downloads

- Every platform now also gets the bare server binary next to its archive: the Windows `.exe`
  and the Linux and macOS binaries download and start without unpacking.
- The Windows `.exe` is code-signed (publisher: Open Source Developer Hannes Thöne).
- Every release archive, binary and the Docker image (`/licenses/`) carry THIRD-PARTY-LICENSES;
  `soulshale license --third-party` prints it, and the first start writes `LICENSE`, `NOTICE`,
  `THIRD-PARTY-LICENSES` and `README.txt` into the server folder.

### Clients

- Java 1.20 to 26.2 clients (default `multiversion.versions = "all"`): every version from
  1.20.1 to 26.2 was played with the real Minecraft client (walking, building, inventory,
  chests, chat, teleports, Nether portals, death and respawn). Fixed what they found: 1.20.1
  command trees, saddled striders disconnecting 1.20.1 clients, menu titles, advancements and
  entity names on 1.20.1, joins of 1.21.2 to 1.21.10, movement kicks after teleports and
  decorated pot sherds.
- Bedrock: end credits (players are no longer stuck in the End), coordinates and immediate
  respawn from the game rules, firework boosts while gliding, loaded crossbows, unbreakable
  items, can-place-on/can-break, lodestone compasses, mount speed and jumping, the score under
  player names, bundles, block tags, enchantment glint, item models, the locator bar and
  `/tick freeze`.

### Gameplay

- More mob behaviour that aims to match Vanilla 26.3, checked tick by tick against Vanilla:
  temporary invulnerability after damage, boats pushing mobs and colliding with entities,
  wardens, shulkers, skeleton traps, camels, allays, endermen, bees, rabbits, parrots on
  shoulders, happy ghasts, schooling fish, dolphins, pillagers, piglins, the wither and the
  ender dragon, and more.
- Data packs and commands: block transformers (axe, shovel, hoe and custom items), Looting's
  equipment drops, the bow's ammo use and the `minecraft:checkerboard` biome source are read
  from the data; data pack JSON is read in file order.
- Hunger: a lagging player whose moves arrive in one batch now pays the swimming exhaustion
  like on Vanilla.
- Items inside the base of a moving piston collide with it like on Vanilla.

### Performance

- Much higher throughput with 250 and more players spread over the world: light updates no
  longer copy the chunks they write.

### Server and plugins

- Paper and Spigot plugins: the Bukkit layer 0.1.8 supports FastAsyncWorldEdit (block
  entities) and Citizens, GrimAC now detects reach and hitbox cheats like on Paper, and
  plugins can end a player's item use (`clearActiveItem`).
- Plugin ABI 1.27 to 1.30: an anti-cheat API (connection latency through timed transactions,
  client edition, version and brand, the server's own collision queries, player state),
  plugin NPCs (mobs and player NPCs a plugin controls) and packet listeners that run
  concurrently, outside the plugin's lock, and ending a player's item use (1.30). The example
  plugin `examples/anticheat-plugin` shows the anti-cheat API.
- Packet limits sized like Paper's (500 packets per second averaged over 7 s, a queue of 4096
  inbound packets per connection); new keys `security.max-packet-rate`,
  `security.packet-rate-interval` and `security.max-inbound-packets`. A kick for too many
  packets logs which limit it hit.
- Replay viewer (operator tool): viewers watch in creative mode without touching the world
  and control the replay from their hotbar and chest menus (play, pause, speed, seek, follow a
  player, pick a recording).

## 0.1.0-beta.5

Minecraft Java Edition 26.3.

### Clients

- Java 1.20 to 1.20.4 clients can join through the built-in version translation, next to 1.20.5
  and newer. `multiversion.versions` chooses the versions a server accepts (default `"all"`).
  Explosions and item cooldowns are now also shown correctly to 1.20.5 to 1.21.1 clients.
- All 260 play packets of Vanilla 26.3 are sent and handled.
- Bedrock: joins work again (the world is sent in the order the client expects), walking no
  longer rubber-bands, and players who return through a Nether portal leave the loading screen.
  Further gaps closed: attack cooldown, off-hand use, spear stabs, attributes, camera, parrots,
  sleeping, arm swings, elytra flight, eating, entity events and absorption.

### Gameplay

- More behaviour that aims to match Vanilla 26.3, checked tick by tick against Vanilla, in
  several rounds over blocks, mobs and data packs: pistons and minecarts collide exactly like
  Vanilla with moving blocks, passengers tick after their vehicle, plus many fixes in riding,
  pets, combat, villagers, conversions, projectile hits and team pushing.
- Data packs: full loot predicates, more item modifiers and copy functions, the pack filter also
  for recipes, functions and advancements, inline noise settings in dimensions, and tags,
  providers, mob variants and dimension environments read from the packs instead of built in.
- PvP knockback, command parse errors and respawning behave like Vanilla.
- Experimental minecart improvements: in worlds with the `minecart_improvements` feature flag,
  minecarts move with Vanilla's new minecart behaviour.
- Chunks, entities and player data of older Minecraft versions are upgraded when they load.

### Performance

- Overload regulator (`performance.overload`, on in the `performance` and `crowd` profiles):
  while world ticks take too long, the server sheds load step by step (spawn intervals, waking
  inactive mobs, path finding budget, simulation distance) and gives it back once the ticks are
  fast again; under memory pressure the view distance steps down. Explosions are cheaper.
- Faster joins: a warm-up after the start, spawn chunks loaded at login, chunks a player waits
  for are sent between ticks, so the first chunks arrive sooner. `performance.chunks.fast-view-fill`
  (on from the `performance` profile) fills a joining player's view at the pace the client asks for.
- Parallel path finding for mobs in the `performance` profile; cheaper mob ticks in every
  profile without a change in behaviour.
- Redstone: wire cascades skip updates that change nothing and remember their neighbourhoods.
- Less memory: chunks nobody is near are kept packed in memory, Vanilla data and registry tags
  are stored once and more compactly, and memory is handed back more often.
- Faster world generation and light updates for block changes, still bit-exact with Vanilla.
- `performance.chunks.vanilla-feature-order` decorates neighbouring chunks in Vanilla's order
  (on in `vanilla` and `paper`); off, decoration is faster.
- Data-pack functions on big command storage run faster.

### Server and plugins

- Plugin ABI 1.14 to 1.26: batch reads and writes of whole chunk sections (1.26), chunk capture
  for map renderers, registry entry data, entity size and viewers, loading and saving offline
  players' data, persistent data on block entities and nested persistent data, nested event
  handlers, plugin world generators with generator steps, biomes and populators (chosen per
  world, also from `bukkit.yml`), teams and boss bars, weather, statistics, per-player time,
  weather and abilities, Bedrock player facts and forms, and a world overload event.
- Paper and Spigot plugins: fixes for Dynmap, squaremap, Shopkeepers, OpenInv, FancyNpcs,
  Simple Voice Chat, InvSee++ (offline players), NBT-API and Multiverse.
- The first start in a Paper or Spigot server folder takes over its settings, worlds and plugins.
- Operator tools: session recording saves what players did, and the replay viewer
  (`/soulshale replay`) plays a recording again in a world of its own. Both are off by default;
  see [Operator tools](https://docs.soulshale.org/guides/operator-tools).

## 0.1.0-beta.4

Minecraft Java Edition 26.3.

### Profiles

- New servers now start with the `paper` profile: they behave like a default Paper server.
  Set `profile = "vanilla"` in `soulshale.toml` (or `SOULSHALE_PROFILE=vanilla`) for behaviour
  that aims to match Vanilla as exactly as possible. An existing `soulshale.toml` without a
  `profile` gets `profile = "vanilla"` written into it once, so existing servers keep their
  behaviour.
- New `crowd` profile for thousands of players in one place: the `performance` profile plus
  crowd mode (`performance.crowd`), in which far players move less smoothly, each player sees
  only the nearest players and the locator bar updates less often.
- The `performance` profile throttles mob AI: mobs away from players think less often, brain
  sensors scan less often, employed villagers that cannot walk away skip their brain while
  trading, and items resting on the ground tick in full only every few ticks. `vanilla` and
  `paper` keep Vanilla's behaviour.
- The `performance` profile now builds on `paper` (exploit fixes, anti-Xray, Bukkit-style
  commands included), spawns per mob category at its own interval and uses a simulation
  distance of 8.

### Gameplay

- Enchantments are read from Vanilla's data, with their world effects: tick and
  location_changed effects, mob summons, team joins, hit_block on digging and conditional
  projectile_spawned effects.
- Console command feedback and errors are logged as `System chat: <text>` like Vanilla, and
  `execute in` from the console continues at once.
- Light is updated in chunks that a neighbour's features (trees and other decorations) write
  into, so the light is right where features cross chunk borders.
- More behaviour checked tick by tick against Vanilla 26.3, with fixes: commands, trading,
  block entities, menus, maps and item frames, horses, bees, foxes, pandas, pistons,
  collisions, points of interest and minecarts.
- A player whose spectator camera changes sees the right entities again.

### Performance

- The server starts much faster: terrain generators are built in the background, data is
  loaded in parallel and the initial spawn search works again.
- Less memory: cached chunk packets are kept compressed only, idle buffers and per-load
  leftovers are returned when the server is empty, scheduled ticks and structure templates
  are stored more compactly, advancements are read only while players are online, and the
  allocator gives memory back on every thread; the low-memory allocator options are built
  into every binary, not only into the Docker image.
- Faster world generation and light (ore veins, sky light, reused job buffers that are
  freed when idle), still bit-exact with Vanilla.
- Mobs in large numbers cost less: faster crowd queries and path searches, tick-exact.
- Crowds of players cost less: player collisions, pressure plates and entity visibility are
  worked out in parallel, with the same packets as on one thread; one copy less per network
  batch, and `performance.threads.network = 0` now means one thread per two cores.

### Server and plugins

- Paper and Spigot plugins: the Bukkit layer 0.1.3 runs more plugins (Folia schedulers, the
  Log4j console, creating and unloading worlds, many more API methods, the help map) and needs
  less memory (a Java heap that shrinks while the server is idle); the first joins after the
  start are faster.
- Bedrock: when a client rejects a packet, the server now logs which one before the connection
  closes, so join problems can be traced.
- Docker: `latest` now follows the newest release.
- The repository is ready for contributors: contributing guide, security policy, code of
  conduct, issue and pull request templates.

## 0.1.0-beta.3

Minecraft Java Edition 26.3.

### Gameplay

- Mobs much closer to Vanilla 26.3: zombies and their reinforcements, skeletons, endermen,
  charged creepers, creakings, the wither, the warden, breezes, striders, happy ghasts,
  guardians, bats, raiders, ravagers, hoglins and piglins; leashes, tempting, panic, shoulder
  riding, babies with their own size, mob riders steering their mounts, zombie horsemen.
- Combat: melee and projectile hits on every entity, sweeping, spear stab and Lunge, critical
  hits like Vanilla, end crystals hit by projectiles and melee, death messages with entity names.
- Items: patched and normalised item components, spawn eggs with entity data, tridents,
  throwables, firework rockets, debug stick, locks matching custom data, enchantments on mob
  equipment drops, item entities and stuck arrows like Vanilla.
- Blocks: mining, block physics, dispensers, spawners, copper chests, sculk, berries, beacons,
  cauldrons and more; block contact of orbs, TNT, minecarts and boats; boats in bubble columns.
- Fluids, light and world generation checked against Vanilla over many seeds, with fixes.
- Advancements: effect sources, explosion causes, location, player and item predicates.
- Death: the cursor stack, crafting grid and open menu drop like Vanilla.

### Performance

- Faster world generation (SIMD noise, shared aquifer cells, faster ores and features), still
  bit-exact with Vanilla, and a faster chunk pipeline; the shared world generation caches stay
  within a memory bound.
- Crowds of players and mobs cost less: connections are written once per tick, effects and
  advancement checks run in parallel, cheaper collisions, pushes and entity queries, faster
  locator bar and entity tracking.
- Faster spawning and random ticks; tile region mode is on in the `performance` profile.
- Compute workers run at a lower priority by default, so the tick thread comes first; on weak
  hardware the network threads and read cache follow the memory budget.

### Server and plugins

- Paper and Spigot plugins: drop the jars into `plugins/` and start. The server installs the
  Bukkit layer and, if needed, a Java runtime by itself, also in Docker, on Windows and macOS.
- New `/soulshale` (`/vl`) admin command: status, TPS, MSPT, profiler, chunks, entities,
  memory, config reload and connection debug; `/plugins` and `/version` like Paper.
- Console with a line editor, prompt and colours on every terminal; a clear message and a
  console prompt when the EULA is not yet accepted (the Windows window stays open).
- Bans, whitelist and a full server are refused during login like Vanilla.
- `/give` accepts every item component.
- Plugin ABI 1.12: entity network ids, plugin commands registered after load, read-only world
  access in level hooks, explosion and piston block lists.
- Protocol: the remaining packets of Vanilla 26.3, including locator bar waypoints.
- Bedrock: anvil, enchanting, smithing, stonecutter, grindstone, beacon, loom, lectern and mount
  menus, enchantments and potions on items, teams; NetherNet no longer stalls on large batches.
- Older clients: respawn works, new mobs appear as stand-ins, related items are shown.

## 0.1.0-beta.2

Minecraft Java Edition 26.3.

### Gameplay

- Death and respawn like Vanilla: kill credit, death messages, sleeping, beds, respawn anchors
  and spawn points.
- Dispensers build golems and withers, use spawn eggs, buckets, fire charges and more;
  droppers and crafters reach every container; jukeboxes and shelves are containers.
- Many more items and blocks behave like Vanilla: tools, bone meal, wax, buckets, bottles,
  throwables, elytra, totems, tridents, maces, fishing, fireworks, shields, pots and sherds,
  hanging signs, suspicious blocks, waterlogging, sponges, dripleaf, turtle eggs, kelp, coral.
- Block contact for every entity (pressure plates, tripwires, cactus, cobwebs, lily pads) and
  falling block damage; step and fall sounds.
- Mobs: many more mob mechanics tick-exact with Vanilla (egg laying, sheep dyeing, lightning
  conversions, leashes on fences, piglins guarding containers, ominous trial spawners, animal
  sound variants).
- Vehicles carry their passengers through portals; the End dragon fight starts and ends
  correctly; `/kill` and `/summon` work on the dragon and all mobs like Vanilla.
- All advancement triggers and statistics of Minecraft 26.3, with rewards like Vanilla.
- Loot tables: better compatibility, `set_components` and `/loot spawn`.
- Container locks on block entities; custom dimensions from data packs; several independent
  worlds on one server.

### Performance

- World generation about 1.6x faster per core, still bit-exact with Vanilla.
- Faster light updates after block changes and faster chunk delivery while all workers are busy.
- Mob activation range for far-away mobs (configurable), cheaper
  despawn checks and path finding; dense crowds cost less network time.
- Lower memory use: memory is given back while the server is empty, world generation data
  and structure templates load on demand.
- Runs on very weak hardware: respects CPU quotas, one core plays smoothly.
- Linux archives and the Docker image include an x86-64-v3 (AVX2) build that is picked
  automatically on CPUs that support it.
- Optional tile region mode: natural spawning and random ticks on several cores.

### Server and plugins

- Plugin ABI 1.10: many new events (player, entity, block, chunk, world, inventory), entity,
  world, menu, item, scoreboard, boss bar and registry API, packet listeners, custom goals and
  world populators.
- New anti-cheat rule `anticheat.digging.fast-break-check`.
- Proxy: BungeeCord forwarding, `send`/`alert`/`reload` and a console; it tries each server
  once and shows the server's kick reason.
- Bedrock: clients can also join over NetherNet (WebRTC); containers, crafting, block
  entities, sidebar and item names; every connection attempt is logged.
- Older clients: recipe book, stonecutter, advancements and book and container items.
- Safer world storage: full disks and damaged files no longer lose data, world conversion
  can resume.
- Pterodactyl and Pelican: a simple and an advanced egg, one image per Minecraft version.

### Building from source

- The Vanilla data is no longer part of the source: the build downloads Mojang's official
  server jar and extracts the data from it (a JDK is downloaded too if none is installed).

## 0.1.0-beta.1

The first public release, for Minecraft Java Edition 26.3.
