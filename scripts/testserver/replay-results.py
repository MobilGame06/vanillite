#!/usr/bin/env python3
"""The results of one run of `cargo xtask parity replay --segments` (#392), per recording.

Usage: replay-results.py <state dir> <seconds> <max ticks> <parity-fuzz dir> <recording dir>...
Writes <state dir>/state/results/<port>-<name>.json (verdict, first divergence, the result of
every segment and resync, the playtime it covered and the run's seconds shared by it), a line
in <state dir>/state/cost.tsv, and keeps a recording with a divergence or a Vanillite failure
in <state dir>/kept/<port>-<name>/ (meta, packets, the region files around the replayed
regions of its worlds and checkpoints, and in replay/ the summary, the shrunk repros in found/,
its scenarios and the worlds of its segments and resyncs, paths pointing there). Prints one
line per recording for the replay viewer (#386): `| session_<start>_<port> | <verdict> |`.
Called by scripts/testserver/replay-recordings.sh."""
import json, os, re, shutil, sys, time
state, seconds, max_ticks, fuzz, dirs = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4], sys.argv[5:]
lines = []
for l in open(os.path.join(fuzz, "sessions.jsonl")) if os.path.exists(os.path.join(fuzz, "sessions.jsonl")) else []:
    try:
        lines.append(json.loads(l))
    except ValueError:
        pass
def ticks(d):
    try:
        t = json.load(open(os.path.join(d, "meta.json"))).get("ticks")
        if t:
            return t
    except (OSError, ValueError):
        pass
    last = 0
    for l in open(os.path.join(d, "packets.jsonl"), errors="replace"):
        m = re.match(r'\{"tick":(\d+)', l)
        if m:
            last = int(m.group(1)) + 1
    return last
def replayed(d):
    """The recorded ticks the replay covered: per segment up to the next one, MAX_TICKS at most."""
    own = [l for l in lines if os.path.realpath(l["session"]) == os.path.realpath(d) and l["resyncs"] == 0
           and l["result"] != "bedrock-only"]
    spans = {l["segment"]: min((l["end"] or ticks(d)) - l["start"], max_ticks) for l in own}
    return max(sum(spans.values()), 0)
