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
set -uo pipefail
state=${1:?usage: replay-recordings.sh <state dir> <out dir>}
out=${2:?usage: replay-recordings.sh <state dir> <out dir>}
max_recordings=${MAX_RECORDINGS:-6}
max_ticks=${MAX_TICKS:-6000}
max_marked=${MAX_MARKED:-12}
min_activity=${MIN_ACTIVITY:-20}
mkdir -p "$state"
touch "$state/replayed"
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
echo "replaying ${#dirs[@]} recording(s), at most $max_ticks ticks each"
cargo xtask parity replay "${dirs[@]}" --ticks "$max_ticks"
status=$?
rm -rf "$out/session-replay"
if [ -d target/parity-fuzz ]; then
    cp -r target/parity-fuzz "$out/session-replay"
    rm -rf "$out/session-replay/work"
    picks >> "$out/session-replay/summary.md"
    # The replay viewer on vanillite-test shows the results (#386); best effort.
    rsync "$out/session-replay/summary.md" "vanillite-verdicts:./$(date -u +%Y%m%d-%H%M%S).md" \
        || echo "cannot send the summary to the replay viewer" >&2
fi
# Marked even when the replay failed: the summary says so, and a recording that breaks the
# replay must not block the next ones.
for dir in "${dirs[@]}"; do
    name=${dir##*/}
    echo "${name%%-*}/${name#*-}" >> "$state/replayed"
done
rm -rf "${state:?}/new"
exit "$status"
