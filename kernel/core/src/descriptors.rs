//! Hardware tables as raw 64-bit words: segments (GDT), task state (TSS)
//! and interrupt gates (IDT).
//!
//! The bit layouts come from the Intel Software Developer's Manual,
//! volume 3A. The image writes these words into its tables and loads them.

/// Selectors are byte offsets into the GDT with the requested privilege
/// in the bottom two bits. The task state occupies two slots.
pub const KERNEL_CODE: u16 = 1 << 3;
pub const KERNEL_DATA: u16 = 2 << 3;
pub const TASK_STATE: u16 = 3 << 3;
pub const USER_DATA: u16 = (5 << 3) | 3;
pub const USER_CODE: u16 = (6 << 3) | 3;
pub const GDT_ENTRIES: usize = 7;

/// Byte size of a 64-bit task-state segment (TSS).
pub const TASK_STATE_BYTES: usize = 104;
/// Architectural x86 exception vectors (0..31). Kest handles all of them.
pub const VECTORS: usize = 32;
/// The primary interrupt controller routes the interval timer to this gate.
pub const TIMER_VECTOR: u32 = 0x20;
/// Software interrupts available to programs. Only exit is final.
pub const EXIT_VECTOR: u32 = 0x80;
pub const APPEND_VECTOR: u32 = 0x81;
pub const SESSION_VECTOR: u32 = 0x82;
pub const IDT_ENTRIES: usize = SESSION_VECTOR as usize + 1;

pub const NMI: u32 = 2;
pub const DOUBLE_FAULT: u32 = 8;
pub const PAGE_FAULT: u32 = 14;
pub const MACHINE_CHECK: u32 = 18;

/// One bit per synchronous fault or trap a program can cause on the
/// reference machine (Intel SDM, volume 3A, table 7-1). A bad TSS belongs
/// to the kernel. Interrupts, aborts and unsupported vectors stay fatal.
pub const PROGRAM_FAULTS: u32 = {
    let mut mask = 0;
    let mut vector = 0;
    while vector < VECTORS {
        if matches!(vector, 0 | 1 | 3..=7 | 11..=14 | 16 | 17 | 19) {
            mask |= 1 << vector;
        }
        vector += 1;
    }
    mask
};

/// Interrupt stack table (IST) slots in the TSS. A gate naming a slot
/// switches the CPU to that stack regardless of the interrupted stack.
pub const DOUBLE_FAULT_STACK: u64 = 1;
pub const NMI_STACK: u64 = 2;

// Segment descriptor fields.
const LIMIT: u64 = 0xf_ffff;
const LIMIT_LOW: u64 = LIMIT & 0xffff;
const LIMIT_HIGH: u64 = (LIMIT >> 16) << 48;
const ACCESSED: u64 = 1 << 40;
/// Readable for a code segment, writable for a data segment.
const READ_WRITE: u64 = 1 << 41;
const EXECUTABLE: u64 = 1 << 43;
const CODE_OR_DATA: u64 = 1 << 44;
const RING_THREE: u64 = 3 << 45;
const PRESENT: u64 = 1 << 47;
const LONG_MODE: u64 = 1 << 53;
const WIDE_OPERANDS: u64 = 1 << 54;
const PAGE_GRANULAR: u64 = 1 << 55;
// System descriptor types.
const AVAILABLE_TASK_STATE: u64 = 0x9 << 40;
const INTERRUPT_GATE: u64 = 0xe << 40;

/// Flat ring-0 (kernel privilege) segments. Marking both accessed stops
/// the CPU from writing back to the descriptor table.
const CODE: u64 = LIMIT_LOW
    | LIMIT_HIGH
    | ACCESSED
    | READ_WRITE
    | EXECUTABLE
    | CODE_OR_DATA
    | PRESENT
    | LONG_MODE
    | PAGE_GRANULAR;
const DATA: u64 = LIMIT_LOW
    | LIMIT_HIGH
    | ACCESSED
    | READ_WRITE
    | CODE_OR_DATA
    | PRESENT
    | WIDE_OPERANDS
    | PAGE_GRANULAR;

/// The null entry, kernel segments, task state and user segments.
pub fn descriptor_table(task_state: u64) -> [u64; GDT_ENTRIES] {
    let limit = TASK_STATE_BYTES as u64 - 1;
    let base_low = (task_state & 0x00ff_ffff) << 16;
    let base_middle = (task_state & 0xff00_0000) << 32;
    [
        0,
        CODE,
        DATA,
        limit | base_low | PRESENT | AVAILABLE_TASK_STATE | base_middle,
        task_state >> 32,
        DATA | RING_THREE,
        CODE | RING_THREE,
    ]
}

/// The gate for `vector`: enter `handler` in the kernel's code segment with
/// interrupts masked. Double faults and non-maskable interrupts get their
/// own stacks. Other gates use the interrupted stack at kernel privilege
/// and RSP0 on entry from user mode.
pub fn interrupt_gate(vector: u32, handler: u64) -> [u64; 2] {
    let stack = match vector {
        DOUBLE_FAULT => DOUBLE_FAULT_STACK,
        NMI => NMI_STACK,
        _ => 0,
    };
    let privilege = if matches!(vector, EXIT_VECTOR | APPEND_VECTOR | SESSION_VECTOR) {
        RING_THREE
    } else {
        0
    };
    let offset_low = handler & 0xffff;
    let offset_middle = (handler & 0xffff_0000) << 32;
    [
        offset_low
            | (u64::from(KERNEL_CODE) << 16)
            | (stack << 32)
            | PRESENT
            | privilege
            | INTERRUPT_GATE
            | offset_middle,
        handler >> 32,
    ]
}

