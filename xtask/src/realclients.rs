//! `cargo xtask multiversion real-clients`: real Minecraft Java clients of the supported older
//! versions (and the current one as the baseline) against a local Vanillite (#462).
//!
//! Every client is Mojang's own, downloaded from Mojang's version manifest into the cache
//! (`<cache>/clients/`: jars, libraries, the asset index and the assets the client needs to
//! start; never into the repository) and started offline in its own Xvfb display with software
//! OpenGL, joining by quick play. `xdotool` plays: walk, break and place a block, move an item
//! in the inventory, take an item out of a chest, chat, a command, a nether portal, death and
//! respawn, disconnect. RCON sets the scene and checks the result of every step on the server.
//! The client log must stay free of errors and disconnects. Output: a table per version on
//! stdout, `report.md`, `result.json`, the logs and a screenshot per version in
//! `target/real-clients/` (or `--work`). Needs Java, Xvfb and xdotool (ImageMagick `import` for
//! the screenshots, optional). Not part of the quick check: a run takes minutes.

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use vanillite_datagen::{cache, vanilla};

use crate::Result;

/// The versions of a default run: a representative set of the older ones (#462) and the
/// server's own as the baseline.
const DEFAULT_VERSIONS: &[&str] = &[
    "1.20.1", "1.20.2", "1.20.4", "1.20.6", "1.21.1", "1.21.4", "1.21.5", "1.21.8", "26.1.2",
    "26.2", "26.3",
];

/// The client window and the GUI scale the screen positions below are computed for.
const WIDTH: i32 = 854;
const HEIGHT: i32 = 480;
const GUI_SCALE: i32 = 2;

/// Height of the test platforms (top of the dirt layer is `PLATFORM_Y`, players stand on it).
const PLATFORM_Y: i32 = 150;
/// Pitch that puts the crosshair of a player standing at the centre of a block on the top face
/// of the block two blocks ahead (eye height 1.62: atan(1.62 / 2)).
const PITCH_AHEAD: f64 = 39.0;

/// Asset paths the client does not need here: sounds (no audio device under Xvfb) and the
/// languages other than English (which the jar carries).
const SKIPPED_ASSETS: &[&str] = &["minecraft/sounds/", "minecraft/lang/"];

/// Client log lines that are no errors of the server: an offline client fails to reach
/// Mojang's services, and Xvfb has no audio device.
const BENIGN: &[&str] = &[
    "Failed to fetch user properties",
    "Failed to fetch Realms",
    "Realms",
    "SoundSystem",
    "OpenAL",
    "profile key",
    "MinecraftClientHttpException",
    "authlib",
    "telemetry",
    "Telemetry",
    "Failed to verify",
    "status=401",
    "player/attributes",
    "Failed to retrieve",
    "Couldn't fetch",
    // Xvfb has no cursor theme (reported through the GL error callback).
    "GL ERROR",
    "@ Render",
    "cursor shape unavailable",
];

#[derive(Debug)]
struct Options {
    versions: Vec<String>,
    jobs: usize,
    port: u16,
    binary: Option<PathBuf>,
    profile: String,
    work: Option<PathBuf>,
    cache: Option<PathBuf>,
}

