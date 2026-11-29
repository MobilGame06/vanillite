#!/usr/bin/env bash
# Provisions the Soulshale test server (Ubuntu). Idempotent: safe to run again at any time.
# Run with `cargo xtask testserver provision` (pipes this script to `ssh <host> bash -s`).
#
# - Paper reference server on port 30000 (/opt/paper, paper.service, user minecraft).
# - Soulshale test servers on ports 30001-30999 (/opt/soulshale/<port>, soulshale@<port>.service,
#   user soulshale), deployed with `cargo xtask deploy` through /usr/local/bin/soulshale-deploy.
# - Benchmark instances (`cargo xtask loadtest` and `cargo xtask bench`), running only during a
#   run, all offline mode with the settings of `soulshale-bench props`: Soulshale on 30901 and,
#   taking turns on 30900, Paper (/opt/paper-loadtest), Vanilla (/opt/vanilla-loadtest),
#   Pumpkin (/opt/pumpkin-loadtest) and the proxies Velocity (/opt/velocity-loadtest) and
#   soulshale-proxy (/opt/soulshale/bench/proxy) in front of 30901. Controlled with
#   /usr/local/bin/soulshale-bench; every run pins them to a fixed hardware profile
#   (`soulshale-bench limit`: 4c8g or 1c1g) so results stay comparable when this machine changes.
# - Docker engine for `cargo xtask docker` (image builds over SSH).
# - soulshale-proxy on 30010 (/opt/soulshale-proxy, soulshale-proxy.service, deployed with
#   `ssh <host> soulshale-proxy-deploy < target/release-fast/soulshale-proxy`) in front of
#   Soulshale 30001, 30002 and 30040 (`/server plugins`) and a Paper with modern forwarding on
#   30011 (/opt/paper-proxy). Console: `soulshale-console proxy <command>`; a changed proxy.toml
#   is applied with `proxy reload`, never by a restart while players are online.
# - Bedrock players on UDP 30019: the Bedrock frontend of Soulshale 30001 (`[bedrock]` set by the
#   drop-in soulshale@30001.service.d/bedrock.conf), and on UDP 30020 the Bedrock frontend of
#   the proxy (`[bedrock]` in /opt/soulshale-proxy/proxy.toml).
# - soulshale-autodeploy (timer, every 30 minutes): builds the newest green dev commit in
#   /opt/soulshale-build and deploys it to 30001, 30002, 30030, 30040, 30100 and the proxy on
#   30010, with a chat announcement and rollback; log in /var/log/soulshale-autodeploy.log.
#   Skips a round while a benchmark holds the lock of `soulshale-bench lock`. Manual deploys of a
#   branch go to 30003-30099.
# - Soulshale 30030: chunk generation test server (own world, flight allowed, all server-side
#   movement checks off so fast flying is never teleported back; drop-in chunk-test.conf).
# - Soulshale 30040: plugin test server (#192; own world, profile paper, drop-in plugins.conf) with
#   the native example plugins and the Bukkit/Paper layer of the private repository
#   soulshale-bukkit (JVM, HelloBukkit, VBench), both rebuilt by soulshale-autodeploy. Plugins are
#   added and removed with `soulshale-plugin 30040 add|remove|list`. No other instance has the layer.
# - Soulshale 30100: public test server for friends (#375; own world, survival, difficulty normal,
#   no whitelist, profile vanilla, session recording; drop-in public.conf with tighter memory and
#   CPU limits, no forced creative mode; daily world reset at 05:00 Europe/Berlin).
# - Soulshale 30101: replay viewer (#386; whitelisted test accounts only, OP 4): loads the recorded
#   sessions of 30100 and 30001 from the library /var/lib/soulshale-replays (soulshale-replays-sync,
#   every 15 min) into a world of its own and plays them (`/soulshale replay`).
# - Join info on 30001, 30002, 30030, 30040, 30100 and 30101 (soulshale-join-notice@<port>): links,
#   version and dev commit, profile, hardware share, distances, daily reset, recording notice and
#   how to report bugs, in chat for every player who joins.
# - Tab-list footer on the same instances (soulshale-footer@<port>.timer, every minute): RAM, CPU
#   over the last minute and the running session recording.
# - Session recording on Soulshale 30001 and 30100 (drop-ins session-recording.conf and
#   public.conf, #152): every player session goes to /opt/soulshale/<port>/recordings/<start>/ for
#   `cargo xtask parity replay <port>:latest`; soulshale-disk-guard keeps them 7 days (near-empty
#   ones 1 day), at most 40 per server, fewer when the disk fills up, and never a marked one.
#   soulshale-test2 replays them at night (/srv/soulshale-recordings).
# - soulshale-disk-guard (timer, #384, all roles): retention and threshold cleanup of disposable
#   data (scripts/testserver/disk-guard.sh), journald capped at 500 MB.
# - soulshale-incidents (service): saves every crash and suspicious disconnect of the Soulshale
#   instances and the proxy as a bundle in /var/lib/soulshale-incidents (`soulshale-incidents
#   list|show`, `cargo xtask testserver incidents`).
# Only ports 30000-30999 are reachable by players.
#
# Role bench (SOULSHALE_TESTSERVER_ROLE=bench, `cargo xtask testserver --host soulshale-bench
# provision`, #186): the dedicated benchmark server with a public address. Only the parts the
# benchmarks need (packages, users, RCON helper, Soulshale units and deploy, the benchmark
# instances, the monitor and the forwarding secret), plus hardening: a firewall that allows only
# SSH and TCP/UDP 30000-30999, SSH with keys only, unattended security upgrades, no other
# services. Nothing runs there outside a benchmark. soulshale-bench-auto (timer, #232) runs the
# benchmark series of the newest green dev by itself at night (22:00-06:59 Europe/Berlin, #312)
# whenever the bench is free (see below).
# The same role also provisions the benchmark mini-PC soulshale-minipc (#437, an LXC container
# without a public address, reached by a reverse SSH tunnel): in a container the firewall is
# left to the host. SOULSHALE_BENCH_AUTO=off (set by xtask per host) installs soulshale-bench-auto
# but keeps its timer off: the nightly series runs on one benchmark machine only.
set -euo pipefail
role=${SOULSHALE_TESTSERVER_ROLE:-test}
case $role in
    test | bench) ;;
    *) echo "unknown role $role (test, bench)" >&2; exit 2 ;;
esac

PAPER_VERSION=26.3
PAPER_BUILD=262
PAPER_SHA256=b2d24a0abe99f481b35504b119e35ac721013f59d9c670aa9a4d05814a81617b
PAPER_URL="https://fill-data.papermc.io/v1/objects/${PAPER_SHA256}/paper-${PAPER_VERSION}-${PAPER_BUILD}.jar"

# Writes stdin to $1 only when the content changed; prints the path when it did.
write_if_changed() {
    local target=$1 tmp
    tmp=$(mktemp)
    cat > "$tmp"
    if [ -f "$target" ] && cmp -s "$tmp" "$target"; then
        rm -f "$tmp"
    else
        install -m "${2:-644}" "$tmp" "$target"
        rm -f "$tmp"
        echo "updated $target"
    fi
}

echo "== packages"
export DEBIAN_FRONTEND=noninteractive
# A fresh cloud machine upgrades its packages on first boot: wait until that holds no apt lock.
if [ "$role" = bench ] && command -v cloud-init > /dev/null; then
    cloud-init status --wait > /dev/null || true
fi
missing=()
for pkg in openjdk-25-jre-headless openjdk-25-jdk-headless curl rsync jq python3 git build-essential zstd; do
    dpkg -s "$pkg" > /dev/null 2>&1 || missing+=("$pkg")