/// Whether the CPU saves a meaningful instruction pointer for `vector`.
/// A double fault's is undefined, and a machine check's may not be valid.
pub fn saves_instruction_pointer(vector: u32) -> bool {
    !matches!(vector, DOUBLE_FAULT | MACHINE_CHECK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flat_segments_have_their_well_known_encodings() {
        let table = descriptor_table(0);
        assert_eq!(table[0], 0);
        // 64-bit code: present, ring 0, execute and read, accessed.
        assert_eq!(table[1], 0x00af_9b00_0000_ffff);
        // Data: present, ring 0, read and write, accessed.
        assert_eq!(table[2], 0x00cf_9300_0000_ffff);
        assert_eq!((KERNEL_CODE, KERNEL_DATA, TASK_STATE), (8, 16, 24));
    }

    #[test]
    fn the_user_selectors_and_their_segments_both_use_ring_three() {
        let table = descriptor_table(0);
        assert_eq!((USER_DATA, USER_CODE), (0x2b, 0x33));
        assert_eq!(table[5], 0x00cf_f300_0000_ffff);
        assert_eq!(table[6], 0x00af_fb00_0000_ffff);
    }

    #[test]
    fn the_task_state_descriptor_holds_every_bit_of_its_base() {
        // Decode the fields back the way the CPU reads them.
        for base in [
            0,
            0x1234_5678,
            0xffff_ffff_8001_2340,
            0x0123_4567_89ab_cdef,
            u64::MAX,
        ] {
            let [_, _, _, low, high, ..] = descriptor_table(base);
            let limit = low & 0xffff;
            let decoded = (low >> 16 & 0x00ff_ffff) | (low >> 56 << 24) | (high << 32);
            let kind = low >> 40 & 0xff;
            assert_eq!(limit, 103);
            assert_eq!(decoded, base);
            assert_eq!(kind, 0x89, "present, available 64-bit task state");
            assert_eq!(low >> 48 & 0xff, 0, "no limit or flag bits above");
        }
    }

    #[test]
    fn a_gate_holds_every_bit_of_its_handler() {
        for handler in [0, 0xffff_ffff_8000_1234, 0x0123_4567_89ab_cdef, u64::MAX] {
            for vector in 0..VECTORS as u32 {
                let [low, high] = interrupt_gate(vector, handler);
                let decoded = (low & 0xffff) | (low >> 48 << 16) | (high << 32);
                assert_eq!(decoded, handler);
                assert_eq!(low >> 16 & 0xffff, u64::from(KERNEL_CODE));
                assert_eq!(low >> 40 & 0xff, 0x8e, "present ring-0 interrupt gate");
                let stack = low >> 32 & 0xff;
                let expected = match vector {
                    8 => 1,
                    2 => 2,
                    _ => 0,
                };
                assert_eq!(stack, expected, "vector {vector}");
            }
        }
    }

    #[test]
    fn the_timer_uses_a_privileged_interrupt_gate_on_the_entry_stack() {
        assert_eq!(TIMER_VECTOR, 0x20);
        assert_eq!(
            interrupt_gate(TIMER_VECTOR, 0xffff_ffff_8000_1234),
            [0x8000_8e00_0008_1234, 0xffff_ffff]
        );
    }

    #[test]
    fn the_session_gate_also_requires_the_kernel_entry_stack() {
        assert_eq!(IDT_ENTRIES, 131);
        assert_eq!(interrupt_gate(0x82, 0x1234), [0xee00_0008_1234, 0]);
    }

    #[test]
    fn only_exit_and_append_accept_user_requests() {
        assert_eq!(IDT_ENTRIES, 131);
        assert_eq!(APPEND_VECTOR, 0x81);
        for vector in 0..256 {
            let [low, _] = interrupt_gate(vector, 0);
            let user = matches!(vector, 0x80..=0x82);
            assert_eq!(low >> 45 & 3, if user { 3 } else { 0 }, "vector {vector}");
        }
    }

    #[test]
    fn only_the_exit_gate_accepts_a_user_interrupt() {
        // All three requests must use the kernel code selector
        // and RSP0. Every other vector stays privileged.
        assert_eq!(EXIT_VECTOR, 0x80);
        for vector in 0..256 {
            let [low, high] = interrupt_gate(vector, 0xffff_ffff_8000_1234);
            if matches!(vector, 0x80..=0x82) {
                // Kernel code, RSP0, present ring-3 interrupt gate.
                assert_eq!([low, high], [0x8000_ee00_0008_1234, 0xffff_ffff]);
            } else {
                assert_eq!(low >> 45 & 3, 0, "vector {vector}");
            }
        }
    }

    #[test]
    fn only_synchronous_program_exceptions_can_end_a_launch() {
        for vector in 0..VECTORS {
            // NMI, aborts, an invalid TSS and unsupported vectors stay fatal.
            let fatal = matches!(vector, 2 | 8..=10 | 15 | 18 | 20..);
            assert_eq!(
                PROGRAM_FAULTS & (1 << vector) == 0,
                fatal,
                "vector {vector}"
            );
        }
    }

    #[test]
    fn two_vectors_save_no_usable_instruction_pointer() {
        let without: [u32; 2] = [8, 18];
        for vector in 0..VECTORS as u32 {
            assert_eq!(
                saves_instruction_pointer(vector),
                !without.contains(&vector)
            );
        }
    }
}
