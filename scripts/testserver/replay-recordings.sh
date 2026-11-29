#!/usr/bin/env bash
# Replays the session recordings of the Vanillite test servers on vanillite-test (#152: 30001,
# #375: the public server 30100) that no earlier run replayed, against Vanilla (step
# session-replay of nightly.sh, #257, and the continuous replay worker, #392).
# Usage: replay-recordings.sh <state dir> <out dir>
# Takes them from the ssh host vanillite-recordings (read-only, one folder per server port,
# scripts/testserver/provision-test2.sh) one at a time, picked by meta.json (#374): first every
# session marked with `/vanillite session mark` (oldest first), then the others by activity
# score, highest first; a finished session below MIN_ACTIVITY is skipped (near idle; the disk
# guard prunes it after a day), one without a score (recorded before #374) counts as 0 but is
# not skipped. Copies one into <state dir>/new/<port>-<name> (a session that is still running
# waits for the next run), runs `cargo xtask parity replay --segments` on it: a recording with
# checkpoints replays as segments, each from one checkpoint to the next (#392), MAX_TICKS ticks
# each (of a marked one at least to its last mark), with up to RESYNCS resyncs per segment
# after a divergence, at most SHRINK_ROUNDS rounds to shrink a divergence and REPLAY_JOBS
# Vanilla recorders. Its summary goes to <out dir>/session-replay/<port>-<name>.md; its
# results, cost and, with a divergence, the kept copy with the repros to <state dir>/state and
# <state dir>/kept (scripts/testserver/replay-results.py). Then <port>/<name> goes to
# <state dir>/replayed and the copy is deleted. A recording whose replay was aborted twice
# (killed, out of memory) is given up as such. No new recording starts after MAX_MINUTES
# (default 35) or MAX_RECORDINGS (default 60), so a run ends within its time limit and the rest
# follows the next run (#347). <out dir>/session-replay/summary.md lists them all and goes to
# the replay viewer (#386).
set -uo pipefail
state=${1:?usage: replay-recordings.sh <state dir> <out dir>}
out=${2:?usage: replay-recordings.sh <state dir> <out dir>}
max_recordings=${MAX_RECORDINGS:-60}
max_minutes=${MAX_MINUTES:-35}
max_ticks=${MAX_TICKS:-6000}
min_activity=${MIN_ACTIVITY:-20}
resyncs=${RESYNCS:-2}
shrink_rounds=${SHRINK_ROUNDS:-12}
jobs=${REPLAY_JOBS:-2}
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$state" "$state/state/results" "$state/kept"
touch "$state/replayed" "$state/state/attempts"
# Entries of the time when only 30001 was recorded have no port.
sed -i -E 's|^([0-9]{4}-)|30001/\1|' "$state/replayed"
rm -rf "${state:?}/new" "$out/session-replay"
mkdir -p "$state/new" "$out/session-replay"
summary=$out/session-replay/summary.md
rm -f "$summary.parts" "$summary.verdicts"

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
picked=("${marked[@]}")
for entry in $(printf '%s\n' "${scored[@]}" | sort -s -k1,1nr | cut -d' ' -f2); do
    picked+=("$entry")
done
status=0
done=0
replayed_marked=0
left=0
for recording in "${picked[@]}"; do
    if [ "$done" -ge "$max_recordings" ] || [ "$SECONDS" -ge $((max_minutes * 60)) ]; then
        left=$((left + 1))
        continue
    fi
    name=${recording/\//-}
    local_dir=$state/new/$name
    rsync -a "vanillite-recordings:./$recording/" "$local_dir/" \
        || { echo "cannot copy $recording" >&2; continue; }
    # A running session writes its packets at least every 10 s.
    if [ -n "$(find "$local_dir/packets.jsonl" -mmin -10)" ]; then
        echo "$recording: still running, next time"
        rm -rf "$local_dir"
        continue
    fi
    echo "replaying $recording in segments, at most $max_ticks ticks each, $resyncs resyncs"
    echo "$recording" >> "$state/state/attempts"
    rm -rf target/parity-fuzz
    started=$SECONDS
    cargo xtask parity replay "$local_dir" --ticks "$max_ticks" --segments --resyncs "$resyncs" \
        --shrink-rounds "$shrink_rounds" --jobs "$jobs" || status=1
    if [ -d target/parity-fuzz ]; then
        if [ -f target/parity-fuzz/summary.md ]; then
            cp target/parity-fuzz/summary.md "$out/session-replay/$name.md"
            { echo "## $recording"; sed '1d' target/parity-fuzz/summary.md; echo; } >> "$summary.parts"
        fi
        python3 "$here/replay-results.py" "$state" $((SECONDS - started)) "$max_ticks" \
            "$(pwd)/target/parity-fuzz" "$local_dir" >> "$summary.verdicts" \
            || echo "cannot write the results of $recording" >&2
        rm -rf target/parity-fuzz/worlds
    fi
    # Marked even when the replay failed: the summary says so, and a recording that breaks the
    # replay must not block the next ones.
    echo "$recording" >> "$state/replayed"
    grep -qxF "$recording" <(printf '%s\n' "${marked[@]}") && replayed_marked=$((replayed_marked + 1))
    rm -rf "$local_dir"
    done=$((done + 1))
done
{
    echo "# Session replay"
    echo
    if [ "$done" = 0 ] && [ "$left" = 0 ]; then
        echo "No new recordings."
    else
        echo "$done recording(s) replayed in $((SECONDS / 60)) min ($replayed_marked marked with" \
            "\`/vanillite session mark\`, the others by activity score), $left left for the next run."
    fi
    if [ "${#skipped[@]}" -gt 0 ]; then
        echo
        echo "Skipped as near idle (activity score below $min_activity): ${skipped[*]}."
    fi
    if [ -s "$summary.verdicts" ]; then
        printf '\n| session | result |\n|---|---|\n'
        cat "$summary.verdicts"
    fi
    echo
    cat "$summary.parts" 2> /dev/null
} > "$summary"
rm -f "$summary.parts" "$summary.verdicts"
rm -rf "${state:?}/new"
if [ "$done" -gt 0 ]; then
    # The replay viewer on vanillite-test shows the results (#386); best effort.
    rsync "$summary" "vanillite-verdicts:./$(date -u +%Y%m%d-%H%M%S)-$$.md" \
        || echo "cannot send the summary to the replay viewer" >&2
fi
exit "$status"
