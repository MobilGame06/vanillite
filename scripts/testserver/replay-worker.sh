#!/usr/bin/env bash
# The continuous session replay on vanillite-test2 (#392). vanillite-replay-worker (timer every
# 20 minutes outside the nightly window) runs this file of the newest green dev commit in
# /opt/vanillite-work/src as user vanillite-work while it holds the server's lock:
# `replay-worker.sh <state dir> <minutes> <end>`.
# Replays one recording after the other with replay-recordings.sh (marked first, then by
# activity score; segments from the checkpoints, resync after a divergence) while it is less
# than <minutes> since the start and recordings are left. A recording that started finishes
# (a long one can take longer than the timer's interval), but at most up to <end> (seconds
# since the epoch: the nightly window, or two hours); one stopped there counts as aborted and
# is given up after the second time. Each run's summary goes to
# <state dir>/state/runs/<time>.md (the newest 200 stay), the results per recording to
# <state dir>/state/results/ (`vanillite-replays`).
set -uo pipefail
usage="usage: replay-worker.sh <state dir> <minutes> <end>"
state=${1:?$usage}
minutes=${2:?$usage}
end=${3:?$usage}
deadline=$(($(date +%s) + minutes * 60))
export VANILLITE_PARITY_PROFILE=release-fast
mkdir -p "$state/state/runs"

rustup toolchain install --profile minimal > /dev/null 2>&1
cargo build --locked -q -p xtask \
    && cargo build --locked -q --profile release-fast -p vanillite-test --bin parity_fuzz \
    || { echo "build failed" >&2; exit 1; }

while [ "$(date +%s)" -lt "$deadline" ] && [ $((end - $(date +%s))) -gt 300 ]; do
    run=$state/state/runs/$(date -u +%Y%m%d-%H%M%S)
    mkdir -p "$run"
    left=$(((end - $(date +%s)) / 60))
    MAX_RECORDINGS=1 MAX_MARKED=1 MAX_TICKS=${MAX_TICKS:-12000} \
        timeout --signal=INT --kill-after=60 "${left}m" \
        bash scripts/testserver/replay-recordings.sh "$state" "$run"
    status=$?
    summary=$run/session-replay/summary.md
    if [ -f "$summary" ]; then
        cp "$summary" "$run.md"
    else
        echo "replay ended with status $status, no summary" > "$run.md"
    fi
    rm -rf "$run"
    if grep -qs '^No new recordings' "$run.md"; then
        break
    fi
done
ls -1 "$state/state/runs"/*.md 2> /dev/null | sort | head -n -200 | xargs -r rm -f
