#!/usr/bin/env python3
"""Writes THIRD-PARTY-LICENSES: the licences and notices of everything the server binary is built
from besides Soulshale itself, for the release archives, the bare binaries (embedded through
SOULSHALE_THIRD_PARTY_LICENSES, see crates/soulshale/build.rs) and the Docker image.

    scripts/release/third-party-licenses.py [--target <triple>]... [--output <file>]

The crates come from the dependency graph of `soulshale` (all release features) for the given
targets (default: every release target), read with cargo-about. Their licences must be in the
allow list of deny.toml: a crate without a readable licence or with another one fails, so a new
dependency cannot ship without its notice. Bundled C sources and the C library linked into the
static builds are added from their own licence files.
"""

import argparse
import json
import os
import subprocess
import sys
import tempfile
import textwrap
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RELEASE_TARGETS = [
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
]
# Crates that compile bundled C sources: the licence file of those sources, relative to the
# crate, where cargo-about does not find it among the crate's own licence files.
BUNDLED = {
    "aws-lc-sys": ["aws-lc/LICENSE"],
    "libdeflate-sys": ["libdeflate/COPYING"],
}
RULE = "=" * 79


def cargo_about(targets):
    with open(ROOT / "deny.toml", "rb") as f:
        allow = tomllib.load(f)["licenses"]["allow"]
    config = {
        "accepted": allow,
        "targets": targets,
        "ignore-build-dependencies": True,
        "ignore-dev-dependencies": True,
    }
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "about.toml"
        # TOML from JSON: the values are strings, lists of strings and booleans.
        path.write_text(
            "".join(f"{key} = {json.dumps(value)}\n" for key, value in config.items())
        )
        out = Path(tmp) / "about.json"
        cmd = [
            "cargo", "about", "generate", "--format", "json", "--fail", "--locked",
            "-c", str(path), "-m", str(ROOT / "crates/soulshale/Cargo.toml"),
            "--features", "mimalloc", "-o", str(out),
        ]
        try:
            subprocess.run(cmd, check=True, cwd=ROOT)
        except FileNotFoundError:
            sys.exit("cargo not found")
        except subprocess.CalledProcessError as e:
            sys.exit(f"cargo about failed ({e.returncode}); install it with "
                     "`cargo install --locked cargo-about --features cli`")
        return json.loads(out.read_text(encoding="utf-8"))


def manifest_dirs():
    meta = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked",
         "--manifest-path", str(ROOT / "crates/soulshale/Cargo.toml")],
        check=True, cwd=ROOT, capture_output=True,
    )
    return {
        (p["name"], p["version"]): Path(p["manifest_path"]).parent
        for p in json.loads(meta.stdout)["packages"]
    }


def own(package):
    return package.get("source") is None


def section(title, body):
    title = "\n".join(textwrap.wrap(title, len(RULE), break_on_hyphens=False))
    return f"{RULE}\n{title}\n{RULE}\n\n{body.strip()}\n\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--target", action="append", dest="targets")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    targets = args.targets or RELEASE_TARGETS
    about = cargo_about(targets)

    crates = sorted(
        (c for c in about["crates"] if not own(c["package"])),
        key=lambda c: (c["package"]["name"], c["package"]["version"]),
    )
    out = [
        "Third-party software in Soulshale\n\n"
        "The Soulshale server binary contains the following third-party software. Each part is\n"
        "used under the licence named for it; the licence texts and notices follow below.\n"
        "Soulshale itself is licensed under the Apache License, Version 2.0 (LICENSE, NOTICE).\n\n"
        f"Built for: {', '.join(targets)}\n\n"
    ]

    listing = []
    for c in crates:
        p = c["package"]
        where = p.get("repository") or f"https://crates.io/crates/{p['name']}"
        listing.append(f"{p['name']} {p['version']}  ({c['license']})\n    {where}")
    listing.append("Rust standard library  (MIT OR Apache-2.0)\n    https://github.com/rust-lang/rust")
    musl = any("musl" in t for t in targets)
    if musl:
        listing.append("musl libc, statically linked into the Linux builds  (MIT)\n    https://musl.libc.org")
    out.append(section("Components", "\n".join(listing)))

    release = ROOT / "scripts/release/licenses"
    out.append(section("Rust standard library", (release / "rust.txt").read_text(encoding="utf-8")))
    if musl:
        out.append(section("musl libc", (release / "musl.txt").read_text(encoding="utf-8")))

    dirs = manifest_dirs()
    for c in crates:
        p = c["package"]
        for rel in BUNDLED.get(p["name"], []):
            path = dirs[(p["name"], p["version"])] / rel
            if not path.is_file():
                sys.exit(f"{p['name']} {p['version']}: bundled licence file {rel} not found; "
                         "update BUNDLED in scripts/release/third-party-licenses.py")
            title = f"Bundled C sources of {p['name']} {p['version']} ({rel})"
            out.append(section(title, path.read_text(encoding="utf-8", errors="replace")))
    missing = set(BUNDLED) - {c["package"]["name"] for c in crates}
    if missing and targets == RELEASE_TARGETS:
        sys.exit(f"no longer a dependency: {', '.join(sorted(missing))}; "
                 "update BUNDLED in scripts/release/third-party-licenses.py")

    # One entry per text; texts that differ only in white space are the same.
    texts = {}
    for lic in about["licenses"]:
        users = sorted({
            f"{u['crate']['name']} {u['crate']['version']}"
            for u in lic["used_by"] if not own(u["crate"])
        })
        if users:
            key = (lic["id"], " ".join(lic["text"].split()))
            entry = texts.setdefault(key, (lic["text"], set()))
            entry[1].update(users)
    for (spdx, _), (text, users) in sorted(texts.items(), key=lambda t: (t[0][0], sorted(t[1][1]))):
        out.append(section(f"{spdx}, used by: {', '.join(sorted(users))}", text))

    result = "".join(out).rstrip() + "\n"
    result = "\n".join(line.rstrip() for line in result.split("\n"))
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(result, encoding="utf-8", newline="\n")
    else:
        sys.stdout.write(result)


if __name__ == "__main__":
    main()