done
if [ ${#missing[@]} -gt 0 ]; then
    apt-get update -q
    apt-get install -y -q "${missing[@]}"
fi

if [ "$role" = bench ]; then
    echo "== hardening (public address: firewall, SSH keys only, security upgrades)"
    missing=()
    for pkg in ufw unattended-upgrades; do
        dpkg -s "$pkg" > /dev/null 2>&1 || missing+=("$pkg")
    done
    if [ ${#missing[@]} -gt 0 ]; then
        apt-get update -q
        apt-get install -y -q "${missing[@]}"
    fi
    # The first value sshd reads wins: this file sorts before the cloud image's settings.
    write_if_changed /etc/ssh/sshd_config.d/00-soulshale-hardening.conf <<'EOF'
# Installed by scripts/testserver/provision.sh (role bench): keys only.
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin prohibit-password
PermitEmptyPasswords no
X11Forwarding no
EOF
    sshd -t
    systemctl reload ssh
fi
# A container (the mini-PC) has no address of its own on the internet: its host owns the firewall.
if [ "$role" = bench ] && ! systemd-detect-virt -c -q; then
    ufw default deny incoming > /dev/null
    ufw default allow outgoing > /dev/null
    ufw allow 22/tcp > /dev/null
    ufw allow 30000:30999/tcp > /dev/null
    ufw allow 30000:30999/udp > /dev/null
    ufw --force enable > /dev/null
fi
if [ "$role" = bench ]; then
    write_if_changed /etc/apt/apt.conf.d/20auto-upgrades <<'EOF'
APT::Periodic::Update-Package-Lists "1";
APT::Periodic::Unattended-Upgrade "1";
APT::Periodic::AutocleanInterval "7";
EOF
    # Package updates at a fixed time of day, never during the nightly benchmark (02:00 UTC).
    for timer in apt-daily apt-daily-upgrade; do
        install -d "/etc/systemd/system/$timer.timer.d"
        write_if_changed "/etc/systemd/system/$timer.timer.d/soulshale.conf" <<EOF
[Timer]
OnCalendar=
OnCalendar=*-*-* $([ "$timer" = apt-daily ] && echo 10:00 || echo 10:30)
RandomizedDelaySec=0
EOF
    done
    # No services besides SSH and the benchmark instances; nothing that wakes up during a run.
    for unit in snapd.service snapd.socket snapd.seeded.service ModemManager.service \
        fwupd.service fwupd-refresh.timer udisks2.service multipathd.service multipathd.socket \
        motd-news.timer; do
        if systemctl list-unit-files "$unit" > /dev/null 2>&1; then
            systemctl disable --now --quiet "$unit" 2> /dev/null || true
            systemctl mask --quiet "$unit" 2> /dev/null || true
        fi
    done
    systemctl daemon-reload
fi

# Docker engine with buildx: `cargo xtask docker` builds the image here over SSH.
if [ "$role" = test ]; then
echo "== docker"
if ! command -v docker > /dev/null; then
    . /etc/os-release
    install -m 0755 -d /etc/apt/keyrings
    curl -fsSL "https://download.docker.com/linux/${ID}/gpg" | gpg --dearmor --yes -o /etc/apt/keyrings/docker.gpg
    echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.gpg] https://download.docker.com/linux/${ID} ${VERSION_CODENAME} stable" \
        > /etc/apt/sources.list.d/docker.list
    apt-get update -q
    apt-get install -y -q docker-ce docker-ce-cli containerd.io docker-buildx-plugin
fi
systemctl enable --now docker > /dev/null
fi

echo "== users"
id minecraft > /dev/null 2>&1 || useradd --system --home-dir /opt/paper --create-home --shell /usr/sbin/nologin minecraft
id soulshale > /dev/null 2>&1 || useradd --system --home-dir /opt/soulshale --create-home --shell /usr/sbin/nologin soulshale
install -d -o soulshale -g soulshale /opt/soulshale

# Players who are whitelisted and OP level 4 on every test server. Paper's whitelist.json and
# ops.json are the source; soulshale-deploy copies both into every Soulshale instance.
# "creative": always in creative mode on every test server (see testserver-creative below).
players='[
  {"uuid": "d97211d5-1155-4faa-95db-7ddec775418c", "name": "de_hannes"},
  {"uuid": "997ddb16-a31a-43b1-8f10-dac13d1f6af6", "name": "Looxtastisch", "creative": true},
  {"uuid": "759689da-4bf5-4370-8f27-08382b24bb63", "name": "Tiegertropfen119", "creative": true},
  {"uuid": "57c2aa2f-d04a-4e8f-9e49-9e85adb3cef3", "name": "MobilGame06"},
  {"uuid": "00000000-0000-0000-0009-01f0d0488531", "name": ".Hannes7589"}
]'
install -d /etc/soulshale-test
echo "$players" | jq '[.[] | select(.creative) | {uuid, name}]' \
    | write_if_changed /etc/soulshale-test/creative-players.json

echo "== rcon (paper-rcon [--port <port>] <command>, password in /root/.paper-rcon)"
if [ ! -s /root/.paper-rcon ]; then
    (umask 077 && head -c 24 /dev/urandom | base64 | tr -d '/+=' > /root/.paper-rcon)
fi
rcon_password=$(cat /root/.paper-rcon)
write_if_changed /usr/local/bin/paper-rcon 755 <<'EOF'
#!/usr/bin/env python3
"""Sends one console command to a local Paper server via RCON.

Usage: paper-rcon [--port <port>] <command...>  (25575: reference server, 25576: load test)
Installed by scripts/testserver/provision.sh."""
import socket, struct, sys
args = sys.argv[1:]
port = 25575
if args[:1] == ["--port"]:
    port, args = int(args[1]), args[2:]
pw = open("/root/.paper-rcon").read().strip()
def pkt(i, t, body):
    b = body.encode() + b"\x00\x00"
    return struct.pack("<iii", len(b) + 8, i, t) + b
def recv(s):
    n = struct.unpack("<i", s.recv(4))[0]
    data = b""
    while len(data) < n:
        data += s.recv(n - len(data))
    i, t = struct.unpack("<ii", data[:8])
    return i, data[8:-2].decode(errors="replace")
s = socket.create_connection(("127.0.0.1", port), timeout=5)
s.sendall(pkt(1, 3, pw))
if recv(s)[0] == -1:
    sys.exit("RCON auth failed")
s.sendall(pkt(2, 2, " ".join(args)))
print(recv(s)[1])
EOF

echo "== paper (reference server, port 30000)"
install -d -o minecraft -g minecraft /opt/paper
jar="/opt/paper/paper-${PAPER_VERSION}-${PAPER_BUILD}.jar"
if [ ! -f "$jar" ]; then
    curl -fsSL -o "$jar.part" "$PAPER_URL"
    echo "${PAPER_SHA256}  $jar.part" | sha256sum -c -
    mv "$jar.part" "$jar"
    chown minecraft:minecraft "$jar"
fi
ln -sfn "$(basename "$jar")" /opt/paper/paper.jar
chown -h minecraft:minecraft /opt/paper/paper.jar
if [ ! -f /opt/paper/server.properties ]; then
    # Fresh install: the owner accepted the Minecraft EULA for this test machine.
    echo "eula=true" > /opt/paper/eula.txt
    printf 'server-port=30000\nonline-mode=true\nwhite-list=true\n' > /opt/paper/server.properties
    printf 'enable-rcon=true\nrcon.port=25575\nrcon.password=%s\n' "$rcon_password" \
        >> /opt/paper/server.properties
    echo "$players" | jq '[.[] | {uuid, name}]' > /opt/paper/whitelist.json
    echo "$players" | jq '[.[] | {uuid, name, level: 4, bypassesPlayerLimit: false}]' \
        > /opt/paper/ops.json
    chown minecraft:minecraft /opt/paper/eula.txt /opt/paper/server.properties /opt/paper/*.json
fi
write_if_changed /etc/systemd/system/paper.service <<'EOF'
[Unit]
Description=Paper Minecraft server (test)
After=network-online.target
[Service]
User=minecraft
WorkingDirectory=/opt/paper
ExecStart=/usr/bin/java -Xms1G -Xmx4G -jar paper.jar --nogui
Restart=always
RestartSec=5
[Install]
WantedBy=multi-user.target
EOF

echo "== soulshale (test servers, ports 30001-30999)"
write_if_changed /etc/systemd/system/soulshale@.service <<'EOF'
[Unit]
Description=Soulshale test server on port %i
After=network-online.target soulshale-console@%i.socket
Wants=network-online.target
Requires=soulshale-console@%i.socket

[Service]
User=soulshale
Group=soulshale
WorkingDirectory=/opt/soulshale/%i
ExecStartPre=-/usr/local/bin/testserver-creative soulshale /opt/soulshale/%i
ExecStart=/opt/soulshale/%i/soulshale
# The rule profile is explicit, not the binary's default (paper, #319); an instance's drop-in
# overrides it (30040: paper; the bench start: its profile argument).
Environment=SOULSHALE_PROFILE=vanilla
# Console commands: `soulshale-console <port> <command>` writes into this FIFO.
Sockets=soulshale-console@%i.socket
StandardInput=socket
StandardOutput=journal
StandardError=journal
Environment=RUST_BACKTRACE=1
Restart=always
RestartSec=5
KillSignal=SIGTERM
TimeoutStopSec=60
LimitNOFILE=65536
MemoryMax=3G
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/opt/soulshale/%i

[Install]
WantedBy=multi-user.target
EOF

# The console of an instance (its stdin) is a FIFO that systemd keeps open, so it never ends.
write_if_changed /etc/systemd/system/soulshale-console@.socket <<'EOF'
[Unit]
Description=Console FIFO of Soulshale instance %i
[Socket]
ListenFIFO=/run/soulshale-console/%i
SocketMode=0600
RemoveOnStop=true
Service=soulshale@%i.service
EOF
write_if_changed /usr/local/bin/soulshale-console 755 <<'EOF'
#!/usr/bin/env bash
# Usage: soulshale-console <port> <command...>
# Runs a console command on a running Soulshale instance (e.g. `soulshale-console 30001 say hi`);
# `proxy` as port: on soulshale-proxy (e.g. `soulshale-console proxy proxy reload`).
# Installed by scripts/testserver/provision.sh.
set -euo pipefail
port=${1:?usage: soulshale-console <port> <command...>}
shift
fifo=/run/soulshale-console/$port
unit=soulshale@$port
[ "$port" = proxy ] && unit=soulshale-proxy
# No FIFO: an instance started before it existed. Never create a plain file in its place: the
# socket could then not start, nor the instance with it.
if ! systemctl is-active --quiet "$unit" || [ ! -p "$fifo" ]; then
    echo "$unit is not running with a console" >&2
    exit 1
fi
printf '%s\n' "$*" > "$fifo"
EOF

echo "== creative players (/etc/soulshale-test/creative-players.json)"
write_if_changed /usr/local/bin/testserver-creative 755 <<'EOF'
#!/usr/bin/env python3
"""Keeps the players in /etc/soulshale-test/creative-players.json in creative mode.

Usage: testserver-creative paper [<rcon port>] (Paper timer: gamemode creative for online ones)
       testserver-creative soulshale <dir>    (Soulshale: player data, before the instance starts
                                              and whenever the server writes player data)
Installed by scripts/testserver/provision.sh."""
import gzip, json, os, re, struct, subprocess, sys

players = json.load(open("/etc/soulshale-test/creative-players.json"))

def paper(port):
    rcon = ["paper-rcon"] + (["--port", port] if port else [])
    online = subprocess.run(rcon + ["list"], capture_output=True, text=True).stdout
    names = {n.strip() for n in online.partition(":")[2].split(",") if n.strip()}
    for p in players:
        if p["name"] in names:
            subprocess.run(rcon + ["gamemode", "creative", p["name"]], capture_output=True)

# Minimal NBT reader and writer: tags as (type, value).
def read_tag(b, i, t):
    fixed = {1: ">b", 2: ">h", 3: ">i", 4: ">q", 5: ">f", 6: ">d"}
    if t in fixed:
        n = struct.calcsize(fixed[t])
        return struct.unpack_from(fixed[t], b, i)[0], i + n
    if t in (7, 11, 12):
        n = struct.unpack_from(">i", b, i)[0]
        f = {7: "b", 11: "i", 12: "q"}[t]
        size = struct.calcsize(f)
        return list(struct.unpack_from(">%d%s" % (n, f), b, i + 4)), i + 4 + n * size
    if t == 8:
        n = struct.unpack_from(">H", b, i)[0]
        return b[i + 2:i + 2 + n], i + 2 + n
    if t == 9:
        et, n = struct.unpack_from(">bi", b, i)
        i += 5
        items = []
        for _ in range(n):
            v, i = read_tag(b, i, et)
            items.append(v)
        return (et, items), i
    if t == 10:
        c = {}
        while b[i] != 0:
            ct = b[i]
            n = struct.unpack_from(">H", b, i + 1)[0]
            name = b[i + 3:i + 3 + n]
            v, i = read_tag(b, i + 3 + n, ct)
            c[name] = (ct, v)
        return c, i + 1
    raise ValueError("bad tag type %d" % t)

def write_tag(t, v):
    fixed = {1: ">b", 2: ">h", 3: ">i", 4: ">q", 5: ">f", 6: ">d"}
    if t in fixed:
        return struct.pack(fixed[t], v)
    if t in (7, 11, 12):
        return struct.pack(">i%d%s" % (len(v), {7: "b", 11: "i", 12: "q"}[t]), len(v), *v)
    if t == 8:
        return struct.pack(">H", len(v)) + v
    if t == 9:
        et, items = v
        return struct.pack(">bi", et, len(items)) + b"".join(write_tag(et, x) for x in items)
    if t == 10:
        out = b""
        for name, (ct, cv) in v.items():
            out += struct.pack(">bH", ct, len(name)) + name + write_tag(ct, cv)
        return out + b"\x00"
    raise ValueError("bad tag type %d" % t)

def read_file(path):
    b = gzip.decompress(open(path, "rb").read())
    n = struct.unpack_from(">H", b, 1)[0]
    return read_tag(b, 3 + n, 10)[0]

def write_file(path, root):
    tmp = path + ".creative-tmp"
    with open(tmp, "wb") as f:
        f.write(gzip.compress(b"\x0a\x00\x00" + write_tag(10, root)))
    os.replace(tmp, path)

def soulshale(dir):
    props = open(os.path.join(dir, "server.properties")).read() if os.path.exists(
        os.path.join(dir, "server.properties")) else ""
    m = re.search(r"^level-name=(.*)$", props, re.M)
    world = os.path.join(dir, m.group(1).strip() if m else "world")
    if not os.path.exists(os.path.join(world, "level.dat")):
        return
    data = os.path.join(world, "players", "data")
    os.makedirs(data, exist_ok=True)
    for p in players:
        path = os.path.join(data, p["uuid"] + ".dat")
        if os.path.exists(path):
            root = read_file(path)
            if root.get(b"playerGameType") == (3, 1):
                continue
        else:
            # Never joined: a new player at the world spawn, like the server would place it.
            spawn = read_file(os.path.join(world, "level.dat"))[b"Data"][1].get(b"spawn", (10, {}))[1]
            x, y, z = spawn.get(b"pos", (11, [0, 64, 0]))[1]
            yaw = spawn.get(b"yaw", (5, 0.0))[1]
            root = {
                b"Pos": (9, (6, [x + 0.5, float(y), z + 0.5])),
                b"Rotation": (9, (5, [yaw, 0.0])),
                b"Dimension": (8, b"minecraft:overworld"),
            }
        root[b"playerGameType"] = (3, 1)
        write_file(path, root)
        print("creative:", p["name"], path)

if sys.argv[1:2] == ["paper"] and len(sys.argv) <= 3:
    paper(sys.argv[2] if len(sys.argv) == 3 else None)
elif sys.argv[1:2] == ["soulshale"] and len(sys.argv) == 3:
    soulshale(sys.argv[2])
else:
    sys.exit(__doc__)
EOF
write_if_changed /etc/systemd/system/paper-creative.service <<'EOF'
[Unit]
Description=Keep the creative test players in creative mode on Paper (testserver-creative)
[Service]
Type=oneshot
ExecStart=/usr/local/bin/testserver-creative paper
ExecStart=-/usr/local/bin/testserver-creative paper 25577
EOF
write_if_changed /etc/systemd/system/paper-creative.timer <<'EOF'
[Unit]
Description=Run paper-creative.service every 15 seconds
[Timer]
OnBootSec=30
OnUnitActiveSec=15
AccuracySec=1
[Install]
WantedBy=timers.target
EOF
# Soulshale overwrites a player's data when they leave: put creative back right after each write.
write_if_changed /etc/systemd/system/soulshale-creative@.path <<'EOF'
[Unit]
Description=Watch the player data of Soulshale instance %i for creative test players
[Path]
PathChanged=/opt/soulshale/%i/world/players/data
[Install]
WantedBy=multi-user.target
EOF
write_if_changed /etc/systemd/system/soulshale-creative@.service <<'EOF'
[Unit]
Description=Keep the creative test players in creative mode on Soulshale instance %i
[Service]
Type=oneshot
User=soulshale
Group=soulshale
ExecStart=/usr/local/bin/testserver-creative soulshale /opt/soulshale/%i
EOF

write_if_changed /usr/local/bin/soulshale-deploy 755 <<'EOF'
#!/usr/bin/env bash
# Usage: soulshale-deploy <port> < soulshale-binary
# Installs the binary from stdin as /opt/soulshale/<port>/soulshale, writes the Vanilla keys
# this test setup needs into server.properties, copies Paper's whitelist and ops and (re)starts
# soulshale@<port>.service. Port 30901 is the load test instance: offline mode without
# whitelist, started but not enabled (`cargo xtask loadtest` stops it after the run).
# 30001, 30002, 30030, 30040 and 30100 belong to soulshale-autodeploy (newest green dev), which
# sets SOULSHALE_DEPLOY_AUTO=1 and the MOTD in SOULSHALE_DEPLOY_MOTD. 30100 is public: no
# whitelist and no forced creative mode.
# Installed by scripts/testserver/provision.sh.
set -euo pipefail
port=${1:?usage: soulshale-deploy <port> < binary}
if ! [[ "$port" =~ ^[0-9]+$ ]] || [ "$port" -lt 30001 ] || [ "$port" -gt 30999 ]; then
    echo "port must be 30001-30999 (30000 is Paper)" >&2
    exit 2
fi
if [[ " 30001 30002 30030 30040 30100 30101 " == *" $port "* ]] && [ "${SOULSHALE_DEPLOY_AUTO:-}" != 1 ]; then
    echo "30001, 30002, 30030, 30040, 30100 and 30101 run the newest green dev (soulshale-autodeploy): land on dev instead," >&2
    echo "or test a branch on a port in 30003-30099 and stop it afterwards" >&2
    exit 2
fi
dir=/opt/soulshale/$port
install -d -o soulshale -g soulshale "$dir"
tmp=$(mktemp -p "$dir" .soulshale.XXXXXX)
cat > "$tmp"
[ -s "$tmp" ] || { rm -f "$tmp"; echo "no binary on stdin" >&2; exit 2; }
chmod 755 "$tmp"
chown soulshale:soulshale "$tmp"
systemctl stop "soulshale@$port" 2> /dev/null || true
mv -f "$tmp" "$dir/soulshale"

props=$dir/server.properties
touch "$props"
set_prop() {
    if grep -q "^$1=" "$props"; then
        sed -i "s|^$1=.*|$1=$2|" "$props"
    else
        echo "$1=$2" >> "$props"
    fi
}
set_prop server-port "$port"
if [ "$port" = 30901 ]; then
    # The shared benchmark settings (seed, offline mode, distances), like the references.
    soulshale-bench props soulshale
    rm -f "$dir/tick.log"
elif [ "$port" = 30100 ]; then
    # The public test server: everyone may join.
    set_prop online-mode true
    set_prop white-list false
    set_prop enforce-whitelist false
else
    set_prop online-mode true
    set_prop white-list true
fi
if [ -n "${SOULSHALE_DEPLOY_MOTD:-}" ]; then
    set_prop motd "$SOULSHALE_DEPLOY_MOTD"
fi
# The Minecraft EULA is accepted for this test server.
echo "eula=true" > "$dir/eula.txt"
for f in whitelist.json ops.json; do
    if [ -f "/opt/paper/$f" ]; then
        cp "/opt/paper/$f" "$dir/$f"
    fi
done
chown soulshale:soulshale "$props" "$dir/eula.txt" "$dir"/*.json 2> /dev/null || true

if [ "$port" = 30901 ]; then
    systemctl restart "soulshale@$port"
    exit 0
fi
if [ "$port" = 30100 ] || [ "$port" = 30101 ]; then
    systemctl enable --quiet "soulshale@$port"
else
    systemctl enable --quiet "soulshale@$port" "soulshale-creative@$port.path"
    systemctl start "soulshale-creative@$port.path"
fi
systemctl restart "soulshale@$port"
sleep 1
systemctl --no-pager --lines=10 status "soulshale@$port" || true
EOF

echo "== benchmark instances (xtask loadtest and bench; running only during a run)"
# Soulshale on 30901; the references take turns on 30900: Paper (paper-loadtest), Vanilla
# (vanilla-loadtest), Pumpkin (pumpkin-loadtest), and as proxies in front of 30901 Velocity
# (velocity-loadtest) and soulshale-proxy (soulshale-proxy-loadtest). All share the settings of
# `soulshale-bench props` (same seed, world type, difficulty and distances).
VANILLA_VERSION=26.3
VANILLA_SHA1=33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c
# Release tag and its commit; `cargo xtask bench` reads both into the published results.
PUMPKIN_TAG="0.2.2+26.3-26.60"
PUMPKIN_COMMIT=eda69440e6369c5f8a05c3f69fc809c40dab93a6
PUMPKIN_SHA256=3755df414cdece664223388a93421c5c674682f5b9264387416b8a9074cd8d59
VELOCITY_JAR=velocity-4.3.1-45.jar
VELOCITY_SHA256=0844bcabdcdb4f5b875906fd4c3365bc1bb76918e42bc595ed88ad195258dd75
CHUNKY_JAR=Chunky-Paper-1.5.66.jar
CHUNKY_URL=https://cdn.modrinth.com/data/fALzjamp/versions/RBuKjN4k/Chunky-Paper-1.5.66.jar
CHUNKY_SHA512=c67b14569b8624d8d4ca550f0a064703e144d388073b4c34a913c3bd34ea39351bef504542101d7f85b499b4de95c24d027a62ee64aad3f9a7051ae4bec80c52

# Downloads $2 to $1 unless present and checks it with `<tool>sum -c` ($3: tool, $4: hash).
fetch() {
    local target=$1 url=$2 tool=$3 hash=$4
    [ -f "$target" ] && return 0
    curl -fsSL -o "$target.part" "$url"
    echo "$hash  $target.part" | "${tool}sum" -c -
    mv "$target.part" "$target"
}

install -d /etc/systemd/system/soulshale@30901.service.d
write_if_changed /etc/systemd/system/soulshale@30901.service.d/loadtest.conf <<'EOF'
[Service]
# Tick durations for `cargo xtask loadtest`; the same memory limit as the Paper instance's heap.
Environment=SOULSHALE_TICK_LOG=tick.log
# Accepts the benchmark proxies (modern forwarding) and still direct connections.
EnvironmentFile=/etc/soulshale-test/proxy-backend.env
MemoryMax=6G
Restart=no
EOF
install -d -o soulshale -g soulshale /opt/soulshale/bench /opt/soulshale/bench/bin /opt/soulshale/bench/results

install -d -o minecraft -g minecraft /opt/paper-loadtest /opt/paper-loadtest/plugins
ln -sfn "$jar" /opt/paper-loadtest/paper.jar
# All bots connect from one address: no per-address connection throttle.
if [ -f /opt/paper-loadtest/bukkit.yml ]; then
    sed -i 's/^\(\s*connection-throttle:\).*/\1 -1/' /opt/paper-loadtest/bukkit.yml
else
    printf 'settings:\n  connection-throttle: -1\n' > /opt/paper-loadtest/bukkit.yml
fi
# The load test world was flat before the suite (#71): start over with the shared seed.
if grep -q '^level-type=minecraft\\\?:flat' /opt/paper-loadtest/server.properties 2> /dev/null; then
    rm -rf /opt/paper-loadtest/world*
fi
fetch "/opt/soulshale/bench/$CHUNKY_JAR" "$CHUNKY_URL" sha512 "$CHUNKY_SHA512"
write_if_changed /etc/systemd/system/paper-loadtest.service <<'EOF'
[Unit]
Description=Paper benchmark reference (offline mode, port 30900, only during xtask loadtest/bench)
After=network-online.target
[Service]
User=minecraft
WorkingDirectory=/opt/paper-loadtest
ExecStart=/usr/bin/java -Xms1G -Xmx6G -jar paper.jar --nogui
LimitNOFILE=65536
SuccessExitStatus=143
EOF

install -d -o minecraft -g minecraft /opt/vanilla-loadtest
fetch "/opt/vanilla-loadtest/server-$VANILLA_VERSION.jar" \
    "https://piston-data.mojang.com/v1/objects/$VANILLA_SHA1/server.jar" sha1 "$VANILLA_SHA1"
ln -sfn "server-$VANILLA_VERSION.jar" /opt/vanilla-loadtest/server.jar
write_if_changed /etc/systemd/system/vanilla-loadtest.service <<'EOF'
[Unit]
Description=Vanilla benchmark reference (offline mode, port 30900, only during xtask bench)
After=network-online.target
[Service]
User=minecraft
WorkingDirectory=/opt/vanilla-loadtest
ExecStart=/usr/bin/java -Xms1G -Xmx6G -jar server.jar --nogui
LimitNOFILE=65536
SuccessExitStatus=143
EOF

install -d -o minecraft -g minecraft /opt/pumpkin-loadtest
fetch "/opt/pumpkin-loadtest/pumpkin-$PUMPKIN_TAG" \
    "https://github.com/Pumpkin-MC/Pumpkin/releases/download/${PUMPKIN_TAG/+/%2B}/pumpkin-X64-Linux" \
    sha256 "$PUMPKIN_SHA256"
chmod 755 "/opt/pumpkin-loadtest/pumpkin-$PUMPKIN_TAG"
ln -sfn "pumpkin-$PUMPKIN_TAG" /opt/pumpkin-loadtest/pumpkin
# Pumpkin's defaults with the benchmark settings (seed, port, offline, distances, peaceful), no
# Bedrock listener, no telemetry and no update check.
write_if_changed /opt/pumpkin-loadtest/pumpkin.toml <<'EOF'
seed = "-578941029922802438"
default_difficulty = "Peaceful"
op_permission_level = 4
allow_nether = true
allow_end = true
hardcore = false
tps = 20.0
default_gamemode = "Survival"
force_gamemode = false
scrub_ips = true
use_favicon = true
default_level_name = "world"
allow_chat_reports = false
white_list = false
enforce_whitelist = false
accepts_transfers = true
spawn_protection = 0

[logging]
enabled = true
level = "info"
threads = false
thread_ids = false
target = false
color = false
timestamp = true
timestamp_format = "[hour]:[minute]:[second]"
file = "latest.log"

[world]
lighting = "default"
autosave_ticks = 6000

[networking.java]
enabled = true
address = "0.0.0.0:30900"
encryption = false
online_mode = false
max_players = 10000
view_distance = 10
simulation_distance = 10
keep_alive_time = 15
motd = "Pumpkin benchmark reference"

[networking.java.compression]
enabled = true
threshold = 256
level = 4

[networking.bedrock]
enabled = false

[networking.lan_broadcast]
enabled = false

[commands]
use_console = true
use_tty = false
log_console = true
broadcast_console_to_ops = true
default_op_level = 0

[update_checker]
enabled = false

[telemetry]
enabled = false
EOF
chown -R minecraft:minecraft /opt/pumpkin-loadtest
write_if_changed /etc/systemd/system/pumpkin-loadtest-console.socket <<'EOF'
[Unit]
Description=Console FIFO of the Pumpkin benchmark reference
[Socket]
ListenFIFO=/run/soulshale-console/pumpkin
SocketUser=minecraft
SocketMode=0600
RemoveOnStop=true
Service=pumpkin-loadtest.service
EOF
write_if_changed /etc/systemd/system/pumpkin-loadtest.service <<'EOF'
[Unit]
Description=Pumpkin benchmark reference (offline mode, port 30900, only during xtask bench)
After=network-online.target pumpkin-loadtest-console.socket
Requires=pumpkin-loadtest-console.socket
[Service]
User=minecraft
WorkingDirectory=/opt/pumpkin-loadtest
ExecStart=/opt/pumpkin-loadtest/pumpkin
Sockets=pumpkin-loadtest-console.socket
StandardInput=socket
StandardOutput=journal
StandardError=journal
LimitNOFILE=65536
MemoryMax=6G
EOF

install -d -o minecraft -g minecraft /opt/velocity-loadtest /opt/velocity-loadtest/plugins/bStats
fetch "/opt/velocity-loadtest/$VELOCITY_JAR" \
    "https://fill-data.papermc.io/v1/objects/$VELOCITY_SHA256/$VELOCITY_JAR" sha256 "$VELOCITY_SHA256"
ln -sfn "$VELOCITY_JAR" /opt/velocity-loadtest/velocity.jar
install -d /etc/soulshale-test
if [ ! -s /etc/soulshale-test/forwarding.secret ]; then
    (umask 077 && head -c 24 /dev/urandom | base64 | tr -d '/+=' > /etc/soulshale-test/forwarding.secret)
fi
install -m 600 /etc/soulshale-test/forwarding.secret /opt/velocity-loadtest/forwarding.secret
printf 'enabled=false\n' > /opt/velocity-loadtest/plugins/bStats/config.txt
write_if_changed /opt/velocity-loadtest/velocity.toml <<'EOF'
# Velocity in front of the Soulshale benchmark instance 30901 (xtask bench proxy).
# Installed by scripts/testserver/provision.sh.
config-version = "2.9"
bind = "0.0.0.0:30900"
motd = "Velocity benchmark reference"
show-max-players = 10000
online-mode = false
force-key-authentication = false
prevent-client-proxy-connections = false
player-info-forwarding-mode = "MODERN"
forwarding-secret-file = "forwarding.secret"
announce-forge = false
kick-existing-players = false
sample-players-in-ping = false
enable-player-address-logging = false

[servers]
soulshale = "127.0.0.1:30901"
try = ["soulshale"]

[forced-hosts]

[advanced]
compression-threshold = 256
compression-level = -1
# All bots connect from one address.
login-ratelimit = 0
connection-timeout = 5000
read-timeout = 30000
haproxy-protocol = false
tcp-fast-open = false
bungee-plugin-message-channel = true
show-ping-requests = false
failover-on-unexpected-server-disconnect = true
announce-proxy-commands = true
log-command-executions = false
log-player-connections = false
accepts-transfers = false

[query]
enabled = false
port = 30900
map = "Velocity"
show-plugins = false
EOF
chown -R minecraft:minecraft /opt/velocity-loadtest
write_if_changed /etc/systemd/system/velocity-loadtest.service <<'EOF'
[Unit]
Description=Velocity benchmark reference in front of 30901 (port 30900, only during xtask bench)
After=network-online.target
[Service]
User=minecraft
WorkingDirectory=/opt/velocity-loadtest
ExecStart=/usr/bin/java -Xms512M -Xmx2G -jar velocity.jar
LimitNOFILE=65536
SuccessExitStatus=143
EOF

install -d -o soulshale -g soulshale /opt/soulshale/bench/proxy
install -m 600 -o soulshale -g soulshale /etc/soulshale-test/forwarding.secret \
    /opt/soulshale/bench/proxy/forwarding.secret
write_if_changed /opt/soulshale/bench/proxy/proxy.toml <<'EOF'
# soulshale-proxy in front of the Soulshale benchmark instance 30901 (xtask bench proxy).
# Installed by scripts/testserver/provision.sh.
bind = "0.0.0.0:30900"
online-mode = false
motd = "soulshale-proxy benchmark"
max-players = 10000
forwarding-secret-file = "forwarding.secret"
try = ["soulshale"]

[servers]
soulshale = "127.0.0.1:30901"

[limits]
max-connections = 12000
# All bots connect from one address.
max-pending-per-ip = 1000
login-interval-ms = 0
EOF
write_if_changed /etc/systemd/system/soulshale-proxy-loadtest.service <<'EOF'
[Unit]
Description=soulshale-proxy benchmark in front of 30901 (port 30900, only during xtask bench)
After=network-online.target
[Service]
User=soulshale
Group=soulshale
WorkingDirectory=/opt/soulshale/bench/proxy
ExecStart=/opt/soulshale/bench/bin/soulshale-proxy
LimitNOFILE=65536
MemoryMax=2G
EOF

write_if_changed /usr/local/bin/soulshale-bench 755 <<'EOF'
#!/usr/bin/env bash
# Usage: soulshale-bench <command> [<target>] ...   (driven by `cargo xtask bench`)
# Targets: soulshale (soulshale@30901), paper, vanilla, pumpkin (30900), velocity and
# soulshale-proxy (30900, in front of 30901).
#   props <target>                 write the shared benchmark settings into server.properties
#   reset <target>                 stop it, delete its world (fresh world with the shared seed) and
#                                  drop its hardware limits
#   limit <target> <profile>       fixed hardware limits for its next start, the same for every
#                                  server: 4c8g (4 CPUs, 8 GiB) or 1c1g (1 CPU, 1 GiB) pins
#                                  CPUs of this machine (AllowedCPUs; with SMT one thread per
#                                  physical core, siblings idle) with a CPUQuota of
#                                  100 % per CPU, MemoryMax and no swap; prints them as JSON.
#                                  `limit <target> <cpu %> <MiB>` sets only quota and memory.
#                                  `reset` drops them
#   hw                             prints the hardware as JSON: CPU model, CPUs of this machine
#                                  and of the host, RAM of both, kernel, virtualisation, the
#                                  CPUs of the bots (`bots`)
#   load                           prints the host load averages, this machine's CPU pressure
#                                  counter (/proc/pressure/cpu) and the CPU time stolen by the
#                                  hypervisor (/proc/stat) as JSON
#   start <target> [<profile>]     start it (Soulshale: rule profile, default vanilla) and wait
#                                  for a status ping;
#                                  prints {"ready_s", "version", "protocol"}
#   stop <target>                  clean stop (saves); prints {"stop_s"}
#   cmds <target>                  console commands from stdin, one per line; prints
#                                  {"sent", "failed", "errors"}; exit 3 when it has no console
#   timed <target> <timeout s> <regex|-> <command...>
#                                  runs a command and prints {"seconds"} until a log line matches
#                                  (-: until RCON answers)
#   cpu <target>                   prints {"cpu_s"}: CPU time of the server process so far
#   chunks <target>                prints {"chunks"}: chunks in the overworld region files
#   idle <target> <seconds>        prints {"rss_mib", "rss_max_mib", "cpu_percent"} over the time
#   chunky on|off                  add or remove the Chunky plugin of paper-loadtest
#   install <name>                 binary from stdin into /opt/soulshale/bench/bin/<name>
#   bots <loadbot args...>         runs bin/loadbot against 127.0.0.1 (stdin/stdout passed through)
#                                  on the physical cores the 4c8g profile leaves free (all CPUs when none
#                                  are), so the bots never take CPU time from the server
#   lock <owner>                   waits for the benchmark lock (/run/soulshale-bench.lock), prints
#                                  "busy <owner>" while another run holds it, then "locked", and
#                                  holds it until stdin closes (xtask bench and loadtest take it)
#   pregen <radius> <threads> <repetitions>
#                                  runs bin/chunk_bench (generate, save, load) under the hardware
#                                  profile 4c8g and prints its JSON
#   profile <profile>              prints a hardware profile as JSON (like `limit`, not applied)
# Installed by scripts/testserver/provision.sh.
set -euo pipefail
seed=-578941029922802438
cmd=${1:?usage: soulshale-bench <command> [<target>] ...}
shift
target=${1:-}

unit_of() {
    case $1 in
        soulshale) echo soulshale@30901.service ;;
        paper | vanilla | pumpkin | velocity | soulshale-proxy) echo "$1-loadtest.service" ;;
        *) echo "unknown target $1" >&2; exit 2 ;;
    esac
}
dir_of() {
    case $1 in
        soulshale) echo /opt/soulshale/30901 ;;
        soulshale-proxy) echo /opt/soulshale/bench/proxy ;;
        *) echo "/opt/$1-loadtest" ;;
    esac
}
port_of() { [ "$1" = soulshale ] && echo 30901 || echo 30900; }
rcon_of() {
    case $1 in
        paper) echo 25576 ;;
        vanilla) echo 25578 ;;
        *) echo "" ;;
    esac
}
now() { date +%s.%N; }
# Stops a unit; Pumpkin with its console socket, whose next write (the monitor's tick query)
# would start it again.
stop_unit() {
    case $1 in
        pumpkin-loadtest.service) systemctl stop pumpkin-loadtest-console.socket "$1" 2> /dev/null || true ;;
        *) systemctl stop "$1" 2> /dev/null || true ;;
    esac
}
since() { awk -v a="$1" -v b="$(now)" 'BEGIN { printf "%.3f", b - a }'; }

props() {
    local file=$1 port=$2 rcon=$3
    touch "$file"
    set_prop() {
        if grep -q "^$1=" "$file"; then
            sed -i "s|^$1=.*|$1=$2|" "$file"
        else
            echo "$1=$2" >> "$file"
        fi
    }
    set_prop server-port "$port"
    set_prop online-mode false
    set_prop white-list false
    set_prop enforce-secure-profile false
    set_prop max-players 10000
    set_prop level-seed "$seed"
    set_prop level-type minecraft:normal
    set_prop generate-structures true
    set_prop spawn-protection 0
    # Straight-flight bots (loadbot --movement straight:...) cruise above the terrain.
    set_prop allow-flight true
    # No mobs spawn by themselves: hostile mobs would kill the bots, which do not respawn.
    set_prop difficulty peaceful
    set_prop view-distance 10
    set_prop simulation-distance 10
    # The world keeps ticking without players: idle numbers measure a running server.
    set_prop pause-when-empty-seconds 0
    if [ -n "$rcon" ]; then
        set_prop enable-rcon true
        set_prop rcon.port "$rcon"
        set_prop rcon.password "$(cat /root/.paper-rcon)"
    fi
    echo "eula=true" > "$(dirname "$file")/eula.txt"
}