total = sum(replayed(d) for d in dirs) or 1
for d in dirs:
    base = os.path.basename(d)
    port, name = base.split("-", 1)
    real = os.path.realpath(d)
    own = [l for l in lines if os.path.realpath(l["session"]) == real]
    playtime = ticks(d)
    covered = replayed(d)
    try:
        meta = json.load(open(os.path.join(d, "meta.json")))
    except (OSError, ValueError):
        meta = {}
    first = None
    for l in own:
        if l["result"] in ("diverges", "vanillite-error") and l["resyncs"] == 0:
            if first is None or (l["divergence_tick"] or 0) < (first["divergence_tick"] or 0):
                first = l
    errors = [l for l in own if l["result"] == "vanilla-error"]
    # Bedrock players alone (#434): their inputs are not a Java client's, nothing to compare.
    bedrock_only = [l for l in own if l["result"] == "bedrock-only"]
    if first:
        verdict = first["text"]
    elif bedrock_only and len(bedrock_only) == len(own):
        verdict = bedrock_only[0]["text"]
    elif own and not errors:
        verdict = "replays equal"
    elif own:
        verdict = errors[0]["text"]
    else:
        verdict = "not replayed (see the summary)"
    # The run's time shared by the replayed playtime.
    cost = seconds * covered / total
    diverged = [l for l in own if l["result"] in ("diverges", "vanillite-error")]
    result = {
        "session": f"{port}/{name}",
        "replayed": time.strftime("%Y-%m-%d %H:%M UTC", time.gmtime()),
        "marked": meta.get("marked") is True,
        "score": (meta.get("activity") or {}).get("score"),
        "playtime_ticks": playtime,
        "replayed_ticks": covered,
        "segments": len({l["segment"] for l in own}),
        "resyncs": len([l for l in own if l["resyncs"] > 0]),
        "replay_seconds": round(cost, 1),
        "seconds_per_minute": round(cost / max(covered / 1200, 1 / 60), 1),
        "verdict": verdict,
        "divergence_tick": first["divergence_tick"] if first else None,
        "divergences": len(diverged),
        "bedrock_players": next((l["bedrock_players"] for l in own if l.get("bedrock_players")), []),
        "kept": None,
        "results": own,
    }
    if diverged:
        # Kept with what its repro needs; paths point to the kept copy. Of the worlds only the
        # region files around the replayed regions (a session's world is large).
        keep = os.path.join(state, "kept", base)
        shutil.rmtree(keep, ignore_errors=True)
        replay = os.path.join(keep, "replay")
        stem = "session_" + re.sub(r"[^a-z0-9]+", "_", base.lower()).strip("_")
        needed = set()
        scenarios = []
        for sub in ("found", "sessions"):
            src = os.path.join(fuzz, sub)
            for f in sorted(os.listdir(src)) if os.path.isdir(src) else []:
                if sub == "found" or f.startswith(stem):
                    scenarios.append((sub, f))
                    try:
                        (x0, _, z0), (x1, _, z1) = json.load(open(os.path.join(src, f)))["region"]
                    except (OSError, ValueError, KeyError, TypeError):
                        continue
                    for rx in range((x0 - 32) >> 9, ((x1 + 32) >> 9) + 1):
                        for rz in range((z0 - 32) >> 9, ((z1 + 32) >> 9) + 1):
                            needed.add(f"r.{rx}.{rz}.mca")
        def copy_world(src, dst):
            for folder in ("region", "entities", "poi"):
                os.makedirs(os.path.join(dst, folder), exist_ok=True)
                for f in os.listdir(os.path.join(src, folder)) if os.path.isdir(os.path.join(src, folder)) else []:
                    if f in needed:
                        shutil.copy(os.path.join(src, folder, f), os.path.join(dst, folder, f))
        os.makedirs(keep)
        for f in ("meta.json", "packets.jsonl"):
            shutil.copy(os.path.join(d, f), keep)
        copy_world(os.path.join(d, "world"), os.path.join(keep, "world"))
        for c in os.listdir(os.path.join(d, "checkpoints")) if os.path.isdir(os.path.join(d, "checkpoints")) else []:
            if os.path.isfile(os.path.join(d, "checkpoints", c, "state.json")):
                os.makedirs(os.path.join(keep, "checkpoints", c))
                shutil.copy(os.path.join(d, "checkpoints", c, "state.json"), os.path.join(keep, "checkpoints", c))
                copy_world(os.path.join(d, "checkpoints", c, "world"), os.path.join(keep, "checkpoints", c, "world"))
        worlds = os.path.join(fuzz, "worlds")
        for w in os.listdir(worlds) if os.path.isdir(worlds) else []:
            if not w.startswith(stem):
                continue
            src, dst = os.path.join(worlds, w), os.path.join(replay, "worlds", w)
            if os.path.isfile(os.path.join(src, "state.json")):
                # Vanilla's state at a resync.
                copy_world(os.path.join(src, "world"), os.path.join(dst, "world"))
                shutil.copy(os.path.join(src, "state.json"), dst)
            else:
                copy_world(src, dst)
        for sub, f in scenarios:
            os.makedirs(os.path.join(replay, sub), exist_ok=True)
            text = open(os.path.join(fuzz, sub, f)).read()
            text = text.replace(os.path.join(fuzz, "worlds"), os.path.join(replay, "worlds")).replace(real, keep)
            open(os.path.join(replay, sub, f), "w").write(text)
        shutil.copy(os.path.join(fuzz, "summary.md"), os.path.join(replay, "summary.md"))
        result["kept"] = keep
    with open(os.path.join(state, "state", "results", base + ".json"), "w") as f:
        json.dump(result, f, indent=1)
    with open(os.path.join(state, "state", "cost.tsv"), "a") as f:
        f.write(f"{result['replayed']}\t{port}/{name}\t{playtime}\t{covered}\t{round(cost, 1)}\n")
    # The replay viewer's line: `session_<start>` with the start of the recording.
    print("| session_{}_{} | {} |".format(re.sub(r"\D", "_", name), port, verdict.replace("|", "\\|")))
