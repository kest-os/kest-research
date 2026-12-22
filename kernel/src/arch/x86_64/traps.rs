//! Descriptor tables, the entry code in `entry.s` and running a thread.

use super::{EFER, cpus, read_msr, write_msr};
use crate::arch::{apic, halt};
use crate::fatal;
use crate::machine::Machine;
use core::arch::{asm, global_asm};
use core::mem::{offset_of, size_of};
use kest_kernel_core::context;
use kest_kernel_core::descriptors::{
    self, CALL_VECTOR, GDT_ENTRIES, IDT_ENTRIES, KERNEL_CODE, KERNEL_DATA, LINE_VECTOR,
    MESSAGE_VECTOR, PAGE_FAULT, SPURIOUS_VECTOR, TASK_STATE, TASK_STATE_BYTES, TIMER_VECTOR,
    USER_CODE, USER_DATA, VECTORS, WAKE_VECTOR,
};
use kest_kernel_core::frames::Frame;
use kest_kernel_core::hardware::Hardware;
use kest_kernel_core::kernel::{CPUS, Event, LINES, MESSAGES};
use kest_kernel_core::layout::tail;

const STAR: u32 = 0xc000_0081;
const LSTAR: u32 = 0xc000_0082;
const FLAG_MASK: u32 = 0xc000_0084;
const FS_BASE: u32 = 0xc000_0100;
const GS_BASE: u32 = 0xc000_0101;
const KERNEL_GS_BASE: u32 = 0xc000_0102;
const EFER_SYSCALL: u64 = 1;
/// Trap, interrupt, direction, I/O privilege, nested task and alignment
/// check flags are clear on entry.
const ENTRY_FLAG_MASK: u64 = 0x4_7700;

/// What the entry code finds through GS. CPUs write to theirs all the time,
/// so no two share a cache line.
#[repr(C, align(64))]
struct Local {
    kernel_stack: u64,
    context_top: u64,
    scratch: u64,
}

// The CPU switches to RSP0 on entry from a program unless a gate selects an
// interrupt stack. Setting `io_map` past the end denies all port access.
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
    assert!(offset_of!(TaskState, rsp0) == 4);
    // The first two slots of the interrupt stack table.
    assert!(offset_of!(TaskState, double_fault_stack) == 36);
    assert!(offset_of!(TaskState, nmi_stack) == 44);
    assert!(offset_of!(TaskState, io_map) == 102);
    assert!(TIMER_VECTOR as usize == VECTORS);
    assert!(LINE_VECTOR as usize + LINES <= SPURIOUS_VECTOR as usize);
    assert!(MESSAGE_VECTOR as usize + MESSAGES == IDT_ENTRIES);
    // The entry code and the linker script count to the same number.
    assert!(IDT_ENTRIES == 144);
    // The entry code pushes in the order that core reads.
    assert!(context::VECTOR == 15 && context::SS + 1 == context::SAVED);
};

#[repr(C, align(16))]
struct InterruptTable([[u64; 2]; IDT_ENTRIES]);

// The CPUs and the entry code use these for as long as the kernel runs. Each
// CPU has its own element and writes no other. The first CPU writes the
// interrupt table before the others start. No Rust reference to any of them
// ever exists.
static mut LOCAL: [Local; CPUS] = [const {
    Local {
        kernel_stack: 0,
        context_top: 0,
        scratch: 0,
    }
}; CPUS];
static mut TASK_STATES: [AlignedTaskState; CPUS] = [const {
    AlignedTaskState(TaskState {
        reserved: 0,
        rsp0: 0,
        unused_ring_stacks: [0; 24],
        double_fault_stack: 0,
        nmi_stack: 0,
        unused_interrupt_stacks: [0; 50],
        io_map: TASK_STATE_BYTES as u16,
    })
}; CPUS];
static mut DESCRIPTOR_TABLES: [[u64; GDT_ENTRIES]; CPUS] = [[0; GDT_ENTRIES]; CPUS];
static mut INTERRUPT_TABLE: InterruptTable = InterruptTable([[0; 2]; IDT_ENTRIES]);

// SAFETY: The assembly emits one address per vector, in order, and the
// linker script checks the count.
unsafe extern "C" {
    safe static KEST_VECTORS: [u64; IDT_ENTRIES];

    /// Continue a program and return when it enters the kernel.
    ///
    /// # Safety
    /// Interrupts are masked. `context` is the mapped, exclusively held
    /// context of a thread whose root is active. Its selectors, flags and
    /// addresses were set by core or saved by the CPU.
    fn kest_enter(context: *mut u64);

    /// Wait for an interrupt and return its vector.
    ///
    /// # Safety
    /// Interrupts are masked and every enabled source has a gate.
    fn kest_idle() -> u64;

    // Only the CPU may enter here.
    fn kest_call();
}

