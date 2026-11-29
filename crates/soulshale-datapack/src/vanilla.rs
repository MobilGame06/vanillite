//! The Vanilla data pack, taken from Mojang's server jar on first start.
//!
//! Mojang content is never shipped with Soulshale. The server downloads `server.jar` from the
//! URL pinned in `soulshale_data::version` (the user has accepted the EULA), checks its SHA-1,
//! and extracts `data/**` of the inner server jar into `<cache>/vanilla/<sha1>/`. Offline
//! installs pass a local copy of the same jar instead.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha1::{Digest, Sha1};
use soulshale_data::version::{SERVER_JAR_SHA1, SERVER_JAR_URL, VERSION_ID};

use crate::{Error, io_err};

/// Marks a completely extracted pack.
const COMPLETE: &str = ".complete";
/// Vanilla's English translations inside the pack directory (`Language.loadDefault`).
pub const LANGUAGE_FILE: &str = "assets/minecraft/lang/en_us.json";

/// Returns the directory of the extracted Vanilla data pack (it contains `data/minecraft/`),
/// extracting it first if needed.
///
/// `local_jar` is used instead of a download when given; it must be the pinned jar too.
///
/// Safe to call from several processes and threads at once (e.g. tests run in parallel): each
/// call works in its own temporary files, and the first complete pack to be renamed into place
/// wins.
pub fn ensure_vanilla_pack(cache_dir: &Path, local_jar: Option<&Path>) -> Result<PathBuf, Error> {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let root = cache_dir.join("vanilla");
    let pack = root.join(SERVER_JAR_SHA1);
    if pack.join(COMPLETE).exists() {
        return Ok(pack);
    }
    // Unique per process and call, so parallel callers never share a temporary file.
    let unique = format!(
        "{}-{}",
        std::process::id(),
        CALLS.fetch_add(1, Ordering::Relaxed)
    );
    std::fs::create_dir_all(&root).map_err(io_err(&root))?;

    let kept = kept_jar(&root);
    let (jar, downloaded) = match local_jar {
        Some(p) => (p.to_path_buf(), false),
        // A jar kept by `ensure_server_jar` saves the download.
        None if kept.is_file() => (kept, false),
        None => {
            let p = root.join(format!("server-{VERSION_ID}.{unique}.jar"));
            download(SERVER_JAR_URL, &p)?;
            (p, true)
        }
    };
    check_jar(&jar, downloaded)?;

    let tmp = root.join(format!("{SERVER_JAR_SHA1}.{unique}.tmp"));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp).map_err(io_err(&tmp))?;
    }
    std::fs::create_dir_all(&tmp).map_err(io_err(&tmp))?;
    let inner = tmp.join("server.jar");
    copy_entry(
        &jar,
        &format!("META-INF/versions/{VERSION_ID}/server-{VERSION_ID}.jar"),
        &inner,
    )?;
    extract_data(&inner, &tmp)?;
    std::fs::remove_file(&inner).map_err(io_err(&inner))?;
    File::create(tmp.join(COMPLETE)).map_err(io_err(&tmp))?;
    if downloaded {
        let _ = std::fs::remove_file(&jar);
    }
    if pack.join(COMPLETE).exists() {
        // Another process finished first.
        let _ = std::fs::remove_dir_all(&tmp);
        return Ok(pack);
    }
    if pack.exists() && !pack.join(COMPLETE).exists() {
        std::fs::remove_dir_all(&pack).map_err(io_err(&pack))?;
    }
    if let Err(e) = std::fs::rename(&tmp, &pack) {
        let _ = std::fs::remove_dir_all(&tmp);
        if pack.join(COMPLETE).exists() {
            return Ok(pack);
        }
        return Err(io_err(&pack)(e));
    }
    Ok(pack)
}

/// Where [`ensure_server_jar`] keeps the downloaded server jar in the cache's `vanilla` folder.
fn kept_jar(root: &Path) -> PathBuf {
    root.join(format!("server-{SERVER_JAR_SHA1}.jar"))
}

/// Returns Mojang's server jar of this version (the bundler jar with the inner server jar and
/// its libraries): `local_jar` when given, else a copy kept in `<cache>/vanilla/`, downloaded
/// once from the pinned URL. Both are checked against the pinned SHA-1. Used by plugins that
/// load Mojang's classes on the user's machine (the Bukkit layer's NMS mode); the server itself
/// only needs the extracted data pack.
///
/// Safe to call from several processes at once: the download goes to a temporary file that is
/// renamed into place.
pub fn ensure_server_jar(cache_dir: &Path, local_jar: Option<&Path>) -> Result<PathBuf, Error> {
    if let Some(jar) = local_jar {
        check_jar(jar, false)?;
        return Ok(jar.to_path_buf());
    }
    let root = cache_dir.join("vanilla");
    let kept = kept_jar(&root);
    if kept.is_file() && check_jar(&kept, false).is_ok() {
        return Ok(kept);
    }
    std::fs::create_dir_all(&root).map_err(io_err(&root))?;
    let tmp = root.join(format!("server-{VERSION_ID}.{}.jar", std::process::id()));
    download(SERVER_JAR_URL, &tmp)?;
    check_jar(&tmp, true)?;
    std::fs::rename(&tmp, &kept).map_err(io_err(&kept))?;
    Ok(kept)
}