# Sends the lines of stdin to the console of $target; prints the JSON summary.
send_cmds() {
    local unit=$1 rcon=$2 fifo=$3
    if [ -n "$rcon" ]; then
        python3 -c '
import json, socket, struct, sys
port = int(sys.argv[1])
pw = open("/root/.paper-rcon").read().strip()
def pkt(i, t, body):
    b = body.encode() + b"\x00\x00"
    return struct.pack("<iii", len(b) + 8, i, t) + b
def recv(s):
    n = struct.unpack("<i", s.recv(4))[0]
    data = b""
    while len(data) < n:
        data += s.recv(n - len(data))
    return struct.unpack("<ii", data[:8]), data[8:-2].decode(errors="replace")
s = socket.create_connection(("127.0.0.1", port), timeout=1800)
s.sendall(pkt(1, 3, pw))
if recv(s)[0][0] == -1:
    sys.exit("RCON auth failed")
sent, errors = 0, []
bad = ("<--[HERE]", "unexpected error")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    s.sendall(pkt(2, 2, line))
    reply = recv(s)[1]
    sent += 1
    if any(b in reply for b in bad):
        errors.append(line[:80] + ": " + reply[:160])
print(json.dumps({"sent": sent, "failed": len(errors), "errors": errors[:5]}))
' "$rcon"
        return
    fi
    [ -p "$fifo" ] || { echo '{"sent": 0, "failed": 0, "errors": ["no console"]}'; exit 3; }
    local start marker sent tmp
    start=$(date '+%Y-%m-%d %H:%M:%S')
    marker="bench-marker-$RANDOM$RANDOM"
    # The commands, then an unknown command as a marker: its error line says that all of them
    # ran (every server logs console errors).
    tmp=$(mktemp)
    grep . > "$tmp" || true
    sent=$(wc -l < "$tmp")
    { cat "$tmp"; echo "$marker"; } > "$fifo"
    rm -f "$tmp"
    local deadline=$((SECONDS + 300))
    while [ "$SECONDS" -lt "$deadline" ]; do
        journalctl -q -u "$unit" --since "$start" -o cat | grep -q "$marker" && break
        sleep 0.5
    done
    journalctl -q -u "$unit" --since "$start" -o cat \
        | grep -E '<--\[HERE\]|unexpected error' | grep -v "$marker" \
        | head -n 50 | jq -R -s --argjson sent "$sent" \
            '(split("\n") | map(select(length > 0))) as $e
             | {sent: $sent, failed: ($e | length), errors: ($e[:5] | map(.[:200]))}'
}

# The CPU layout of this machine (#437): `cpu_layout server <n>` prints the CPUs of a server
# with n CPUs, `cpu_layout bots` those of the load bots. With SMT (sibling threads of one
# physical core in the cpuset) a server gets one thread of each of the first n physical cores and
# the siblings stay idle, the bots get every thread of the cores after the first four (the 4c8g
# profile; all CPUs when there are none); so server and bots never share a physical core.
# Without SMT (one CPU per core, soulshale-bench): the first n CPUs, the bots those after the
# first four.
cpu_layout() {
    python3 -c '
import sys
cpus = []
for part in open("/sys/fs/cgroup/cpuset.cpus.effective").read().strip().split(","):
    a, _, b = part.partition("-")
    cpus += range(int(a), int(b or a) + 1)
cores = {}
for c in cpus:
    try:
        key = open(f"/sys/devices/system/cpu/cpu{c}/topology/thread_siblings_list").read().strip()
    except OSError:
        key = str(c)
    cores.setdefault(key, []).append(c)
cores = list(cores.values())
if sys.argv[1] == "bots":
    print(",".join(str(c) for core in cores[4:] for c in core) or ",".join(map(str, cpus)))
else:
    n = int(sys.argv[2])
    if len(cpus) < n:
        sys.exit(f"the profile needs {n} CPUs, this machine has {len(cpus)}")
    pick = [core[0] for core in cores[:n]] if len(cores) >= n else cpus[:n]
    print(",".join(map(str, pick)))
' "$@"
}

# Named hardware profile $1: sets cpus (n CPUs of this machine's cpuset in the host's numbering,
# see cpu_layout), quota, mib and profile_json. The numbers stay the same when the machine changes.
hw_profile() {
    local n
    case $1 in
        4c8g) n=4 mib=8192 ;;
        1c1g) n=1 mib=1024 ;;
        *) echo "unknown hardware profile $1 (4c8g, 1c1g)" >&2; exit 2 ;;
    esac
    cpus=$(cpu_layout server "$n")
    quota=$((n * 100))
    profile_json=$(jq -n -c --arg p "$1" --arg cpus "$cpus" --argjson n "$n" --argjson mib "$mib" \
        '{profile: $p, cpus: $n, cpu_list: $cpus, cpu_quota_percent: ($n * 100), memory_max_mib: $mib, swap: false}')
}

# The CPUs of the load bots (cpu_layout bots).
bot_cpus() { cpu_layout bots; }

case $cmd in
    props)
        case $target in
            soulshale | paper | vanilla)
                props "$(dir_of "$target")/server.properties" "$(port_of "$target")" "$(rcon_of "$target")"
                chown "$( [ "$target" = soulshale ] && echo soulshale || echo minecraft)": \
                    "$(dir_of "$target")/server.properties" "$(dir_of "$target")/eula.txt"
                ;;
            *) ;; # Pumpkin and the proxies have their own configuration files.
        esac
        ;;
    reset)
        # The references take turns on 30900: one left running would answer the status ping of
        # the next one, which then cannot bind the port.
        if [ "$(port_of "$target")" = 30900 ]; then
            for other in paper vanilla pumpkin velocity soulshale-proxy; do
                stop_unit "$(unit_of "$other")"
            done
        fi
        stop_unit "$(unit_of "$target")"
        if [ -e "/run/systemd/system/$(unit_of "$target").d/zz-bench-limit.conf" ]; then
            rm -f "/run/systemd/system/$(unit_of "$target").d/zz-bench-limit.conf"
            systemctl daemon-reload
        fi
        "$0" props "$target"
        rm -rf "$(dir_of "$target")"/world* "$(dir_of "$target")/tick.log"
        ;;
    start)
        unit=$(unit_of "$target")
        dropin=/run/systemd/system/soulshale@30901.service.d/bench-profile.conf
        if [ "$target" = soulshale ]; then
            # Always explicit (#319): without a profile argument the run uses vanilla.
            install -d "$(dirname "$dropin")"
            printf '[Service]\nEnvironment=SOULSHALE_PROFILE=%s\n' "${2:-vanilla}" > "$dropin"
            systemctl daemon-reload
            rm -f /opt/soulshale/30901/tick.log
        fi
        t0=$(now)
        systemctl start "$unit"
        for _ in $(seq 3000); do
            if status=$(python3 -c '
import json, socket, struct, sys
def varint(v):
    out = b""
    while True:
        b = v & 0x7F
        v >>= 7
        out += bytes([b | (0x80 if v else 0)])
        if not v:
            return out
def read_varint(s):
    v, shift = 0, 0
    while True:
        b = s.recv(1)[0]
        v |= (b & 0x7F) << shift
        shift += 7
        if not b & 0x80:
            return v
port = int(sys.argv[1])
s = socket.create_connection(("127.0.0.1", port), timeout=2)
host = b"127.0.0.1"
hs = varint(0) + varint(0xFFFFFFFF) + varint(len(host)) + host + struct.pack(">H", port) + varint(1)
s.sendall(varint(len(hs)) + hs + varint(1) + varint(0))
read_varint(s)
read_varint(s)
n = read_varint(s)
data = b""
while len(data) < n:
    data += s.recv(n - len(data))
v = json.loads(data).get("version", {})
print(json.dumps({"version": v.get("name"), "protocol": v.get("protocol")}))
' "$(port_of "$target")" 2> /dev/null); then
                echo "$status" | jq -c --argjson s "$(since "$t0")" '{ready_s: $s} + .'
                exit 0
            fi
            systemctl is-active --quiet "$unit" || { echo "$unit stopped while starting" >&2; exit 1; }
            sleep 0.1
        done
        echo "$unit did not answer a status ping within 300 s" >&2
        exit 1
        ;;
    limit)
        # Sorts after the unit's other drop-ins (loadtest.conf sets MemoryMax), so it wins.
        dropin=/run/systemd/system/$(unit_of "$target").d/zz-bench-limit.conf
        install -d "$(dirname "$dropin")"
        if [ -n "${3:-}" ]; then
            printf '[Service]\nCPUQuota=%s%%\nMemoryMax=%sM\nMemorySwapMax=0\n' "${2:?cpu %}" "$3" > "$dropin"
            systemctl daemon-reload
            exit 0
        fi
        hw_profile "${2:?profile}"
        printf '[Service]\nAllowedCPUs=%s\nCPUQuota=%s%%\nMemoryMax=%sM\nMemorySwapMax=0\n' \
            "$cpus" "$quota" "$mib" > "$dropin"
        systemctl daemon-reload
        echo "$profile_json"
        ;;
    profile)
        hw_profile "${1:?profile}"
        echo "$profile_json"
        ;;
    hw)
        python3 -c '
import json, os, platform, sys
def first(path, key):
    for line in open(path):
        if line.startswith(key):
            return line.split(":", 1)[1].strip()
def count(spec):
    n = 0
    for part in spec.strip().split(","):
        a, _, b = part.partition("-")
        n += int(b or a) - int(a) + 1
    return n
node_kib = 0
for node in os.listdir("/sys/devices/system/node"):
    if node.startswith("node"):
        node_kib += int(first(f"/sys/devices/system/node/{node}/meminfo", f"Node {node[4:]} MemTotal").split()[0])
virt = os.popen("systemd-detect-virt 2> /dev/null").read().strip() or "none"
print(json.dumps({
    "cpu_model": first("/proc/cpuinfo", "model name"),
    "cpus": count(open("/sys/fs/cgroup/cpuset.cpus.effective").read()),
    "cpu_list": open("/sys/fs/cgroup/cpuset.cpus.effective").read().strip(),
    "host_cpus": count(open("/sys/devices/system/cpu/online").read()) if virt == "none" else count(open("/sys/devices/system/cpu/possible").read()),
    "mem_mib": int(first("/proc/meminfo", "MemTotal").split()[0]) // 1024,
    "host_mem_mib": node_kib // 1024,
    "kernel": platform.release(),
    "virtualisation": virt,
    "bot_cpu_list": sys.argv[1],
}))
' "$(bot_cpus)"
        ;;
    load)
        # In the container /proc/loadavg is the host's, /proc/pressure/cpu this machine's.
        read -r l1 l5 l15 _ < /proc/loadavg
        some=$(awk '/^some/ { sub("total=", "", $5); print $5 }' /proc/pressure/cpu)
        # In a VM: CPU time the hypervisor gave to others (all CPUs, in clock ticks).
        steal=$(awk '/^cpu / { print $9 + 0 }' /proc/stat)
        jq -n -c --argjson t "$(now)" --argjson l1 "$l1" --argjson l5 "$l5" --argjson l15 "$l15" \
            --argjson some "$some" --argjson steal "$steal" --argjson hz "$(getconf CLK_TCK)" \
            '{t: $t, load1: $l1, load5: $l5, load15: $l15, cpu_pressure_some_us: $some,
              steal_s: ($steal / $hz)}'
        ;;
    stop)
        t0=$(now)
        stop_unit "$(unit_of "$target")"
        jq -n -c --argjson s "$(since "$t0")" '{stop_s: $s}'
        ;;
    cmds)
        fifo=
        case $target in
            soulshale) fifo=/run/soulshale-console/30901 ;;
            pumpkin) fifo=/run/soulshale-console/pumpkin ;;
        esac
        send_cmds "$(unit_of "$target")" "$(rcon_of "$target")" "$fifo"
        ;;
    timed)
        timeout=${2:?timeout}
        regex=${3:?regex}
        shift 3
        unit=$(unit_of "$target")
        rcon=$(rcon_of "$target")
        start=$(date '+%Y-%m-%d %H:%M:%S')
        if [ -n "$rcon" ]; then
            t0=$(now)
            echo "$*" | send_cmds "$unit" "$rcon" "" > /dev/null
            # "-": RCON answers when the command has run.
            if [ "$regex" = - ]; then
                jq -n -c --argjson s "$(since "$t0")" '{seconds: $s}'
                exit 0
            fi
        else
            [ "$regex" != - ] || { echo "$target has no RCON: give a log regex" >&2; exit 2; }
            fifo=/run/soulshale-console/$([ "$target" = soulshale ] && echo 30901 || echo "$target")
            [ -p "$fifo" ] || { echo "$target has no console" >&2; exit 3; }
            t0=$(now)
            echo "$*" > "$fifo"
        fi
        deadline=$(awk -v a="$t0" -v t="$timeout" 'BEGIN { print a + t }')
        while awk -v d="$deadline" -v n="$(now)" 'BEGIN { exit !(n < d) }'; do
            if journalctl -q -u "$unit" --since "$start" -o cat | grep -qE "$regex"; then
                jq -n -c --argjson s "$(since "$t0")" '{seconds: $s}'
                exit 0
            fi
            sleep 0.1
        done
        echo "no log line matching $regex within $timeout s" >&2
        exit 1
        ;;
    idle)
        seconds=${2:?seconds}
        unit=$(unit_of "$target")
        pid=$(systemctl show -p MainPID --value "$unit")
        [ "${pid:-0}" -gt 0 ] || { echo "$unit is not running" >&2; exit 1; }
        hz=$(getconf CLK_TCK)
        cpu() { sed 's/^.*) //' "/proc/$pid/stat" | awk '{ print $12 + $13 }'; }
        c0=$(cpu)
        sum=0 max=0
        for _ in $(seq "$seconds"); do
            rss=$(awk '/^VmRSS:/ { print $2 }' "/proc/$pid/status")
            sum=$((sum + rss))
            [ "$rss" -gt "$max" ] && max=$rss
            sleep 1
        done
        c1=$(cpu)
        jq -n -c --argjson sum "$sum" --argjson max "$max" --argjson n "$seconds" \
            --argjson cpu "$((c1 - c0))" --argjson hz "$hz" \
            '{rss_mib: ($sum / $n / 1024 * 100 | round / 100), rss_max_mib: ($max / 1024 * 100 | round / 100),
              cpu_percent: ($cpu / $hz / $n * 100 * 100 | round / 100)}'
        ;;
    cpu)
        pid=$(systemctl show -p MainPID --value "$(unit_of "$target")")
        [ "${pid:-0}" -gt 0 ] || { echo "$target is not running" >&2; exit 1; }
        sed 's/^.*) //' "/proc/$pid/stat" | awk -v hz="$(getconf CLK_TCK)" '{ printf "{\"cpu_s\": %.2f}\n", ($12 + $13) / hz }'
        ;;
    chunks)
        # Chunks stored in the overworld region files: Anvil header entries in use, or entries
        # with data in the newer index copy of Soulshale's own format (.vwr, see vwr.rs).
        python3 -c '
import glob, json, struct, sys
n = 0
for f in glob.glob(sys.argv[1] + "/world*/**/region/r.*.*", recursive=True):
    if "nether" in f or "the_end" in f or "DIM" in f:
        continue
    with open(f, "rb") as h:
        head = h.read(4096 + 2 * 24832)
    if f.endswith(".mca"):
        n += sum(1 for i in range(0, 4096, 4) if head[i:i + 4] != b"\0\0\0\0")
    elif f.endswith(".vwr") and len(head) == 4096 + 2 * 24832:
        index = max((4096, 4096 + 24832), key=lambda o: struct.unpack_from("<Q", head, o)[0])
        n += sum(1 for i in range(1024) if struct.unpack_from("<I", head, index + 16 + 24 * i + 6)[0])
print(json.dumps({"chunks": n}))
' "$(dir_of "$target")"
        ;;
    lock)
        exec 9>> /run/soulshale-bench.lock
        if ! flock -n 9; then
            echo "busy $(cat /run/soulshale-bench.owner 2> /dev/null)"
            flock 9
        fi
        echo "${target:-unknown} since $(date -u '+%Y-%m-%d %H:%M UTC')" > /run/soulshale-bench.owner
        echo locked
        # The lock (fd 9) lives as long as this process: until the caller closes stdin.
        cat > /dev/null
        ;;
    chunky)
        case $target in
            on) ln -sfn /opt/soulshale/bench/Chunky-Paper-*.jar /opt/paper-loadtest/plugins/Chunky.jar ;;
            off) rm -f /opt/paper-loadtest/plugins/Chunky.jar ;;
            *) echo "usage: soulshale-bench chunky on|off" >&2; exit 2 ;;
        esac
        ;;
    install)
        case $target in
            soulshale-proxy | chunk_bench | loadbot) ;;
            *) echo "usage: soulshale-bench install soulshale-proxy|chunk_bench|loadbot < binary" >&2; exit 2 ;;
        esac
        tmp=$(mktemp -p /opt/soulshale/bench/bin)
        cat > "$tmp"
        [ -s "$tmp" ] || { rm -f "$tmp"; echo "no binary on stdin" >&2; exit 2; }
        chmod 755 "$tmp"
        chown soulshale:soulshale "$tmp"
        mv -f "$tmp" "/opt/soulshale/bench/bin/$target"
        ;;
    bots)
        # stdin and stdout stay the caller's (--pipe): loadbot ends when stdin closes.
        exec systemd-run --quiet --wait --pipe --collect --uid=soulshale --gid=soulshale \
            -p AllowedCPUs="$(bot_cpus)" -p LimitNOFILE=1048576 -p MemoryMax=3G -p MemorySwapMax=0 \
            /opt/soulshale/bench/bin/loadbot --host 127.0.0.1 "$@"
        ;;
    pregen)
        radius=${1:?radius}
        threads=${2:?threads}
        reps=${3:-1}
        work=/opt/soulshale/bench/pregen
        install -d -o soulshale -g soulshale "$work"
        # The same hardware profile as the servers (4c8g).
        hw_profile 4c8g
        for _ in $(seq "$reps"); do
            systemd-run --quiet --wait --pipe --collect --uid=soulshale --gid=soulshale \
                -p AllowedCPUs="$cpus" -p CPUQuota="$quota%" -p MemoryMax="${mib}M" \
                -p MemorySwapMax=0 -E SOULSHALE_CACHE=/opt/soulshale/30901/cache \
                /opt/soulshale/bench/bin/chunk_bench --radius "$radius" --threads "$threads" \
                --pump --load --dir "$work/world" 2> /dev/null
        done
        rm -rf "$work/world"
        ;;
    *)
        sed -n '2,/^# Installed/p' "$0" | sed 's/^# \{0,1\}//' >&2
        exit 2
        ;;
esac
EOF
"/usr/local/bin/soulshale-bench" props paper
"/usr/local/bin/soulshale-bench" props vanilla

write_if_changed /usr/local/bin/soulshale-loadtest-monitor 755 <<'EOF'
#!/usr/bin/env bash
# Usage: soulshale-loadtest-monitor <unit>
# Streams load test metrics of a systemd unit to stdout until the connection closes:
#   H <clock ticks per second>
#   S <rss KiB> <cpu ticks> <net rx bytes> <net tx bytes> <read syscalls> <storage read bytes>
#     <storage write bytes>                                  every second
#   T <tick nanoseconds>                                     every tick (soulshale@<port>)
#   Q <output of /tick query>                                every 5 s (paper/vanilla/pumpkin-loadtest)
# Installed by scripts/testserver/provision.sh.
set -u
unit=${1:?usage: soulshale-loadtest-monitor <unit>}
trap 'kill $(jobs -p) 2> /dev/null' EXIT
echo "H $(getconf CLK_TCK)"
case $unit in
    soulshale@*)
        port=${unit#soulshale@}
        port=${port%.service}
        tail -n 0 -F "/opt/soulshale/$port/tick.log" 2> /dev/null | sed -u 's/^/T /' &
        ;;
    paper-loadtest* | vanilla-loadtest*)
        rcon=25576
        case $unit in vanilla-loadtest*) rcon=25578 ;; esac
        while sleep 5; do
            echo "Q $(paper-rcon --port "$rcon" tick query 2> /dev/null | tr '\n' ' ')"
        done &
        ;;
    pumpkin-loadtest*)
        # No RCON: the query goes to the console FIFO, its answer to stdout (the journal).
        journalctl -u "$unit" -f -n 0 -o cat 2> /dev/null | sed -u 's/\x1b\[[0-9;]*m//g' |
            while IFS= read -r line; do
                case $line in
                    *"Average time per tick:"*) avg=$line ;;
                    *Percentiles:*) echo "Q ${avg:-} $line"; avg= ;;
                esac
            done &
        while sleep 5; do
            [ -p /run/soulshale-console/pumpkin ] && echo "tick query" > /run/soulshale-console/pumpkin
        done &
        ;;
esac
while sleep 1; do
    pid=$(systemctl show -p MainPID --value "$unit")
    rss=0 cpu=0 io="0 0 0"
    if [ "${pid:-0}" -gt 0 ] && [ -r "/proc/$pid/stat" ]; then
        rss=$(awk '/^VmRSS:/ { print $2 }' "/proc/$pid/status")
        cpu=$(sed 's/^.*) //' "/proc/$pid/stat" | awk '{ print $12 + $13 }')
        io=$(awk '{ v[$1] = $2 } END { print v["syscr:"] + 0, v["read_bytes:"] + 0, v["write_bytes:"] + 0 }' "/proc/$pid/io" 2> /dev/null)
    fi
    net=$(awk -F'[: ]+' 'NR > 2 && $2 != "lo" { rx += $3; tx += $11 } END { print rx + 0, tx + 0 }' /proc/net/dev)
    echo "S $rss $cpu $net $io"
done
EOF

if [ ! -s /etc/soulshale-test/forwarding.secret ]; then
    (umask 077 && head -c 24 /dev/urandom | base64 | tr -d '/+=' > /etc/soulshale-test/forwarding.secret)
fi
secret=$(cat /etc/soulshale-test/forwarding.secret)
# Soulshale 30001, 30002, 30040 and 30901 accept proxied players and still direct connections.
printf 'SOULSHALE_PROXY__VELOCITY_SECRET=%s\nSOULSHALE_PROXY__ALLOW_DIRECT_CONNECTIONS=true\n' \
    "$secret" | write_if_changed /etc/soulshale-test/proxy-backend.env 600

echo "== disk guard (soulshale-disk-guard, #384)"
# Keeps the disk from filling up without deleting what a test needs: retention per kind of data,
# a cleanup from 80 % disk use (more from 90 %) and a list of what is never deleted, all in
# scripts/testserver/disk-guard.sh, which `cargo xtask testserver provision` passes as
# $SOULSHALE_DISK_GUARD_SCRIPT. Runs every 15 minutes; every deletion goes to
# /var/log/soulshale-disk-guard.log; `soulshale-disk-guard status` shows disk use and the last
# deletions, `soulshale-disk-guard keep <path>` protects a path for good.
if [ -n "${SOULSHALE_DISK_GUARD_SCRIPT:-}" ]; then
    printf '%s\n' "$SOULSHALE_DISK_GUARD_SCRIPT" | write_if_changed /usr/local/bin/soulshale-disk-guard 755
