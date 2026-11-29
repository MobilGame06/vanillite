#!/usr/bin/env bash
# vanillite-disk-guard (#384): keeps the disk of a Vanillite test server from filling up without
# ever deleting what a test still needs.
# Usage: vanillite-disk-guard run [--dry-run]     retention rules, then the threshold cleanup
#                                                 (timer every 15 min; --dry-run only prints)
#        vanillite-disk-guard status [<lines>]    disk use, the tracked folders, the last deletions
#        vanillite-disk-guard short               one line: use, free space, last deletion
#        vanillite-disk-guard keep <path> [<why>] never delete <path> (nor anything in it)
# The role of the server (test, test2, bench) is in /etc/vanillite-disk-guard.role.
#
# Never deleted, whatever the disk use: the current worlds and the 30100 world archives (their
# reset keeps the newest 7), the autodeploy state with the last-good binaries for rollback
# (prev-*), incidents, nightly results (/var/lib/vanillite-nightly keeps its own 14), fuzz,
# replay and golden outputs, benchmark results (/opt/vanillite/bench), every path listed in
# /var/lib/vanillite-disk-guard/keep (`keep`), every recording that holds a marker file (keep,
# KEEP, marked*, mark.json) or says "marked": true in its meta.json (`/vanillite session mark`,
# a divergence the replay found, #374), every recording kept on vanillite-test2
# (/opt/vanillite-work/recordings/kept, the replay state in recordings/state and replayed, the
# Vanilla data in /opt/vanillite-work/.cache) and a session that is still being recorded
# (written to in the last 10 minutes).
#
# Always (retention), test: a finished recording with less than 64 KiB of packets or an
# activity score in its meta.json below 20 (VANILLITE_MIN_ACTIVITY; a session in which nothing
# happened, #374) after 1 day; any recording after 7 days; all but the newest 40 per
# server; the autodeploy build dir when it grows over 30 GiB. test2: copies in
# recordings/new and temp dirs in tmp/ of /opt/vanillite-work nobody touched for a day (left
# behind by aborted runs), parity temp dirs in /tmp (a tmpfs) untouched for an hour. bench: nothing beyond vanillite-bench-auto's own limits.
# From 80 % disk use (soft) the least valuable go first until 75 % are reached: test: near-empty
# recordings, rotated logs and the journal (down to 200 MB), the autodeploy build dir, then the
# oldest recordings except the newest 10 per server; test2: rotated logs and journal, the build
# outputs in src/target (rebuilt by the next run; Vanilla jars, golden caches, fuzz and replay
# results stay); bench: rotated logs and journal, the build dir of vanillite-bench-auto. From
# 90 % (hard) also: test: the oldest recordings except the newest 2 per server; test2: all
# replay copies and temp dirs; bench: the perf symbol cache /root/.debug.
# Build dirs and work dirs are only deleted while their lock is free (autodeploy, vanillite-lock,
# vanillite-bench lock). Every deletion is logged to /var/log/vanillite-disk-guard.log (time,
# size, path, reason, disk use).
# Installed by scripts/testserver/provision.sh and provision-test2.sh from
# scripts/testserver/disk-guard.sh.
set -uo pipefail
soft=${VANILLITE_DISK_GUARD_SOFT:-80}
hard=${VANILLITE_DISK_GUARD_HARD:-90}
goal=${VANILLITE_DISK_GUARD_GOAL:-75}
role=${VANILLITE_DISK_GUARD_ROLE:-$(cat /etc/vanillite-disk-guard.role 2> /dev/null || echo test)}
state=/var/lib/vanillite-disk-guard
keepfile=$state/keep
logfile=/var/log/vanillite-disk-guard.log
dry=false
work=/opt/vanillite-work

used() { df --output=pcent / | tail -n 1 | tr -dc 0-9; }
avail() { df -h --output=avail / | tail -n 1 | tr -d ' '; }
human() { numfmt --to=iec --from-unit=1024 "${1:-0}"; }
now() { date -u '+%Y-%m-%d %H:%M:%S UTC'; }
logline() { printf '%s\t%s\n' "$(now)" "$*" >> "$logfile"; }

