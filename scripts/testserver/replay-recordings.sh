#!/usr/bin/env bash
# Replays the session recordings of the Vanillite test servers on vanillite-test (#152: 30001,
# #375: the public server 30100) that no earlier run replayed, against Vanilla (step
# session-replay of nightly.sh, #257).
# Usage: replay-recordings.sh <state dir> <out dir>
# Copies them from the ssh host vanillite-recordings (read-only, one folder per server port,
# scripts/testserver/provision-test2.sh) into <state dir>/new/<port>-<name>, so the report
# names the server each recording comes from. Picks by meta.json (#374): first every session
# marked with `/vanillite session mark` (oldest first, at most MAX_MARKED, beyond
# MAX_RECORDINGS), then the others by activity score, highest first, up to MAX_RECORDINGS in
# all; a finished session below MIN_ACTIVITY is skipped (near idle; the disk guard prunes it
# after a day), one without a score (recorded before #374) counts as 0 but is not skipped.
# Leaves out a session that is still running, runs `cargo xtask parity replay` on them (the
# first MAX_TICKS ticks each, of a marked one at least to its last mark) and copies
# target/parity-fuzz (summary.md: one line per recording with its marks and the distinct
# divergences, shrunk scenarios in found/) to <out dir>/session-replay. The replayed
# recordings go to <state dir>/replayed as <port>/<name>; the copies are deleted.
# Segments and resync (#392): a recording with checkpoints replays as segments (each from one
# checkpoint to the next, MAX_TICKS each) with up to RESYNCS resyncs per segment after a
# divergence. Per recording <state dir>/state/results/<port>-<name>.json holds its verdict,
# first divergence, the result of every segment and the replay's cost (seconds per minute of
# playtime; also a line in <state dir>/state/cost.tsv); a recording with a divergence or a
# Vanillite failure is kept with its replay (summary, shrunk repro in found/, the scenarios and
# the worlds they need) in <state dir>/kept/<port>-<name>/ (never deleted by the disk guard).
# A recording whose replay was aborted twice (killed, out of memory) is given up as such.
set -uo pipefail
state=${1:?usage: replay-recordings.sh <state dir> <out dir>}
out=${2:?usage: replay-recordings.sh <state dir> <out dir>}
max_recordings=${MAX_RECORDINGS:-6}
max_ticks=${MAX_TICKS:-6000}
max_marked=${MAX_MARKED:-12}
min_activity=${MIN_ACTIVITY:-20}
resyncs=${RESYNCS:-2}
shrink_rounds=${SHRINK_ROUNDS:-12}
jobs=${REPLAY_JOBS:-2}
mkdir -p "$state" "$state/state/results" "$state/kept"
touch "$state/replayed" "$state/state/attempts"
# Entries of the time when only 30001 was recorded have no port.
sed -i -E 's|^([0-9]{4}-)|30001/\1|' "$state/replayed"
rm -rf "${state:?}/new"
mkdir -p "$state/new"

list() { # <path>: the names in it
    rsync --list-only "vanillite-recordings:./${1:-}" | awk '{print $NF}'
}
ports=$(list | grep -E '^30[0-9]{3}$' | sort) \
    || { echo "cannot list the recordings of vanillite-test" >&2; exit 1; }
recordings=$(for port in $ports; do
    { list "$port/" || echo "cannot list the recordings of $port" >&2; } \
        | grep -E '^[0-9]{4}-[0-9]{2}-[0-9]{2}_[0-9]{2}-[0-9]{2}-[0-9]{2}$' | sed "s|^|$port/|"
done | sort -t/ -k2)
# The meta.json of every recording (small), to pick by.
rm -rf "${state:?}/meta"
for port in $ports; do
    mkdir -p "$state/meta/$port"
    rsync -a --include='/*/' --include='/*/meta.json' --exclude='*' \
        "vanillite-recordings:./$port/" "$state/meta/$port/" \
        || echo "cannot copy the meta.json files of $port" >&2
done
# Marked recordings (oldest first), then the others by score (highest first); near idle ones
# are skipped.
marked=()
scored=()
skipped=()
for recording in $recordings; do
    grep -qxF "$recording" "$state/replayed" && continue
    if [ "$(grep -cxF "$recording" "$state/state/attempts")" -ge 2 ]; then
        echo "$recording: replay aborted twice, given up"
        printf '{"session":"%s","verdict":"replay aborted twice (killed or out of memory)","divergence_tick":null}\n' \
            "$recording" > "$state/state/results/${recording/\//-}.json"
        echo "$recording" >> "$state/replayed"
        continue
    fi
    meta=$state/meta/$recording/meta.json
    if grep -qsE '"marked" *: *true' "$meta"; then
        marked+=("$recording")
        continue
    fi
    score=$(grep -osE '"score" *: *[0-9]+' "$meta" | grep -oE '[0-9]+$')
    if [ -n "$score" ] && [ "$score" -lt "$min_activity" ] && grep -qsE '"ended" *: *true' "$meta"; then
        skipped+=("$recording (score $score)")
        continue
    fi
    scored+=("${score:-0} $recording")
