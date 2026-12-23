//! Create the first program and give it the machine handle so it can
//! decide which resources to pass on.

use super::*;
use crate::context::{R8, R10, RDX, RSI};
use crate::inventory::PAGE_SIZE;
use crate::tables::ENTRIES;
use kest_abi::bundle::{INIT_BUNDLE, INIT_CODE, INIT_DATA, INIT_STACK_PAGES, INIT_STACK_TOP, Init};
use kest_abi::{Error, rights};

impl<H: Hardware> Kernel<'_, H> {
    /// Build the first program from the bundle that starts at `bundle`.
    ///
    /// Its thread starts with handles in registers: RDI its space, RSI the
    /// budget for the whole machine, RDX the machine and R10 the bundle.
    /// R8 holds the number of pages in the bundle.
    pub fn start(&mut self, init: Init, bundle: Frame, pages: u64) -> Result<(), Error> {
        self.begin(0);
        let budget = self.root_budget;
        let space = self.create_space(budget, Ref::default(), 0, false)?;
        let file = self.create_fixed_memory(budget, bundle, pages, false)?;
        self.map(space, file, INIT_BUNDLE, 0, pages, rights::READ)?;
        self.map(
            space,
            file,
            INIT_CODE,
            init.code,
            init.code_pages,
            rights::READ | rights::EXECUTE,
        )?;
        if init.total_data_pages != 0 {
            let data = self.create_memory(budget, init.total_data_pages)?;
            while self.grow(data) {}
            for page in 0..init.data_pages {
                let from = self.page(file, init.data + page);
                let to = self.page(data, page);
                for word in 0..ENTRIES {
                    let value = self.hardware.load(from, word);
                    self.hardware.store(to, word, value);
                }
            }
            let access = rights::READ | rights::WRITE;
            self.map(space, data, INIT_DATA, 0, init.total_data_pages, access)?;
        }
        let stack = self.create_memory(budget, INIT_STACK_PAGES)?;
        while self.grow(stack) {}
        self.map(
            space,
            stack,
            INIT_STACK_TOP - INIT_STACK_PAGES * PAGE_SIZE,
            0,
            INIT_STACK_PAGES,
            rights::READ | rights::WRITE,
        )?;

        let machine = self.insert(Node::Device(Device::Machine), budget)?;
        let own = self.insert_handle(space, space, rights::ALL, 0)?;
        let readable = rights::READ | rights::EXECUTE | rights::DUPLICATE;
        let handles = [
            (RSI, self.insert_handle(space, budget, rights::ALL, 0)?),
            (RDX, self.insert_handle(space, machine, rights::ALL, 0)?),
            (R10, self.insert_handle(space, file, readable, 0)?),
            (R8, pages),
        ];
        let thread = self.create_thread(space, INIT_CODE, INIT_STACK_TOP, own, 0)?;
        for (register, value) in handles {
            self.set_register(thread, register, value);
        }
        Ok(())
    }
}
