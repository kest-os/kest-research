//! Only the dedicated function at 00:05.0. The PCI configuration
//! access capability avoids mapping any device register into memory.

use core::arch::asm;
use core::sync::atomic::{Ordering, fence};
use kest_kernel_core::reject::Reject;
use kest_kernel_core::virtio::{
    self, BAR, DEVICE, ISR, MASK_INTX, MASTER, NOTIFY, PCI_CFG, Reset, Submitted,
};

const ADDRESS: u16 = 0xcf8;
const DATA: u16 = 0xcfc;
const FUNCTION: u32 = (1 << 31) | (5 << 11);
const COMMAND: u8 = 4;

#[derive(Clone, Copy)]
enum Width {
    Byte = 1,
    Half = 2,
    Word = 4,
}
use Width::{Byte, Half, Word};

fn select(offset: u8) {
    assert!(offset.is_multiple_of(4));
    // SAFETY: The only CPU owns the PCI configuration ports with
    // interrupts masked. Only the fixed function can be selected.
    unsafe {
        asm!("out dx, eax", in("dx") ADDRESS, in("eax") FUNCTION | u32::from(offset), options(nostack,preserves_flags))
    };
}

fn read(offset: u8, width: Width) -> u32 {
    select(offset);
    let value: u32;
    // SAFETY: The selected configuration field starts on a dword
    // boundary. Read only its width, zero extending narrow results.
    unsafe {
        match width {
            Byte => {
                asm!("xor eax, eax","in al, dx", in("dx") DATA, out("eax") value, options(nostack))
            }
            Half => {
                asm!("xor eax, eax","in ax, dx", in("dx") DATA, out("eax") value, options(nostack))
            }
            Word => {
                asm!("in eax, dx", in("dx") DATA, out("eax") value, options(nostack,preserves_flags))
            }
        }
    }
    value
}

fn write(offset: u8, width: Width, value: u32) {
    select(offset);
    // SAFETY: Only the command register and the validated configuration
    // capability are writable here. A half-word command write leaves
    // the adjacent write-one-to-clear PCI status bits alone.
    unsafe {
        match width {
            Byte => {
                asm!("out dx, al", in("dx") DATA, in("al") value as u8, options(nostack,preserves_flags))
            }
            Half => {
                asm!("out dx, ax", in("dx") DATA, in("ax") value as u16, options(nostack,preserves_flags))
            }
            Word => {
                asm!("out dx, eax", in("dx") DATA, in("eax") value, options(nostack,preserves_flags))
            }
        }
    }
}

// VirtIO PCI common configuration offsets, sizes and status bits.
#[derive(Clone, Copy)]
struct Register(u32, Width);

const SELECT_DEVICE: Register = Register(0, Word);
const FEATURES: Register = Register(4, Word);
const SELECT_DRIVER: Register = Register(8, Word);
const ACCEPT: Register = Register(12, Word);
const QUEUES: Register = Register(18, Half);
const STATUS: Register = Register(20, Byte);
const GENERATION: Register = Register(21, Byte);
const SELECT_QUEUE: Register = Register(22, Half);
const SIZE: Register = Register(24, Half);
const ENABLE: Register = Register(28, Half);
const NOTIFY_OFFSET: Register = Register(30, Half);
const ACKNOWLEDGE: u32 = 1;
const DRIVER: u32 = 2;
const DRIVER_OK: u32 = 4;
const FEATURES_OK: u32 = 8;
const CONFIGURED: u32 = ACKNOWLEDGE | DRIVER | FEATURES_OK;

pub(super) struct Device {
    command: u16,
}

impl Device {
    pub(super) fn open(disk: virtio::Disk) -> Result<Self, Reject> {
        let config = core::array::from_fn(|i| read((i * 4) as u8, Word));
        virtio::identify(&config)?;
        let command = (config[1] as u16 | MASK_INTX) & !MASTER;
        write(COMMAND, Half, command.into());
        write(PCI_CFG + 4, Byte, BAR);
        if read(PCI_CFG + 4, Byte) != BAR || read(COMMAND, Half) != u32::from(command) {
            return Err(Reject::BlockSetup);
        }
        let device = Self { command };
        if !device.reset().verified() {
            return Err(Reject::BlockActive);
        }
        if let Err(reason) = device.negotiate(disk) {
            if !device.reset().verified() {
                return Err(Reject::BlockActive);
            }
            return Err(reason);
        }
        Ok(device)
    }