else
    echo "no SOULSHALE_DISK_GUARD_SCRIPT (run cargo xtask testserver provision): soulshale-disk-guard unchanged"
fi
echo "$role" | write_if_changed /etc/soulshale-disk-guard.role
install -d /var/lib/soulshale-disk-guard /etc/systemd/journald.conf.d
journald_changed=$(write_if_changed /etc/systemd/journald.conf.d/soulshale.conf <<'EOF'
[Journal]
SystemMaxUse=500M
SystemKeepFree=4G
EOF
)
if [ -n "$journald_changed" ]; then
    echo "$journald_changed"
    systemctl restart systemd-journald
fi
write_if_changed /etc/logrotate.d/soulshale-disk-guard <<'EOF'
/var/log/soulshale-disk-guard.log {
    monthly
    rotate 12
    compress
    missingok
    notifempty
}
EOF
write_if_changed /etc/systemd/system/soulshale-disk-guard.service <<'EOF'
[Unit]
Description=Keep the disk of the Soulshale test server from filling up (soulshale-disk-guard)

[Service]
Type=oneshot
ExecStart=/usr/local/bin/soulshale-disk-guard run
Nice=19
IOSchedulingClass=idle
EOF
write_if_changed /etc/systemd/system/soulshale-disk-guard.timer <<'EOF'
[Unit]
Description=Keep the disk of the Soulshale test server from filling up, every 15 minutes

[Timer]
OnBootSec=5min
OnCalendar=*:0/15
Persistent=true

[Install]
WantedBy=timers.target
EOF
# Replaced by soulshale-disk-guard: the former recordings prune (timer and instance start).
if [ -e /etc/systemd/system/soulshale-recordings-prune.timer ]; then
    systemctl disable --quiet --now soulshale-recordings-prune.timer || true
    rm -f /etc/systemd/system/soulshale-recordings-prune.timer \
        /etc/systemd/system/soulshale-recordings-prune.service /usr/local/bin/soulshale-recordings-prune
fi
systemctl daemon-reload
if [ -x /usr/local/bin/soulshale-disk-guard ]; then
    systemctl enable --quiet --now soulshale-disk-guard.timer
fi

if [ "$role" = bench ]; then
echo "== autonomous benchmark series (soulshale-bench-auto, #232)"
# Runs the benchmark series of the newest green dev by itself, without anyone driving it from
# outside: `cargo xtask bench` runs here against this machine (SOULSHALE_BENCH_HOST=local, see
# the ssh shim). Builds with rustup in /opt/soulshale-bench-auto; reads the public repository and
# the GitHub API without credentials.
auto=/opt/soulshale-bench-auto
install -d "$auto" "$auto/home" "$auto/shim" /var/lib/soulshale-bench-auto
install -d -o soulshale -g soulshale /opt/soulshale/bench/auto /opt/soulshale/bench/auto/runs
if [ ! -x "$auto/cargo/bin/rustup" ]; then
    curl -fsSL https://sh.rustup.rs | env HOME="$auto/home" RUSTUP_HOME="$auto/rustup" \
        CARGO_HOME="$auto/cargo" sh -s -- -y --quiet --no-modify-path --profile minimal \
        --default-toolchain none
fi
write_if_changed "$auto/shim/ssh" 755 <<'EOF'
#!/bin/sh
# `ssh local <command>`, as `cargo xtask bench` and `loadtest` call it, runs the command here
# (soulshale-bench-auto, #232); every other host goes to the real ssh.
if [ "${1:-}" = local ]; then
    shift
    exec bash -c "$*"
fi
exec /usr/bin/ssh "$@"
EOF
write_if_changed /usr/local/bin/soulshale-bench-auto 755 <<'EOF'
#!/usr/bin/env bash
# Usage: soulshale-bench-auto [status | run [--force] | tick]
# The benchmark series of the newest green dev (#232), without agents:
# - tick (soulshale-bench-auto.timer, every 10 minutes): resumes the unfinished run, or starts a
#   new one when the newest dev commit whose CI passed has code that has not been benchmarked yet
#   or the last finished run is older than 24 h. A run builds that commit (release-fast, nice,
#   idle IO) in /opt/soulshale-bench-auto/src and then works through its steps: every scenario
#   of `cargo xtask bench list` on every server one by one, then startup, dense, flight, farm
#   and redstone again under the 1c1g profile (#222), then `cargo xtask loadtest --steps
#   1000,2000,5000`. Scenarios that scatter on this VM (spread, weak) run 3 times each, the
#   median counts (`bench --repeat`, #436). Everything holds the shared benchmark lock (`soulshale-bench lock`): a
#   build or step starts only when the lock is free and nobody waits for it, a build stops as
#   soon as someone waits, and after a step the run yields to a waiting run and resumes later.
# - run [--force]: starts a tick now (--force: a new run even when this code was benchmarked).
# - status: the green dev commit, the last finished run, the current one and the lock.
# Results: /opt/soulshale/bench/auto/runs/<time>-<code commit>/ (results.json: the whole run as
# `cargo xtask bench` writes it; README.md, latest.json, history.json: rendered by `cargo xtask
# bench publish` with the history of the runs here, kept in /opt/soulshale/bench/auto/benchmarks;
# steps/ and logs/: raw, kept for the newest 30 runs; the 1c1g runs as results-1c1g.json,
# README-1c1g.md, latest-1c1g.json, history-1c1g.json with the history in benchmarks-1c1g), `latest` points to the newest finished run.
# Log: journalctl -u soulshale-bench-auto. Installed by scripts/testserver/provision.sh (role bench).
set -uo pipefail
repo=https://github.com/hthoene/soulshale.git
api=https://api.github.com/repos/hthoene/soulshale
home=/opt/soulshale-bench-auto
src=$home/src
state=/var/lib/soulshale-bench-auto
out=/opt/soulshale/bench/auto
lockfile=/run/soulshale-bench.lock
max_age=$((24 * 3600))
keep_raw=30
keep_days=365
suite_days=30
# 40 GiB, at most 40 % of the disk (the mini-PC has 49 GB).
target_max_kib=$(df -k --output=size / | tail -n 1 | awk '{ m = 40 * 1024 * 1024; s = int($1 * 0.4); print (s < m ? s : m) }')
loadtest_steps=1000,2000,5000
# Weak hardware (#222): these scenarios again under the 1c1g profile, kept apart from the rest.
weak_limits=1c1g
weak_scenarios=" startup dense flight farm redstone "
# Scenarios whose runs scatter on this VM (#436): measured 3 times, the median counts and a
# spread over 30 % marks the result unreliable (`cargo xtask bench --repeat`).
repeat_scenarios=" spread weak "
repeat_runs=3

export HOME=$home/home RUSTUP_HOME=$home/rustup CARGO_HOME=$home/cargo
export PATH=$home/shim:$home/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
export SOULSHALE_BENCH_HOST=local CARGO_TERM_COLOR=never

owner() { cat /run/soulshale-bench.owner 2> /dev/null; }
# The lock is free (taken and released at once).
bench_free() { (flock -n 8) 8>> "$lockfile"; }
# Somebody waits for the lock (a blocked flock on its inode).
waiting() {
    local ino
    ino=$(stat -c %i "$lockfile" 2> /dev/null) || return 1
    grep -- '-> FLOCK' /proc/locks | grep -q ":$ino "
}
xtask() { (cd "$src" && cargo run --locked -q -p xtask -- "$@"); }
green() {
    curl -fsS -H 'Accept: application/vnd.github+json' \
        "$api/actions/workflows/ci.yml/runs?branch=dev&event=push&status=success&per_page=1" \
        | jq -r '.workflow_runs[0].head_sha // empty'
}

case "${1:-status}" in
    status)
        echo "green dev:   $(green || echo '? (GitHub API unavailable)')"
        if [ -s "$state/last-code" ]; then
            echo "benchmarked: $(cut -c1-12 "$state/last-code"), finished $(date -u -d "@$(cat "$state/last-finished")" '+%F %H:%M UTC') ($(readlink "$out/latest"))"
        else
            echo "benchmarked: nothing yet"
        fi
        if [ -s "$state/current" ]; then
            dir=$(cat "$state/current")
            n=$(cat "$dir/steps.txt" 2> /dev/null | wc -l)
            d=$(cat "$dir/done.txt" 2> /dev/null | wc -l)
            echo "current run: ${dir##*/}, $d of $n steps done$( [ "$d" -lt "$n" ] && echo ", next: $(sed -n "$((d + 1))p" "$dir/steps.txt")")"
        else
            echo "current run: none"
        fi
        [ -s "$state/failed-code" ] && echo "unbuildable: $(cut -c1-12 "$state/failed-code") (skipped until dev moves on)"
        if bench_free; then echo "bench lock:  free"; else echo "bench lock:  held by $(owner)"; fi
        echo "service:     $(systemctl is-active soulshale-bench-auto.service), next tick $(systemctl show -P NextElapseUSecRealtime soulshale-bench-auto.timer)"
        journalctl -q -u soulshale-bench-auto -n "${2:-15}" -o short-iso --no-pager
        exit 0
        ;;
    run)
        [ "${2:-}" = --force ] && touch "$state/force"
        systemctl start --no-block soulshale-bench-auto.service
        echo "started: soulshale-bench-auto status, journalctl -fu soulshale-bench-auto"
        exit 0
        ;;
    tick) ;;
    *)
        echo "usage: soulshale-bench-auto [status | run [--force] | tick]" >&2
        exit 2
        ;;
esac

install -d "$state" "$out/runs"
exec 9> "$state/lock"
flock -n 9 || exit 0

if [ ! -d "$src/.git" ]; then
    git clone --quiet "$repo" "$src" || { echo "cannot clone $repo"; exit 0; }
fi

# A new run when there is none to resume.
if [ ! -s "$state/current" ]; then
    sha=$(green)
    [ -n "$sha" ] || { echo "no green dev commit found (GitHub API unavailable?)"; exit 0; }
    git -C "$src" fetch --quiet origin dev || { echo "cannot fetch dev"; exit 0; }
    code=$(git -C "$src" log -1 --format=%H "$sha" -- . ':(exclude)benchmarks')
    [ -n "$code" ] || { echo "${sha:0:12} is not on dev"; exit 0; }
    force=false
    [ -e "$state/force" ] && force=true
    if ! $force; then
        [ "$code" = "$(cat "$state/failed-code" 2> /dev/null)" ] && exit 0
        if [ "$code" = "$(cat "$state/last-code" 2> /dev/null)" ] \
            && [ $(($(date +%s) - $(cat "$state/last-finished" 2> /dev/null || echo 0))) -lt "$max_age" ]; then
            exit 0
        fi
    fi
    if ! bench_free || waiting; then
        echo "new run for ${code:0:12} waits: the bench is busy ($(owner))"
        exit 0
    fi
    dir=$out/runs/$(date -u +%Y%m%dT%H%M%SZ)-${code:0:12}
    install -d "$dir/steps" "$dir/logs"
    echo "$sha" > "$dir/sha"
    echo "$code" > "$dir/code"
    echo "$dir" > "$state/current"
    rm -f "$state/force"
    echo "new run ${dir##*/} for dev ${sha:0:12}"
fi
dir=$(cat "$state/current")
sha=$(cat "$dir/sha")
code=$(cat "$dir/code")
id=${dir##*/}
stamp=${id%%-*}

# Builds the run's commit while holding the lock (the build would disturb a measurement);
# stops as soon as somebody waits for the lock, cargo goes on from there next time.
build() {
    exec 8>> "$lockfile"
    flock -n 8 || { exec 8>&-; return 2; }
    echo "soulshale-bench-auto: building ${code:0:12} (stops when you wait) since $(date -u '+%Y-%m-%d %H:%M UTC')" \
        > /run/soulshale-bench.owner
    if [ "$(du -sk "$src/target" 2> /dev/null | cut -f1)" -gt "$target_max_kib" ] 2> /dev/null; then
        rm -rf "$src/target"
    fi
    setsid nice -n 19 ionice -c 3 bash -ec '
        cd "$1"
        git checkout --quiet --force --detach "$2"
        rustup toolchain install --profile minimal > /dev/null
        cargo build --locked -q -p xtask
        cargo build --locked --profile release-fast -p loadbot -p soulshale -p soulshale-proxy
        cargo build --locked --profile release-fast -p soulshale-server --example chunk_bench
        # What `cargo xtask loadtest` builds (other features than with the proxy).
        cargo build --locked --profile release-fast -p loadbot -p soulshale
    ' build "$src" "$sha" > "$dir/logs/build.log" 2>&1 &
    local pid=$! rc
    while kill -0 "$pid" 2> /dev/null; do
        if waiting; then
            kill -TERM -- "-$pid" 2> /dev/null
            wait "$pid"
            exec 8>&-
            return 2
        fi
        sleep 5
    done
    wait "$pid"
    rc=$?
    exec 8>&-
    return "$rc"
}
started=$SECONDS
build
case $? in
    0) [ $((SECONDS - started)) -gt 30 ] && echo "built ${code:0:12} in $((SECONDS - started)) s" ;;
    2) echo "yielding: the bench is wanted ($(owner)); resuming later"; exit 0 ;;
    *)
        echo "FAILED: ${code:0:12} does not build, see $dir/logs/build.log; skipped until dev moves on"
        tail -n 30 "$dir/logs/build.log"
        echo "$code" > "$state/failed-code"
        rm -f "$state/current"
        exit 1
        ;;
esac

# The steps of the run, fixed when it starts.
if [ ! -s "$dir/steps.txt" ]; then
    xtask bench list | while read -r name rest; do
        servers=$(sed -n 's/.*(\(.*\))$/\1/p' <<< "$rest" | tr -d ' ' | tr , ' ')
        for server in $servers; do echo "bench $name $server"; done
        if [[ $weak_scenarios == *" $name "* ]]; then
            for server in $servers; do echo "weak $name $server"; done
        fi
    done > "$dir/steps.tmp.all"
    # The 1c1g steps after the 4c8g ones.
    { grep '^bench ' "$dir/steps.tmp.all"; grep '^weak ' "$dir/steps.tmp.all"; } > "$dir/steps.tmp"
    rm -f "$dir/steps.tmp.all"
    echo loadtest >> "$dir/steps.tmp"
    mv "$dir/steps.tmp" "$dir/steps.txt"
    touch "$dir/done.txt"
fi
total=$(wc -l < "$dir/steps.txt")
while :; do
    done_n=$(wc -l < "$dir/done.txt")
    [ "$done_n" -lt "$total" ] || break
    step=$(sed -n "$((done_n + 1))p" "$dir/steps.txt")
    if ! bench_free || waiting; then
        echo "yielding after $done_n of $total steps: the bench is wanted ($(owner)); resuming later"
        exit 0
    fi
    started=$SECONDS
    read -r kind name server <<< "$step"
    if [ "$kind" = bench ] || [ "$kind" = weak ]; then
        limits=()
        steps_dir=$dir/steps
        if [ "$kind" = weak ]; then
            limits=(--limits "$weak_limits")
            steps_dir=$dir/steps-$weak_limits
        fi
        # (only where the run's xtask knows --repeat)
        if [[ $repeat_scenarios == *" $name "* ]] && grep -q -- '"--repeat"' "$src/xtask/src/bench.rs"; then
            limits+=(--repeat "$repeat_runs")
        fi
        log=$dir/logs/$kind-$name-$server.log
        xtask bench "$name" --servers "$server" "${limits[@]}" > "$log" 2>&1
        rc=$?
        file=$(sed -n 's/^wrote \(.*\/results\.json\)$/\1/p' "$log" | tail -n 1)
        if [ -n "$file" ] && [ -f "$file" ]; then
            install -d "$steps_dir"
            cp "$file" "$steps_dir/$name-$server.json"
            rm -rf "$(dirname "$file")"
        fi
    else
        xtask loadtest --steps "$loadtest_steps" > "$dir/logs/loadtest.log" 2>&1
        rc=$?
    fi
    printf '%s\t%s\t%s\n' "$step" "$rc" "$((SECONDS - started))" >> "$dir/done.txt"
    echo "step $((done_n + 1))/$total $step: exit $rc after $((SECONDS - started)) s"
done

