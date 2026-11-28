# Moving from Paper or Spigot

Put the Vanillite binary into the folder of a Paper, Spigot or Bukkit server and start it: the
first start takes over the server's settings, worlds and plugins. Only `vanillite.toml` is
written; Bukkit's, Spigot's, Paper's and Multiverse's files are read and never changed.

A folder counts as a Paper, Spigot or Bukkit server when it has no `vanillite.toml` yet and has
`bukkit.yml`, `spigot.yml` or Paper's `config/paper-global.yml` / `config/paper-world-defaults.yml`.
A later start reads the written `vanillite.toml` as usual; delete it to run the migration again.

## Settings

| Source | Taken over |
|---|---|
| `server.properties` | Read as on any server (Vanilla's keys). Vanillite writes it back with all its keys; the original is kept in `vanillite-migration/server.properties`. |
| The server's kind | `profile = "paper"` with Paper's `config/` files, else `profile = "spigot"`. |
| `bukkit.yml` | `spawn-limits.*` (mob caps), `ticks-per.*-spawns` (spawn intervals), `ticks-per.autosave`, `worlds.<world>.generator` (as `bukkit:<Plugin>[:<id>]`). |
| `spigot.yml` `world-settings.default` and `world-settings.<world>` | View and simulation distance, `merge-radius`, `item-despawn-rate`, `arrow-despawn-rate`, `entity-activation-range` (ranges, villager immunities, `wake-up-inactive`), `entity-tracking-range` (players, animals, monsters, misc), `ticks-per.hopper-*`, `max-tnt-per-tick`, `max-entity-collisions`. |
| `config/paper-global.yml` | `proxies.velocity` (the secret, when forwarding is enabled), `misc.max-joins-per-tick`, `watchdog.*`, `chunk-system.*-threads`, the `unsupported-settings` exploits (headless pistons, permanent block break, piston duplication, unsafe end portal teleportation). |
| `config/paper-world-defaults.yml` and a world's `paper-world.yml` | `anticheat.anti-xray`, `chunks.auto-save-interval`, `chunks.delay-chunk-unloads-by`, `collisions.max-entity-collisions`, `entities.behavior.inactive-mob-goal-selector-throttle-rate`, `entities.spawning` (despawn ranges, spawn limits, ticks per spawn), `environment.max-block-ticks` / `max-fluid-ticks`, `misc.redstone-implementation` (`VANILLA`, `ALTERNATE_CURRENT`), `unsupported-settings.fix-invulnerable-end-crystal-exploit`. |

A value is written only where it differs from the profile (for a world: from the server's
values), with a comment naming the file, the key and the value it came from. Per-world values
go into `[worlds."<dimension>"]`: `minecraft:overworld`, `minecraft:the_nether` and
`minecraft:the_end` for `<level-name>`, `<level-name>_nether` and `<level-name>_the_end`, and
`minecraft:<name>` for an extra world. A value Vanillite has only server-wide (e.g.
`misc.redstone-implementation` of a single world) is not taken per world.

The log of the first start lists, once, what was migrated, every setting without a Vanillite
equivalent (per file, by its YAML path) and every value that could not be taken (out of range,
an option Vanillite does not have).

## Worlds

- **The default world** (`level-name`) with its Nether and End is used where it is: Paper 26
  keeps them in `<level>/dimensions/minecraft/`, Spigot in `<level>_nether/` and
  `<level>_the_end/`, for which `storage.layout = "spigot"` is written so nothing is moved (see
  [folder layouts](worlds.md#folder-layouts)).
- **Extra worlds** are registered as `[extra-worlds."<name>"]` with their environment and
  generator:
  - with Multiverse-Core, the worlds of `plugins/Multiverse-Core/worlds.yml` (version 4 and 5)
    that are on disk and loaded at startup (`auto-load`);
  - without it, every folder with a `level.dat` next to the default world (Spigot, CraftBukkit
    and older Paper) and every world Paper 26 keeps in `<level>/dimensions/minecraft/<name>/`
    (not the dimensions of data packs).

  The environment comes from Multiverse or the world's folders (`dimensions/minecraft/the_nether`,
  `DIM-1`); Paper 26 does not record it, so such a world without Multiverse is registered as
  `normal` (the log says so). The generator comes from Multiverse or `worlds.<name>.generator` of
  `bukkit.yml`. A world of Paper 26 is opened in place, in `<level>/dimensions/minecraft/<name>/`,
  with its spawn from Paper's `data/paper/level_overrides.dat`.

## Plugins

Paper and Spigot plugins in `plugins/` run on the Bukkit layer as on any Vanillite server
(`plugins.bukkit.auto-setup` installs it on the first start, see [plugins](plugins.md)). The log
of the first start lists the plugin jars it found.
