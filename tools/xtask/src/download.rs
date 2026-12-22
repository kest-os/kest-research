//! Files from elsewhere, each identified by its SHA-256.
//!
//! They are downloaded once into a content-addressed cache outside the
//! source tree and verified again every time they are used.

use crate::{Result, execute, sha256};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

/// `$XDG_CACHE_HOME/kest/sha256`, where each file is named after its digest.
pub fn cache() -> Result<PathBuf> {
    let base = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".cache")))
        .ok_or("set XDG_CACHE_HOME to an absolute path")?;
    let cache = base.join("kest/sha256");
    fs::create_dir_all(&cache)?;
    Ok(cache)
}

/// Path of the verified file that `url` leads to.
pub fn fetch(cache: &Path, url: &str, digest: &str) -> Result<PathBuf> {
    cached(cache, digest, |output| {
        eprintln!("Fetching {url}");
        execute(
            Command::new("curl")
                .args(["-q", "--fail", "--show-error", "--silent", "--location"])
                .args(["--proto", "=https", "--max-time", "180", "--output"])
                .arg(output)
                .arg(url),
        )
    })
}

/// Return the cache entry for `digest`, producing it with `source` if it is
/// missing. Only complete, verified files are published. An existing entry
/// with the wrong contents is an error and is never replaced silently.
pub fn cached(
    cache: &Path,
    digest: &str,
    source: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    // Unique per attempt, so concurrent runs never write the same file.
    static ATTEMPT: AtomicU32 = AtomicU32::new(0);
    let path = cache.join(digest);
    if !path.try_exists()? {
        let attempt = ATTEMPT.fetch_add(1, Ordering::Relaxed);
        let partial = cache.join(format!(
            ".{digest}.{}-{attempt}.partial",
            std::process::id()
        ));
        let produced = source(&partial).and_then(|()| verify(&partial, digest));
        if let Err(error) = produced {
            let _ = fs::remove_file(&partial);
            return Err(error);
        }
        // Atomic. A concurrent run can only publish the same verified bytes.
        fs::rename(&partial, &path)?;
    }
    verify(&path, digest)?;
    Ok(path)
}

fn verify(path: &Path, digest: &str) -> Result<()> {
    if sha256::of_file(path)? != digest {
        return Err(format!("SHA-256 mismatch for {}", path.display()).into());
    }
    Ok(())
}
