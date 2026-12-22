//! The pinned Limine release, the one external binary that Kest boots with.

use crate::Result;
use crate::download::{cache, cached, fetch};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const RELEASE: &str =
    "https://github.com/Limine-Bootloader/Limine/releases/download/v12.12.0/limine-binary.tar.xz";
const RELEASE_SHA256: &str = "112c67884dcd7c9d3c2305fa039776915ac1bd7d3eb971cb3e744ebb9218ad30";
const LOADER: &str = "limine-binary/BOOTX64.EFI";
const LOADER_SHA256: &str = "b44200c2eea9016fbe4df96b532a2f76dcd46401ea41c381cb9e9b965052b75c";

/// Path of the verified UEFI loader, fetching the release on first use.
pub fn loader() -> Result<PathBuf> {
    let cache = cache()?;
    cached(&cache, LOADER_SHA256, |output| {
        let release = fetch(&cache, RELEASE, RELEASE_SHA256)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::path::Path;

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
