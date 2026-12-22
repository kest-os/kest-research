//! What this program was given.

use crate::object::{Budget, Channel, Space};
use core::mem::ManuallyDrop;
use core::sync::atomic::{AtomicPtr, Ordering};
use kest_abi::PAGE;
use kest_abi::startup::{self, names};

/// The name under which a service receives the channel it answers.
pub const LISTEN: &str = "listen";
/// The name of the bundle, for programs that may read it.
pub const BUNDLE: &str = "bundle";

type Page = [u8; PAGE as usize];
static STARTUP: AtomicPtr<Page> = AtomicPtr::new(core::ptr::null_mut());

/// The first Rust function of a program. The parameter only makes the
/// function generic, so that a program without `main!` needs no `main`.
///
/// # Safety
/// Only `_start` may call this, with the address of the page that the
/// launcher mapped read-only for the life of the program.
#[cfg(target_os = "none")]
pub unsafe extern "C" fn enter<const UNUSED: u8>(page: u64) -> ! {
    unsafe extern "Rust" {
        /// Defined by `main!`.
        safe fn kest_main() -> u64;
    }
    STARTUP.store(
        core::ptr::with_exposed_provenance_mut(page as usize),
        Ordering::Relaxed,
    );
    crate::exit(kest_main())
}

fn page() -> Option<&'static Page> {
    // SAFETY: Only `enter` stores a value, and it points to an immutable
    // page that stays mapped.
    unsafe { STARTUP.load(Ordering::Relaxed).as_ref() }
}

/// The value of the handle granted under `name`, if there is one.
pub fn grant(name: &str) -> Option<u64> {
    startup::grant(page()?, name)
}

/// Like [`grant`] for a handle the program cannot work without.
pub fn require(name: &str) -> u64 {
    grant(name).unwrap_or_else(|| panic!("this program needs `{name}`"))
}

/// The bytes the launcher passed along.
pub fn arguments() -> &'static [u8] {
    page().map_or(&[], startup::arguments)
}

/// An object that this program uses for as long as it runs. Dropping the
/// wrapper leaves the handle open.
pub type Own<T> = ManuallyDrop<T>;

/// This program's own address space. The handle stays open when the result
/// is dropped, so every part of a program can ask for it.
pub fn space() -> Own<Space> {
    ManuallyDrop::new(Space::from_raw(require(names::SPACE)))
}

/// The budget that pays for this program. The handle stays open, too.
pub fn budget() -> Own<Budget> {
    ManuallyDrop::new(Budget::from_raw(require(names::BUDGET)))
}

/// A granted channel that stays open when the result is dropped.
pub fn channel(name: &str) -> Own<Channel> {
    ManuallyDrop::new(Channel::from_raw(require(name)))
}
