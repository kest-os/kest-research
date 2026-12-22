//! More than one thread in a program.

use crate::Result;
use crate::map::Mapping;
use crate::object::{Budget, Space, Thread};

const STACK_PAGES: u64 = 8;

/// Start a thread in this program. `space` and `budget` must be its own.
/// The thread runs until it calls [`crate::end_thread`] or the program ends.
/// Its stack stays allocated until then.
pub fn spawn(
    space: &Space,
    budget: &Budget,
    function: extern "C" fn(u64) -> !,
    argument: u64,
) -> Result<Thread> {
    let stack = budget.memory(STACK_PAGES)?;
    let mapping = Mapping::new(space, &stack, true)?;
    let end = mapping.end();
    // The mapping must outlive the thread, and nobody hears about its end.
    core::mem::forget(mapping);
    // SAFETY: The function never returns, so the missing return address only
    // matters for alignment: a function expects RSP to be eight below a
    // 16-byte boundary. Nothing else uses the stack.
    unsafe { space.start(function as *const () as u64, end - 8, argument) }
}