# Protected: listed in the keep file (also a parent of a listed path), or holds a marker.
kept() {
    local p=$1 k
    if [ -s "$keepfile" ]; then
        while IFS=$'\t' read -r k _; do
            [ -n "$k" ] || continue
            case "$p/" in "$k"/*) return 0 ;; esac
            case "$k/" in "$p"/*) return 0 ;; esac
        done < "$keepfile"
    fi
    case "$p/" in "$work"/recordings/kept/* | "$work"/recordings/state/* | "$work"/recordings/replayed/* \
        | "$work"/.cache/*) return 0 ;; esac
    [ -d "$p" ] || return 1
    [ -n "$(find "$p" -maxdepth 2 \( -name keep -o -name KEEP -o -name 'marked*' \
        -o -name mark.json \) -print -quit 2> /dev/null)" ] && return 0
    grep -qsE '"marked" *: *true' "$p/meta.json"
}

# Deletes <path> unless it is protected; with <lock> only while that lock is free.
del() {
    local p=$1 why=$2 lock=${3:-} kib
    [ -e "$p" ] || return 1
    kept "$p" && return 1
    kib=$(du -sxk "$p" 2> /dev/null | cut -f1)
    if $dry; then
        echo "would delete $(human "$kib") $p ($why)"
        return 0
    fi
    if [ -n "$lock" ]; then
        if ! (flock -n 7 || exit 1; rm -rf -- "$p") 7>> "$lock"; then
            echo "skipped $p ($why): $lock is held"
            return 1
        fi
    else
        rm -rf -- "$p"
    fi
    logline "$(human "${kib:-0}")	$p	$why	disk $(used) %"
    echo "deleted $(human "$kib") $p ($why)"
}

journal() {
    local before after
    before=$(journalctl --disk-usage 2> /dev/null | grep -oE '[0-9.]+[KMGT]')
    if $dry; then
        echo "would shrink the journal ($before) to 200M"
        return 0
    fi
    journalctl --vacuum-size=200M > /dev/null 2>&1
    after=$(journalctl --disk-usage 2> /dev/null | grep -oE '[0-9.]+[KMGT]')
    [ "$before" = "$after" ] || logline "$before -> $after	journal	shrunk to 200M	disk $(used) %"
}

rotated_logs() { # rotated logs (not the guard's own), one day old
    find /var/log -xdev -type f \( -name '*.[0-9]' -o -name '*.gz' -o -name '*.[0-9].log' \) \
        ! -name 'vanillite-disk-guard*' -mtime +0 2> /dev/null | sort | sed 's|$|\trotated log\t|'
}

# --- recordings (role test): /opt/vanillite/<port>/recordings/<start>/
running() { [ -n "$(find "$1" -maxdepth 1 -mmin -10 -print -quit 2> /dev/null)" ]; }
packets_kib() { echo $(($(stat -c %s "$1/packets.jsonl" 2> /dev/null || echo 0) / 1024)); }
age_days() { # from the start time in the name
    local n=${1##*/} t
    t=$(date -u -d "${n:0:10} ${n:11:2}:${n:14:2}:${n:17:2}" +%s 2> /dev/null) || { echo 0; return; }
    echo $((($(date +%s) - t) / 86400))
}
# Finished, unprotected recordings of one server, newest first.
recordings_of() {
    local d
    for d in $(ls -1d "$1"/recordings/*/ 2> /dev/null | sort -r); do
        d=${d%/}
        [[ ${d##*/} =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}_[0-9]{2}-[0-9]{2}-[0-9]{2}$ ]] || continue
        running "$d" && continue
        kept "$d" && continue
        echo "$d"
    done
}
# The recordings of all servers except the newest <n> of each, oldest first.
recordings_beyond() {
    local s
    for s in /opt/vanillite/*/; do
        recordings_of "${s%/}" | tail -n +$(($1 + 1))
    done | awk -F/ '{print $NF "\t" $0}' | sort | cut -f2
}
# The activity score of a finished recording (#374, the nightly replay skips one below
# MIN_ACTIVITY), empty for one recorded before.
idle_score() {
    grep -qsE '"ended" *: *true' "$1/meta.json" || return 0
    local score
    score=$(grep -osE '"score" *: *[0-9]+' "$1/meta.json" | grep -oE '[0-9]+$')
    [ -n "$score" ] && [ "$score" -lt "${VANILLITE_MIN_ACTIVITY:-20}" ] && echo "$score"
    return 0
}
small_recordings() { # <min age days>
    local d score
    recordings_beyond 0 | while read -r d; do
        [ "$(age_days "$d")" -ge "$1" ] || continue
        if [ "$(packets_kib "$d")" -lt 64 ]; then
            printf '%s\tnear-empty session (%s KiB of packets)\t\n' "$d" "$(packets_kib "$d")"
        elif score=$(idle_score "$d") && [ -n "$score" ]; then
            printf '%s\tnear-idle session (activity score %s)\t\n' "$d" "$score"
        fi
    done
}

# --- the rules per role: retention always, candidates (path, reason, lock) for the cleanup.
retention() {
    local d
    case "$role" in
        test)
            small_recordings 1 | while IFS=$'\t' read -r d why _; do del "$d" "$why, older than 1 day"; done
            recordings_beyond 0 | while read -r d; do
                [ "$(age_days "$d")" -ge 7 ] && del "$d" "recording older than 7 days"
            done
            recordings_beyond 40 | while read -r d; do del "$d" "more than 40 recordings on its server"; done
            if [ "$(du -sxk /opt/vanillite-build/target 2> /dev/null | cut -f1)" -gt $((30 * 1024 * 1024)) ] 2> /dev/null; then
                del /opt/vanillite-build/target "build dir over 30 GiB, rebuilt by the next autodeploy" \
                    /var/lib/vanillite-autodeploy/lock
            fi
            ;;
        test2)
            find "$work/recordings/new" "$work/tmp" -mindepth 1 -maxdepth 1 -mtime +0 2> /dev/null \
                | while read -r d; do
                    [ -z "$(find "$d" -mmin -1440 -print -quit 2> /dev/null)" ] \
                        && del "$d" "left behind by an aborted run, untouched for a day" /run/vanillite-lock
                done
            # /tmp is a tmpfs here: leftovers of parity runs cost RAM.
            find /tmp -mindepth 1 -maxdepth 1 \( -name 'vanillite-parity*' -o -name 'vanillite-scenario-*' \) \
                -mmin +60 2> /dev/null | while read -r d; do
                    [ -z "$(find "$d" -mmin -60 -print -quit 2> /dev/null)" ] \
                        && del "$d" "parity temp dir in /tmp, untouched for an hour" /run/vanillite-lock
                done
            ;;
    esac
}
candidates() { # <soft|hard>
    case "$role:$1" in
        test:soft)
            small_recordings 0
            rotated_logs
            printf 'journal\tjournal\t\n'
            printf '/opt/vanillite-build/target\tautodeploy build dir, rebuilt by the next autodeploy\t/var/lib/vanillite-autodeploy/lock\n'
            recordings_beyond 10 | sed 's|$|\toldest recording (the newest 10 per server stay)\t|'
            ;;
        test:hard)
            recordings_beyond 2 | sed 's|$|\toldest recording (the newest 2 per server stay)\t|'
            ;;
        test2:soft)
            rotated_logs
            printf 'journal\tjournal\t\n'
            for d in "$work"/src/target/*/incremental "$work"/src/target/{debug,release,release-fast,profiling,tmp,loadtest-weak}; do
                [ -e "$d" ] && printf '%s\tbuild output, rebuilt by the next run\t/run/vanillite-lock\n' "$d"
            done
            ;;
        test2:hard)
            find "$work/recordings/new" "$work/tmp" -mindepth 1 -maxdepth 1 2> /dev/null \
                | sed 's|$|\treplay copy or temp dir of a run\t/run/vanillite-lock|'
            ;;
        bench:soft)
            rotated_logs
            printf 'journal\tjournal\t\n'
            printf '/opt/vanillite-bench-auto/src/target\tbuild dir of vanillite-bench-auto, rebuilt by the next run\t/run/vanillite-bench.lock\n'
            ;;
        bench:hard)
            printf '/root/.debug\tperf symbol cache\t\n'
            ;;
    esac
}
tracked() {
    case "$role" in
        test) echo /opt/vanillite/*/recordings /var/lib/vanillite-world-archive /opt/vanillite-build/target \
            /var/lib/vanillite-autodeploy /var/lib/vanillite-incidents /var/log ;;
        test2) echo "$work"/recordings/* "$work"/src/target "$work"/tmp /var/lib/vanillite-nightly /var/log ;;
        bench) echo /opt/vanillite/bench /opt/vanillite-bench-auto/src/target /root/.debug /var/log ;;
    esac
}

cleanup() {
    local tier p why lock u
    u=$(used)
    [ "$u" -ge "$soft" ] || return 0
    echo "disk at $u %: cleanup down to $goal %"
    for tier in soft hard; do
        [ "$tier" = hard ] && [ "$u" -lt "$hard" ] && break
        while IFS=$'\t' read -r p why lock; do
            $dry || [ "$(used)" -gt "$goal" ] || return 0
            if [ "$p" = journal ]; then journal; else del "$p" "disk at $(used) % ($tier): $why" "$lock"; fi
        done < <(candidates "$tier")
    done
    if ! $dry && [ "$(used)" -ge "$hard" ]; then
        logline "-	-	WARNING: still $(used) % used, nothing more may be deleted automatically	disk $(used) %"
        echo "WARNING: still $(used) % used, nothing more may be deleted automatically" >&2
    fi
}

case "${1:-}" in
    run)
        [ "${2:-}" = --dry-run ] && dry=true
        install -d "$state"
        exec 9>> "$state/lock"
        flock -n 9 || { echo "another vanillite-disk-guard runs"; exit 0; }
        touch "$logfile"
        retention
        cleanup
        $dry || date -u '+%Y-%m-%d %H:%M UTC' > "$state/last-run"
        ;;
    status)
        echo "disk: $(used) % used, $(avail) free (cleanup from $soft %, more from $hard %, down to $goal %)"
        echo "role $role, last run $(cat "$state/last-run" 2> /dev/null || echo never)"
        echo "tracked:"
        for p in $(tracked); do
            [ -e "$p" ] && printf '  %s\n' "$(du -sxh "$p" 2> /dev/null)"
        done
        [ -s "$keepfile" ] && { echo "always kept ($keepfile):"; sed 's/^/  /' "$keepfile"; }
        echo "last deletions ($logfile):"
        tail -n "${2:-10}" "$logfile" 2> /dev/null | sed 's/^/  /'
        ;;
    short)
        last=$(tail -n 1 "$logfile" 2> /dev/null | cut -f1,2,3 | tr '\t' ' ')
        echo "disk: $(used) % used, $(avail) free; last deletion: ${last:-none} (vanillite-disk-guard status)"
        ;;
    keep)
        p=$(realpath -m "${2:?usage: vanillite-disk-guard keep <path> [<why>]}")
        install -d "$state"
        grep -qsF "$p	" "$keepfile" || printf '%s\t%s\n' "$p" "${3:-kept by hand $(now)}" >> "$keepfile"
        echo "never deleted: $p"
        ;;
    *)
        echo "usage: vanillite-disk-guard run [--dry-run] | status [<lines>] | short | keep <path> [<why>]" >&2
        exit 2
        ;;
esac