fn parse(args: &[&str]) -> Result<Options> {
    let mut o = Options {
        versions: DEFAULT_VERSIONS.iter().map(|v| (*v).to_owned()).collect(),
        jobs: 3,
        port: 25570,
        binary: None,
        profile: "release-fast".to_owned(),
        work: None,
        cache: None,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || {
            it.next()
                .map(|v| (*v).to_owned())
                .ok_or(format!("{arg} needs a value"))
        };
        match *arg {
            "--versions" => {
                o.versions = value()?
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            "--jobs" => o.jobs = value()?.parse().map_err(|e| format!("--jobs: {e}"))?,
            "--port" => o.port = value()?.parse().map_err(|e| format!("--port: {e}"))?,
            "--binary" => o.binary = Some(PathBuf::from(value()?)),
            "--profile" => o.profile = value()?,
            "--work" => o.work = Some(PathBuf::from(value()?)),
            "--cache" => o.cache = Some(PathBuf::from(value()?)),
            _ => return Err(crate::USAGE.to_owned()),
        }
    }
    o.jobs = o.jobs.max(1);
    if o.versions.is_empty() {
        return Err("--versions: no version given".to_owned());
    }
    Ok(o)
}

/// `cargo xtask multiversion real-clients [options]`.
pub fn run(root: &Path, args: &[&str]) -> Result<()> {
    let o = parse(args)?;
    for tool in ["Xvfb", "xdotool"] {
        if Command::new("which")
            .arg(tool)
            .output()
            .map(|out| !out.status.success())
            .unwrap_or(false)
        {
            return Err(format!(
                "{tool} not found: real clients need Xvfb and xdotool (apt install xvfb xdotool)"
            ));
        }
    }
    let cache_dir = o
        .cache
        .clone()
        .unwrap_or_else(|| cache::cache_root(root).join("clients"));
    let work = o
        .work
        .clone()
        .unwrap_or_else(|| crate::target_dir(root).join("real-clients"));
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;

    let manifest = vanilla::manifest()?;
    let mut clients = Vec::new();
    for version in &o.versions {
        println!("client {version}: preparing");
        clients.push(prepare(&cache_dir, &manifest, version)?);
    }
    let major = clients.iter().map(|c| c.java_major).max().unwrap_or(21);
    let java = match vanilla::java_home(major, &cache::cache_root(root))? {
        Some(home) => home.join("bin").join("java"),
        None => PathBuf::from("java"),
    };

    let binary = match &o.binary {
        Some(b) => b.clone(),
        None => {
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
            crate::devenv::run(Command::new(&cargo).current_dir(root).args([
                "build",
                "--locked",
                "--profile",
                &o.profile,
                "-p",
                "vanillite",
            ]))?;
            crate::target_dir(root).join(&o.profile).join("vanillite")
        }
    };
    let binary =
        std::fs::canonicalize(&binary).map_err(|e| format!("{}: {e}", binary.display()))?;

    let server = Server::start(&binary, &work.join("server"), o.port)?;
    let queue = Mutex::new(clients.iter().enumerate().collect::<Vec<_>>());
    let results = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..o.jobs.min(clients.len()) {
            s.spawn(|| {
                loop {
                    let next = queue.lock().map(|mut q| q.pop()).ok().flatten();
                    let Some((index, client)) = next else { break };
                    let r = run_client(&server, &java, &work, client, index);
                    println!("client {}: {}", client.version, summary(&r));
                    if let Ok(mut all) = results.lock() {
                        all.push(r);
                    }
                }
            });
        }
    });
    let server_log = server.stop();
    let mut results = results.into_inner().unwrap_or_default();
    results.sort_by_key(|r| {
        o.versions
            .iter()
            .position(|v| *v == r.version)
            .unwrap_or(usize::MAX)
    });
    for r in &mut results {
        r.server_lines = server_log
            .lines()
            .filter(|l| {
                l.contains(&r.name) && (l.contains("/WARN]") || l.contains("/ERROR]"))
                    || l.contains("multiversion:") && l.contains(&format!("for {}:", r.version))
            })
            .map(str::to_owned)
            .collect();
    }

    let report = markdown(&results);
    std::fs::write(work.join("report.md"), &report)
        .map_err(|e| format!("{}: {e}", work.display()))?;
    let json: Vec<Value> = results.iter().map(VersionResult::json).collect();
    std::fs::write(
        work.join("result.json"),
        serde_json::to_string_pretty(&json).unwrap_or_default(),
    )
    .map_err(|e| format!("{}: {e}", work.display()))?;
    println!("\n{report}");
    println!("report: {}", work.join("report.md").display());
    let failed: Vec<&str> = results
        .iter()
        .filter(|r| !r.passed())
        .map(|r| r.version.as_str())
        .collect();
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("real clients failed: {}", failed.join(", ")))
    }
}

/// A downloaded client.
#[derive(Debug)]
struct Client {
    version: String,
    main_class: String,
    classpath: Vec<PathBuf>,
    assets: PathBuf,
    asset_index: String,
    java_major: u64,
}

/// Downloads what `version` needs to start into `cache` (each file once, SHA-1 checked).
fn prepare(cache: &Path, manifest: &Value, version: &str) -> Result<Client> {
    let url = manifest["versions"]
        .as_array()
        .and_then(|vs| vs.iter().find(|v| v["id"].as_str() == Some(version)))
        .and_then(|v| v["url"].as_str())
        .ok_or(format!(
            "version {version} not in Mojang's version manifest"
        ))?;
    let dir = cache.join("versions").join(version);
    let meta_path = dir.join(format!("{version}.json"));
    fetch(url, &meta_path, None)?;
    let meta: Value = serde_json::from_slice(
        &std::fs::read(&meta_path).map_err(|e| format!("{}: {e}", meta_path.display()))?,
    )
    .map_err(|e| format!("{}: {e}", meta_path.display()))?;

    let jar = dir.join("client.jar");
    fetch(
        vanilla::str_at(&meta, &["downloads", "client", "url"])?,
        &jar,
        meta["downloads"]["client"]["sha1"].as_str(),
    )?;
    let mut classpath = Vec::new();
    for lib in meta["libraries"].as_array().into_iter().flatten() {
        if !allowed(&lib["rules"]) {
            continue;
        }
        let artifact = &lib["downloads"]["artifact"];
        let (Some(path), Some(url)) = (artifact["path"].as_str(), artifact["url"].as_str()) else {
            continue;
        };
        let file = cache.join("libraries").join(path);
        if !classpath.contains(&file) {
            fetch(url, &file, artifact["sha1"].as_str())?;
            classpath.push(file);
        }
    }
    classpath.push(jar);

    let assets = cache.join("assets");
    let asset_index = vanilla::str_at(&meta, &["assetIndex", "id"])?.to_owned();
    let index_path = assets.join("indexes").join(format!("{asset_index}.json"));
    fetch(
        vanilla::str_at(&meta, &["assetIndex", "url"])?,
        &index_path,
        meta["assetIndex"]["sha1"].as_str(),
    )?;
    let index: Value = serde_json::from_slice(
        &std::fs::read(&index_path).map_err(|e| format!("{}: {e}", index_path.display()))?,
    )
    .map_err(|e| format!("{}: {e}", index_path.display()))?;
    for (name, object) in index["objects"].as_object().into_iter().flatten() {
        if SKIPPED_ASSETS.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        let Some(hash) = object["hash"].as_str().filter(|h| h.len() > 2) else {
            continue;
        };
        let prefix = hash.get(..2).unwrap_or_default();
        fetch(
            &format!("https://resources.download.minecraft.net/{prefix}/{hash}"),
            &assets.join("objects").join(prefix).join(hash),
            Some(hash),
        )?;
    }
    Ok(Client {
        version: version.to_owned(),
        main_class: vanilla::str_at(&meta, &["mainClass"])?.to_owned(),
        classpath,
        assets,
        asset_index,
        java_major: meta["javaVersion"]["majorVersion"].as_u64().unwrap_or(21),
    })
}

