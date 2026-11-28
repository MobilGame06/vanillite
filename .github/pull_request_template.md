## What and why

<!-- What this changes and why. Link the issue it fixes, if any. -->

## Checklist

- [ ] Based on `dev`.
- [ ] `scripts/quick-check.sh` passes (fmt, generated-file checks, clippy `-D warnings`, quick parity tier).
- [ ] Tests for the change pass (`cargo nextest run -p <crate>`); new behaviour has a test.
- [ ] Game mechanics: a parity scenario against Vanilla covers the change (see `docs/development.md#parity-tests`).
- [ ] No code copied from GPL-family projects or Mojang, no Mojang data or assets; third-party code has its licence in `NOTICE`.
- [ ] Commits signed off (`git commit -s`, recommended).