# The whole run: the steps merged into one results.json, rendered with the history kept here
# (`cargo xtask bench publish`); the 1c1g steps likewise into results-1c1g.json with their own
# history (benchmarks-1c1g), never mixed with the fixed profile.
render() { # <steps dir> <results file> <history dir> <copy suffix>
    jq -s --arg date "$stamp" 'reduce .[] as $r ({}; . * $r) | .date = $date' "$1"/*.json > "$2"
    [ -d "$3" ] || cp -a "$src/benchmarks" "$3"
    rsync -a --delete "$3/" "$src/benchmarks/"
    if xtask bench publish "$2" > "$dir/logs/publish$4.log" 2>&1; then
        rsync -a --delete "$src/benchmarks/" "$3/"
        cp "$3/README.md" "$dir/README$4.md"
        cp "$3/results/latest.json" "$dir/latest$4.json"
        cp "$3/results/history.json" "$dir/history$4.json"
    else
        echo "rendering $2 failed, see $dir/logs/publish$4.log"
    fi
    git -C "$src" checkout --quiet -- benchmarks
    git -C "$src" clean -fdq -- benchmarks
}
if compgen -G "$dir/steps/*.json" > /dev/null; then
    render "$dir/steps" "$dir/results.json" "$out/benchmarks" ""
    if compgen -G "$dir/steps-$weak_limits/*.json" > /dev/null; then
        render "$dir/steps-$weak_limits" "$dir/results-$weak_limits.json" \
            "$out/benchmarks-$weak_limits" "-$weak_limits"
    fi
    ln -sfn "runs/$id" "$out/latest.tmp" && mv -T "$out/latest.tmp" "$out/latest"
    chown -R soulshale:soulshale "$dir"
    echo "finished ${id}: $(grep -c . "$dir/done.txt") steps, $(awk -F'\t' '$2 != 0' "$dir/done.txt" | wc -l) failed; results in $dir"
else
    echo "finished ${id} without results: every step failed, see $dir/logs"
fi
echo "$code" > "$state/last-code"
date +%s > "$state/last-finished"
rm -f "$state/current"

# Bounded disk use: raw data of older runs, very old runs, raw per-server files of xtask bench.
ls -1d "$out"/runs/*/ 2> /dev/null | sort -r | tail -n +$((keep_raw + 1)) \
    | while read -r d; do rm -rf "$d/steps" "$d/steps-$weak_limits" "$d/logs"; done
find "$out/runs" -mindepth 1 -maxdepth 1 -type d -mtime +"$keep_days" -exec rm -rf {} +
find /opt/soulshale/bench/suite -mindepth 1 -maxdepth 1 -type d -mtime +"$suite_days" -exec rm -rf {} +
exit 0
EOF
write_if_changed /etc/systemd/system/soulshale-bench-auto.service <<'EOF'
[Unit]
Description=Benchmark series of the newest green dev when the bench is free (soulshale-bench-auto)
After=network-online.target
Wants=network-online.target
[Service]
Type=oneshot
ExecStart=/usr/local/bin/soulshale-bench-auto tick
# A whole series takes hours; the timer starts no second one while this runs.
TimeoutStartSec=infinity
EOF
write_if_changed /etc/systemd/system/soulshale-bench-auto.timer <<'EOF'
[Unit]
Description=Resume or start the benchmark series every 10 minutes (soulshale-bench-auto)
[Timer]
OnBootSec=5min
OnCalendar=*:0/10
AccuracySec=10s
[Install]
WantedBy=timers.target
EOF
install -d /etc/systemd/system/soulshale-bench-auto.timer.d
write_if_changed /etc/systemd/system/soulshale-bench-auto.timer.d/night-only.conf <<'EOF'
# User 28.11: full benchmark suite only at night (22:00-06:59 Europe/Berlin); daytime is for short developer runs.
[Timer]
OnBootSec=
OnCalendar=
OnCalendar=*-*-* 22..23,00..06:00/10:00 Europe/Berlin
EOF
    systemctl daemon-reload
    if [ "${SOULSHALE_BENCH_AUTO:-on}" = off ]; then
        # Stops only the timer: a series already running finishes its current tick.
        systemctl disable --quiet --now soulshale-bench-auto.timer
        echo "soulshale-bench-auto.timer off (the nightly series runs on another benchmark machine)"
    else
        systemctl enable --quiet --now soulshale-bench-auto.timer
    fi
    echo "== done (role bench)"
    exit 0
fi

echo "== proxy (soulshale-proxy on 30010; Paper with modern forwarding on 30011)"
for port in 30001 30002 30040; do
    install -d "/etc/systemd/system/soulshale@$port.service.d"
    write_if_changed "/etc/systemd/system/soulshale@$port.service.d/proxy.conf" <<'EOF'
[Service]
EnvironmentFile=/etc/soulshale-test/proxy-backend.env
EOF
done

echo "== Bedrock (UDP 30019 in front of Soulshale 30001)"
install -d /etc/systemd/system/soulshale@30001.service.d
write_if_changed /etc/systemd/system/soulshale@30001.service.d/bedrock.conf <<'EOF'
[Service]
Environment=SOULSHALE_BEDROCK__ENABLED=true
Environment=SOULSHALE_BEDROCK__PORT=30019
EOF

# Paper behind the proxy: offline mode in server.properties, identities from the proxy.
install -d -o minecraft -g minecraft /opt/paper-proxy /opt/paper-proxy/config
ln -sfn "$jar" /opt/paper-proxy/paper.jar
echo "eula=true" > /opt/paper-proxy/eula.txt
props=/opt/paper-proxy/server.properties
touch "$props"
set_prop() {
    if grep -q "^$1=" "$props"; then
        sed -i "s|^$1=.*|$1=$2|" "$props"
    else
        echo "$1=$2" >> "$props"
    fi
}
set_prop server-port 30011
set_prop online-mode false
set_prop white-list true
set_prop enforce-whitelist true
set_prop motd "Soulshale test: Paper behind the proxy"
set_prop enable-rcon true
set_prop rcon.port 25577
set_prop rcon.password "$rcon_password"
cp /opt/paper/whitelist.json /opt/paper/ops.json /opt/paper-proxy/
global=/opt/paper-proxy/config/paper-global.yml
[ -f "$global" ] || cp /opt/paper/config/paper-global.yml "$global"
sed -i "/^  velocity:/,/^  [a-z]/{s/^    enabled: .*/    enabled: true/;s/^    online-mode: .*/    online-mode: true/;s/^    secret: .*/    secret: '$secret'/}" "$global"
chown -R minecraft:minecraft /opt/paper-proxy
write_if_changed /etc/systemd/system/paper-proxy.service <<'EOF'
[Unit]
Description=Paper behind soulshale-proxy (modern forwarding, port 30011)
After=network-online.target
[Service]
User=minecraft
WorkingDirectory=/opt/paper-proxy
ExecStart=/usr/bin/java -Xms512M -Xmx1536M -jar paper.jar --nogui
Restart=always
RestartSec=5
[Install]
WantedBy=multi-user.target
EOF

install -d -o soulshale -g soulshale /opt/soulshale-proxy
install -m 600 -o soulshale -g soulshale /etc/soulshale-test/forwarding.secret \
    /opt/soulshale-proxy/forwarding.secret
proxy_config_changed=$(write_if_changed /opt/soulshale-proxy/proxy.toml <<'EOF'
# soulshale-proxy on the test server. Installed by scripts/testserver/provision.sh.
bind = "0.0.0.0:30010"
online-mode = true
motd = "Soulshale test: proxy (/server to switch)"
max-players = 100
forwarding-secret-file = "forwarding.secret"
try = ["soulshale", "import", "paper"]

[servers]
soulshale = "127.0.0.1:30001"
import = "127.0.0.1:30002"
paper = "127.0.0.1:30011"
# Plugin test server: not in `try`, players switch with /server plugins.
plugins = "127.0.0.1:30040"

[permissions]
server = ["*"]
glist = ["*"]

# Bedrock players join the proxy's network on UDP 30020.
[bedrock]
enabled = true
bind = "0.0.0.0:30020"
EOF
)
[ -z "$proxy_config_changed" ] || echo "$proxy_config_changed"
# The proxy's console (stdin) is a FIFO like the instances': `soulshale-console proxy <command>`.
proxy_socket_changed=$(write_if_changed /etc/systemd/system/soulshale-proxy-console.socket <<'EOF'
[Unit]
Description=Console FIFO of soulshale-proxy
[Socket]
ListenFIFO=/run/soulshale-console/proxy
SocketMode=0600
RemoveOnStop=true
Service=soulshale-proxy.service
EOF
)
proxy_service_changed=$(write_if_changed /etc/systemd/system/soulshale-proxy.service <<'EOF'
[Unit]
Description=soulshale-proxy on port 30010
After=network-online.target soulshale-proxy-console.socket
Wants=network-online.target
Requires=soulshale-proxy-console.socket
[Service]
User=soulshale
Group=soulshale
WorkingDirectory=/opt/soulshale-proxy
ExecStart=/opt/soulshale-proxy/soulshale-proxy
Sockets=soulshale-proxy-console.socket
StandardInput=socket
StandardOutput=journal
StandardError=journal
Environment=RUST_BACKTRACE=1
Restart=always
RestartSec=5
LimitNOFILE=65536
MemoryMax=1G
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/opt/soulshale-proxy
[Install]
WantedBy=multi-user.target
EOF
)
proxy_unit_changed=$proxy_socket_changed$proxy_service_changed
[ -z "$proxy_socket_changed" ] || echo "$proxy_socket_changed"
[ -z "$proxy_service_changed" ] || echo "$proxy_service_changed"
write_if_changed /usr/local/bin/soulshale-proxy-deploy 755 <<'EOF'
#!/usr/bin/env bash
# Usage: soulshale-proxy-deploy < soulshale-proxy-binary
# Installs the binary as /opt/soulshale-proxy/soulshale-proxy and (re)starts the proxy.
# Only soulshale-autodeploy (SOULSHALE_DEPLOY_AUTO=1) deploys here: the proxy follows dev.
# Installed by scripts/testserver/provision.sh.
set -euo pipefail
if [ "${SOULSHALE_DEPLOY_AUTO:-}" != 1 ]; then
    echo "the proxy runs the newest green dev (soulshale-autodeploy): land on dev instead" >&2
    exit 2
fi
dir=/opt/soulshale-proxy
tmp=$(mktemp -p "$dir" .proxy.XXXXXX)
cat > "$tmp"
[ -s "$tmp" ] || { rm -f "$tmp"; echo "no binary on stdin" >&2; exit 2; }
chmod 755 "$tmp"
chown soulshale:soulshale "$tmp"
mv -f "$tmp" "$dir/soulshale-proxy"
systemctl enable --quiet soulshale-proxy.service
systemctl restart soulshale-proxy.service
sleep 1
systemctl --no-pager --lines=10 status soulshale-proxy.service || true
EOF

echo "== session recording (Soulshale 30001 and 30100, #152)"
# Every session of the players on 30001 and 30100 is recorded (world snapshot + packets) for
# replays against Vanilla (`cargo xtask parity replay 30001:latest`). soulshale-disk-guard prunes
# old sessions.
recording_ports=(30001 30100)
# soulshale-test2 copies the recordings for its nightly replay (#257) with its own key, which
# may only read them (rrsync -ro): /srv/soulshale-recordings/<port> is a read-only bind mount of
# the recordings of each recorded instance (rrsync refuses links out of its folder).
# `cargo xtask testserver provision` passes the key.
install -d -m 755 /srv/soulshale-recordings
for port in "${recording_ports[@]}"; do
    install -d -o soulshale -g soulshale "/opt/soulshale/$port" "/opt/soulshale/$port/recordings"
    [ -L "/srv/soulshale-recordings/$port" ] && rm "/srv/soulshale-recordings/$port"
    mount_unit=$(systemd-escape -p --suffix=mount "/srv/soulshale-recordings/$port")
    write_if_changed "/etc/systemd/system/$mount_unit" <<EOF
[Unit]
Description=Session recordings of Soulshale $port for the nightly replay (read-only)
[Mount]
What=/opt/soulshale/$port/recordings
Where=/srv/soulshale-recordings/$port
Type=none
Options=bind,ro
[Install]
WantedBy=multi-user.target
EOF
    systemctl daemon-reload
    systemctl enable --quiet --now "$mount_unit"
done
if [ -n "${SOULSHALE_RECORDINGS_READER:-}" ]; then
    reader="restrict,command=\"/usr/bin/rrsync -ro /srv/soulshale-recordings\" $SOULSHALE_RECORDINGS_READER"
    install -d -m 700 /root/.ssh
    touch /root/.ssh/authorized_keys
    if ! grep -qxF "$reader" /root/.ssh/authorized_keys; then
        sed -i '/ soulshale-test2-recordings$/d' /root/.ssh/authorized_keys
        echo "$reader" >> /root/.ssh/authorized_keys
        echo "updated /root/.ssh/authorized_keys (recordings reader)"
    fi
fi
install -d /etc/systemd/system/soulshale@30001.service.d
write_if_changed /etc/systemd/system/soulshale@30001.service.d/session-recording.conf <<'EOF'
[Service]
Environment=SOULSHALE_DEBUG__SESSION_RECORDING=true
EOF
systemctl daemon-reload

echo "== chunk generation test server (Soulshale 30030: flight, no movement checks)"
# Players fly fast through new terrain to test chunk generation and loading: the server never
# teleports them back ("moved too quickly") and never kicks them for flying.
install -d /etc/systemd/system/soulshale@30030.service.d
write_if_changed /etc/systemd/system/soulshale@30030.service.d/chunk-test.conf <<'EOF'
[Service]
Environment=SOULSHALE_MOVEMENT__TOO_FAST_CHECK=false
Environment=SOULSHALE_MOVEMENT__ELYTRA_TOO_FAST_CHECK=false
Environment=SOULSHALE_MOVEMENT__WRONG_MOVEMENT_CHECK=false
Environment=SOULSHALE_MOVEMENT__FLYING_KICK=false
EOF
install -d -o soulshale -g soulshale /opt/soulshale/30030
props30030=/opt/soulshale/30030/server.properties
[ -f "$props30030" ] || install -o soulshale -g soulshale -m 644 /dev/null "$props30030"
for kv in allow-flight=true view-distance=16 simulation-distance=10 spawn-protection=0; do
    grep -q "^${kv%%=*}=" "$props30030" && sed -i "s|^${kv%%=*}=.*|$kv|" "$props30030" \
        || echo "$kv" >> "$props30030"
done

echo "== public test server (Soulshale 30100: friends, session recording, #375)"
# Public: no whitelist, survival, difficulty normal, a world of its own (random seed, Anvil), profile
# vanilla so its recorded sessions replay against Vanilla. The test accounts keep OP 4 (ops.json
# from Paper) but are not forced into creative mode here. Tighter limits than the other
# instances, so a crowd of players cannot starve them (4 cores, 10 GiB on this machine).
install -d /etc/systemd/system/soulshale@30100.service.d
write_if_changed /etc/systemd/system/soulshale@30100.service.d/public.conf <<'EOF'
[Service]
Environment=SOULSHALE_DEBUG__SESSION_RECORDING=true
# Session recordings need the world in Vanilla's region files.
Environment=SOULSHALE_STORAGE__WORLD_FORMAT=anvil
# Replaces the unit's ExecStartPre (testserver-creative): nobody is forced into creative here.
ExecStartPre=
MemoryMax=1536M
MemorySwapMax=0
CPUQuota=150%
CPUWeight=50
IOWeight=50
EOF
install -d -o soulshale -g soulshale /opt/soulshale/30100
props30100=/opt/soulshale/30100/server.properties
[ -f "$props30100" ] || install -o soulshale -g soulshale -m 644 /dev/null "$props30100"
for kv in white-list=false enforce-whitelist=false gamemode=survival force-gamemode=false \
    difficulty=normal view-distance=10 simulation-distance=10; do
    grep -q "^${kv%%=*}=" "$props30100" && sed -i "s|^${kv%%=*}=.*|$kv|" "$props30100" \
        || echo "$kv" >> "$props30100"
done
# Two lines with legacy colour codes, escaped for server.properties (\u00A7 = section sign):
# "✦ Soulshale ✦ Vanilla Minecraft, written in Rust" (gold, the name bold yellow) and
# "Public test · sessions recorded anonymously" (grey and aqua). Both fit the server list.
motd30100='\u00A76\u2726 \u00A7e\u00A7lSoulshale\u00A76 \u2726 Vanilla Minecraft, written in Rust\n\u00A77Public test \u00A78\u00B7 \u00A7bsessions recorded anonymously'
if ! grep -qxF "motd=$motd30100" "$props30100"; then
    sed -i '/^motd=/d' "$props30100"
    printf 'motd=%s\n' "$motd30100" >> "$props30100"
fi
# Configuration and data cache like 30001, without its test bot.
if [ ! -f /opt/soulshale/30100/soulshale.toml ] && [ -f /opt/soulshale/30001/soulshale.toml ]; then
    grep -v '^test-bots' /opt/soulshale/30001/soulshale.toml > /opt/soulshale/30100/soulshale.toml
    chown soulshale:soulshale /opt/soulshale/30100/soulshale.toml
fi
if [ ! -d /opt/soulshale/30100/cache ] && [ -d /opt/soulshale/30001/cache ]; then
    cp -a /opt/soulshale/30001/cache /opt/soulshale/30100/cache
fi
# Every player who joins gets a short info in chat (soulshale-join-notice@<port>, see below).
rm -rf /etc/soulshale-test/join-notice

echo "== terrain self-check (Soulshale 30001, 30002, 30030 and 30100, #367)"
# Every 32nd generated chunk is built a second time on its own and compared; a difference logs
# "Terrain self-check: chunk X, Z differs in N blocks". Costs about 1/32 of the terrain stage, only
# while chunks are generated. `soulshale-autodeploy status` counts the lines of the last 24 h.
# Takes effect with the next restart (the next deploy).
for port in 30001 30002 30030 30100; do
    install -d "/etc/systemd/system/soulshale@$port.service.d"
    write_if_changed "/etc/systemd/system/soulshale@$port.service.d/verify-terrain.conf" <<'EOF'
[Service]
Environment=SOULSHALE_VERIFY_TERRAIN=32
EOF
done
systemctl daemon-reload

echo "== replay viewer (Soulshale 30101: watch recorded sessions, #386)"
# Whitelisted test accounts (OP 4) watch the recorded sessions of 30100 and 30001 as spectators:
# `/soulshale replay load <n>` copies a recording's world snapshot into the world `replay` and
# plays it tick by tick (profile vanilla) with the recorded players as p0, p1, ...
# soulshale-replays-sync (every 15 min) copies new finished recordings into the library
# /var/lib/soulshale-replays/<port>-<start>/ (never touching the originals) with info.json (players,
# length, packets, replay verdict of soulshale-test2's nightly, marked) and index.tsv; it deletes
# the oldest unprotected copies over SOULSHALE_REPLAYS_MAX_GIB (20) or from 80 % disk use (keeping
# the newest 10); copies with a divergence or a mark (the disk guard's markers, #384) stay.
# Deletions go to the disk guard's log.
install -d -m 755 /var/lib/soulshale-replays /var/lib/soulshale-replays/verdicts
install -d /etc/systemd/system/soulshale@30101.service.d
write_if_changed /etc/systemd/system/soulshale@30101.service.d/replay.conf <<'EOF'
[Service]
Environment=SOULSHALE_DEBUG__REPLAY_LIBRARY=/var/lib/soulshale-replays
# Recordings are Anvil snapshots: the replay world stays in Vanilla's region files.
Environment=SOULSHALE_STORAGE__WORLD_FORMAT=anvil
# Replaces the unit's ExecStartPre (testserver-creative): viewers are spectators.
ExecStartPre=
EOF
install -d -o soulshale -g soulshale /opt/soulshale/30101
props30101=/opt/soulshale/30101/server.properties
[ -f "$props30101" ] || install -o soulshale -g soulshale -m 644 /dev/null "$props30101"
for kv in white-list=true enforce-whitelist=true gamemode=spectator force-gamemode=false \
    difficulty=normal level-type=minecraft:flat generate-structures=false spawn-protection=0 \
    view-distance=10 simulation-distance=10 'motd=Soulshale replay viewer'; do
    grep -q "^${kv%%=*}=" "$props30101" && sed -i "s|^${kv%%=*}=.*|$kv|" "$props30101" \
        || echo "$kv" >> "$props30101"
done
if [ ! -f /opt/soulshale/30101/soulshale.toml ] && [ -f /opt/soulshale/30001/soulshale.toml ]; then
    grep -v '^test-bots' /opt/soulshale/30001/soulshale.toml > /opt/soulshale/30101/soulshale.toml
    chown soulshale:soulshale /opt/soulshale/30101/soulshale.toml
fi
if [ ! -d /opt/soulshale/30101/cache ] && [ -d /opt/soulshale/30001/cache ]; then
    cp -a /opt/soulshale/30001/cache /opt/soulshale/30101/cache
fi
# soulshale-test2 writes the summaries of its session replays into verdicts/ with its own key,
# which may only write there (rrsync -wo); `cargo xtask testserver provision` passes the key.
if [ -n "${SOULSHALE_VERDICTS_WRITER:-}" ]; then
    writer="restrict,command=\"/usr/bin/rrsync -wo /var/lib/soulshale-replays/verdicts\" $SOULSHALE_VERDICTS_WRITER"
    install -d -m 700 /root/.ssh
    touch /root/.ssh/authorized_keys
    if ! grep -qxF "$writer" /root/.ssh/authorized_keys; then
        sed -i '/ soulshale-test2-verdicts$/d' /root/.ssh/authorized_keys
        echo "$writer" >> /root/.ssh/authorized_keys
        echo "updated /root/.ssh/authorized_keys (replay verdicts writer)"
    fi
fi
write_if_changed /usr/local/bin/soulshale-replays-sync 755 <<'EOF'
#!/usr/bin/env python3
"""Usage: soulshale-replays-sync [--dry-run] (soulshale-replays-sync.timer, every 15 min)

Copies the finished session recordings of Soulshale 30100 and 30001 into the library of the
replay viewer 30101 (/var/lib/soulshale-replays/<port>-<start>/), never changing the originals;
a recording written to in the last 10 minutes still runs, one without world/ is still converted.
Writes info.json per copy (source, start, players, ticks, packets, size, verdict and
divergence_tick from the nightly replay summaries in verdicts/, marked) and index.tsv.
Retention: the oldest copies go while the library is over SOULSHALE_REPLAYS_MAX_GIB (20) or the
disk is 80 % full, always keeping the newest 10; a copy with a divergence or a mark (keep, KEEP,
marked*, mark.json, "marked": true in meta.json, at the copy or the original) is never deleted.
Installed by scripts/testserver/provision.sh."""
import json, os, re, shutil, sys, time

LIB = "/var/lib/soulshale-replays"
SOURCES = {"30100": "/opt/soulshale/30100/recordings", "30001": "/opt/soulshale/30001/recordings"}
NAME = re.compile(r"^\d{4}-\d\d-\d\d_\d\d-\d\d-\d\d$")
MAX = float(os.environ.get("SOULSHALE_REPLAYS_MAX_GIB", "20")) * 2**30
DISK, KEEP_NEWEST = 80, 10
GUARD_LOG = "/var/log/soulshale-disk-guard.log"
dry = "--dry-run" in sys.argv


def size(d):
    return sum(os.path.getsize(os.path.join(r, f)) for r, _, fs in os.walk(d) for f in fs)


def marked(d):
    if not os.path.isdir(d):
        return False
    for f in os.listdir(d):
        if f in ("keep", "KEEP", "mark.json") or f.startswith("marked"):
            return True
    try:
        return json.load(open(os.path.join(d, "meta.json"))).get("marked") is True
    except (OSError, ValueError):
        return False


def running(d):
    newest = max((os.path.getmtime(os.path.join(d, f)) for f in os.listdir(d)), default=0)
    return time.time() - newest < 600


def counts(d):
    players, ticks, packets = set(), 0, 0
    with open(os.path.join(d, "packets.jsonl"), errors="replace") as f:
        for line in f:
            try:
                e = json.loads(line)
            except ValueError:
                continue
            ticks = max(ticks, e.get("tick", 0))
            if "join" in e:
                players.add(e["join"])
            else:
                packets += 1
    return len(players), ticks, packets


def verdicts():
    """start -> (text, first divergence tick) from the summaries of the nightly replay."""
    out = {}
    vdir = os.path.join(LIB, "verdicts")
    for name in sorted(os.listdir(vdir)) if os.path.isdir(vdir) else []:
        for line in open(os.path.join(vdir, name), errors="replace"):
            m = re.match(r"\|\s*session_(\d{4})_(\d\d)_(\d\d)_(\d\d)_(\d\d)_(\d\d)\S*\s*\|\s*(.*?)\s*\|\s*$", line)
            if not m:
                continue
            start = "{}-{}-{}_{}-{}-{}".format(*m.groups()[:6])
            text = m.group(7)
            d = re.match(r"diverges at tick (\d+)", text)
            old = out.get(start)
            tick = int(d.group(1)) if d else None
            if old and old[1] is not None and (tick is None or old[1] < tick):
                continue
            out[start] = (text, tick)
    return out


def disk_used():
    st = os.statvfs(LIB)
    return 100 * (1 - st.f_bavail / st.f_blocks)


def main():
    os.makedirs(LIB, exist_ok=True)
    for port, src in SOURCES.items():
        for name in sorted(os.listdir(src)) if os.path.isdir(src) else []:
            d, dest = os.path.join(src, name), os.path.join(LIB, f"{port}-{name}")
            if not NAME.match(name) or os.path.exists(dest):
                continue
            if not os.path.isdir(os.path.join(d, "world")) or not os.path.isfile(os.path.join(d, "packets.jsonl")) or running(d):
                continue
            if dry:
                print(f"would copy {d}")
                continue
            tmp = dest + ".tmp"
            shutil.rmtree(tmp, ignore_errors=True)
            shutil.copytree(d, tmp)
            os.rename(tmp, dest)
            print(f"copied {d} -> {dest}")
    known = verdicts()
    entries = []
    for id in sorted(os.listdir(LIB)):
        d = os.path.join(LIB, id)
        m = re.match(r"^(\d+)-(.+)$", id)
        if not m or not os.path.isfile(os.path.join(d, "packets.jsonl")):
            continue
        port, start = m.groups()
        path = os.path.join(d, "info.json")
        try:
            info = json.load(open(path))
        except (OSError, ValueError):
            players, ticks, packets = counts(d)
            info = {"source": port, "start": start, "players": players, "ticks": ticks,
                    "packets": packets, "size": size(d)}
        old = dict(info)
        verdict, tick = known.get(start, (info.get("verdict"), info.get("divergence_tick")))
        info["verdict"], info["divergence_tick"] = verdict, tick
        info["marked"] = marked(d) or marked(os.path.join(SOURCES.get(port, "/nonexistent"), start))
        if info != old and not dry:
            with open(path + ".tmp", "w") as f:
                json.dump(info, f)
            os.replace(path + ".tmp", path)
        entries.append((start, id, d, info))
    entries.sort()
    # Retention: oldest first, protected ones and the newest stay.
    total = sum(e[3].get("size", 0) for e in entries)
    for start, id, d, info in entries[:-KEEP_NEWEST] if len(entries) > KEEP_NEWEST else []:
        if total <= MAX and disk_used() < DISK:
            break
        if info.get("marked") or info.get("divergence_tick") is not None:
            continue
        why = "over the library limit" if total > MAX else f"disk over {DISK} %"
        if dry:
            print(f"would delete {d} ({why})")
        else:
            shutil.rmtree(d, ignore_errors=True)
            with open(GUARD_LOG, "a") as log:
                log.write(f"{time.strftime('%Y-%m-%d %H:%M:%S UTC', time.gmtime())}\t"
                          f"{info.get('size', 0) // 1024}K\t{d}\treplay library: {why}\tdisk {disk_used():.0f} %\n")
            print(f"deleted {d} ({why})")
        total -= info.get("size", 0)
        entries = [e for e in entries if e[1] != id]
    if not dry:
        with open(os.path.join(LIB, "index.tsv.tmp"), "w") as f:
            f.write("id\tsource\tstart\tplayers\tticks\tpackets\tverdict\tdivergence_tick\tmarked\n")
            for start, id, d, i in reversed(entries):
                if os.path.isdir(d):
                    f.write(f"{id}\t{i['source']}\t{start}\t{i['players']}\t{i['ticks']}\t{i['packets']}\t"
                            f"{i.get('verdict') or ''}\t{i.get('divergence_tick') or ''}\t{i['marked']}\n")
        os.replace(os.path.join(LIB, "index.tsv.tmp"), os.path.join(LIB, "index.tsv"))


main()
EOF
write_if_changed /etc/systemd/system/soulshale-replays-sync.service <<'EOF'
[Unit]
Description=Copy new session recordings into the replay viewer's library (Soulshale 30101)
[Service]
Type=oneshot
Nice=10
IOSchedulingClass=idle
ExecStart=/usr/local/bin/soulshale-replays-sync
EOF
write_if_changed /etc/systemd/system/soulshale-replays-sync.timer <<'EOF'
[Unit]
Description=Copy new session recordings into the replay viewer's library every 15 minutes
[Timer]
OnBootSec=5min
OnUnitActiveSec=15min
[Install]
WantedBy=timers.target
EOF
systemctl daemon-reload
systemctl enable --quiet --now soulshale-replays-sync.timer

echo "== daily world reset of the public server (Soulshale 30100, 05:00 Europe/Berlin)"
# Warns in chat 10 min, 1 min and 10 s ahead, stops the server, archives the world as tar.zst in
# /var/lib/soulshale-world-archive/<port>/ (newest 7 kept, resets.log: time, old and new seed)
# and starts it with a new random seed. Everything outside the world folder stays: recordings/
# (and with it the nightly replay's copy source), ops, whitelist, icon, configuration.
write_if_changed /usr/local/bin/soulshale-world-reset 755 <<'EOF'
#!/usr/bin/env bash
# Usage: soulshale-world-reset <port> [--now]
# Resets the world of Soulshale instance <port>: chat warnings 10 min, 1 min and 10 s ahead
# (left out with --now), clean stop, the world folders archived to
# /var/lib/soulshale-world-archive/<port>/<time>.tar.zst (newest 7 kept), start with a new random
# seed (level-seed empty), a line in resets.log there. Waits for a running soulshale-autodeploy.
# Installed by scripts/testserver/provision.sh.
set -uo pipefail
port=${1:?usage: soulshale-world-reset <port> [--now]}
dir=/opt/soulshale/$port
archive=/var/lib/soulshale-world-archive/$port
install -d -m 750 "$archive"
say() { soulshale-console "$port" "say $*" > /dev/null 2>&1 || true; }
if [ "${2:-}" != --now ]; then
    say "Daily world reset in 10 minutes: the world starts fresh with a new seed."
    sleep 540
    say "Daily world reset in 1 minute."
    sleep 50
    say "Daily world reset in 10 seconds."
    sleep 10
fi
# Never while soulshale-autodeploy builds or restarts the instances (its lock).
exec 9> /var/lib/soulshale-autodeploy/lock
flock -w 1800 9 || { echo "soulshale-autodeploy holds its lock for 30 minutes, no reset" >&2; exit 1; }
level=$(sed -n 's/^level-name=//p' "$dir/server.properties")
level=${level:-world}
old_seed=$(cat "$archive/seed" 2> /dev/null || echo unknown)
systemctl stop "soulshale@$port"
stamp=$(date -u '+%F_%H-%M')
worlds=()
for w in "$level" "${level}_nether" "${level}_the_end"; do
    [ -d "$dir/$w" ] && worlds+=("$w")
done
if [ ${#worlds[@]} -gt 0 ]; then
    if ! tar -C "$dir" -I 'zstd -T2 -10' -cf "$archive/$stamp.tar.zst.part" "${worlds[@]}"; then
        rm -f "$archive/$stamp.tar.zst.part"
        systemctl start "soulshale@$port"
        echo "$(date -u '+%F %T UTC') FAILED: cannot archive the world, nothing reset" >> "$archive/resets.log"
        exit 1
    fi
    mv "$archive/$stamp.tar.zst.part" "$archive/$stamp.tar.zst"
    for w in "${worlds[@]}"; do rm -rf "${dir:?}/$w"; done
fi
sed -i 's/^level-seed=.*/level-seed=/' "$dir/server.properties"
since=$(date '+%F %T')
systemctl start "soulshale@$port"
new_seed=unknown
for _ in $(seq 120); do
    seed=$(journalctl -q -u "soulshale@$port" --since "$since" -o cat \
        | sed -n 's/.*New world: .*seed \(-\{0,1\}[0-9]*\).*/\1/p' | tail -n 1)
    [ -n "$seed" ] && { new_seed=$seed; break; }
    sleep 1
done
echo "$new_seed" > "$archive/seed"
echo "$(date -u '+%F %T UTC') old-seed=$old_seed new-seed=$new_seed archive=$stamp.tar.zst" >> "$archive/resets.log"
ls -1t "$archive"/*.tar.zst 2> /dev/null | tail -n +8 | xargs -r rm -f
EOF
write_if_changed /etc/systemd/system/soulshale-world-reset@.service <<'EOF'
[Unit]
Description=Daily world reset of Soulshale instance %i
[Service]
Type=oneshot
ExecStart=/usr/local/bin/soulshale-world-reset %i
TimeoutStartSec=1h
Nice=10
IOWeight=20
EOF
write_if_changed /etc/systemd/system/soulshale-world-reset@.timer <<'EOF'
[Unit]
Description=Daily world reset of Soulshale instance %i at 05:00 Europe/Berlin
[Timer]
# The reset itself is 10 minutes later, after the chat warnings.
OnCalendar=*-*-* 04:50:00 Europe/Berlin
AccuracySec=1s
[Install]
WantedBy=timers.target
EOF
systemctl daemon-reload
systemctl enable --quiet --now soulshale-world-reset@30100.timer

echo "== join info (soulshale-join-notice@<port>: info in chat for every player who joins)"
# Soulshale has no join message setting yet: a watcher follows the instance's journal and sends
# the info with tellraw through the console: a framed header, aligned rows (version and dev
# commit, update time, profile and distances, the instance's hardware share), notices (daily
# reset, recording with details on hover, how to report bugs) and the links as clickable words.
# All read when the player joins, so it is never stale; every line fits the chat width.
write_if_changed /usr/local/bin/soulshale-join-notice 755 <<'EOF'
#!/usr/bin/env python3
"""Usage: soulshale-join-notice <port> (soulshale-join-notice@<port>.service)

Sends a short welcome (tellraw) to every player who logs in to Soulshale instance <port>:
a framed header, label/value rows (version, update, profile, hardware), notices and the links.
Every line fits the default chat width (320 px; measured with the glyph widths below).
Installed by scripts/testserver/provision.sh."""
import json, os, re, subprocess, sys, threading, time

port = sys.argv[1] if len(sys.argv) > 1 else "30001"
unit = f"soulshale@{port}.service"
LOGIN = re.compile(r"\]: ([.A-Za-z0-9_]{1,17})\[[^\]]*\] logged in with entity id ")
WIDTH = 300  # px; the chat is 320 px wide at the default settings, the rest is slack
# Advance in px of the default font (glyph + 1 px); 6 for everything else in ASCII. Symbols
# outside it come from the Unicode font (9). Bold adds 1 px per character.
NARROW = {" ": 4, "!": 2, "'": 2, ",": 2, ".": 2, ":": 2, ";": 2, "|": 2, "i": 2, "`": 3,
          "l": 3, "\"": 4, "(": 4, ")": 4, "*": 4, "I": 4, "[": 4, "]": 4, "t": 4, "{": 4,
          "}": 4, "<": 5, ">": 5, "f": 5, "k": 5, "@": 7, "~": 7, "·": 2}


def px(text, bold=False):
    return sum(NARROW.get(c, 6 if ord(c) < 128 else 9) + bold for c in text)


def t(text, color="gray", **style):
    return {"text": text, "color": color, **style}


def gap(width, color="gray", strike=False):
    """Components of exactly `width` px of (struck-through) spaces."""
    width = max(width, 12)
    bold = width % 4  # 5 px spaces: 4a + 5b = width
    parts = [t(" " * ((width - 5 * bold) // 4), color, strikethrough=strike)]
    if bold:
        parts.append(t(" " * bold, color, bold=True, strikethrough=strike))
    return parts


def width_of(parts):
    return sum(px(p["text"], p.get("bold", False)) for p in parts)


def rule(middle):
    """A centred line: a gold rule on both sides of `middle` (components)."""
    side = (WIDTH - width_of(middle) - 2 * 4) // 2
    return gap(side, "gold", True) + [t(" ")] + middle + [t(" ")] + gap(side, "gold", True)


def show(prop):
    return subprocess.run(["systemctl", "show", unit, "-p", prop, "--value"],
                          capture_output=True, text=True).stdout.strip()


def props():
    out = {}
    try:
        for line in open(f"/opt/soulshale/{port}/server.properties"):
            k, _, v = line.strip().partition("=")
            out[k] = v
    except OSError:
        pass
    return out


def ago(seconds):
    m = int(seconds // 60)
    if m < 1:
        return "just now"
    if m < 60:
        return f"{m} min ago"
    if m < 48 * 60:
        return f"{m // 60} h ago"
    return f"{m // 1440} days ago"


def message():
    log = subprocess.run(["journalctl", "-q", "-u", unit, "-n", "3000", "-o", "cat"],
                         capture_output=True, text=True).stdout
    m = re.findall(r"Starting Soulshale (\S+) \(Minecraft [^,]+, (\w+)\)", log)
    version, sha = m[-1] if m else ("?", "?")
    try:
        mtime = os.path.getmtime(f"/opt/soulshale/{port}/soulshale")
        updated = time.strftime("%-d %b %H:%M UTC", time.gmtime(mtime)) + " · " + ago(time.time() - mtime)
    except OSError:
        updated = "?"
    env = show("Environment")
    profile = (re.findall(r"SOULSHALE_PROFILE=(\S+)", env) or ["paper"])[-1]
    cpu = "CPU"
    for line in open("/proc/cpuinfo"):
        if line.startswith("model name"):
            cpu = line.split(":", 1)[1]
            cpu = re.sub(r"\(R\)|\(TM\)|CPU|@.*|\d+-Core Processor|Processor|^\s*(AMD|Intel)", "", cpu)
            cpu = " ".join(cpu.split())
            break
    quota = show("CPUQuotaPerSecUSec")
    cores = float(quota[:-1]) if re.fullmatch(r"[\d.]+s", quota) else os.cpu_count()
    mem = show("MemoryMax")
    ram = f"{int(mem) / 2**30:g} GiB" if mem.isdigit() else "no limit"
    p = props()
    dot = " · "
    public = port == "30100"
    viewer = "SOULSHALE_DEBUG__REPLAY_LIBRARY=" in env

    rows = [("Version", f"{version}{dot}dev {sha}"),
            ("Updated", updated),
            ("Profile", f"{profile}{dot}view {p.get('view-distance', '10')}{dot}sim {p.get('simulation-distance', '10')}"),
            ("Hardware", f"{cpu}{dot}{cores:g} cores{dot}{ram}")]
    indent = 12
    label_w = max(px(label) for label, _ in rows) + 12
    lines = [[t("")],
             rule([t("✦ Soulshale ✦", "gold", bold=True), t(" "),
                   t("Public test server" if public else "Replay viewer" if viewer else "Test server", "gray")])]
    for label, value in rows:
        while px(value) > WIDTH - indent - label_w and len(value) > 4:
            value = value[:-2] + "…"
        lines.append(gap(indent) + [t(label, "gold")] + gap(label_w - px(label)) + [t(value, "white")])
    lines.append([t("")])
    notices = []
    if subprocess.run(["systemctl", "is-enabled", "--quiet", f"soulshale-world-reset@{port}.timer"]).returncode == 0:
        notices.append([t("⟳ ", "gold"), t("World resets daily at 05:00 (Berlin)", "gray")])
    if "SOULSHALE_DEBUG__SESSION_RECORDING=true" in env:
        hover = t("Your gameplay is recorded to replay it against Vanilla\nand find differences. "
                  "No chat, names, UUIDs or\naddresses are stored.", "gray")
        notices.append([t("● ", "red"), t("Sessions recorded anonymously", "gray", underlined=False,
                                               hover_event={"action": "show_text", "value": hover})])
    if viewer:
        def cmd(usage, what):
            c = "/soulshale replay " + usage.split(" ")[0]
            return [t("▶ ", "gold"), t(usage, "yellow", click_event={"action": "suggest_command", "command": c}),
                    t(" " + what, "gray")]
        notices += [[t("▶ ", "gold"), t("Watch recorded sessions as a spectator:", "gray")],
                    cmd("list", "recordings, click to load"),
                    cmd("play · pause · stop", "control"),
                    cmd("speed <x> · seek <mm:ss>", "time"),
                    cmd("follow p0", "go to a player"),
                    cmd("info", "result of the parity replay")]
    issues = "https://github.com/hthoene/soulshale/issues/new/choose"
    notices.append([t("✎ ", "aqua"), t("Found a bug? ", "gray"),
                    t("Report it on GitHub", "aqua", underlined=True,
                      click_event={"action": "open_url", "url": issues},
                      hover_event={"action": "show_text", "value": t(
                          "Opens GitHub issues – please add time, place and what happened",
                          "gray")})])
    for n in notices:
        lines.append(gap(indent) + n)

    def link(word, url):
        return t(word, "aqua", underlined=True,
                 click_event={"action": "open_url", "url": url},
                 hover_event={"action": "show_text", "value": t(url, "gray")})
    lines.append(rule([link("Website", "https://soulshale.org"), t(dot, "dark_gray"),
                       link("Docs", "https://docs.soulshale.org")]))
    lines.append([t("")])
    out = [""]
    for i, line in enumerate(lines):
        out += ([t("\n")] if i else []) + line
    return out, lines


def send(name):
    try:
        out, _ = message()
    except Exception as e:  # never stop the watcher
        print(f"join info for {name}: {e}", file=sys.stderr)
        return
    subprocess.run(["soulshale-console", port, f"tellraw {name} {json.dumps(out, ensure_ascii=False)}"],
                   capture_output=True)


if __name__ == "__main__":
    journal = subprocess.Popen(["journalctl", "-q", "-f", "-n", "0", "-o", "cat", "-u", unit],
                               stdout=subprocess.PIPE, text=True)
    for line in journal.stdout:
        m = LOGIN.search(line)
        if m:
            # The client shows chat once it has loaded the world.
            threading.Timer(3, send, (m.group(1),)).start()
EOF
write_if_changed /etc/systemd/system/soulshale-join-notice@.service <<'EOF'
[Unit]
Description=Info in chat for players who join Soulshale instance %i
After=systemd-journald.service
[Service]
ExecStart=/usr/local/bin/soulshale-join-notice %i
Restart=always
RestartSec=10
MemoryMax=64M
[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload
for port in 30001 30002 30030 30040 30100 30101; do
    systemctl enable --quiet "soulshale-join-notice@$port.service"
    systemctl restart "soulshale-join-notice@$port.service"
done

echo "== tab-list footer (soulshale-footer@<port>: RAM, CPU and session in the player list)"
# Every minute while players are connected, the footer of every player's list shows the
# instance's memory (cgroup memory.current without inactive page cache, vs MemoryMax), its CPU
# over the last minute vs its quota and, where recording is on, the running session (the newest
# recording folder). Sent with `/soulshale tablist` through the console; a build without that
# command just answers with an error, so the timer does nothing until one is deployed. The
# footer is a clientbound packet and the command a console command: session recordings keep
# neither, so replays are not affected.
write_if_changed /usr/local/bin/soulshale-footer 755 <<'EOF'
#!/usr/bin/env python3
"""Usage: soulshale-footer <port> (soulshale-footer@<port>.timer, every minute)

Sets the player-list footer of every player on Soulshale instance <port>: RAM, CPU and the
session recording. Installed by scripts/testserver/provision.sh."""
import json, os, subprocess, sys, time

port = sys.argv[1]
unit = f"soulshale@{port}.service"
state = f"/run/soulshale-footer/{port}"


def show(prop):
    return subprocess.run(["systemctl", "show", unit, "-p", prop, "--value"],
                          capture_output=True, text=True).stdout.strip()


def read(path):
    with open(path) as f:
        return f.read().strip()


def t(text, color="gray"):
    return {"text": text, "color": color}


def connected():
    out = subprocess.run(["ss", "-Htn", "state", "established", f"( sport = :{port} )"],
                         capture_output=True, text=True).stdout
    return bool(out.strip())


def main():
    if subprocess.run(["systemctl", "is-active", "--quiet", unit]).returncode != 0:
        return
    cgroup = "/sys/fs/cgroup" + show("ControlGroup")
    cpu = dict(line.split() for line in read(f"{cgroup}/cpu.stat").splitlines())
    usage, now = int(cpu["usage_usec"]), time.monotonic()
    try:
        last_usage, last_time = map(float, read(state).split())
    except (OSError, ValueError):
        last_usage, last_time = None, None
    os.makedirs(os.path.dirname(state), exist_ok=True)
    with open(state, "w") as f:
        f.write(f"{usage} {now}\n")
    if not connected():
        return
    mem = dict(line.split() for line in read(f"{cgroup}/memory.stat").splitlines())
    used = int(read(f"{cgroup}/memory.current")) - int(mem.get("inactive_file", 0))
    limit = read(f"{cgroup}/memory.max")
    ram = f"{used / 2**20:.0f}" + (f" / {int(limit) / 2**20:.0f} MiB" if limit.isdigit() else " MiB")
    quota, period = read(f"{cgroup}/cpu.max").split()
    cores = f"{int(quota) / int(period):g}" if quota != "max" else f"{os.cpu_count()}"
    parts = [t("RAM ", "gold"), t(ram, "white")]
    if last_usage is not None and usage >= last_usage and 0 < now - last_time < 300:
        load = (usage - last_usage) / 1e6 / (now - last_time)
        parts += [t(" · ", "dark_gray"), t("CPU ", "gold"), t(f"{load:.1f} / {cores} cores", "white")]
    if "SOULSHALE_DEBUG__SESSION_RECORDING=true" in show("Environment"):
        base = f"/opt/soulshale/{port}/recordings"
        try:
            sessions = sorted(d for d in os.listdir(base) if os.path.isdir(f"{base}/{d}"))
        except OSError:
            sessions = []
        if sessions:
            parts += [t(" · ", "dark_gray"), t("Session ", "gold"), t(sessions[-1], "white")]
    footer = json.dumps([""] + parts, ensure_ascii=False)
    subprocess.run(["soulshale-console", port, f"soulshale tablist @a set \"\" {footer}"],
                   capture_output=True)


if __name__ == "__main__":
    main()
EOF
write_if_changed /etc/systemd/system/soulshale-footer@.service <<'EOF'
[Unit]
Description=Player-list footer (RAM, CPU, session) of Soulshale instance %i
[Service]
Type=oneshot
ExecStart=/usr/local/bin/soulshale-footer %i
EOF
write_if_changed /etc/systemd/system/soulshale-footer@.timer <<'EOF'
[Unit]
Description=Player-list footer of Soulshale instance %i every minute
[Timer]
OnCalendar=*-*-* *:*:00
AccuracySec=1s
[Install]
WantedBy=timers.target
EOF
systemctl daemon-reload
for port in 30001 30002 30030 30040 30100 30101; do
    systemctl enable --quiet --now "soulshale-footer@$port.timer"
done

echo "== server icon (the Soulshale logo, 64x64, on every Soulshale test instance)"
# Read at start: an instance shows it after its next restart (deploy). Not on the benchmark
# instance 30901 nor on the Paper servers.
base64 -d > /etc/soulshale-test/server-icon.png <<'EOF'
iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAHsklEQVR4nORba0wUVxQ+d3Z5BKsxUAvyKlqNBgpYo/6oLVrb1MXE
YNI2pvgA1EjqAwEDaFuJkQruIizaaittkcqjsYYoMVHaGHnUNtE2rZS4SVNtjWsNqOWHVgR3dm7PhV0yLCy7szOzu9TvB8ycnbn3
zpn7fffOuedy8JSDg6ccWvAR/j6/do5AoIodcxRyo1LrfwcfgICXce/Shsn9/z4pAaBbsXrbC6A8Hh8JfiZwz7RXah6CF+E1B1C6
lzN/90cmUCglQMLHvAZoD7bo/Zg3Z9cSslcAL8ArDjC3pC/Cjl6Nh8lu3tIJIGyO0TVeAZWhqgNun1sTTQmUYS1rsCqJdVHsENBA
KOyOXtFwG1SCKg6g51KDzFxYITZ+F9YQAnJAoQ+deCBG+MdAVpwfAIWhuANutaSnAeUq8H2/AAoC+8MNIMLOWF1jMygIxRxgPv9u
EoDmMJa4BNQEhXacvGQrNWzKdoC55Z1QoEFleLgJS/PSxGpo2AQY2BejO9ULMuCxA2jrUq15ICobC9iHxYSCT0B7KUBxzPLZn3o6
bHrkgFvfpqcQSo7h7XPBP9BJiZATu7yxAyRCkgO6L6TPtPCcAQ/fAv9EU4BWKIx4o/FPd29wywF3zq4MsWqn7KFA8lDdg8CPgaPF
AAFq1PAPSiJXnu1zdT1xURjBWdxqQgi+dRIDEwrUTCktxNnkSXxp1NlV4zrgztnNIULAo2vohziYgMDnvslZJiVErqzuc36NC9xu
WZuM7vsJDwNgYsGCD7cwWlffOd5FLsftwQII3QkTD/muHp7B7VHA3LLmDF6eBhMCtDlG17DKnSud9oCLhqQRQ13wQNA6xinwc7A2
sraKbRUZ050O204dgGGqwo6DL8Xbz6elsUgNYV61gP/Cwto41NYhHM6KiCdEKHR2g1MH4Md4kECF5kv6OZPtNsYpHFpywU+BkaYc
Me/1G56dbBWAfT06nbuML4KUzrKSoDqxKTa14SjjGPgZcKT6JlpX95nYFigE1KFXZo13n8tRAAtOazMkvSe2+aEeXNdaQrLEBmNW
BLaZuhRtdz9fD108kDAcz/MzPegXBJomnuxUbHguGd/cIXdudtcBARynOeOoBxjy2g6+x/bnVzSY7CeM95zA4ZDt3sRNSgAjzlEP
olPrjzHugY/A6o7R1X8htg3yHtvqbhmSIjhMD1r1idvENhv3roP3MYr3VVkR29zhvRiSQ1j4ZVgp1gPGPcZBPOwH72FM3uPXayVI
hCcxvFF6YOOg1/QAe+IWObwXw9Mg5ig9YFz0hh6wOmJ19cfFNqm8F8PjKC7Tg3ZD0g6xzQt6YHLkfWVm+A6pvBdDVhgbnVDednDe
Qvu5ynrA+D6C91WZEQtx+lsOMiA3jh8AgnC61Thvqt3AuMk4CgoDv9uzkGbDvcuYGTcVv1dOg8xAjRILGVHEInwtNjCOKqsHpAYn
XiPKI9CPdZIokAmlVnJ0beXJ+WKDjasmkA8TH6TZKjYYM6fno4N1oACUW8qiVO+oB/iP6YHL0PQ4GCxjxmu1w5rCeM/qAoWg5Fqe
1lEPGGcZd8FDOOU9US63SenFzFF6MMRdUgNSQaFaLd6LocZqrq5Nn1QgNtg4LEUPTHywdsQcA7t+gVK8F0Od5WwCpWI9sHHYXT1g
8bxRvMd5fimoALXW8z3WAwrcOrV5L4aaCQ2DesDWF+0Gmx587uwGXMM7Gqs7MRxvpIMm5XkvhtoZHWx+UCQ2oB7kwNh60NkdFjIi
4mzMDC9Sg/diqJ7SgsHT/RcN8xbbz53owUOealctWFA9HGM0ZkQuxnn+flAZ3sjp4TgQmi6Uzg2zGxz1gPF+RmrtTfv5J+ujwoAI
Td5on9MKNBxdj93vMiiDcK028JTYwPSAEjgGlHzsyHteY2XXhoMioJc5ga539qvLBIk2fcJqwnGKJEigon24pOC3cbu1MWP6B7ga
/RHIBDrSjH8L82p7ThLwMEHCjp/3RoY8CgnbIwDkIS/lpMgIAnApywqv/jDWj4z32PVZopOcrj+Aw6ZxUqCmJLv6jrwUGUd8X5Y4
k9cQA5GXJNUdqOUTXs43jcjvq9wYHcpZ+Wv4qiLAQ2CPbQKNUJhfc9ftJClJk4tXd3exgt9uP5CYQjnwNE0u4gmvZRx/XWwkVv6U
pw+Pb7yTo0JO3lf3JKfJedTVluzq6qB9XYk4xLE4vCeZmsvaDMnF9pOqjAh2vAwkAh3Wi3+2PYjrmZ/rwcMzyE6V/bEyPvQJrynD
hmxClZPi0EE96Lx2F6TyHpfoeWz5EdA83pf/5QPfpMo6oqP8xSQrJYdRJKUkS3dfNd0FKV0fr23nOD47t+a+fyRLO6KjPDHNSqEC
HeFWuvyv6AC3QOkN1J2d+cd7FM1NUHymlVLQ1Rwd/DgBG1zMNjuAfGAZQrFmSk+C0g/PoOqWmVZ9UjQhlKXSO90y47QHINGxuzdo
ecvunIbeibVlxhEd+vhFVtBU48LqqE1TYzmADWsgkM35J7pV3zTllQ0OKUWmK0sfd80nIGzE99rj/Er2G93IhjVvPDyD1zdOslVl
CwkqIRS2siiPrQcMTl8tnLW0qOb+/3PjpCMu6ZPm8ASqfkEHWK10S0Fdz1/gA/jMAf6Cp373+H8AAAD//xpT4zwAAAAGSURBVAMA
ckH2SDztaxcAAAAASUVORK5CYII=
EOF
for dir in /opt/soulshale/30[0-9][0-9][0-9]; do
    [ "${dir##*/}" = 30901 ] && continue
    cmp -s /etc/soulshale-test/server-icon.png "$dir/server-icon.png" \
        || install -o soulshale -g soulshale -m 644 /etc/soulshale-test/server-icon.png "$dir/server-icon.png"
done

echo "== plugin test server (Soulshale 30040: native example plugins and the Bukkit layer, #192)"
# Profile paper; the layer's JVM (libjvm of JDK 25) runs inside the server process. Only this
# instance has plugins/bukkit: every other instance stays without JVM.
install -d /etc/systemd/system/soulshale@30040.service.d
write_if_changed /etc/systemd/system/soulshale@30040.service.d/plugins.conf <<'EOF'
[Service]
Environment=SOULSHALE_PROFILE=paper
Environment=JAVA_HOME=/usr/lib/jvm/java-25-openjdk-amd64
# Room for the JVM next to the server.
MemoryMax=4G
EOF
install -d -o soulshale -g soulshale /opt/soulshale/30040 /opt/soulshale/30040/plugins
props30040=/opt/soulshale/30040/server.properties
[ -f "$props30040" ] || install -o soulshale -g soulshale -m 644 /dev/null "$props30040"
grep -q "^view-distance=" "$props30040" && sed -i "s|^view-distance=.*|view-distance=8|" "$props30040" \
    || echo "view-distance=8" >> "$props30040"
write_if_changed /usr/local/bin/soulshale-plugin 755 <<'EOF'
#!/usr/bin/env bash
# Usage: soulshale-plugin <port> list
#        soulshale-plugin <port> add <url-or-path> [--no-restart]
#        soulshale-plugin <port> remove <name> [--no-restart]
#        soulshale-plugin <port> restart
# Manages the plugins of Soulshale instance <port> (/opt/soulshale/<port>/plugins). `add` takes a
# local path or an http(s) URL of
# - a Bukkit/Paper plugin (.jar with plugin.yml or paper-plugin.yml): plugins/<name>.jar, loaded by
#   the Bukkit layer (plugins/bukkit, only on 30040),
# - a native Soulshale plugin: a package file (.vlp) or a directory with plugin.toml and the
#   library: plugins/<id>.vlp or plugins/<id>/ (an existing config.toml is kept).
# `remove` takes a name of `list` and moves the plugin (with its data) to plugins/.removed/<time>/.
# Both restart the instance after a 10 s chat warning unless --no-restart is given.
# The example plugins on 30040 belong to soulshale-autodeploy: a removed one comes back with the
# next update of it. Installed by scripts/testserver/provision.sh.
set -euo pipefail
usage() { sed -n '2,5s/^# //p' "$0" >&2; exit 2; }
port=${1:-}
[[ "$port" =~ ^30[0-9]{3}$ ]] || usage
dir=/opt/soulshale/$port/plugins
[ -d "/opt/soulshale/$port" ] || { echo "no instance on $port" >&2; exit 1; }
restart=true
args=()
for a in "${@:2}"; do
    if [ "$a" = --no-restart ]; then restart=false; else args+=("$a"); fi
done
set -- "${args[@]}"

restart_instance() { # <reason>
    $restart || { echo "restart soulshale@$port to load the change: soulshale-plugin $port restart"; return; }
    if systemctl is-active --quiet "soulshale@$port"; then
        soulshale-console "$port" "say Restart in 10 seconds: $1" > /dev/null 2>&1 || true
        sleep 10
    fi
    systemctl restart "soulshale@$port"
    echo "restarted soulshale@$port"
}

# Prints "jar <name>" or "vlp <id>" for a plugin file, from its manifest.
inspect() {
    python3 -I - "$1" <<'PY'
import re, sys, tomllib, zipfile
try:
    z = zipfile.ZipFile(sys.argv[1])
except zipfile.BadZipFile:
    sys.exit("not a .jar or .vlp file")
names = set(z.namelist())
if "plugin.toml" in names:
    print("vlp", tomllib.loads(z.read("plugin.toml").decode())["id"])
else:
    for m in ("paper-plugin.yml", "plugin.yml"):
        if m in names:
            n = re.search(r"^name:\s*['\"]?([^'\"\s#]+)", z.read(m).decode(), re.M)
            if n:
                print("jar", n.group(1))
                sys.exit()
    sys.exit("no plugin.toml, plugin.yml or paper-plugin.yml in the file")
PY
}

case "${1:-}" in
    list)
        install -d "$dir"
        for p in "$dir"/*; do
            [ -e "$p" ] || continue
            name=${p##*/}
            if [ -f "$p/plugin.toml" ]; then
                printf '%-24s native  %s\n' "$name" "$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$p/plugin.toml")"
            elif [[ "$name" == *.vlp ]]; then
                printf '%-24s native  (package file)\n' "${name%.vlp}"
            elif [[ "$name" == *.jar ]]; then
                printf '%-24s bukkit\n' "${name%.jar}"
            fi
        done
        ;;
    add)
        src=${2:?usage: soulshale-plugin <port> add <url-or-path>}
        tmp=$(mktemp -d)
        trap 'rm -rf "$tmp"' EXIT
        if [[ "$src" =~ ^https?:// ]]; then
            curl -fsSL -o "$tmp/download" "$src"
            src=$tmp/download
        fi
        install -d -o soulshale -g soulshale "$dir"
        if [ -d "$src" ]; then
            [ -f "$src/plugin.toml" ] || { echo "$src has no plugin.toml" >&2; exit 1; }
            id=$(python3 -I -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["id"])' "$src/plugin.toml")
            install -d -o soulshale -g soulshale "$dir/$id"
            for f in "$src"/*; do
                [ -f "$f" ] || continue
                [ "${f##*/}" = config.toml ] && [ -e "$dir/$id/config.toml" ] && continue
                install -o soulshale -g soulshale -m 644 "$f" "$dir/$id/"
            done
            name=$id
        else
            read -r kind name < <(inspect "$src")
            [ -n "${name:-}" ] || exit 1
            install -o soulshale -g soulshale -m 644 "$src" "$dir/$name.$kind"
        fi
        echo "added $name"
        restart_instance "plugin $name added"
        ;;
    remove)
        name=${2:?usage: soulshale-plugin <port> remove <name>}
        [[ "$name" =~ ^[A-Za-z0-9_.-]+$ && "$name" != .* ]] || { echo "bad name $name" >&2; exit 2; }
        found=()
        for p in "$dir/$name.jar" "$dir/$name.vlp" "$dir/$name"; do
            [ -e "$p" ] && found+=("$p")
        done
        [ ${#found[@]} -gt 0 ] || { echo "no plugin $name in $dir" >&2; exit 1; }
        trash=$dir/.removed/$(date '+%Y%m%d-%H%M%S')
        install -d -o soulshale -g soulshale "$dir/.removed" "$trash"
        mv "${found[@]}" "$trash/"
        echo "removed $name (moved to $trash)"
        restart_instance "plugin $name removed"
        ;;
    restart)
        restart_instance "plugins changed"
        ;;
    *) usage ;;