global_asm!(
    include_str!("entry.s"),
    kernel_stack = const offset_of!(Local, kernel_stack),
    context_top = const offset_of!(Local, context_top),
    scratch = const offset_of!(Local, scratch),
    saved_bytes = const context::SAVED * 8,
    user_data = const USER_DATA,
    user_code = const USER_CODE,
    call_vector = const CALL_VECTOR,
    vectors = const VECTORS,
    nmi = const descriptors::NMI,
    double_fault = const descriptors::DOUBLE_FAULT,
    machine_check = const descriptors::MACHINE_CHECK,
    phase = sym fatal::PHASE,
    reporting = const fatal::REPORTING,
    report = sym report,
    halt = sym halt,
);

#[repr(C, packed)]
struct TablePointer {
    limit: u16,
    base: *const (),
}

/// Install the kernel's segments, task state and interrupt handlers.
///
/// # Safety
/// Call once on each CPU at CPL 0 with interrupts masked, with the number of
/// that CPU. The first must be done before another starts. The image must
/// stay mapped at its linked address.
pub(crate) unsafe fn install(cpu: usize) {
    assert!(cpu < CPUS);
    let task_state = task_state(cpu);
    // SAFETY: The assertion keeps both inside their arrays.
    let (table, local) = unsafe {
        (
            (&raw mut DESCRIPTOR_TABLES)
                .cast::<[u64; GDT_ENTRIES]>()
                .add(cpu),
            (&raw mut LOCAL).cast::<Local>().add(cpu),
        )
    };
    let descriptors = TablePointer {
        limit: (size_of::<[u64; GDT_ENTRIES]>() - 1) as u16,
        base: table.cast_const().cast(),
    };
    let interrupts = TablePointer {
        limit: (size_of::<InterruptTable>() - 1) as u16,
        base: (&raw const INTERRUPT_TABLE).cast(),
    };
    let double_fault_stack = cpus::stack(cpu, tail::DOUBLE_FAULT_STACK).end;
    let nmi_stack = cpus::stack(cpu, tail::NMI_STACK).end;
    // SAFETY: Exclusive first initialisation. Each stack grows down from the
    // end of its range. Both tables are complete before they are loaded, and
    // every selector loaded afterwards comes from the new table.
    unsafe {
        (&raw mut (*task_state).double_fault_stack).write_unaligned(double_fault_stack);
        (&raw mut (*task_state).nmi_stack).write_unaligned(nmi_stack);
        table.write(descriptors::descriptor_table(task_state.addr() as u64));
        if cpu == 0 {
            let gates = (&raw mut INTERRUPT_TABLE).cast::<[u64; 2]>();
            for (vector, &handler) in KEST_VECTORS.iter().enumerate() {
                gates
                    .add(vector)
                    .write(descriptors::interrupt_gate(vector as u32, handler));
            }
        }
        asm!(
            "lgdt [{gdt}]",
            "push {code}",
            "lea {scratch}, [rip + 2f]",
            "push {scratch}",
            "retfq",
            "2:",
            "mov ss, {data:x}",
            "mov ds, {zero:x}",
            "mov es, {zero:x}",
            "mov fs, {zero:x}",
            "mov gs, {zero:x}",
            "ltr {task:x}",
            "lidt [{idt}]",
            gdt = in(reg) &descriptors,
            idt = in(reg) &interrupts,
            code = const KERNEL_CODE,
            data = in(reg) KERNEL_DATA,
            task = in(reg) TASK_STATE,
            zero = in(reg) 0,
            scratch = out(reg) _,
        );
        write_msr(GS_BASE, local.addr() as u64);
        write_msr(KERNEL_GS_BASE, 0);
    }
}

/// The task state that only `cpu` uses.
fn task_state(cpu: usize) -> *mut TaskState {
    assert!(cpu < CPUS);
    // SAFETY: The assertion keeps this inside the array. The alignment comes
    // from a wrapper with a single field.
    unsafe { (&raw mut TASK_STATES).cast::<AlignedTaskState>().add(cpu) }.cast()
}

/// Let programs enter the kernel with `syscall`.
///
/// # Safety
/// Call after [`install`]. The CPU then no longer has the exact state that
/// the handoff and the switch require.
pub(crate) unsafe fn enable_calls() {
    // SAFETY: Every x86-64 CPU has these registers. The selectors match the
    // installed table and the target is the stub written for this entry.
    unsafe {
        write_msr(EFER, read_msr(EFER) | EFER_SYSCALL);
        write_msr(STAR, descriptors::system_call_selectors());
        write_msr(LSTAR, (kest_call as *const ()).addr() as u64);
        write_msr(FLAG_MASK, ENTRY_FLAG_MASK);
    }
}

/// Why a CPU entered the kernel. This is read before the CPU waits for its
/// turn, while nobody can take the thread's context away.
pub(crate) enum Trap {
    Call,
    Fault {
        vector: u64,
        address: u64,
        error: u64,
    },
    Interrupt(u64),
}