    fn select(&self, Register(offset, width): Register) {
        assert!(offset.is_multiple_of(width as u32) && offset <= NOTIFY);
        write(PCI_CFG + 8, Word, offset);
        write(PCI_CFG + 12, Word, width as u32);
    }

    fn get(&self, register: Register) -> u32 {
        self.select(register);
        read(PCI_CFG + 16, register.1)
    }

    fn set(&self, register: Register, value: u32) {
        self.select(register);
        write(PCI_CFG + 16, register.1, value);
    }

    fn checked(&self, register: Register, value: u32) -> Result<(), Reject> {
        self.set(register, value);
        if self.get(register) != value {
            return Err(Reject::BlockSetup);
        }
        Ok(())
    }

    fn negotiate(&self, disk: virtio::Disk) -> Result<(), Reject> {
        self.checked(STATUS, ACKNOWLEDGE)?;
        self.checked(STATUS, ACKNOWLEDGE | DRIVER)?;
        self.set(SELECT_DEVICE, 0);
        let low = self.get(FEATURES);
        self.set(SELECT_DEVICE, 1);
        let high = self.get(FEATURES);
        virtio::features(low, high)?;
        self.set(SELECT_DRIVER, 0);
        self.set(ACCEPT, virtio::READ_ONLY);
        self.set(SELECT_DRIVER, 1);
        self.set(ACCEPT, virtio::VERSION_1);
        self.checked(STATUS, CONFIGURED)?;
        self.checked(SELECT_QUEUE, 0)?;
        let generation = self.get(GENERATION);
        let capacity = u64::from(self.get(Register(DEVICE, Word)))
            | (u64::from(self.get(Register(DEVICE + 4, Word))) << 32);
        if generation != self.get(GENERATION) || self.get(ENABLE) != 0 {
            return Err(Reject::BlockSetup);
        }
        disk.setup(
            self.get(QUEUES) as u16,
            self.get(SIZE) as u16,
            self.get(NOTIFY_OFFSET) as u16,
            capacity,
        )
    }

    pub(super) fn configure(&self, queue: &Submitted) -> Result<(), Reject> {
        let base = queue.frame().address();
        for (offset, within) in [(32, 0), (40, virtio::AVAILABLE), (48, virtio::USED)] {
            let address = base.checked_add(within as u64).ok_or(Reject::BlockSetup)?;
            self.checked(Register(offset, Word), address as u32)?;
            self.checked(Register(offset + 4, Word), (address >> 32) as u32)?;
        }
        self.checked(ENABLE, 1)
    }

    pub(super) fn submit(&self) -> Result<(), Reject> {
        // All descriptors and the available index must be visible
        // before DRIVER_OK makes the queue live.
        fence(Ordering::SeqCst);
        let command = u32::from(self.command | MASTER);
        write(COMMAND, Half, command);
        if read(COMMAND, Half) != command {
            return Err(Reject::BlockSetup);
        }
        self.checked(STATUS, CONFIGURED | DRIVER_OK)?;
        self.set(Register(NOTIFY, Half), 0);
        Ok(())
    }

    pub(super) fn running(&self) -> bool {
        self.get(STATUS) == CONFIGURED | DRIVER_OK && self.get(ENABLE) == 1
    }

    pub(super) fn reset(&self) -> Reset {
        self.set(STATUS, 0);
        let mut status = self.get(STATUS);
        for _ in 0..1024 {
            if status == 0 {
                break;
            }
            status = self.get(STATUS);
        }
        write(COMMAND, Half, self.command.into());
        // Interrupt status is read-to-clear. No interrupt delivery
        // is enabled and no other owner shares this function.
        self.get(Register(ISR, Byte));
        let reset = Reset {
            status: status as u8,
            enabled: self.get(ENABLE) as u16,
            command: read(COMMAND, Half) as u16,
            interrupt: self.get(Register(ISR, Byte)) as u8,
        };
        fence(Ordering::SeqCst);
        reset
    }
}