esac
EOF

echo "== auto-deploy of dev (soulshale-autodeploy: 30001, 30002, 30030, 30040, 30100, 30101, proxy 30010)"
id soulshale-build > /dev/null 2>&1 \
    || useradd --system --home-dir /opt/soulshale-build --create-home --shell /usr/sbin/nologin soulshale-build
install -d -o soulshale-build -g soulshale-build /opt/soulshale-build
if [ ! -x /opt/soulshale-build/.cargo/bin/rustup ]; then
    curl -fsSL https://sh.rustup.rs | runuser -u soulshale-build -- env HOME=/opt/soulshale-build \
        sh -s -- -y --quiet --no-modify-path --profile minimal --default-toolchain none
fi
# soulshale-bukkit is private: the build user reads it with a read-only deploy key.
install -d -m 700 -o soulshale-build -g soulshale-build /opt/soulshale-build/.ssh
if [ ! -f /opt/soulshale-build/.ssh/soulshale-bukkit ]; then
    runuser -u soulshale-build -- ssh-keygen -q -t ed25519 -N '' -C soulshale-test-autodeploy \
        -f /opt/soulshale-build/.ssh/soulshale-bukkit
    echo "new deploy key: add it once, read-only, with"
    echo "  gh repo deploy-key add - -R hthoene/soulshale-bukkit -t soulshale-test-autodeploy <<< '$(cat /opt/soulshale-build/.ssh/soulshale-bukkit.pub)'"
