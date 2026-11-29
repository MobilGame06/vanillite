#!/usr/bin/env bash
# Packs a release archive: the server binary, LICENSE, NOTICE, THIRD-PARTY-LICENSES (the file
# SOULSHALE_THIRD_PARTY_LICENSES names, which the build embedded too) and README.txt in a folder
# named like the archive. Windows gets a .zip, the others a .tar.gz. The bare server binary also goes
# into <out dir>, named like the archive (<stem>.exe on Windows, <stem> elsewhere); it carries the
# licence files itself (soulshale --license, written into the server folder on the first start).
#
#   scripts/release/package.sh <binary> <os> <arch> <out dir> [<extra binary>...]
#
# Extra binaries keep their file names (Linux x86_64: soulshale-x86-64-v3, which the server
# starts in its place on CPUs with AVX2; Linux: soulshale-gnu, which it starts when plugins/
# holds plugins).
# The archive is <out dir>/soulshale-<version>-mc<minecraft>-<os>-<arch>.<zip|tar.gz>.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
binary="$1" os="$2" arch="$3" out="$4"
shift 4

third_party="${SOULSHALE_THIRD_PARTY_LICENSES:?set SOULSHALE_THIRD_PARTY_LICENSES (scripts/release/third-party-licenses.py)}"
eval "$("$root/scripts/release/meta.sh")"
stem="${name}-${os}-${arch}"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/$stem" "$out"
out="$(cd "$out" && pwd)"

exe=soulshale
[[ "$os" == windows ]] && exe=soulshale.exe
cp "$binary" "$stage/$stem/$exe"
chmod 755 "$stage/$stem/$exe"
for extra in "$@"; do
    install -m 755 "$extra" "$stage/$stem/"
done
cp "$root/LICENSE" "$root/NOTICE" "$stage/$stem/"
cp "$third_party" "$stage/$stem/THIRD-PARTY-LICENSES"
start='./soulshale'
[[ "$os" == windows ]] && start='soulshale.exe'
sed -e "s/@VERSION@/$version/g" -e "s/@MC@/$mc/g" -e "s|@START@|$start|g" \
    "$root/scripts/release/README.txt" > "$stage/$stem/README.txt"
# Keep only the notes for this operating system.
for other in Windows macOS; do
    if [[ "$(echo "$other" | tr '[:upper:]' '[:lower:]')" != "$os" ]]; then
        sed -i.bak "/^$other:\$/,/^\$/d" "$stage/$stem/README.txt" && rm "$stage/$stem/README.txt.bak"
    fi
done
if [[ "$os" == windows ]]; then
    # Windows text files: CRLF line ends.
    for file in README.txt LICENSE NOTICE THIRD-PARTY-LICENSES; do
        sed -i.bak 's/$/\r/' "$stage/$stem/$file" && rm "$stage/$stem/$file.bak"
    done
    archive="$out/$stem.zip"
    rm -f "$archive"
    (cd "$stage" && 7z a -tzip -bso0 "$archive" "$stem")
else
    archive="$out/$stem.tar.gz"
    owner=()
    tar --version 2>/dev/null | grep -q GNU && owner=(--owner=0 --group=0 --numeric-owner)
    tar -C "$stage" ${owner[@]+"${owner[@]}"} -czf "$archive" "$stem"
fi
echo "$archive"
bare="$out/$stem"
[[ "$os" == windows ]] && bare="$out/$stem.exe"
install -m 755 "$binary" "$bare"
echo "$bare"