done
picked=("${marked[@]:0:$max_marked}")
for entry in $(printf '%s\n' "${scored[@]}" | sort -s -k1,1nr | cut -d' ' -f2); do
    picked+=("$entry")
done
dirs=()
replayed_marked=0
for recording in "${picked[@]}"; do
    is_marked=false
    printf '%s\n' "${marked[@]}" | grep -qxF "$recording" && is_marked=true
    $is_marked || [ "${#dirs[@]}" -lt "$max_recordings" ] || break
    local_dir=$state/new/${recording/\//-}
    rsync -a "vanillite-recordings:./$recording/" "$local_dir/" \
        || { echo "cannot copy $recording" >&2; continue; }
    # A running session writes its packets at least every 10 s.
    if [ -n "$(find "$local_dir/packets.jsonl" -mmin -10)" ]; then
        echo "$recording: still running, next time"
        rm -rf "$local_dir"
        continue
    fi
    $is_marked && replayed_marked=$((replayed_marked + 1))
    dirs+=("$local_dir")
done
# The summary's note on what was picked and skipped.
picks() {
    echo
    echo "${#dirs[@]} recording(s) replayed ($replayed_marked marked with \`/vanillite session mark\`, of ${#marked[@]}; the others by activity score)."
    if [ "${#skipped[@]}" -gt 0 ]; then
        echo
        echo "Skipped as near idle (activity score below $min_activity): ${skipped[*]}."
    fi
}
if [ "${#dirs[@]}" = 0 ]; then
    mkdir -p "$out/session-replay"
    { printf '# Session replay\n\nNo new recordings.\n'; picks; } > "$out/session-replay/summary.md"
    exit 0
fi
echo "replaying ${#dirs[@]} recording(s) in segments, at most $max_ticks ticks each, $resyncs resyncs"
for dir in "${dirs[@]}"; do
    name=${dir##*/}
    echo "${name%%-*}/${name#*-}" >> "$state/state/attempts"
done
rm -rf target/parity-fuzz
started=$(date +%s)
cargo xtask parity replay "${dirs[@]}" --ticks "$max_ticks" --segments --resyncs "$resyncs" \
    --shrink-rounds "$shrink_rounds" --jobs "$jobs"
status=$?
seconds=$(($(date +%s) - started))
rm -rf "$out/session-replay"
if [ -d target/parity-fuzz ]; then
    mkdir -p "$out/session-replay"
    cp target/parity-fuzz/summary.md target/parity-fuzz/sessions.jsonl "$out/session-replay/" 2> /dev/null
    picks >> "$out/session-replay/summary.md"
    # Per recording: its results, its cost and, with a divergence, the kept copy (#392).
    python3 - "$state" "$out/session-replay" "$seconds" "$max_ticks" "$(pwd)/target/parity-fuzz" "${dirs[@]}" <<'PY'
import json, os, re, shutil, sys, time
state, out, seconds, max_ticks, fuzz, dirs = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), sys.argv[5], sys.argv[6:]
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
    own = [l for l in lines if os.path.realpath(l["session"]) == os.path.realpath(d) and l["resyncs"] == 0]
    spans = {l["segment"]: min((l["end"] or ticks(d)) - l["start"], max_ticks) for l in own}
    return max(sum(spans.values()), 0)
total = sum(replayed(d) for d in dirs) or 1
verdicts = []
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
    if first:
        verdict = first["text"]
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
    verdicts.append("| session_{}_{} | {} |".format(re.sub(r"\D", "_", name), port, verdict.replace("|", "\\|")))
with open(os.path.join(out, "verdicts.md"), "w") as f:
    f.write("# Session replay verdicts\n\n| session | result |\n|---|---|\n" + "\n".join(verdicts) + "\n")
PY
    # The replay viewer on vanillite-test shows the results (#386); best effort.
    rsync "$out/session-replay/verdicts.md" "vanillite-verdicts:./$(date -u +%Y%m%d-%H%M%S)-$$.md" \
        || echo "cannot send the verdicts to the replay viewer" >&2
fi
# Marked even when the replay failed: the summary says so, and a recording that breaks the
# replay must not block the next ones.
for dir in "${dirs[@]}"; do
    name=${dir##*/}
    echo "${name%%-*}/${name#*-}" >> "$state/replayed"
done
rm -rf "${state:?}/new" target/parity-fuzz/worlds
exit "$status"