fi
install -d /var/lib/soulshale-autodeploy
write_if_changed /usr/local/bin/soulshale-autodeploy 755 <<'EOF'
#!/usr/bin/env bash
# Usage: soulshale-autodeploy [run | status [<lines>]]
# run (soulshale-autodeploy.timer, every 30 minutes): takes the newest dev commit whose CI
# workflow passed (dev lands often, so the head itself is often still running or cancelled) and
# the head of soulshale-bukkit's main branch. If one of them is newer than the deployed one, builds
# soulshale, soulshale-proxy and the native example plugins (release-fast) in /opt/soulshale-build
# and, when it changed, the Bukkit layer (/opt/soulshale-build/bukkit, scripts/build.sh), announces
# the restart in chat 10 s ahead, deploys 30001, 30002, 30030, 30040 (with its plugins), 30100,
# 30101 and the proxy on 30010 (only those whose binary or plugins changed) and rolls all of them back if one
# does not come up. An unbuildable or rolled back commit is not tried again; the next one is. An
# unbuildable layer keeps the previous one.
# Log: /var/log/soulshale-autodeploy.log. Installed by scripts/testserver/provision.sh.
set -uo pipefail
repo=https://github.com/hthoene/soulshale.git
api=https://api.github.com/repos/hthoene/soulshale
bukkit_repo=git@github.com:hthoene/soulshale-bukkit.git
bukkit_branch=main
ports=(30001 30002 30030 30040 30100 30101)
declare -A motd=([30001]="Soulshale test: own worldgen" [30002]="Soulshale test: Paper world import"
    [30030]="Soulshale test: chunk generation, no movement checks"
    [30040]="Soulshale test: plugins (native + Bukkit layer)")
# Instances without an entry keep the MOTD that provision.sh writes (30100: two coloured lines,
# 30101: replay viewer).
# The instance with plugins and the example plugins (directories in examples/) it gets.
plugin_port=30040
native_examples=(hello-plugin packet-plugin)
build=/opt/soulshale-build
state=/var/lib/soulshale-autodeploy
plugins_cur=$state/plugins-$plugin_port
plugins_new=$state/plugins-$plugin_port.new
logfile=/var/log/soulshale-autodeploy.log
start_timeout=120
sha=

log() {
    printf '%s %s %s\n' "$(date '+%F %T')" "${sha:0:12}" "$*" | tee -a "$logfile"
}

case "${1:-run}" in
    status)
        echo "deployed: $(cat "$state/deployed" 2> /dev/null || echo none)"
        echo "bukkit layer: $(cat "$state/bukkit-deployed" 2> /dev/null || echo none)"
        soulshale-disk-guard short 2> /dev/null || true
        # Terrain self-check (#367, drop-in verify-terrain.conf): mismatches of the last 24 h.
        checks=
        for port in 30001 30002 30030 30100; do
            checks+=" $port: $(journalctl -q -u "soulshale@$port" --since -24h -o cat 2> /dev/null |
                grep -c 'Terrain self-check')"
        done
        echo "terrain self-check mismatches (24 h):$checks"
        tail -n "${2:-15}" "$logfile" 2> /dev/null
        exit 0
        ;;
    run) ;;
    *)
        echo "usage: soulshale-autodeploy [run | status [<lines>]]" >&2
        exit 2
        ;;
esac

install -d "$state"
exec 9> "$state/lock"
flock -n 9 || exit 0
# Never builds or restarts during a benchmark (`soulshale-bench lock`): that would disturb its
# numbers. Skips this round while a run holds the lock and holds it while building and deploying.
exec 8>> /run/soulshale-bench.lock
flock -n 8 || exit 0
echo "soulshale-autodeploy since $(date -u '+%Y-%m-%d %H:%M UTC')" > /run/soulshale-bench.owner

as_build() {
    runuser -u soulshale-build -- env HOME="$build" PATH="$build/.cargo/bin:/usr/bin:/bin" \
        GIT_SSH_COMMAND="ssh -i $build/.ssh/soulshale-bukkit -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new" \
        "$@"
}

# The newest dev commit whose whole CI workflow (all jobs) succeeded.
sha=$(curl -fsS -H 'Accept: application/vnd.github+json' \
    "$api/actions/workflows/ci.yml/runs?branch=dev&event=push&status=success&per_page=1" \
    | jq -r '.workflow_runs[0].head_sha // empty')
[ -n "$sha" ] || { echo "no green dev commit found (GitHub API unavailable?)" >&2; exit 0; }
# A branch in /etc/soulshale-autodeploy.ref is deployed instead while the green dev commit does
# not contain it yet (a change the servers need before it lands); then the file is removed.
ref=$(cat /etc/soulshale-autodeploy.ref 2> /dev/null)
if [ -n "$ref" ]; then
    rsha=$(as_build git ls-remote "$repo" "refs/heads/$ref" 2> /dev/null | cut -f1)
    contained=$(curl -fsS -H 'Accept: application/vnd.github+json' "$api/compare/$rsha...$sha" \
        2> /dev/null | jq -r '.status // empty')
    if [ -z "$rsha" ] || [ "$contained" = ahead ] || [ "$contained" = identical ]; then
        rm -f /etc/soulshale-autodeploy.ref
        ref=
    else
        sha=$rsha
    fi
fi
deployed=$(cat "$state/deployed" 2> /dev/null)
new_dev=true
if [ "$sha" = "$deployed" ] || [ "$sha" = "$(cat "$state/skipped" 2> /dev/null)" ]; then
    new_dev=false
fi
# The layer: rebuilt when the head of its branch changed.
bsha=$(as_build git ls-remote "$bukkit_repo" "refs/heads/$bukkit_branch" 2> /dev/null | cut -f1)
[ -n "$bsha" ] || echo "cannot read $bukkit_repo (deploy key added?)" >&2
new_bukkit=false
if [ -n "$bsha" ] && [ "$bsha" != "$(cat "$state/bukkit-deployed" 2> /dev/null)" ] \
    && [ "$bsha" != "$(cat "$state/bukkit-skipped" 2> /dev/null)" ]; then
    new_bukkit=true
fi
$new_dev || $new_bukkit || exit 0
as_build bash -ec '
    cd "$HOME"
    [ -d src/.git ] || git clone --quiet "$1" src
    git -C src fetch --quiet origin dev ${2:+"+refs/heads/$2:refs/remotes/origin/$2"}
' build "$repo" "$ref" || { echo "cannot fetch dev" >&2; exit 0; }
# A re-run of an older commit's CI does not take the servers back.
if $new_dev && [ -n "$deployed" ] && as_build git -C "$build/src" merge-base --is-ancestor "$sha" "$deployed"; then
    new_dev=false
fi
$new_dev || $new_bukkit || exit 0
# Only the layer changed: the deployed dev commit is built again (no-op in the target dir).
$new_dev || sha=${deployed:-$sha}

log "building$($new_dev && echo " dev")$($new_bukkit && echo " bukkit layer ${bsha:0:12}")"
started=$SECONDS
# The example plugins are built in their own cargo run so they cannot change the server's features.
if ! as_build bash -ec '
    cd "$HOME/src"
    git checkout --quiet --force --detach "$1"
    rustup toolchain install --profile minimal > /dev/null
    export CARGO_TARGET_DIR="$HOME/target"
    cargo build --locked --profile release-fast -p soulshale -p soulshale-proxy
    shift
    for ex in "$@"; do
        cargo build --locked --profile release-fast --manifest-path "examples/$ex/Cargo.toml"
    done
' build "$sha" "${native_examples[@]}" > "$state/build.log" 2>&1; then
    log "FAILED: build failed after $((SECONDS - started)) s, see $state/build.log"
    tail -n 30 "$state/build.log"
    $new_dev && echo "$sha" > "$state/skipped"
    exit 1
fi
log "built in $((SECONDS - started)) s"
server_bin=$build/target/release-fast/soulshale
proxy_bin=$build/target/release-fast/soulshale-proxy

bukkit_built=false
if $new_bukkit; then
    started=$SECONDS
    if as_build bash -ec '
        cd "$HOME"
        [ -d bukkit/.git ] || git clone --quiet "$1" bukkit
        git -C bukkit fetch --quiet origin "$2"
        git -C bukkit checkout --quiet --force --detach "$3"
        export RUSTUP_TOOLCHAIN=$(sed -n "s/^channel = \"\(.*\)\"/\1/p" src/rust-toolchain.toml)
        bukkit/scripts/build.sh
    ' build "$bukkit_repo" "$bukkit_branch" "$bsha" > "$state/bukkit-build.log" 2>&1; then
        bukkit_built=true
        log "built the bukkit layer ${bsha:0:12} in $((SECONDS - started)) s"
    else
        log "FAILED: bukkit layer ${bsha:0:12} does not build, keeping the previous one; see $state/bukkit-build.log"
        tail -n 30 "$state/bukkit-build.log"
        echo "$bsha" > "$state/bukkit-skipped"
    fi
fi

# The plugins of $plugin_port: the previous set, the example plugins of this build and the layer.
rm -rf "$plugins_new"
mkdir -p "$plugins_new"
[ -d "$plugins_cur" ] && cp -a "$plugins_cur/." "$plugins_new/"
for ex in "${native_examples[@]}"; do
    manifest=$build/src/examples/$ex/plugin.toml
    id=$(sed -n 's/^id = "\(.*\)"/\1/p' "$manifest")
    lib=$(sed -n 's/^library = "\(.*\)"/\1/p' "$manifest")
    rm -rf "${plugins_new:?}/$id"
    mkdir -p "$plugins_new/$id"
    cp "$manifest" "$build/target/release-fast/lib$lib.so" "$plugins_new/$id/"
    [ -f "$build/src/examples/$ex/config.toml" ] && cp "$build/src/examples/$ex/config.toml" "$plugins_new/$id/"
done
if $bukkit_built; then
    rm -rf "$plugins_new/bukkit"
    cp -a "$build/bukkit/build/dist/plugins/." "$plugins_new/"
fi

# Copies a staged plugin set into the instance: new files replace the old ones (a new inode, so
# a running server keeps its mapped libraries), a config.toml that exists is kept.
install_plugins() { # <staged dir>
    local dst=/opt/soulshale/$plugin_port/plugins f
    install -d -o soulshale -g soulshale "/opt/soulshale/$plugin_port" "$dst"
    (cd "$1" && find . -mindepth 1 -type d) | while read -r f; do
        install -d -o soulshale -g soulshale "$dst/$f"
    done
    (cd "$1" && find . -type f) | while read -r f; do
        [ "${f##*/}" = config.toml ] && [ -e "$dst/$f" ] && continue
        install -o soulshale -g soulshale -m 644 "$1/$f" "$dst/$f"
    done
}
# Records what runs now.
commit_state() {
    echo "$sha" > "$state/deployed"
    $bukkit_built && echo "$bsha" > "$state/bukkit-deployed"
    rm -rf "$plugins_cur"
    mv "$plugins_new" "$plugins_cur"
}

changed=()
for port in "${ports[@]}"; do
    if ! cmp -s "$server_bin" "/opt/soulshale/$port/soulshale"; then
        changed+=("$port")
    elif [ "$port" = "$plugin_port" ] && ! diff -rq "$plugins_new" "$plugins_cur" > /dev/null 2>&1; then
        changed+=("$port")
    fi
