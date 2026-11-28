# Contributing to Vanillite

Thank you for helping. Issues and pull requests are welcome. Please read the
[Code of Conduct](CODE_OF_CONDUCT.md) first, and report security problems privately as described
in [SECURITY.md](SECURITY.md), never in a public issue.

## Branches

`dev` is the development branch: base every pull request on `dev`. `main` is the release branch
and only moves when a release is made.

## Building

- Rust is pinned in `rust-toolchain.toml`; rustup installs it on the first `cargo` call.
- The first build downloads Mojang's server jar and extracts the Vanilla data from it (needs
  network, `curl` and a JDK; about two minutes, once per machine). No Mojang data is committed:
  see [Vanilla data](docs/development.md#vanilla-data).
- Run `cargo xtask setup` once per clone: it installs the merge driver for generated files.
- `cargo run -p vanillite` starts a server; `cargo xtask` lists the repository tasks.

The [development guide](docs/development.md) covers setup, build profiles, the data pipeline
and everything else in detail.

## Testing

- `cargo nextest run --workspace` (or `cargo test --workspace`) runs the tests; run the tests of
  the crates you changed at least.
- Behaviour must match Vanilla. A change to game mechanics needs a parity scenario that runs in
  Mojang's server and in Vanillite and compares every tick (see
  [Parity tests](docs/development.md#parity-tests)). Parity tests use the `vanilla` profile.
- After a merge, `cargo xtask regen` rewrites the generated files.

## Quick check

Before you push, run

```sh
scripts/quick-check.sh
```

It runs what CI checks first: `cargo fmt`, the generated-file checks (`cargo xtask codegen
--check`, `egg --check`, `golden check`), `cargo clippy --workspace --all-targets --all-features
-- -D warnings` and the quick tier of the parity scenarios. `cargo deny check` checks the
licences and advisories of dependencies.

## Guidelines

- Code, comments and documentation are in English.
- Keep changes focused; one topic per pull request.
- Performance matters: no global locks or work per tick that grows with the square of players
  or entities.
- Do not copy code from projects under the GPL family of licences (for example Paper, Spigot,
  Folia or other servers under GPL/LGPL/AGPL) or from Mojang's code. Ideas and public protocol
  descriptions are fine; code from permissively licensed projects only with its licence and an
  entry in [NOTICE](NOTICE).
- Never commit Minecraft code, assets or data extracted from Mojang's jars.

## Licensing of contributions

Vanillite is licensed under the [Apache License, Version 2.0](LICENSE). By submitting a
contribution you agree that it is licensed under the same licence (inbound = outbound, as
described in section 5 of the licence). There is no contributor licence agreement.

We recommend signing off your commits (`git commit -s`), which adds a `Signed-off-by:` line and
certifies the [Developer Certificate of Origin](https://developercertificate.org/): that you
wrote the change or otherwise have the right to submit it under the project's licence.
