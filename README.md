<p align="center">
  <img src="docs/assets/logo.svg" width="112" alt="Soulshale logo">
</p>

<h1 align="center">Soulshale</h1>

<p align="center">
  <b>Vanilla Minecraft. Written in Rust.</b><br>
  A Minecraft: Java Edition server that aims to play exactly like Vanilla, while being fast and light on memory.
</p>

<p align="center">
  <a href="https://github.com/hthoene/soulshale/releases"><img src="https://img.shields.io/github/v/release/hthoene/soulshale?include_prereleases&label=release" alt="Release"></a>
  <a href="https://hub.docker.com/r/thoenehannes/soulshale"><img src="https://img.shields.io/docker/v/thoenehannes/soulshale/beta?label=docker" alt="Docker"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="License: Apache 2.0"></a>
  <img src="https://img.shields.io/badge/Minecraft-26.3-62b47a" alt="Minecraft 26.3">
</p>

<p align="center">
  <a href="https://soulshale.org">Website</a> ·
  <a href="https://docs.soulshale.org">Documentation</a> ·
  <a href="https://github.com/hthoene/soulshale/releases">Downloads</a>
</p>

> **Beta.** Soulshale `0.1.0-beta.6` is a beta. Back up your worlds and report problems in the
> [issues](https://github.com/hthoene/soulshale/issues).

## Try it

Join the public test server with Minecraft: Java Edition 26.3 (or any version from 1.20):

```
soulshale.org
```

The test server runs the newest development build, and its world is reset every day.

## What works

- **Minecraft 26.3**, with Vanilla world generation, mobs, redstone, commands and survival.
- **Older Java clients** from 1.20 to 26.2 can join.
- **Bedrock players** can join (built in).
- **Paper and Spigot plugins**: put the jars into `plugins/` (optional, still beta).
- **Native plugins** in Rust or C with a stable API.
- **Vanilla, Paper and Spigot worlds** open as they are.
- **Profiles**: `paper` (default) or `vanilla` for the most exact Vanilla behaviour.
- **Windows, Linux, macOS, Docker and Pterodactyl.** No Java needed.

## How light is it?

| | Soulshale | Paper 26.3 |
|---|---:|---:|
| RAM at idle | **50 MiB** | 1389 MiB |
| RAM with 100 players | **219 MiB** | 2407 MiB |
| Start (existing world) | **1.2 s** | 13.4 s |

All numbers, charts and how they were measured:
[docs.soulshale.org/benchmarks](https://docs.soulshale.org/benchmarks).

## Get started

**Download** the program for your system from the
[releases](https://github.com/hthoene/soulshale/releases), put it into its own folder and start it.
On the first start, accept the [Minecraft EULA](https://aka.ms/MinecraftEULA).

**Docker:**

```sh
docker run -d -p 25565:25565 -v soulshale-data:/data -e SOULSHALE_EULA=true thoenehannes/soulshale
```

Installation, Pterodactyl, configuration and everything else:
[docs.soulshale.org](https://docs.soulshale.org).

## Contributing

Issues and pull requests are welcome; base pull requests on `dev`. See
[CONTRIBUTING.md](CONTRIBUTING.md). Report security problems privately, see
[SECURITY.md](SECURITY.md).

## License

Copyright 2026 Hannes Thöne. Licensed under the [Apache License, Version 2.0](LICENSE); see
[NOTICE](NOTICE).

Soulshale is not an official Minecraft product and is not approved by or associated with Mojang
or Microsoft. It contains no Minecraft code or assets.