/// Make this CPU ready to run the thread in `context`, and return the
/// address of its registers for [`enter`].
pub(crate) fn prepare(
    machine: &mut Machine,
    context: Frame,
    root: Frame,
    deadline: u64,
) -> *mut u64 {
    machine.load_root(root);
    if machine.adopt(context) {
        // A selector that a program loaded would outlive its thread.
        // SAFETY: Null selectors are valid in long mode. Loading GS changes
        // the active base, so swap the program's base in around it.
        unsafe {
            asm!(
                "mov ds, {zero:x}",
                "mov es, {zero:x}",
                "mov fs, {zero:x}",
                "swapgs",
                "mov gs, {zero:x}",
                "swapgs",
                zero = in(reg) 0,
                options(nostack, preserves_flags),
            );
        }
    }
    let pointer = machine.load(context, context::FS_BASE);
    if machine.change_thread_pointer(pointer) {
        // SAFETY: Core only stores user addresses here.
        unsafe { write_msr(FS_BASE, pointer) };
    }
    machine.arm(deadline);
    let registers = machine.pointer(context, 0);
    let top = registers.addr() + context::SAVED * 8;
    // SAFETY: RSP0 lies inside the task state that only this CPU uses.
    unsafe { (&raw mut (*task_state(machine.cpu)).rsp0).write_unaligned(top as u64) };
    registers
}

/// Run a thread until something needs the kernel.
///
/// # Safety
/// `registers` must come from [`prepare`] on this CPU, for a thread and a
/// root that core chose for it and with nothing in between but the release
/// of the kernel's lock. Both stay allocated until this CPU has left the
/// thread's root, because core quiesces it before it frees them.
pub(crate) unsafe fn enter(registers: *mut u64) -> Trap {
    // SAFETY: Guaranteed by the caller.
    let word = |index: usize| unsafe { registers.add(index).read_volatile() };
    // SAFETY: Guaranteed by the caller.
    unsafe { kest_enter(registers) };
    let vector = word(context::VECTOR);
    if vector == u64::from(CALL_VECTOR) {
        return Trap::Call;
    }
    if vector >= VECTORS as u64 {
        return Trap::Interrupt(vector);
    }
    Trap::Fault {
        vector,
        address: if vector == u64::from(PAGE_FAULT) {
            super::fault_address()
        } else {
            0
        },
        error: word(context::ERROR),
    }
}

/// Make this CPU ready to [`wait`] until `deadline`.
pub(crate) fn rest(machine: &mut Machine, deadline: u64) {
    // An idle CPU must not keep using tables that may be freed. The thread
    // that ran here may continue elsewhere.
    cpus::leave_program(machine.cpu);
    machine.save_vectors();
    machine.arm(deadline);
}

/// Wait for something to happen.
pub(crate) fn wait() -> Trap {
    // SAFETY: Interrupts are masked, and the controllers only deliver
    // vectors that have a gate.
    Trap::Interrupt(unsafe { kest_idle() })
}

impl Trap {
    /// What this means to core. Acknowledges an interrupt.
    pub(crate) fn event(self, machine: &mut Machine) -> Event {
        match self {
            Self::Call => Event::Call,
            Self::Fault {
                vector,
                address,
                error,
            } => Event::Fault {
                vector,
                address,
                error,
            },
            Self::Interrupt(vector) => interrupt(machine, vector),
        }
    }
}

fn interrupt(machine: &mut Machine, vector: u64) -> Event {
    const TIMER: u64 = TIMER_VECTOR as u64;
    const WAKE: u64 = WAKE_VECTOR as u64;
    const FIRST: u64 = LINE_VECTOR as u64;
    const LAST: u64 = FIRST + LINES as u64 - 1;
    const FIRST_MESSAGE: u64 = MESSAGE_VECTOR as u64;
    match vector {
        TIMER | WAKE => {
            machine.disarm();
            apic::end_of_interrupt();
            Event::Tick
        }
        FIRST..=LAST => {
            let line = (vector - FIRST) as u32;
            // A level-triggered line would fire again at once.
            machine.enable_line(line, false);
            apic::end_of_interrupt();
            Event::Line(line)
        }
        FIRST_MESSAGE.. => {
            apic::end_of_interrupt();
            Event::Line(LINES as u32 + (vector - FIRST_MESSAGE) as u32)
        }
        // A withdrawn interrupt needs no acknowledgement.
        _ => Event::Tick,
    }
}

/// Report an exception in the kernel and halt.
extern "C" fn report(vector: u64, error: u64, rip: u64, cr2: u64, phase: u8) -> ! {
    let vector = vector as u32;
    let has_error = matches!(vector, 8 | 10..=14 | 17);
    let exception = fatal::Exception {
        vector,
        rip: descriptors::saves_instruction_pointer(vector).then_some(rip),
        error: has_error.then_some(error as u32),
        address: (vector == PAGE_FAULT).then_some(cr2),
    };
    let mut line = fatal::begin(phase);
    exception.describe(&mut line);
    line.finish();
    halt()
}
