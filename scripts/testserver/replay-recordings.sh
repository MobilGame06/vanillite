#!/usr/bin/env bash
# Replays the session recordings of the Vanillite test servers on vanillite-test (#152: 30001,
# #375: the public server 30100) that no earlier run replayed, against Vanilla (step
# session-replay of nightly.sh, #257).
# Usage: replay-recordings.sh <state dir> <out dir>
# Copies them from the ssh host vanillite-recordings (read-only, one folder per server port,
# scripts/testserver/provision-test2.sh) into <state dir>/new/<port>-<name>, so the report
# names the server each recording comes from; the oldest first (of all servers) and at most
# MAX_RECORDINGS, leaves out a session that is still running, runs `cargo xtask parity replay`
# on them (the first MAX_TICKS ticks each) and copies target/parity-fuzz (summary.md: one line
# per recording and the distinct divergences, shrunk scenarios in found/) to
# <out dir>/session-replay. The replayed recordings go to <state dir>/replayed as
# <port>/<name>; the copies are deleted.
set -uo pipefail
state=${1:?usage: replay-recordings.sh <state dir> <out dir>}
out=${2:?usage: replay-recordings.sh <state dir> <out dir>}
max_recordings=${MAX_RECORDINGS:-60}
max_ticks=${MAX_TICKS:-6000}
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
dirs=()
for recording in $recordings; do
    grep -qxF "$recording" "$state/replayed" && continue
    [ "${#dirs[@]}" -ge "$max_recordings" ] && break
    local_dir=$state/new/${recording/\//-}
    rsync -a "vanillite-recordings:./$recording/" "$local_dir/" \
        || { echo "cannot copy $recording" >&2; continue; }
    # A running session writes its packets at least every 10 s.
    if [ -n "$(find "$local_dir/packets.jsonl" -mmin -10)" ]; then
        echo "$recording: still running, next time"
        rm -rf "$local_dir"
        continue
    fi
    dirs+=("$local_dir")
done
if [ "${#dirs[@]}" = 0 ]; then
    mkdir -p "$out/session-replay"
    printf '# Session replay\n\nNo new recordings.\n' > "$out/session-replay/summary.md"
    exit 0
fi
echo "replaying ${#dirs[@]} recording(s), at most $max_ticks ticks each"
cargo xtask parity replay "${dirs[@]}" --ticks "$max_ticks"
status=$?
rm -rf "$out/session-replay"
if [ -d target/parity-fuzz ]; then
    cp -r target/parity-fuzz "$out/session-replay"
    rm -rf "$out/session-replay/work"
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