/// Checks the pinned SHA-1 of a server jar; a downloaded jar that fails is removed.
fn check_jar(jar: &Path, downloaded: bool) -> Result<(), Error> {
    let actual = sha1_hex(jar)?;
    if actual != SERVER_JAR_SHA1 {
        if downloaded {
            let _ = std::fs::remove_file(jar);
        }
        return Err(Error::Checksum {
            path: jar.to_path_buf(),
            expected: SERVER_JAR_SHA1,
            actual,
        });
    }
    Ok(())
}

/// Returns Vanilla's `en_us.json` of the extracted pack at `pack`, extracting it from the
/// server jar first if a pack of an older Soulshale lacks it (`local_jar` or a download).
pub fn ensure_language(pack: &Path, local_jar: Option<&Path>) -> Result<PathBuf, Error> {
    let file = pack.join(LANGUAGE_FILE);
    if file.exists() {
        return Ok(file);
    }
    let root = pack.parent().unwrap_or(pack);
    let kept = kept_jar(root);
    let (jar, downloaded) = match local_jar {
        Some(p) => (p.to_path_buf(), false),
        // A jar kept by `ensure_server_jar` saves the download.
        None if kept.is_file() => (kept, false),
        None => {
            let p = root.join(format!("server-{VERSION_ID}.{}.jar", std::process::id()));
            download(SERVER_JAR_URL, &p)?;
            (p, true)
        }
    };
    check_jar(&jar, downloaded)?;
    let inner = root.join(format!("inner-{VERSION_ID}.{}.jar", std::process::id()));
    let copied = copy_entry(
        &jar,
        &format!("META-INF/versions/{VERSION_ID}/server-{VERSION_ID}.jar"),
        &inner,
    );
    if downloaded {
        let _ = std::fs::remove_file(&jar);
    }
    copied?;
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    let extracted = copy_entry(&inner, LANGUAGE_FILE, &tmp);
    let _ = std::fs::remove_file(&inner);
    extracted?;
    std::fs::rename(&tmp, &file).map_err(io_err(&file))?;
    Ok(file)
}

pub(crate) fn open_zip(jar: &Path) -> Result<zip::ZipArchive<File>, Error> {
    let file = File::open(jar).map_err(io_err(jar))?;
    zip::ZipArchive::new(file).map_err(|e| Error::Jar(jar.to_path_buf(), e.to_string()))
}

/// Copies one entry of a zip file to `to`.
fn copy_entry(jar: &Path, name: &str, to: &Path) -> Result<(), Error> {
    let mut zip = open_zip(jar)?;
    let mut entry = zip
        .by_name(name)
        .map_err(|e| Error::Jar(jar.to_path_buf(), format!("{name}: {e}")))?;
    let mut out = BufWriter::new(File::create(to).map_err(io_err(to))?);
    std::io::copy(&mut entry, &mut out).map_err(io_err(to))?;
    out.flush().map_err(io_err(to))
}

/// Extracts every file under `data/` and the English translations of the inner server jar into
/// `dir`.
fn extract_data(jar: &Path, dir: &Path) -> Result<(), Error> {
    let mut zip = open_zip(jar)?;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| Error::Jar(jar.to_path_buf(), e.to_string()))?;
        let name = entry
            .name()
            .map_err(|e| Error::Jar(jar.to_path_buf(), e.to_string()))?;
        if entry.is_dir() || !(name.starts_with("data/") || name == LANGUAGE_FILE) {
            continue;
        }
        // `enclosed_name` rejects absolute paths and `..` components.
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let to = dir.join(rel);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        let mut out = BufWriter::new(File::create(&to).map_err(io_err(&to))?);
        std::io::copy(&mut entry, &mut out).map_err(io_err(&to))?;
        out.flush().map_err(io_err(&to))?;
    }
    Ok(())
}

fn sha1_hex(path: &Path) -> Result<String, Error> {
    let mut file = File::open(path).map_err(io_err(path))?;
    let mut hasher = Sha1::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf).map_err(io_err(path))?;
        let Some(chunk) = buf.get(..n).filter(|c| !c.is_empty()) else {
            break;
        };
        hasher.update(chunk);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

#[cfg(feature = "fetch")]
fn download(url: &str, to: &Path) -> Result<(), Error> {
    let part = to.with_extension("part");
    let mut reader = ureq::get(url)
        .call()
        .map_err(|e| Error::Download(format!("{url}: {e}")))?
        .into_body()
        .into_reader();
    let mut out = BufWriter::new(File::create(&part).map_err(io_err(&part))?);
    std::io::copy(&mut reader, &mut out).map_err(|e| Error::Download(format!("{url}: {e}")))?;
    out.flush().map_err(io_err(&part))?;
    drop(out);
    std::fs::rename(&part, to).map_err(io_err(to))
}

#[cfg(not(feature = "fetch"))]
fn download(url: &str, _to: &Path) -> Result<(), Error> {
    Err(Error::Download(format!(
        "built without the `fetch` feature; download {url} and pass it as a local jar"
    )))
}