/// Whether a library's launcher rules let it load on this machine (Linux; feature rules never
/// match).
fn allowed(rules: &Value) -> bool {
    let Some(rules) = rules.as_array() else {
        return true;
    };
    let mut allow = false;
    for rule in rules {
        if rule.get("features").is_some() {
            continue;
        }
        let os = &rule["os"];
        let matches = os["name"].as_str().is_none_or(|n| n == "linux");
        if matches {
            allow = rule["action"].as_str() == Some("allow");
        }
    }
    allow
}

/// Downloads `url` to `to` unless it is there (and matches `sha1`).
fn fetch(url: &str, to: &Path, sha1: Option<&str>) -> Result<()> {
    if to.exists() && sha1.is_none_or(|s| vanilla::sha1_file(to).is_ok_and(|h| h == s)) {
        return Ok(());
    }
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    vanilla::download(url, to)?;
    if let Some(s) = sha1
        && vanilla::sha1_file(to)? != s
    {
        let _ = std::fs::remove_file(to);
        return Err(format!("{url}: SHA-1 mismatch"));
    }
    Ok(())
}

/// The local server: offline mode, RCON on `port + 1`.
#[derive(Debug)]
struct Server {
    child: Mutex<Child>,
    log: PathBuf,
    port: u16,
    rcon_port: u16,
    password: String,
}

