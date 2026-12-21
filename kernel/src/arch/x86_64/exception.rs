//! CPU exceptions, timer delivery and program requests on the boot CPU.
//!
//! Program faults return to the suspended kernel call. Other exceptions
//! are fatal. Entry from user mode, double faults and non-maskable
//! interrupts each have a private kernel stack.

use super::{halt, image};
use crate::fatal;
use core::arch::global_asm;
use core::mem::{offset_of, size_of};
use kest_kernel_core::descriptors::{
    self, APPEND_VECTOR, EXIT_VECTOR, GDT_ENTRIES, IDT_ENTRIES, KERNEL_CODE, KERNEL_DATA,
    PAGE_FAULT, TASK_STATE, TASK_STATE_BYTES, USER_CODE, USER_DATA, VECTORS,
};
use kest_kernel_core::output::{AppendError, Output};
use kest_kernel_core::{machine, paging::user};

// The CPU uses RSP0 on entry from user mode unless a gate selects an
// interrupt stack. Unused stack pointers and reserved fields stay zero.
// Setting `io_map` past the end disables the hardware I/O permission bitmap.
#[repr(C, packed)]
struct TaskState {
    reserved: u32,
    rsp0: u64,
    unused_ring_stacks: [u8; 24],
    double_fault_stack: u64,
    nmi_stack: u64,
    unused_interrupt_stacks: [u8; 50],
    io_map: u16,
}

#[repr(C, align(8))]
struct AlignedTaskState(TaskState);

const _: () = {
    assert!(size_of::<TaskState>() == TASK_STATE_BYTES);
    assert!(size_of::<AlignedTaskState>() == TASK_STATE_BYTES);
    assert!(offset_of!(TaskState, rsp0) == 4);
    // The first two slots of the interrupt stack table.
    assert!(offset_of!(TaskState, double_fault_stack) == 36);
    assert!(offset_of!(TaskState, nmi_stack) == 44);
    assert!(offset_of!(TaskState, io_map) == 102);
};

type DescriptorTable = [u64; GDT_ENTRIES];
#[repr(C, align(16))]
struct InterruptTable([[u64; 2]; IDT_ENTRIES]);

// The CPU reads these three tables for as long as the kernel runs. `install`
// writes each once before loading it, without ever creating a Rust
// reference. Loading the task register also makes the CPU mark the TSS
// descriptor busy.
static mut TASK_STATE_SEGMENT: AlignedTaskState = AlignedTaskState(TaskState {
    reserved: 0,
    rsp0: 0,
    unused_ring_stacks: [0; 24],
    double_fault_stack: 0,
    nmi_stack: 0,
    unused_interrupt_stacks: [0; 50],
    io_map: TASK_STATE_BYTES as u16,
});
static mut DESCRIPTOR_TABLE: DescriptorTable = [0; GDT_ENTRIES];
static mut INTERRUPT_TABLE: InterruptTable = InterruptTable([[0; 2]; IDT_ENTRIES]);

const _: () = {
    // BT indexes one 32-bit register by exception vector.
    assert!(VECTORS == u32::BITS as usize);
    assert!(VECTORS <= descriptors::TIMER_VECTOR as usize);
    assert!(
        descriptors::TIMER_VECTOR < EXIT_VECTOR
            && EXIT_VECTOR < APPEND_VECTOR
            && APPEND_VECTOR < descriptors::SESSION_VECTOR
            && (descriptors::SESSION_VECTOR as usize) < IDT_ENTRIES
    );
};

/// Separate from exit (tag 0), fault (1) and timer (2).
pub(super) const APPEND_RETURN: u64 = (3 << 32) | APPEND_VECTOR as u64;

pub(super) const SESSION_RETURN: u64 = (4 << 32) | descriptors::SESSION_VECTOR as u64;

