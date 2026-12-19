//! The pinned Limine release.
//!
//! The loader is the one external binary Kest boots with. It is identified
//! by SHA-256, downloaded once into a content-addressed cache outside the
//! source tree and verified again every time it is used.

use crate::{Result, execute, sha256};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

const RELEASE: &str =
    "https://github.com/Limine-Bootloader/Limine/releases/download/v12.12.0/limine-binary.tar.xz";
const RELEASE_SHA256: &str = "112c67884dcd7c9d3c2305fa039776915ac1bd7d3eb971cb3e744ebb9218ad30";
const LOADER: &str = "limine-binary/BOOTX64.EFI";
const LOADER_SHA256: &str = "b44200c2eea9016fbe4df96b532a2f76dcd46401ea41c381cb9e9b965052b75c";

/// `$XDG_CACHE_HOME/kest/sha256`, where each file is named after its digest.
fn cache() -> Result<PathBuf> {
    let base = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".cache")))
        .ok_or("set XDG_CACHE_HOME to an absolute path")?;
    let cache = base.join("kest/sha256");
    fs::create_dir_all(&cache)?;
    Ok(cache)
}

/// Path of the verified UEFI loader, fetching the release on first use.
pub fn loader() -> Result<PathBuf> {
    let cache = cache()?;
    cached(&cache, LOADER_SHA256, |output| {
        let release = cached(&cache, RELEASE_SHA256, |output| {
            eprintln!("Fetching {RELEASE}");
            execute(
                Command::new("curl")
                    .args(["-q", "--fail", "--show-error", "--silent", "--location"])
                    .args(["--proto", "=https", "--max-time", "180", "--output"])
                    .arg(output)
                    .arg(RELEASE),
            )
        })?;
        let unpacked = Command::new("tar")
            .arg("-xOJf")
            .arg(release)
            .arg(LOADER)
            .stderr(Stdio::inherit())
            .output()
            .map_err(|error| format!("cannot run tar: {error}"))?;
        if !unpacked.status.success() {
            return Err(format!("tar could not extract {LOADER}").into());
        }
        Ok(fs::write(output, unpacked.stdout)?)
    })
}

/// Return the cache entry for `digest`, producing it with `source` if it is
/// missing. Only complete, verified files are published. An existing entry
/// with the wrong contents is an error and is never replaced silently.
fn cached(cache: &Path, digest: &str, source: impl FnOnce(&Path) -> Result<()>) -> Result<PathBuf> {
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

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn scratch(test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        let thread = std::thread::current();
        let cache = env::temp_dir().join(format!(
            "kest-xtask-{}-{}",
            std::process::id(),
            thread.name().unwrap().replace("::", "-")
        ));
        fs::create_dir(&cache)?;
        let result = test(&cache);
        fs::remove_dir_all(cache)?;
        result
    }

    #[test]
    fn a_hit_is_verified_and_never_fetched_again() -> Result<()> {
        scratch(|cache| {
            let path = cached(cache, ABC, |output| Ok(fs::write(output, b"abc")?))?;
            assert_eq!(fs::read(&path)?, b"abc");
            cached(cache, ABC, |_| panic!("fetched despite a cache hit"))?;
            Ok(())
        })
    }

    #[test]
    fn a_corrupt_entry_is_reported_and_left_alone() -> Result<()> {
        scratch(|cache| {
            fs::write(cache.join(ABC), b"bad")?;
            let error = cached(cache, ABC, |_| panic!("replaced a cache entry")).unwrap_err();
            assert!(error.to_string().contains("SHA-256 mismatch"));
            assert_eq!(fs::read(cache.join(ABC))?, b"bad");
            Ok(())
        })
    }

    #[test]
    fn wrong_bytes_are_never_published() -> Result<()> {
        scratch(|cache| {
            let error = cached(cache, ABC, |output| Ok(fs::write(output, b"abd")?)).unwrap_err();
            assert!(error.to_string().contains("SHA-256 mismatch"));
            assert_eq!(fs::read_dir(cache)?.count(), 0);
            Ok(())
        })
    }
}