done
proxy_changed=false
cmp -s "$proxy_bin" /opt/soulshale-proxy/soulshale-proxy || proxy_changed=true
if [ ${#changed[@]} -eq 0 ] && ! $proxy_changed; then
    commit_state
    log "ok: binaries and plugins unchanged, nothing restarted"
    exit 0
fi

# Restarting the proxy disconnects the players of every server behind it.
msg="Restart in 10 seconds: update to dev ${sha:0:7}$($bukkit_built && echo ", Bukkit layer ${bsha:0:7}")"
if $proxy_changed; then
    for port in "${ports[@]}"; do soulshale-console "$port" "say $msg" > /dev/null 2>&1; done
    paper-rcon --port 25577 "say $msg" > /dev/null 2>&1
else
    for port in "${changed[@]}"; do soulshale-console "$port" "say $msg" > /dev/null 2>&1; done
fi
sleep 10

# Installs a server binary (clean stop with save, start) and waits for "Done".
deploy_server() { # <port> <binary> <commit label>
    local port=$1 since
    since=$(date '+%F %T')
    SOULSHALE_DEPLOY_AUTO=1 SOULSHALE_DEPLOY_MOTD="${motd[$port]:+${motd[$port]} - dev $3}" \
        soulshale-deploy "$port" < "$2" > /dev/null 2>&1 || return 1
    for _ in $(seq "$start_timeout"); do
        journalctl -q -u "soulshale@$port" --since "$since" -o cat | grep -q 'Done (' && return 0
        sleep 1
    done
    return 1
}
deploy_proxy() { # <binary>
    SOULSHALE_DEPLOY_AUTO=1 soulshale-proxy-deploy < "$1" > /dev/null 2>&1 || return 1
    for _ in $(seq 30); do
        systemctl is-active --quiet soulshale-proxy && ss -Hltn 'sport = :30010' | grep -q . \
            && return 0
        sleep 1
    done
    return 1
}

failed=
done_ports=()
for port in "${changed[@]}"; do
    cp -p "/opt/soulshale/$port/soulshale" "$state/prev-$port" 2> /dev/null || rm -f "$state/prev-$port"
    done_ports+=("$port")
    [ "$port" = "$plugin_port" ] && install_plugins "$plugins_new"
    if ! deploy_server "$port" "$server_bin" "${sha:0:7}"; then
        failed="soulshale@$port did not start within $start_timeout s"
        journalctl -q -u "soulshale@$port" -n 30 -o cat --no-pager
        break
    fi
done
proxy_done=false
if [ -z "$failed" ] && $proxy_changed; then
    cp -p /opt/soulshale-proxy/soulshale-proxy "$state/prev-proxy" 2> /dev/null || rm -f "$state/prev-proxy"
    proxy_done=true
    if ! deploy_proxy "$proxy_bin"; then
        failed="soulshale-proxy did not listen on 30010 within 30 s"
        journalctl -q -u soulshale-proxy -n 30 -o cat --no-pager
    fi
fi

if [ -n "$failed" ]; then
    log "FAILED: $failed; rolling back to ${deployed:0:12}"
    # A new dev commit takes the blame; with the deployed one, the new layer does.
    if $new_dev; then
        echo "$sha" > "$state/skipped"
    elif $bukkit_built; then
        echo "$bsha" > "$state/bukkit-skipped"
    fi
    for port in "${done_ports[@]}"; do
        if [ -f "$state/prev-$port" ]; then
            [ "$port" = "$plugin_port" ] && [ -d "$plugins_cur" ] && install_plugins "$plugins_cur"
            deploy_server "$port" "$state/prev-$port" "${deployed:0:7} (rollback)" \
                || log "rollback of soulshale@$port did not start either"
        fi
    done
    if $proxy_done && [ -f "$state/prev-proxy" ]; then
        deploy_proxy "$state/prev-proxy" || log "rollback of soulshale-proxy did not start either"
    fi
    rm -rf "$plugins_new"
    log "rolled back"
    exit 1
fi
commit_state
log "ok: deployed to ${changed[*]}$($proxy_changed && echo ' proxy')$($bukkit_built && echo " (bukkit layer ${bsha:0:12})")"
EOF
write_if_changed /etc/systemd/system/soulshale-autodeploy.service <<'EOF'
[Unit]
Description=Deploy the newest green dev to Soulshale 30001, 30002, 30030, 30040, 30100, 30101 and the proxy (soulshale-autodeploy)
After=network-online.target
Wants=network-online.target
[Service]
Type=oneshot
ExecStart=/usr/local/bin/soulshale-autodeploy run
TimeoutStartSec=1h
# The build must not slow down the running servers, nor take all their memory; since the
# density kernels of #291 its peak is above 3.4 GiB.
Nice=10
CPUWeight=20
IOWeight=20
MemoryHigh=4800M
MemoryMax=5500M
EOF
write_if_changed /etc/systemd/system/soulshale-autodeploy.timer <<'EOF'
[Unit]
Description=Check for a new green dev every 30 minutes (soulshale-autodeploy)
[Timer]
OnCalendar=*:0/30
AccuracySec=10s
[Install]
WantedBy=timers.target
EOF

echo "== incidents (soulshale-incidents: crashes and suspicious disconnects)"
install -d -m 755 /var/lib/soulshale-incidents
write_if_changed /usr/local/bin/soulshale-incidents 755 <<'EOF'
#!/usr/bin/env python3
"""Crash and disconnect incidents of the Soulshale test servers.

Usage: soulshale-incidents watch | scan <since> [<until>] | list [<count>] | show <id>
  watch  (soulshale-incidents.service) follows the journal of soulshale@*.service and
         soulshale-proxy.service and saves an incident bundle for every crash (panic, crashed
         world thread, exit with an error, kill, OOM kill) and every suspicious disconnect (a log
         line starting with "Suspicious disconnect", a player who loses the connection within
         10 s of logging in or with an error as reason; not on the load test instance 30901)
  scan   the same for a past time range (journalctl --since/--until syntax)
  list   the newest incidents (default 20); "new" marks the first one of its signature
  show   the summary and the backtrace of an incident
Bundles: /var/lib/soulshale-incidents/<id>/ with summary.txt, journal.log (the instance's
journal around the event), backtrace.txt, meta.json; index.tsv lists all incidents.
Retention: 60 days, at most 300 bundles. Installed by scripts/testserver/provision.sh.
"""
import hashlib
import json
import os
import queue
import re
import shutil
import subprocess
import sys
import threading
import time
from datetime import datetime, timezone

ROOT = os.environ.get("SOULSHALE_INCIDENTS_DIR", "/var/lib/soulshale-incidents")
CURSOR = os.path.join(ROOT, ".cursor")
INDEX = os.path.join(ROOT, "index.tsv")
UNITS = ["-u", "soulshale@*.service", "-u", "soulshale-proxy.service"]
AUTODEPLOYED = {
    "soulshale@30001.service",
    "soulshale@30002.service",
    "soulshale@30030.service",
    "soulshale@30040.service",
    "soulshale@30100.service",
    "soulshale@30101.service",
    "soulshale-proxy.service",
}
NO_DISCONNECT = {"soulshale@30901.service"}  # load test bots come and go
SETTLE = 30  # seconds after the last trigger line before the bundle is written
BEFORE = {"crash": 300, "disconnect": 120}  # journal seconds before the first trigger line
EARLY = 10  # a disconnect this soon after the login is suspicious
COOLDOWN = 600  # at most one disconnect incident per instance and player in this time
KEEP_DAYS, KEEP_MAX = 60, 300
MAX_LINES = 5000

LOG = re.compile(r"^\[\d\d:\d\d:\d\d\] \[(?P<thread>[^\]]+?)/(?P<level>[A-Z]+)\]: (?P<text>.*)$")
PANIC = re.compile(r"^thread '(?P<thread>[^']*)'(?: \(\d+\))? panicked at (?P<loc>.+?):?$")
FRAME = re.compile(r"^\s*\d+: (?P<sym><?soulshale\S*)")
LOGIN = re.compile(r"^(?P<name>\S+)\[(?P<addr>[^\]]*)\] logged in with entity id \d+ at \((?P<pos>[^)]*)\)")
LOST = re.compile(r"^(?P<name>\S+) (?:lost connection: (?P<reason>.*)|left the game)")
EXIT = re.compile(r"Main process exited, code=(?P<code>\w+), status=(?P<status>\S+)")
SUSPICIOUS = "Suspicious disconnect"


def message(entry):
    msg = entry.get("MESSAGE", "")
    if isinstance(msg, list):
        msg = bytes(msg).decode("utf-8", "replace")
    return msg or ""


def unit_of(entry):
    return entry.get("_SYSTEMD_UNIT") if entry.get("_PID") != "1" else entry.get("UNIT")


def iso(ts):
    return datetime.fromtimestamp(ts, timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC")


def journal(args):
    out = subprocess.run(["journalctl", "--no-pager", "-q", *args], capture_output=True, text=True,
                         errors="replace")
    return out.stdout


class Watcher:
    def __init__(self):
        self.pending = {}  # key -> incident in the making
        self.last_pid = {}  # unit -> main pid
        self.logins = {}  # (unit, name) -> login time
        self.cooldown = {}  # (unit, name) -> time of the last disconnect incident

    def trigger(self, key, kind, unit, ts, line, **extra):
        inc = self.pending.get(key)
        if inc is None:
            inc = self.pending[key] = {"kind": kind, "unit": unit, "t0": ts, "pid": self.last_pid.get(unit),
                                       "triggers": [], **extra}
        inc["t1"] = ts
        inc["wall"] = time.time()
        if len(inc["triggers"]) < 20:
            inc["triggers"].append(line)

    def feed(self, entry):
        unit = unit_of(entry)
        if not unit:
            return
        ts = int(entry.get("__REALTIME_TIMESTAMP", "0")) / 1e6
        msg = message(entry)
        if entry.get("_PID") == "1":
            m = EXIT.search(msg)
            crashed = m and not (m["code"] == "exited" and m["status"].startswith("0/")) \
                and not (m["code"] == "killed" and m["status"] in ("15/TERM", "2/INT"))
            if crashed or "OOM killer" in msg:
                self.trigger((unit, "crash"), "crash", unit, ts, msg)
            return
        self.last_pid[unit] = entry.get("_PID")
        first = msg.split("\n", 1)[0]
        log = LOG.match(first)
        text = log["text"] if log else first
        if PANIC.match(first) or "crashed; stopping the server" in text:
            self.trigger((unit, "crash"), "crash", unit, ts, first)
        elif text.startswith(SUSPICIOUS) and unit not in NO_DISCONNECT:
            name = text[len(SUSPICIOUS):].lstrip(": ").split(" ", 1)[0]
            self.trigger((unit, "disconnect", name), "disconnect", unit, ts, first, player=name,
                         reason="suspicious")
        elif m := LOGIN.match(text):
            if not m["addr"].startswith("127.0.0.1"):
                self.logins[(unit, m["name"])] = ts
        elif (m := LOST.match(text)) and unit not in NO_DISCONNECT:
            login = self.logins.pop((unit, m["name"]), None)
            key = (unit, m["name"])
            early = login is not None and ts - login <= EARLY
            error = re.search(r"(?i)error|exception|invalid|decode", m["reason"] or "")
            if (early or error) and ts - self.cooldown.get(key, 0) > COOLDOWN:
                self.cooldown[key] = ts
                note = f" ({ts - login:.1f} s after the login)" if early else ""
                self.trigger((unit, "disconnect", m["name"]), "disconnect", unit, ts, first + note,
                             player=m["name"], reason=m["reason"] or "left the game")

    def flush(self, now_journal, force=False):
        for key, inc in list(self.pending.items()):
            if force or time.time() - inc["wall"] >= SETTLE or now_journal - inc["t1"] >= SETTLE:
                del self.pending[key]
                try:
                    collect(inc)
                except Exception as e:  # never stop watching because of one bundle
                    print(f"collecting {key} failed: {e!r}", file=sys.stderr)


def binary_of(unit):
    if unit == "soulshale-proxy.service":
        return "/opt/soulshale-proxy/soulshale-proxy"
    port = unit.split("@", 1)[1].split(".", 1)[0]
    return f"/opt/soulshale/{port}/soulshale"


def deployed(unit):
    info = {}
    if unit in AUTODEPLOYED:
        try:
            with open("/var/lib/soulshale-autodeploy/deployed") as f:
                info["commit"] = f.read().strip()
        except OSError:
            pass
    path = binary_of(unit)
    try:
        h = hashlib.sha256()
        with open(path, "rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                h.update(chunk)
        info["binary"] = path
        info["binary_sha256"] = h.hexdigest()
        info["binary_mtime"] = iso(os.stat(path).st_mtime)
    except OSError:
        pass
    return info


def backtraces(lines):
    """Panic blocks (message and backtrace) among the instance's own journal lines."""
    blocks, block = [], None
    for msg in lines:
        if PANIC.match(msg):
            block = [msg]
            blocks.append(block)
        elif block is not None:
            if LOG.match(msg) or len(block) > 400:
                block = None
            else:
                block.append(msg)
    return blocks


def signature(inc, blocks):
    if inc["kind"] == "disconnect":
        return f"disconnect: {inc['reason']}", ""
    if blocks:
        block = blocks[0]
        loc = PANIC.match(block[0])["loc"]
        if loc.startswith("/rustc/") or "/.cargo/" in loc:
            frame = next((m["sym"] for line in block if (m := FRAME.match(line))), None)
            if frame:
                loc = re.sub(r"::<.*$", "", frame)
        text = block[1] if len(block) > 1 and not block[1].startswith("stack backtrace") else ""
        return f"panic at {loc}", text[:160]
    for line in inc["triggers"]:
        if m := EXIT.search(line):
            return f"exit {m['code']} {m['status']}", ""
        if "OOM killer" in line:
            return "oom kill", ""
    return "crash", inc["triggers"][0][:160]


def players(inc, until):
    """Players online in the instance's process at the event, with their last world and login position."""
    if inc["unit"] == "soulshale-proxy.service" or not inc["pid"]:
        return []
    text = journal([f"_SYSTEMD_UNIT={inc['unit']}", f"_PID={inc['pid']}", "--until", f"@{until:.0f}", "-o", "cat"])
    online = {}
    for line in text.splitlines():
        log = LOG.match(line)
        if not log:
            continue
        body = log["text"]
        if m := LOGIN.match(body):
            online[m["name"]] = {"name": m["name"], "address": m["addr"], "login_position": m["pos"],
                                 "login": line[1:9], "world": None}
        elif m := LOST.match(body):
            if m["name"] in online and m["name"] != inc.get("player"):
                del online[m["name"]]
        name = body.lstrip("[").split("[", 1)[0].split(" ", 1)[0].rstrip(":")
        if name in online and log["thread"].startswith("World "):
            online[name]["world"] = log["thread"][6:]
    if inc.get("player"):
        return [p for n, p in online.items() if n == inc["player"]]
    return list(online.values())


def collect(inc):
    os.makedirs(ROOT, exist_ok=True)
    t0, t1 = inc["t0"], inc["t1"]
    until = t1 + SETTLE
    entries = journal(["-u", inc["unit"], "--since", f"@{t0 - BEFORE[inc['kind']]:.0f}",
                       "--until", f"@{until:.0f}", "-o", "json"]).splitlines()[-MAX_LINES:]
    log_lines, own = [], []
    for raw in entries:
        try:
            e = json.loads(raw)
        except ValueError:
            continue
        ts = int(e.get("__REALTIME_TIMESTAMP", "0")) / 1e6
        msg = message(e)
        stamp = datetime.fromtimestamp(ts, timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3]
        log_lines.append(f"{stamp} {e.get('SYSLOG_IDENTIFIER', '?')}[{e.get('_PID', '?')}]: {msg}")
        if e.get("_PID") != "1":
            own.extend(msg.split("\n"))
    blocks = backtraces(own)
    sig, text = signature(inc, blocks)
    online = players(inc, until if inc["kind"] == "crash" else t1 + 1)
    info = deployed(inc["unit"])

    instance = inc["unit"].split("@", 1)[1].split(".", 1)[0] if "@" in inc["unit"] else "proxy"
    base = f"{datetime.fromtimestamp(t0, timezone.utc):%Y%m%d-%H%M%S}-{instance}-{inc['kind']}"
    ident, n = base, 1
    while os.path.exists(os.path.join(ROOT, ident)):
        n += 1
        ident = f"{base}-{n}"
    seen = []
    if os.path.exists(INDEX):
        with open(INDEX) as f:
            seen = [line.rstrip("\n").split("\t") for line in f if line.strip()]
    earlier = [row[0] for row in seen if len(row) > 5 and row[5] == sig]

    tmp = os.path.join(ROOT, f".{ident}")
    shutil.rmtree(tmp, ignore_errors=True)
    os.makedirs(tmp)
    with open(os.path.join(tmp, "journal.log"), "w") as f:
        f.write("\n".join(log_lines) + "\n")
    if blocks:
        with open(os.path.join(tmp, "backtrace.txt"), "w") as f:
            f.write("\n\n".join("\n".join(b) for b in blocks) + "\n")
    commit = info.get("commit", "")
    meta = {"id": ident, "kind": inc["kind"], "unit": inc["unit"], "pid": inc["pid"], "time": iso(t0),
            "signature": sig, "message": text, "first_of_signature": not earlier,
            "earlier": earlier[-10:], "triggers": inc["triggers"], "players": online, **info}
    with open(os.path.join(tmp, "meta.json"), "w") as f:
        json.dump(meta, f, indent=2)
        f.write("\n")
    summary = [f"Incident {ident}",
               f"Time:      {iso(t0)}",
               f"Instance:  {inc['unit']} (pid {inc['pid'] or '?'})",
               f"Kind:      {inc['kind']}",
               f"Signature: {sig}" + (f"  ({text})" if text else ""),
               f"Seen:      " + (f"{len(earlier)} time(s) before, last {earlier[-1]}" if earlier else "first time"),
               f"Commit:    {commit or 'not an auto-deployed instance'}"
               + (f"; binary {info['binary']} from {info['binary_mtime']}" if "binary" in info else ""),
               "Players:   " + ("none logged" if not online else "")]
    for p in online:
        summary.append(f"  {p['name']} in {p['world'] or '?'}, logged in at {p['login']} UTC"
                       f" at ({p['login_position']})")
    summary.append("Trigger:")
    summary.extend(f"  {line}" for line in inc["triggers"][:10])
    if blocks:
        frames = [line.strip() for line in blocks[0] if FRAME.match(line)][:8]
        if frames:
            summary.append("Backtrace (Soulshale frames, full in backtrace.txt):")
            summary.extend(f"  {line}" for line in frames)
    summary.append("Files: summary.txt, journal.log, meta.json" + (", backtrace.txt" if blocks else ""))
    with open(os.path.join(tmp, "summary.txt"), "w") as f:
        f.write("\n".join(summary) + "\n")
    os.rename(tmp, os.path.join(ROOT, ident))
    with open(INDEX, "a") as f:
        f.write("\t".join([ident, iso(t0), inc["unit"], inc["kind"], commit[:12] or "-", sig,
                           "new" if not earlier else "seen", text.replace("\t", " ")]) + "\n")
    print(f"incident {ident}: {sig}", flush=True)
    prune()


def prune():
    ids = sorted(d for d in os.listdir(ROOT) if d[:1].isdigit())
    cutoff = datetime.fromtimestamp(time.time() - KEEP_DAYS * 86400, timezone.utc).strftime("%Y%m%d")
    for i, ident in enumerate(ids):
        if i < len(ids) - KEEP_MAX or ident[:8] < cutoff:
            shutil.rmtree(os.path.join(ROOT, ident), ignore_errors=True)


def run(args, follow):
    proc = subprocess.Popen(["journalctl", "--no-pager", "-o", "json", *UNITS, *args],
                            stdout=subprocess.PIPE, text=True, errors="replace")
    lines = queue.Queue()

    def reader():
        for line in proc.stdout:
            lines.put(line)
        lines.put(None)

    threading.Thread(target=reader, daemon=True).start()
    w = Watcher()
    now, cursor, saved = 0.0, None, 0.0
    while True:
        try:
            line = lines.get(timeout=1)
        except queue.Empty:
            line = ""
        if line is None:
            break
        if line:
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            now = int(entry.get("__REALTIME_TIMESTAMP", "0")) / 1e6
            cursor = entry.get("__CURSOR", cursor)
            w.feed(entry)
        w.flush(now)
        # The cursor only moves on while nothing is pending: a restart replays an unsaved incident.
        if follow and cursor and not w.pending and time.time() - saved > 10:
            with open(CURSOR + ".tmp", "w") as f:
                f.write(cursor)
            os.replace(CURSOR + ".tmp", CURSOR)
            saved = time.time()
    w.flush(now, force=True)
    return proc.wait()


def rows():
    if not os.path.exists(INDEX):
        return []
    with open(INDEX) as f:
        return [r for r in (line.rstrip("\n").split("\t") for line in f) if len(r) >= 7
                and os.path.isdir(os.path.join(ROOT, r[0]))]


def main(argv):
    cmd = argv[1] if len(argv) > 1 else ""
    if cmd == "watch":
        os.makedirs(ROOT, exist_ok=True)
        cursor = open(CURSOR).read().strip() if os.path.exists(CURSOR) else ""
        if cursor and subprocess.run(["journalctl", "-q", "-n", "1", "--after-cursor", cursor],
                                     capture_output=True).returncode != 0:
            cursor = ""
        return run(["-f", *(["--after-cursor", cursor] if cursor else ["-n", "0"])], follow=True)
    if cmd == "scan" and len(argv) in (3, 4):
        return run(["--since", argv[2], *(["--until", argv[3]] if len(argv) == 4 else [])], follow=False)
    if cmd == "list" and len(argv) <= 3:
        for r in rows()[-int(argv[2] if len(argv) == 3 else 20):]:
            print(f"{r[0]:<36} {r[4]:<12} {r[6]:<4} {r[5]}" + (f"  ({r[7][:80]})" if len(r) > 7 and r[7] else ""))
        return 0
    if cmd == "show" and len(argv) == 3:
        d = os.path.join(ROOT, os.path.basename(argv[2]))
        if not os.path.isdir(d):
            print(f"no incident {argv[2]}", file=sys.stderr)
            return 1
        for name in ("summary.txt", "backtrace.txt"):
            if os.path.exists(os.path.join(d, name)):
                print(open(os.path.join(d, name)).read())
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
EOF
write_if_changed /etc/systemd/system/soulshale-incidents.service <<'EOF'
[Unit]
Description=Save crashes and suspicious disconnects of Soulshale and the proxy (soulshale-incidents)
After=systemd-journald.service
[Service]
ExecStart=/usr/local/bin/soulshale-incidents watch
Restart=always
RestartSec=10
Nice=10
CPUWeight=20
MemoryMax=256M
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/soulshale-incidents
[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable --quiet paper.service paper-proxy.service
systemctl is-active --quiet paper.service || systemctl start paper.service
# Picks up a changed forwarding secret or properties.
systemctl restart paper-proxy.service
systemctl enable --quiet --now paper-creative.timer
for dir in /opt/soulshale/30[0-9][0-9][0-9]; do
    port=${dir##*/}
    case $port in
        30901) ;;
        # The public server forces nobody into creative mode.
        30100 | 30101) systemctl disable --quiet --now "soulshale-creative@$port.path" 2> /dev/null || true ;;
        *) systemctl enable --quiet --now "soulshale-creative@$port.path" ;;
    esac
done
systemctl enable --quiet --now soulshale-autodeploy.timer
# A new auto-deployed instance gets the deployed dev binary of 30001 right away, not only with
# the next green dev commit.
for port in 30100 30101; do
    if [ ! -x "/opt/soulshale/$port/soulshale" ] && [ -x /opt/soulshale/30001/soulshale ] \
        && [ -s /var/lib/soulshale-autodeploy/deployed ]; then
        SOULSHALE_DEPLOY_AUTO=1 soulshale-deploy "$port" < /opt/soulshale/30001/soulshale
    fi
done
# A changed proxy unit needs a restart: only now when nobody is connected, otherwise at the next
# proxy deploy. A changed proxy.toml is reloaded in place.
if [ -n "$proxy_unit_changed" ] && systemctl is-active --quiet soulshale-proxy; then
    if ss -Htn state established '( sport = :30010 )' | grep -q .; then
        echo "soulshale-proxy unit changed: applies at the next proxy deploy (players online)"
    else
        systemctl restart soulshale-proxy
    fi
elif [ -n "$proxy_config_changed" ]; then
    soulshale-console proxy proxy reload || echo "proxy.toml changed: applies at the next proxy deploy"
fi
# Resumes from its saved journal cursor: nothing between two provisions is lost.
systemctl enable --quiet soulshale-incidents.service
systemctl restart soulshale-incidents.service

echo "== players (whitelisted and OP 4 on Paper; copied into Soulshale instances on deploy)"
for _ in $(seq 60); do
    paper-rcon list > /dev/null 2>&1 && break
    sleep 2
done
echo "$players" | jq -r '.[].name' | while read -r name; do
    jq -e --arg n "$name" 'any(.[]; .name == $n)' /opt/paper/whitelist.json > /dev/null \
        || paper-rcon whitelist add "$name"
    jq -e --arg n "$name" 'any(.[]; .name == $n and .level == 4)' /opt/paper/ops.json > /dev/null \
        || paper-rcon op "$name"
done
echo "== done"