/// The resumable gates save the registers beside the CPU's own
/// interrupt frame. No field comes from a user-supplied address.
#[repr(C)]
pub(crate) struct Context {
    segments: [u16; 4],
    registers: [u64; 15],
    rip: u64,
    cs: u64,
    flags: u64,
    rsp: u64,
    ss: u64,
}

impl Context {
    // Register order follows the pops before IRETQ in user.s.
    const RDI: usize = 9;
    const RSI: usize = 10;
    const RAX: usize = 14;

    pub(super) fn arguments(&self) -> (u64, u64) {
        (self.registers[Self::RDI], self.registers[Self::RSI])
    }

    pub(crate) fn reply(&mut self, value: u64) {
        self.registers[Self::RAX] = value;
    }

    // user.s saves R15 first and R8 last in this part of the context.
    pub(super) fn words(&self) -> [u64; 8] {
        core::array::from_fn(|i| self.registers[7 - i])
    }

    pub(super) fn data(&mut self, count: u64, words: [u64; 8]) {
        for (register, word) in self.registers[..8].iter_mut().rev().zip(words) {
            *register = word;
        }
        self.reply(count);
    }

    pub(super) fn complete_read(&mut self, reply: kest_kernel_core::service::Reply) {
        use kest_kernel_core::service::{CANCELLED, LOST, Reply};
        match reply {
            Reply::Data(words) => self.data(core::mem::size_of_val(&words) as u64, words),
            Reply::Cancelled => self.reply(CANCELLED),
            Reply::Lost => self.reply(LOST),
        }
    }

    pub(super) fn append(&mut self, output: &mut Output) {
        let (handle, byte) = self.arguments();
        self.registers[Self::RAX] = match output.append(handle, byte as u8) {
            Ok(()) => 0,
            Err(AppendError::Denied) => 1,
            Err(AppendError::Full) => 2,
        };
    }

    pub(crate) fn producer(tag: u64) -> Self {
        let mut context = Self::native();
        context.registers[Self::RDI] = tag;
        context
    }

    pub(crate) fn native() -> Self {
        Self {
            rsp: kest_kernel_core::paging::native::STACK_TOP,
            ..Self::INITIAL
        }
    }

    pub(crate) const INITIAL: Self = Self {
        segments: [USER_DATA; 4],
        registers: [0; 15],
        rip: user::ENTRY,
        cs: USER_CODE as u64,
        flags: 0x202, // IF set, IOPL zero
        rsp: user::STACK_TOP,
        ss: USER_DATA as u64,
    };
}

const _: () = {
    assert!(offset_of!(Context, rip) == 16 * 8);
    assert!(size_of::<Context>() == 21 * 8);
};

// SAFETY: The assembly emits one immutable 64-bit address per vector, in
// order, and the linker script asserts the count. The entries are hardware
// targets, never callable Rust function pointers.
unsafe extern "C" {
    safe static KEST_VECTORS: [u64; VECTORS];

    // Both packed operands must be valid for the call. The descriptors,
    // tables and stacks they install must outlive every exception.
    fn kest_load_tables(descriptors: *const TablePointer, interrupts: *const TablePointer);

    /// Return a request tag or a value decoded by [`kest_kernel_core::program::Outcome::decode`].
    ///
    /// # Safety
    /// Call on the boot CPU after the switch with interrupts masked. Keep
    /// the verified private root and all its backing exclusively held
    /// through return. Both roots must share the kernel mappings. Only
    /// the timer may be unmasked at the primary interrupt controller.
    /// The context must be exclusively writable in both roots and either
    /// initial or saved by one of this program's resumable gates.
    pub(super) fn kest_run_program(root: u64, context: &mut Context) -> u64;

    // Only the corresponding interrupt gate may enter each stub.
    fn kest_user_exit();
    fn kest_append();
    fn kest_session();
    fn kest_timer();
}

/// The operand of the instructions that load a table: its last valid byte
/// offset and its address.
#[repr(C, packed)]
struct TablePointer {
    limit: u16,
    base: *const (),
}