impl Server {
    fn start(binary: &Path, dir: &Path, port: u16) -> Result<Self> {
        if dir.exists() {
            vanilla::remove_dir(dir)?;
        }
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let rcon_port = port.checked_add(1).ok_or("--port too high")?;
        let password = format!(
            "rc{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        );
        let properties = format!(
            "online-mode=false\nserver-ip=127.0.0.1\nserver-port={port}\nenable-rcon=true\n\
             rcon.port={rcon_port}\nrcon.password={password}\nlevel-seed=462\ngamemode=survival\n\
             difficulty=peaceful\nspawn-protection=0\nmax-players=50\nview-distance=4\n\
             simulation-distance=4\nallow-flight=true\nenable-query=false\nenable-status=true\n"
        );
        let write = |name: &str, text: &str| {
            std::fs::write(dir.join(name), text).map_err(|e| format!("{}: {e}", dir.display()))
        };
        write("server.properties", &properties)?;
        write("eula.txt", "eula=true\n")?;
        let log = dir.join("server.log");
        let out = std::fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let err = out.try_clone().map_err(|e| e.to_string())?;
        let child = Command::new(binary)
            .current_dir(dir)
            .env("VANILLITE_PLUGINS__BUKKIT__AUTO_SETUP", "false")
            // Packets the multi-version layer drops are logged at debug level.
            .env("VANILLITE_LOG", "debug")
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .map_err(|e| format!("{}: {e}", binary.display()))?;
        let server = Self {
            child: Mutex::new(child),
            log,
            port,
            rcon_port,
            password,
        };
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(180) {
            if server.read_log().contains("Done (") {
                println!("server: up on port {port}");
                return Ok(server);
            }
            let exited = server
                .child
                .lock()
                .map(|mut c| c.try_wait().ok().flatten().is_some())
                .unwrap_or(true);
            if exited {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        let log = server.stop();
        Err(format!("the server did not start:\n{}", tail(&log, 30)))
    }

    fn read_log(&self) -> String {
        std::fs::read(&self.log)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    }

    fn rcon(&self) -> Result<Rcon> {
        Rcon::connect(self.rcon_port, &self.password)
    }

    /// Stops the server (`stop`, killed after 30 s) and returns its log.
    fn stop(&self) -> String {
        if let Ok(mut r) = self.rcon() {
            let _ = r.cmd("stop");
        }
        if let Ok(mut child) = self.child.lock() {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(30) {
                if child.try_wait().ok().flatten().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        self.read_log()
    }
}

/// A minimal RCON client (Source RCON protocol, as Vanilla).
#[derive(Debug)]
struct Rcon {
    stream: TcpStream,
    id: i32,
}

impl Rcon {
    fn connect(port: u16, password: &str) -> Result<Self> {
        let stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("rcon: {e}"))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .map_err(|e| format!("rcon: {e}"))?;
        let mut r = Self { stream, id: 0 };
        let (id, _) = r.request(3, password)?;
        if id == -1 {
            return Err("rcon: wrong password".to_owned());
        }
        Ok(r)
    }

    fn request(&mut self, kind: i32, body: &str) -> Result<(i32, String)> {
        self.id = self.id.wrapping_add(1);
        let len = i32::try_from(body.len() + 10).map_err(|e| e.to_string())?;
        let mut packet = Vec::new();
        packet.extend(len.to_le_bytes());
        packet.extend(self.id.to_le_bytes());
        packet.extend(kind.to_le_bytes());
        packet.extend(body.as_bytes());
        packet.extend([0, 0]);
        self.stream
            .write_all(&packet)
            .map_err(|e| format!("rcon: {e}"))?;
        let mut head = [0u8; 4];
        self.stream
            .read_exact(&mut head)
            .map_err(|e| format!("rcon: {e}"))?;
        let len = usize::try_from(i32::from_le_bytes(head)).map_err(|e| e.to_string())?;
        let mut rest = vec![0u8; len];
        self.stream
            .read_exact(&mut rest)
            .map_err(|e| format!("rcon: {e}"))?;
        let id = rest
            .get(..4)
            .and_then(|b| b.try_into().ok())
            .map(i32::from_le_bytes)
            .unwrap_or(-1);
        let text = rest.get(8..len.saturating_sub(2)).unwrap_or_default();
        Ok((id, String::from_utf8_lossy(text).into_owned()))
    }

    fn cmd(&mut self, command: &str) -> Result<String> {
        self.request(2, command).map(|(_, text)| text)
    }
}

/// The outcome of one version.
#[derive(Debug)]
struct VersionResult {
    version: String,
    name: String,
    steps: Vec<(&'static str, std::result::Result<String, String>)>,
    client_errors: Vec<String>,
    client_warnings: Vec<String>,
    server_lines: Vec<String>,
}

/// The steps in the order they run (the table's columns).
const STEPS: &[&str] = &[
    "join",
    "walk",
    "break",
    "place",
    "inventory",
    "chest",
    "chat",
    "command",
    "portal",
    "respawn",
    "leave",
    "client log",
];

impl VersionResult {
    fn passed(&self) -> bool {
        self.steps.len() == STEPS.len() && self.steps.iter().all(|(_, r)| r.is_ok())
    }

    fn json(&self) -> Value {
        json!({
            "version": self.version,
            "passed": self.passed(),
            "steps": self.steps.iter().map(|(n, r)| json!({
                "step": n,
                "passed": r.is_ok(),
                "detail": match r { Ok(d) | Err(d) => d },
            })).collect::<Vec<_>>(),
            "client_errors": self.client_errors,
            "client_warnings": self.client_warnings,
            "server_lines": self.server_lines,
        })
    }
}

fn summary(r: &VersionResult) -> String {
    if r.passed() {
        return "passed".to_owned();
    }
    let failed: Vec<&str> = r
        .steps
        .iter()
        .filter(|(_, s)| s.is_err())
        .map(|(n, _)| *n)
        .collect();
    format!("FAILED ({})", failed.join(", "))
}

fn markdown(results: &[VersionResult]) -> String {
    let mut s = format!("| version | {} |\n|---|", STEPS.join(" | "));
    for _ in STEPS {
        s.push_str("---|");
    }
    s.push('\n');
    for r in results {
        s.push_str(&format!("| {} |", r.version));
        for step in STEPS {
            let cell = match r.steps.iter().find(|(n, _)| n == step) {
                Some((_, Ok(_))) => "✅",
                Some((_, Err(_))) => "❌",
                None => "–",
            };
            s.push_str(&format!(" {cell} |"));
        }
        s.push('\n');
    }
    for r in results {
        let failed: Vec<_> = r.steps.iter().filter(|(_, x)| x.is_err()).collect();
        if failed.is_empty() && r.client_warnings.is_empty() && r.server_lines.is_empty() {
            continue;
        }
        s.push_str(&format!("\n### {}\n", r.version));
        for (n, x) in failed {
            if let Err(e) = x {
                s.push_str(&format!("- {n}: {}\n", e.replace('\n', "\n  ")));
            }
        }
        for w in r.client_warnings.iter().take(20) {
            s.push_str(&format!("- client warning: `{w}`\n"));
        }
        for w in r.server_lines.iter().take(20) {
            s.push_str(&format!("- server: `{w}`\n"));
        }
    }
    s
}

fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    all.get(all.len().saturating_sub(lines)..)
        .unwrap_or_default()
        .join("\n")
}

/// Runs one client through all steps.
fn run_client(
    server: &Server,
    java: &Path,
    work: &Path,
    client: &Client,
    index: usize,
) -> VersionResult {
    let name = format!("rc{}", client.version.replace('.', "_"));
    let mut result = VersionResult {
        version: client.version.clone(),
        name: name.clone(),
        steps: Vec::new(),
        client_errors: Vec::new(),
        client_warnings: Vec::new(),
        server_lines: Vec::new(),
    };
    let dir = work.join("clients").join(&client.version);
    let mut session = match Session::start(server, java, &dir, client, &name, index) {
        Ok(s) => s,
        Err(e) => {
            result.steps.push(("join", Err(e)));
            return result;
        }
    };
    for step in STEPS {
        let r = session.step(step);
        session.screenshot(&format!(
            "{:02}-{}",
            result.steps.len(),
            step.replace(' ', "-")
        ));
        let fatal = r.is_err() && matches!(*step, "join");
        result.steps.push((step, r));
        if fatal {
            break;
        }
        if *step != "leave" && *step != "client log" && !session.online() {
            result.steps.push((
                "client log",
                Err(format!(
                    "disconnected after {step}: {}",
                    session.disconnect_reason()
                )),
            ));
            break;
        }
    }
    let (errors, warnings) = session.client_log_lines();
    result.client_errors = errors;
    result.client_warnings = warnings;
    session.stop();
    result
}

/// A running client in its own X display, driven by `xdotool`, checked over RCON.
#[derive(Debug)]
struct Session {
    display: String,
    xvfb: Child,
    client: Child,
    log: PathBuf,
    dir: PathBuf,
    name: String,
    rcon: Rcon,
    /// The x coordinate of this client's platform (platforms are 16 blocks apart).
    x: i32,
}

impl Session {
    fn start(
        server: &Server,
        java: &Path,
        dir: &Path,
        client: &Client,
        name: &str,
        index: usize,
    ) -> Result<Self> {
        if dir.exists() {
            vanilla::remove_dir(dir)?;
        }
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        std::fs::write(dir.join("options.txt"), OPTIONS)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        std::fs::create_dir_all(dir.join("natives"))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        let (mut xvfb, display) = start_xvfb()?;
        let log = dir.join("client.log");
        let out = std::fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let err = out.try_clone().map_err(|e| e.to_string())?;
        let classpath = std::env::join_paths(&client.classpath).map_err(|e| e.to_string())?;
        let child = Command::new(java)
            .current_dir(dir)
            .env("DISPLAY", &display)
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("LP_NUM_THREADS", "2")
            .arg("-Xmx2G")
            .arg(format!(
                "-Dorg.lwjgl.system.SharedLibraryExtractPath={}",
                dir.join("natives").display()
            ))
            .arg("-cp")
            .arg(classpath)
            .arg(&client.main_class)
            .args([
                "--username",
                name,
                "--version",
                &client.version,
                "--gameDir",
            ])
            .arg(dir)
            .arg("--assetsDir")
            .arg(&client.assets)
            .args([
                "--assetIndex",
                &client.asset_index,
                "--accessToken",
                "0",
                "--userType",
                "legacy",
                "--versionType",
                "release",
                "--width",
                &WIDTH.to_string(),
                "--height",
                &HEIGHT.to_string(),
                "--quickPlayMultiplayer",
                &format!("127.0.0.1:{}", server.port),
            ])
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn();
        let client_child = match child {
            Ok(c) => c,
            Err(e) => {
                let _ = xvfb.kill();
                return Err(format!("{}: {e}", java.display()));
            }
        };
        let rcon = server.rcon()?;
        let x = i32::try_from(index).unwrap_or(0).saturating_mul(16);
        Ok(Self {
            display,
            xvfb,
            client: client_child,
            log,
            dir: dir.to_owned(),
            name: name.to_owned(),
            rcon,
            x,
        })
    }

    fn stop(mut self) {
        let _ = self.client.kill();
        let _ = self.client.wait();
        let _ = self.xvfb.kill();
        let _ = self.xvfb.wait();
    }

    fn step(&mut self, step: &str) -> std::result::Result<String, String> {
        match step {
            "join" => self.join(),
            "walk" => self.walk(),
            "break" => self.break_block(),
            "place" => self.place(),
            "inventory" => self.inventory(),
            "chest" => self.chest(),
            "chat" => self.chat(),
            "command" => self.command(),
            "portal" => self.portal(),
            "respawn" => self.respawn(),
            "leave" => self.leave(),
            "client log" => {
                let (errors, _) = self.client_log_lines();
                if errors.is_empty() {
                    Ok("no errors".to_owned())
                } else {
                    Err(errors.join("\n"))
                }
            }
            _ => Err(format!("unknown step {step}")),
        }
    }

    fn rcon(&mut self, command: &str) -> Result<String> {
        self.rcon.cmd(command)
    }

    fn xdo(&self, args: &[&str]) -> Result<String> {
        let out = Command::new("xdotool")
            .env("DISPLAY", &self.display)
            .args(args)
            .output()
            .map_err(|e| format!("xdotool: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "xdotool {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn key(&self, key: &str) -> Result<()> {
        self.xdo(&["key", "--delay", "60", key]).map(drop)
    }

    fn client_log(&self) -> String {
        std::fs::read(&self.log)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    }

    /// Error lines of the client log (the benign ones of an offline client left out) and the
    /// warnings worth a look.
    fn client_log_lines(&self) -> (Vec<String>, Vec<String>) {
        let log = self.client_log();
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        for line in log.lines() {
            if BENIGN.iter().any(|b| line.contains(b)) {
                continue;
            }
            let lower = line.to_lowercase();
            if line.contains("/ERROR]")
                || line.contains("/FATAL]")
                || lower.contains("lost connection")
                || lower.contains("disconnected from server")
                || line.contains("Exception") && !line.starts_with('\t') && !line.contains("/WARN]")
            {
                errors.push(line.to_owned());
            } else if line.contains("/WARN]") && !warnings.contains(&line.to_owned()) {
                warnings.push(line.to_owned());
            }
        }
        (errors, warnings)
    }

    fn online(&mut self) -> bool {
        let name = self.name.clone();
        self.rcon("list").is_ok_and(|l| listed(&l, &name))
    }

    fn disconnect_reason(&mut self) -> String {
        let log = self.client_log();
        let lines: Vec<&str> = log
            .lines()
            .filter(|l| {
                let l = l.to_lowercase();
                l.contains("disconnect") || l.contains("lost connection") || l.contains("error")
            })
            .collect();
        tail(&lines.join("\n"), 5)
    }

    /// The player's position over RCON.
    fn position(&mut self) -> Result<[f64; 3]> {
        let out = self.rcon(&format!("data get entity {} Pos", self.name))?;
        let inner = out
            .rsplit_once('[')
            .and_then(|(_, r)| r.split_once(']'))
            .map(|(i, _)| i)
            .ok_or(format!("position: {out}"))?;
        let mut pos = [0.0; 3];
        let mut parts = inner.split(',');
        for p in &mut pos {
            *p = parts
                .next()
                .map(|s| s.trim().trim_end_matches('d'))
                .and_then(|s| s.parse().ok())
                .ok_or(format!("position: {out}"))?;
        }
        Ok(pos)
    }

    /// Runs RCON commands, failing on an error answer.
    fn setup(&mut self, commands: &[String]) -> Result<()> {
        for c in commands {
            let out = self.rcon(c)?;
            let lower = out.to_lowercase();
            if [
                "unknown",
                "incorrect",
                "not loaded",
                "no entity",
                "no player",
                "expected",
            ]
            .iter()
            .any(|e| lower.contains(e))
            {
                return Err(format!("`{c}`: {out}"));
            }
        }
        Ok(())
    }

    /// Whether `execute if <condition>` passes.
    fn test(&mut self, condition: &str) -> Result<bool> {
        let out = self.rcon(&format!("execute if {condition}"))?;
        Ok(out.contains("passed"))
    }

    /// Polls `condition` for up to `seconds`.
    fn wait_for(&mut self, seconds: u64, condition: &str) -> Result<bool> {
        let start = Instant::now();
        loop {
            if self.test(condition)? {
                return Ok(true);
            }
            if start.elapsed() > Duration::from_secs(seconds) {
                return Ok(false);
            }
            sleep_ms(500);
        }
    }

    fn teleport(&mut self, x: f64, z: f64, yaw: f64, pitch: f64) -> Result<()> {
        let c = format!("tp {} {x} {PLATFORM_Y} {z} {yaw} {pitch}", self.name);
        self.setup(&[c])?;
        sleep_ms(1000);
        Ok(())
    }

    fn join(&mut self) -> std::result::Result<String, String> {
        let start = Instant::now();
        loop {
            if self.online() {
                break;
            }
            if self.client.try_wait().ok().flatten().is_some() {
                return Err(format!(
                    "the client exited:\n{}",
                    tail(&self.client_log(), 15)
                ));
            }
            if start.elapsed() > Duration::from_secs(300) {
                return Err(format!(
                    "not online after 300 s:\n{}",
                    self.disconnect_reason()
                ));
            }
            sleep_ms(1000);
        }
        let joined = start.elapsed().as_secs();
        // The window gets the keyboard focus (there is no window manager).
        let mut window = String::new();
        while window.is_empty() && start.elapsed() < Duration::from_secs(400) {
            window = self
                // By class: newer clients set a UTF-8 window name xdotool does not match.
                .xdo(&["search", "--onlyvisible", "--class", "."])
                .unwrap_or_default()
                .lines()
                .last()
                .unwrap_or_default()
                .to_owned();
            sleep_ms(500);
        }
        if window.is_empty() {
            return Err("no client window".to_owned());
        }
        self.xdo(&["windowfocus", &window])?;
        self.xdo(&[
            "mousemove",
            &(WIDTH / 2).to_string(),
            &(HEIGHT / 2).to_string(),
        ])?;
        let (x, n) = (self.x, self.name.clone());
        let y = PLATFORM_Y;
        // A platform high above the terrain: stone under dirt, air above, room for the portal.
        self.setup(&[
            format!("op {n}"),
            format!("gamemode survival {n}"),
            format!("clear {n}"),
            format!("tp {n} {}.5 {y} 0.5", x),
        ])?;
        // The chunks around the platform load after the teleport.
        let start = Instant::now();
        while self
            .rcon(&format!(
                "fill {} {} -10 {} {} 4 stone",
                x - 3,
                y - 2,
                x + 3,
                y - 2
            ))?
            .contains("not loaded")
            && start.elapsed() < Duration::from_secs(60)
        {
            sleep_ms(1000);
        }
        self.setup(&[
            format!("fill {} {} -10 {} {} 4 stone", x - 3, y - 2, x + 3, y - 2),
            format!("fill {} {} -10 {} {} 4 dirt", x - 3, y - 1, x + 3, y - 1),
            format!("fill {} {y} -10 {} {} 4 air", x - 3, x + 3, y + 4),
        ])?;
        sleep_ms(4000);
        self.screenshot("joined");
        Ok(format!("online after {joined} s"))
    }

    fn screenshot(&self, name: &str) {
        let _ = Command::new("import")
            .env("DISPLAY", &self.display)
            .args(["-window", "root"])
            .arg(self.dir.join(format!("{name}.png")))
            .output();
    }

    fn walk(&mut self) -> std::result::Result<String, String> {
        let x = f64::from(self.x) + 0.5;
        self.teleport(x, -1.5, 0.0, 0.0)?;
        let before = self.position()?;
        self.xdo(&["keydown", "w", "sleep", "0.8", "keyup", "w"])?;
        sleep_ms(1000);
        let after = self.position()?;
        let moved = after[2] - before[2];
        if moved > 1.0 {
            Ok(format!("walked {moved:.2} blocks"))
        } else {
            Err(format!("moved {moved:.2} blocks: {before:?} → {after:?}"))
        }
    }

    /// The block two ahead of the standing position, at the platform's top layer.
    fn target(&self) -> String {
        format!("{} {} 2", self.x, PLATFORM_Y - 1)
    }

    fn look_ahead(&mut self) -> Result<()> {
        let x = f64::from(self.x) + 0.5;
        self.teleport(x, 0.5, 0.0, PITCH_AHEAD)
    }

    fn break_block(&mut self) -> std::result::Result<String, String> {
        let target = self.target();
        // Stone behind the dirt: the held button must not break through to the next block
        // (the place step aims at its face).
        self.setup(&[
            format!("setblock {target} dirt"),
            format!("setblock {} {} 3 stone", self.x, PLATFORM_Y - 1),
        ])?;
        self.look_ahead()?;
        self.xdo(&["mousedown", "1", "sleep", "1.5", "mouseup", "1"])?;
        if self.wait_for(5, &format!("block {target} air"))? {
            Ok("dirt broken".to_owned())
        } else {
            Err(format!("block at {target} still there"))
        }
    }

    fn place(&mut self) -> std::result::Result<String, String> {
        let (target, n) = (self.target(), self.name.clone());
        self.setup(&[format!("item replace entity {n} hotbar.0 with stone 16")])?;
        self.key("1")?;
        self.look_ahead()?;
        self.xdo(&["click", "3"])?;
        if self.wait_for(5, &format!("block {target} stone"))? {
            Ok("stone placed".to_owned())
        } else {
            Err(format!("no stone at {target}"))
        }
    }

    /// Screen position of a slot (`x`, `y` in the container's GUI coordinates) of a container
    /// screen `height` GUI pixels high (176 wide).
    fn slot(x: i32, y: i32, height: i32) -> (String, String) {
        let left = (WIDTH / GUI_SCALE - 176) / 2;
        let top = (HEIGHT / GUI_SCALE - height) / 2;
        (
            ((left + x + 8) * GUI_SCALE).to_string(),
            ((top + y + 8) * GUI_SCALE).to_string(),
        )
    }

    fn shift_click(&self, at: (String, String)) -> Result<()> {
        self.xdo(&[
            "mousemove",
            &at.0,
            &at.1,
            "sleep",
            "0.3",
            "keydown",
            "shift",
            "sleep",
            "0.2",
            "click",
            "1",
            "sleep",
            "0.2",
            "keyup",
            "shift",
        ])
        .map(drop)
    }

    fn inventory(&mut self) -> std::result::Result<String, String> {
        let n = self.name.clone();
        self.setup(&[format!("item replace entity {n} hotbar.0 with stone 16")])?;
        sleep_ms(500);
        self.key("e")?;
        sleep_ms(1500);
        self.screenshot("inventory");
        // Hotbar slot 0 of the inventory screen (176 × 166): shift-click moves the stack into
        // the main inventory.
        self.shift_click(Self::slot(8, 142, 166))?;
        sleep_ms(1000);
        self.key("Escape")?;
        sleep_ms(500);
        let moved = self.wait_for(3, &format!("items entity {n} inventory.* stone"))?;
        let left = self.test(&format!("items entity {n} hotbar.0 stone"))?;
        if moved && !left {
            Ok("stack moved from the hotbar into the inventory".to_owned())
        } else {
            Err(format!(
                "stack not moved (in main inventory: {moved}, still in hotbar: {left})"
            ))
        }
    }

    fn chest(&mut self) -> std::result::Result<String, String> {
        let n = self.name.clone();
        let chest = format!("{} {PLATFORM_Y} 2", self.x);
        self.setup(&[
            format!("clear {n}"),
            format!("setblock {chest} chest[facing=north]"),
            format!("item replace block {chest} container.0 with diamond"),
        ])?;
        self.look_ahead()?;
        self.xdo(&["click", "3"])?;
        sleep_ms(1500);
        self.screenshot("chest");
        // Slot 0 of a single chest's screen (176 × 168).
        self.shift_click(Self::slot(8, 18, 168))?;
        sleep_ms(1000);
        self.key("Escape")?;
        sleep_ms(500);
        let taken = self.wait_for(3, &format!("items entity {n} container.* diamond"))?;
        self.setup(&[format!("setblock {chest} air")])?;
        if taken {
            Ok("diamond taken out of the chest".to_owned())
        } else {
            Err("the diamond is not in the player's inventory".to_owned())
        }
    }

    fn chat(&mut self) -> std::result::Result<String, String> {
        let text = format!("hello from {}", self.name);
        self.key("t")?;
        sleep_ms(1000);
        self.xdo(&["type", "--delay", "40", &text])?;
        self.key("Return")?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if self
                .client_log()
                .lines()
                .any(|l| l.contains("[CHAT]") && l.contains(&text))
            {
                return Ok("message came back to the client".to_owned());
            }
            sleep_ms(500);
        }
        Err(format!("\"{text}\" not in the client's chat"))
    }

    fn command(&mut self) -> std::result::Result<String, String> {
        let x = self.x;
        self.key("t")?;
        sleep_ms(1000);
        self.xdo(&[
            "type",
            "--delay",
            "40",
            &format!("/tp @s {x}.5 {PLATFORM_Y} -2.5"),
        ])?;
        self.key("Return")?;
        sleep_ms(2000);
        let pos = self.position()?;
        if (pos[0] - f64::from(x) - 0.5).abs() < 0.2 && (pos[2] + 2.5).abs() < 0.2 {
            Ok("/tp moved the player".to_owned())
        } else {
            Err(format!("/tp: player at {pos:?}"))
        }
    }

    fn portal(&mut self) -> std::result::Result<String, String> {
        let (x, n, y) = (self.x, self.name.clone(), PLATFORM_Y);
        self.setup(&[
            format!(
                "fill {} {} -8 {} {} -8 obsidian",
                x - 1,
                y - 1,
                x + 2,
                y + 3
            ),
            format!(
                "fill {x} {y} -8 {} {} -8 nether_portal[axis=x]",
                x + 1,
                y + 2
            ),
            format!("tp {n} {}.0 {y} -7.5 0 0", x + 1),
        ])?;
        // RCON answers commands in the server's overworld context only: in the nether is
        // "online, not in the overworld, and the advancement for entering the nether reached
        // the client".
        let overworld =
            format!("execute in minecraft:overworld if entity @a[name={n},distance=0..]");
        let deeper = format!("{n} has made the advancement [We Need to Go Deeper]");
        let start = Instant::now();
        let mut arrived = false;
        while start.elapsed() < Duration::from_secs(30) {
            if self.client_log().contains(&deeper)
                && self.online()
                && self.rcon(&overworld)?.contains("failed")
            {
                arrived = true;
                break;
            }
            sleep_ms(500);
        }
        if !arrived {
            return Err("not in the nether 30 s after entering the portal".to_owned());
        }
        let took = start.elapsed().as_secs();
        sleep_ms(5000);
        self.screenshot("nether");
        self.setup(&[format!(
            "execute in minecraft:overworld run tp {n} {x}.5 {y} 0.5"
        )])?;
        let back = self.wait_for(10, &format!("entity @a[name={n},distance=0..]"))?;
        if back {
            Ok(format!("nether after {took} s, back in the overworld"))
        } else {
            Err("not back in the overworld".to_owned())
        }
    }

    fn respawn(&mut self) -> std::result::Result<String, String> {
        let n = self.name.clone();
        self.setup(&[format!("kill {n}")])?;
        sleep_ms(3000);
        self.screenshot("death");
        // The death screen's "Respawn" button: 200 × 20 at (width / 2 - 100, height / 4 + 72).
        let (gw, gh) = (WIDTH / GUI_SCALE, HEIGHT / GUI_SCALE);
        let bx = (gw / 2) * GUI_SCALE;
        let by = (gh / 4 + 72 + 10) * GUI_SCALE;
        let alive = format!("entity @a[name={n},nbt={{Health:20.0f}}]");
        self.xdo(&[
            "mousemove",
            &bx.to_string(),
            &by.to_string(),
            "sleep",
            "0.3",
            "click",
            "1",
        ])?;
        if self.wait_for(5, &alive)? {
            return Ok("respawned by the death screen's button".to_owned());
        }
        Err("still dead after clicking Respawn".to_owned())
    }

    fn leave(&mut self) -> std::result::Result<String, String> {
        // A screen left over from the respawn (terrain loading) swallows the first Escape:
        // up to three tries.
        for attempt in 1..=3 {
            sleep_ms(2000);
            self.key("Escape")?;
            sleep_ms(1500);
            self.screenshot(&format!("pause-{attempt}"));
            // The pause screen's last button is "Disconnect": backwards tab focuses it.
            self.key("shift+Tab")?;
            sleep_ms(300);
            self.key("Return")?;
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(5) {
                if !self.online() {
                    return Ok(format!("disconnected by the pause screen (try {attempt})"));
                }
                sleep_ms(500);
            }
        }
        Err("still online after three tries of Disconnect".to_owned())
    }
}

/// Starts Xvfb on the first display without a lock file from :100 on (one at a time: two
/// servers started together could pick the same display).
fn start_xvfb() -> Result<(Child, String)> {
    static START: Mutex<()> = Mutex::new(());
    let _guard = START.lock().map_err(|e| e.to_string())?;
    for n in 100..400 {
        if Path::new(&format!("/tmp/.X{n}-lock")).exists() {
            continue;
        }
        let display = format!(":{n}");
        let mut xvfb = Command::new("Xvfb")
            .args([display.as_str(), "-nolisten", "tcp", "-screen", "0"])
            .arg(format!("{WIDTH}x{HEIGHT}x24"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Xvfb: {e}"))?;
        let socket = PathBuf::from(format!("/tmp/.X11-unix/X{n}"));
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if xvfb.try_wait().ok().flatten().is_some() {
                break;
            }
            if socket.exists() {
                return Ok((xvfb, display));
            }
            sleep_ms(100);
        }
        let _ = xvfb.kill();
        let _ = xvfb.wait();
    }
    Err("Xvfb did not start on any display from :100 to :399".to_owned())
}

/// Whether the answer of `list` names `name`.
fn listed(list: &str, name: &str) -> bool {
    list.rsplit_once(':')
        .map(|(_, names)| names.split(',').any(|n| n.trim() == name))
        .unwrap_or(false)
}

fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// The client options: no pausing without focus, the first-start screens skipped, a small view
/// distance and cheap graphics for software rendering, the GUI scale the screen positions
/// assume. Keys an older version does not know are ignored by it.
const OPTIONS: &str = "pauseOnLostFocus:false
onboardAccessibility:false
skipMultiplayerWarning:true
joinedFirstServer:true
tutorialStep:none
narrator:0
guiScale:2
renderDistance:4
simulationDistance:5
maxFps:30
enableVsync:false
graphicsMode:0
renderClouds:\"false\"
particles:2
mipmapLevels:0
entityShadows:false
autoJump:false
realmsNotifications:false
fullscreen:false
soundCategory_master:0.0
";
