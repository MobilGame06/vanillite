#!/usr/bin/env bash
# Replays the session recordings of the Vanillite test servers on vanillite-test (#152: 30001,
# #375: the public server 30100) that no earlier run replayed, against Vanilla (step
# session-replay of nightly.sh, #257).
# Usage: replay-recordings.sh <state dir> <out dir>
# Takes them from the ssh host vanillite-recordings (read-only, one folder per server port,
# scripts/testserver/provision-test2.sh) one at a time, the oldest first (of all servers): copies
# one into <state dir>/new/<port>-<name> (a session that is still running waits for the next
# run), runs `cargo xtask parity replay` on it (the first MAX_TICKS ticks), copies its
# target/parity-fuzz (summary.md, shrunk scenarios in found/) to
# <out dir>/session-replay/<port>-<name>/, adds <port>/<name> to <state dir>/replayed and deletes
# the copy. No new recording starts after MAX_MINUTES (default 35) or MAX_RECORDINGS (default
# 60), so the step ends within its time limit and the rest follows the next night (#347).
# <out dir>/session-replay/summary.md lists them all and goes to the replay viewer (#386).
set -uo pipefail
state=${1:?usage: replay-recordings.sh <state dir> <out dir>}
out=${2:?usage: replay-recordings.sh <state dir> <out dir>}
max_recordings=${MAX_RECORDINGS:-60}
max_minutes=${MAX_MINUTES:-35}
max_ticks=${MAX_TICKS:-6000}
mkdir -p "$state"
touch "$state/replayed"
# Entries of the time when only 30001 was recorded have no port.
sed -i -E 's|^([0-9]{4}-)|30001/\1|' "$state/replayed"
rm -rf "${state:?}/new" "$out/session-replay"
mkdir -p "$state/new" "$out/session-replay"
summary=$out/session-replay/summary.md

list() { # <path>: the names in it
    rsync --list-only "vanillite-recordings:./${1:-}" | awk '{print $NF}'
}
ports=$(list | grep -E '^30[0-9]{3}$' | sort) \
    || { echo "cannot list the recordings of vanillite-test" >&2; exit 1; }
recordings=$(for port in $ports; do
    { list "$port/" || echo "cannot list the recordings of $port" >&2; } \
        | grep -E '^[0-9]{4}-[0-9]{2}-[0-9]{2}_[0-9]{2}-[0-9]{2}-[0-9]{2}$' | sed "s|^|$port/|"
done | sort -t/ -k2)
status=0
done=0
left=0
for recording in $recordings; do
    grep -qxF "$recording" "$state/replayed" && continue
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
    echo "replaying $recording, at most $max_ticks ticks"
    rm -rf target/parity-fuzz
    cargo xtask parity replay "$local_dir" --ticks "$max_ticks" || status=1
    if [ -d target/parity-fuzz ]; then
        cp -r target/parity-fuzz "$out/session-replay/$name"
        rm -rf "$out/session-replay/$name/work"
        if [ -f "$out/session-replay/$name/summary.md" ]; then
            { echo "## $recording"; sed '1d' "$out/session-replay/$name/summary.md"; echo; } \
                >> "$summary.parts"
        fi
    fi
    # Marked even when the replay failed: the summary says so, and a recording that breaks the
    # replay must not block the next ones.
    echo "$recording" >> "$state/replayed"
    rm -rf "$local_dir"
    done=$((done + 1))
done
{
    echo "# Session replay"
    echo
    if [ "$done" = 0 ] && [ "$left" = 0 ]; then
        echo "No new recordings."
    else
        echo "$done recording(s) replayed in $((SECONDS / 60)) min, $left left for the next run."
    fi
    echo
    cat "$summary.parts" 2> /dev/null
} > "$summary"
rm -f "$summary.parts"
rm -rf "${state:?}/new"
if [ "$done" -gt 0 ]; then
    # The replay viewer on vanillite-test shows the results (#386); best effort.
    rsync "$summary" "vanillite-verdicts:./$(date -u +%Y%m%d-%H%M%S).md" \
        || echo "cannot send the summary to the replay viewer" >&2
fi
exit "$status"
