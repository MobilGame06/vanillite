#!/usr/bin/env bash
# One-time migration of a test or benchmark host from the legacy unit, user and path names (#480).
# `cargo xtask testserver provision` runs it ahead of the provision script (with the argument
# `before`) and again after it (`after`); on a migrated host both do nothing.
#
# before: stops every unit of the old name, renames the users vanillite, vanillite-work and
#   vanillite-build, moves every folder and file of the old name (/opt, /var/lib, /var/log,
#   /srv, /etc) to the new name and leaves a link under the old path, renames the deployed
#   binaries, keeps the drop-ins of the instances (renamed, their contents moved to the new
#   names) and removes the old unit files, helpers and runtime files: the provision script
#   installs the new ones. Worlds, recordings, archives and ports are not touched; each server
#   renames its own files of the old name (vanillite.toml, the world format folder) on start.
# after: enables and starts again what was enabled or running under the old name, and links
#   the old helper names in /usr/local/bin to the new ones, so old commands keep working.
set -uo pipefail
old=vanillite
new=soulshale
state=/var/lib/$new-name-migration
shopt -s nullglob

newname() { local p=$1; printf '%s' "${p//$old/$new}"; }
# What the provision scripts do not manage stays as it is (the reverse SSH tunnel of a benchmark
# machine that is reached through it).
foreign() { [[ $1 == *"$old"-tunnel* ]]; }

case ${1:-} in
before)
    pending=false
    for p in /etc/systemd/system/*$old* /usr/local/bin/$old* /opt/$old* /var/lib/$old* \
        /srv/$old* /etc/$old*; do
        [ -L "$p" ] || foreign "$p" || pending=true
    done
    $pending || exit 0
    echo "migrating this host from the name $old to $new (#480)"
    install -d -m 700 "$state"
    # What ran or was enabled, under the new names (for `after`).
    systemctl list-units --all --plain --no-legend "*$old*" 2> /dev/null \
        | awk '$3 == "active" { print $1 }' | while read -r unit; do
            foreign "$unit" || { newname "$unit"; echo; }
        done >> "$state/active"
    for link in /etc/systemd/system/*.wants/*$old*; do
        foreign "$link" && continue
        echo "$(basename "$(dirname "$link")" .wants) $(newname "$(basename "$link")")"
    done >> "$state/enabled"
    # Stop everything of the old name: instances save their worlds on a clean stop.
    mapfile -t units < <(systemctl list-units --all --plain --no-legend "*$old*" 2> /dev/null \
        | awk '{ print $1 }' | grep -v -- "$old-tunnel")
    [ "${#units[@]}" -gt 0 ] && systemctl stop "${units[@]}" 2> /dev/null
    for user in $old $old-work $old-build; do
        id "$user" > /dev/null 2>&1 || continue
        pkill -TERM -u "$user" 2> /dev/null && sleep 5
        pkill -KILL -u "$user" 2> /dev/null
    done
    # Folders and files of the old name; a link stays under the old path.
    for p in /opt/$old* /var/lib/$old* /srv/$old* /var/log/$old* /etc/$old*; do
        [ -L "$p" ] && continue
        target=$(newname "$p")
        if [ -e "$target" ]; then
            echo "  $target exists, $p stays" >&2
            continue
        fi
        mv "$p" "$target" && ln -s "$target" "$p" && echo "  $p -> $target"
    done
    for p in /etc/systemd/journald.conf.d/*$old* /etc/ssh/sshd_config.d/*$old*; do
        mv "$p" "$(newname "$p")"
    done
    rm -f /etc/logrotate.d/*$old* /etc/sudoers.d/*$old*
    rm -rf /run/$old*
    # The deployed binaries (/opt/soulshale/<port>/vanillite, the proxy and benchmark binaries).
    for bin in /opt/$new*/$old /opt/$new*/*/$old /opt/$new*/$old-proxy /opt/$new*/*/$old-proxy \
        /opt/$new*/*/*/$old /opt/$new*/*/*/$old-proxy; do
        [ -L "$bin" ] || mv "$bin" "$(newname "$bin")"
    done
    for user in $old $old-work $old-build; do
        id "$user" > /dev/null 2>&1 || continue
        to=$(newname "$user")
        groupmod -n "$to" "$user" 2> /dev/null
        usermod -l "$to" -d "/opt/$to" "$user" && echo "  user $user -> $to"
    done
    # Drop-ins stay (instances of branches have their own), the units come from provisioning.
    for d in /etc/systemd/system/*$old*.d; do
        to=$(newname "$d")
        [ -e "$to" ] || mv "$d" "$to"
        [ -d "$to" ] && sed -i "s/$old/$new/g; s/${old^}/${new^}/g; s/${old^^}/${new^^}/g" "$to"/*.conf
    done
    for f in /etc/systemd/system/*.wants/*$old* /etc/systemd/system/*$old* /usr/local/bin/$old*; do
        foreign "$f" || rm -rf "$f"
    done
    # Key files of the users (the deploy key of the Bukkit layer), then the text that names the
    # old paths: environment files, SSH keys and configurations.
    for f in /opt/$new*/.ssh/*$old*; do
        [ -e "$(newname "$f")" ] || mv "$f" "$(newname "$f")"
    done
    for f in /etc/$new*/*.env /etc/$new*.role /root/.ssh/authorized_keys \
        /opt/$new*/.ssh/config /opt/$new*/.ssh/*.pub; do
        [ -f "$f" ] && sed -i "s/$old/$new/g; s/${old^^}/${new^^}/g" "$f"
    done
    systemctl daemon-reload
    systemctl reset-failed
    ;;
after)
    [ -d "$state" ] || exit 0
    systemctl daemon-reload
    while read -r target unit; do
        [ -n "$unit" ] || continue
        systemctl cat "$unit" > /dev/null 2>&1 || continue
        systemctl enable --quiet "$unit" 2> /dev/null || echo "  could not enable $unit ($target)" >&2
    done < "$state/enabled"
    systemctl daemon-reload
    while read -r unit; do
        [ -n "$unit" ] || continue
        systemctl is-active --quiet "$unit" || systemctl start "$unit" 2> /dev/null \
            || echo "  could not start $unit again" >&2
    done < "$state/active"
    for bin in /usr/local/bin/$new*; do
        link=/usr/local/bin/$(basename "${bin/$new/$old}")
        [ -e "$link" ] || ln -s "$bin" "$link"
    done
    mv "$state" "$state.done-$(date +%s)"
    echo "migration from $old finished"
    ;;
*)
    echo "usage: migrate-name.sh before|after" >&2
    exit 2
    ;;
esac