/// Install the kernel's segments, task state and exception handlers.
///
/// # Safety
/// Call once on the boot CPU at CPL 0 with interrupts masked, before any
/// other code uses these tables. The loaded image must remain mapped.
pub(crate) unsafe fn install() {
    let task_state = (&raw const TASK_STATE_SEGMENT).addr() as u64;
    let descriptors = TablePointer {
        limit: (size_of::<DescriptorTable>() - 1) as u16,
        base: (&raw const DESCRIPTOR_TABLE).cast(),
    };
    let interrupts = TablePointer {
        limit: (size_of::<InterruptTable>() - 1) as u16,
        base: (&raw const INTERRUPT_TABLE).cast(),
    };

    // SAFETY: Exclusive first initialization with no references to
    // hardware-owned memory. Each stack grows down from the end of its
    // range. The exception, timer and program gates fit by construction.
    // Unused gates stay zero (absent) when the tables are published.
    unsafe {
        (&raw mut TASK_STATE_SEGMENT.0.rsp0).write_unaligned(image::entry_stack().end);
        (&raw mut TASK_STATE_SEGMENT.0.double_fault_stack)
            .write_unaligned(image::double_fault_stack().end);
        (&raw mut TASK_STATE_SEGMENT.0.nmi_stack).write_unaligned(image::nmi_stack().end);
        (&raw mut DESCRIPTOR_TABLE).write(descriptors::descriptor_table(task_state));
        let gates = (&raw mut INTERRUPT_TABLE).cast::<[u64; 2]>();
        for (vector, &handler) in KEST_VECTORS.iter().enumerate() {
            gates
                .add(vector)
                .write(descriptors::interrupt_gate(vector as u32, handler));
        }
        for (vector, handler) in [
            (descriptors::TIMER_VECTOR, kest_timer as *const ()),
            (EXIT_VECTOR, kest_user_exit as *const ()),
            (APPEND_VECTOR, kest_append as *const ()),
            (descriptors::SESSION_VECTOR, kest_session as *const ()),
        ] {
            gates
                .add(vector as usize)
                .write(descriptors::interrupt_gate(vector, handler as u64));
        }
        kest_load_tables(&descriptors, &interrupts);
    }
}

// Keep the suspended call and the shared return path local to these stubs.
// Only the IDT gates enter the vector stubs. The fatal path claims the
// same phase byte as the panic handler and calls `report` on an aligned stack.
global_asm!(
    include_str!("user.s"),
    include_str!("exception.s"),
    user_data = const USER_DATA,
    user_code = const USER_CODE,
    user_cr0 = const machine::USER_CR0,
    session_return = const SESSION_RETURN,
    append_return = const APPEND_RETURN,
    timer_return = const kest_kernel_core::program::TIMER_RETURN,
    context_words = const size_of::<Context>() / 8,
    program_faults = const descriptors::PROGRAM_FAULTS,
    code = const KERNEL_CODE,
    data = const KERNEL_DATA,
    task = const TASK_STATE,
    double_fault = const descriptors::DOUBLE_FAULT,
    machine_check = const descriptors::MACHINE_CHECK,
    phase = sym fatal::PHASE,
    reporting = const fatal::REPORTING,
    halt = sym halt,
    report = sym report,
);

/// Report an exception and halt. Entered only from the assembly stub, which
/// passes plain integers and never a reference to the hardware frame.
extern "C" fn report(vector: u32, has_error: u32, error: u32, rip: u64, cr2: u64, phase: u8) -> ! {
    let exception = fatal::Exception {
        vector,
        rip: descriptors::saves_instruction_pointer(vector).then_some(rip),
        error: (has_error != 0).then_some(error),
        address: (vector == PAGE_FAULT).then_some(cr2),
    };
    let mut line = fatal::begin(phase);
    exception.describe(&mut line);
    line.finish();
    halt()
}
