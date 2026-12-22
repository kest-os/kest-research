//! Charging, references and the end of objects.

use super::*;
use kest_abi::Error;

impl<H: Hardware> Kernel<'_, H> {
    pub(super) fn charge(&mut self, budget: Index, frames: u64, objects: u64) -> Result<(), Error> {
        let budget = self.slots.budget_mut(budget);
        if frames > budget.frame_limit - budget.frames
            || objects > budget.object_limit - budget.objects
        {
            return Err(Error::Limit);
        }
        budget.frames += frames;
        budget.objects += objects;
        Ok(())
    }

    pub(super) fn refund(&mut self, budget: Index, frames: u64, objects: u64) {
        let budget = self.slots.budget_mut(budget);
        budget.frames -= frames;
        budget.objects -= objects;
    }

    /// Take a zeroed frame that has already been charged.
    pub(super) fn take_frame(&mut self) -> Frame {
        let frame = self.pool.take().expect("budgets promised more frames");
        self.hardware.clear(frame);
        frame
    }

    /// The caller has removed every way to reach the frame. Where a CPU might
    /// still use an old one, it has quiesced them all during this event.
    pub(super) fn give_back(&mut self, frame: Frame) {
        self.pool.give_back(frame);
    }

    /// Create an object and charge its slot.
    pub(super) fn insert(&mut self, node: Node, budget: Index) -> Result<Index, Error> {
        self.charge(budget, 0, 1)?;
        let index = self.slots.insert(node, budget);
        on_list!(
            self.slots,
            budget(budget).owned,
            push_back(Role::Owned, index)
        );
        Ok(index)
    }

    /// Free a slot whose object holds nothing any more.
    pub(super) fn remove(&mut self, index: Index) -> Node {
        let budget = self.slots[index].budget;
        if budget != NONE {
            on_list!(self.slots, budget(budget).owned, unlink(Role::Owned, index));
            self.refund(budget, 0, 1);
            self.retire(budget);
        }
        self.slots.remove(index)
    }

    /// Charge an existing slot to another budget.
    pub(super) fn recharge(&mut self, index: Index, to: Index) -> Result<(), Error> {
        let from = self.slots[index].budget;
        if from == to {
            return Ok(());
        }
        self.charge(to, 0, 1)?;
        on_list!(self.slots, budget(from).owned, unlink(Role::Owned, index));
        self.refund(from, 0, 1);
        self.slots[index].budget = to;
        on_list!(self.slots, budget(to).owned, push_back(Role::Owned, index));
        self.retire(from);
        Ok(())
    }

    /// A budget that nobody can name and that holds nothing has no use.
    fn retire(&mut self, budget: Index) {
        if self.slots[budget].references == 0
            && self.slots.budget(budget).owned == List::default()
            && budget != self.root_budget
        {
            self.doom(budget);
        }
    }

    /// Drop one reference. Handles refer to objects, mappings to memory and
    /// threads to their space. For a channel only handles that can receive
    /// count, because without a receiver nobody will ever answer.
    pub(super) fn release(&mut self, index: Index) {
        self.slots[index].references -= 1;
        if self.slots[index].references == 0 {
            match &self.slots[index].node {
                Node::Budget(_) => self.retire(index),
                Node::Thread(_) | Node::Device(Device::Machine) => {}
                _ => self.doom(index),
            }
        }
    }

    // Ending one object can drop the last reference to the next. A list
    // instead of recursion keeps the kernel stack bounded.
    fn doom(&mut self, index: Index) {
        if !self.slots[index].doomed {
            self.slots[index].doomed = true;
            let mut doomed = self.doomed;
            self.slots.push_back(&mut doomed, Role::Queue, index);
            self.doomed = doomed;
        }
    }

    pub(super) fn reap(&mut self) {
        while self.doomed.first != NONE {
            self.destroy(self.doomed.first);
        }
    }

    /// End an object now, whatever still refers to it.
    pub(super) fn destroy(&mut self, index: Index) {
        if core::mem::take(&mut self.slots[index].doomed) {
            let mut doomed = self.doomed;
            self.slots.unlink(&mut doomed, Role::Queue, index);
            self.doomed = doomed;
        }
        match &self.slots[index].node {
            Node::Budget(_) => self.destroy_budget(index),
            Node::Space(_) => self.destroy_space(index),
            Node::Thread(_) => self.kill(index),
            Node::Channel(_) => self.destroy_channel(index),
            Node::Memory(_) => self.destroy_memory(index),
            Node::Mapping(_) => self.remove_mapping(index),
            Node::Handle(_) => self.close(index),
            &Node::Device(Device::Interrupt { line, .. }) => {
                self.hardware.enable_line(line, false);
                self.lines[line as usize] = NONE;
                self.remove(index);
            }
            Node::Device(_) => {
                self.remove(index);
            }
            Node::Free => panic!("object ended twice"),
        }
    }

    fn destroy_budget(&mut self, top: Index) {
        // Walk down to a budget without children, empty it and start over
        // from the parent, without using the stack for depth.
        let mut at = top;
        loop {
            let first = self.slots.budget(at).owned.first;
            if first != NONE {
                if matches!(self.slots[first].node, Node::Budget(_)) {
                    at = first;
                } else {
                    self.destroy(first);
                }
                continue;
            }
            // Emptying it may have doomed it. It ends here instead.
            if core::mem::take(&mut self.slots[at].doomed) {
                let mut doomed = self.doomed;
                self.slots.unlink(&mut doomed, Role::Queue, at);
                self.doomed = doomed;
            }
            let parent = self.slots[at].budget;
            let budget = self.slots.budget(at);
            assert!(budget.frames == 0 && budget.objects == 0 && budget.runnable.first == NONE);
            let (frames, objects) = (budget.frame_limit, budget.object_limit);
            if parent != NONE {
                self.refund(parent, frames, objects);
            }
            self.remove(at);
            if at == top {
                return;
            }
            at = parent;
        }
    }

    /// Give `space` a handle, charged to the budget that pays for it.
    pub(super) fn insert_handle(
        &mut self,
        space: Index,
        object: Index,
        rights: u64,
        badge: u64,
    ) -> Result<u64, Error> {
        let handle = Handle {
            space,
            object: self.slots.reference(object),
            rights,
            badge,
        };
        let index = self.insert(Node::Handle(handle), self.slots[space].budget)?;
        on_list!(
            self.slots,
            space(space).handles,
            push_back(Role::Member, index)
        );
        if self.counts(space, object, rights) {
            self.slots[object].references += 1;
        }
        Ok(self.handle_value(index))
    }

    /// Whether a handle keeps its object alive. A space's handle to itself
    /// does not, or no program that knows itself would ever go away.
    fn counts(&self, holder: Index, object: Index, rights: u64) -> bool {
        match self.slots[object].node {
            Node::Channel(_) => rights & kest_abi::rights::RECEIVE != 0,
            Node::Space(_) => holder != object,
            _ => true,
        }
    }

    pub(super) fn handle_value(&self, index: Index) -> u64 {
        slots::pack(index, self.slots[index].generation)
    }

    /// Find one of `space`'s handles by the value its program uses.
    pub(super) fn find_handle(&self, space: Index, value: u64) -> Result<Index, Error> {
        let index = slots::unpack(value);
        match self.slots.get(index).map(|slot| &slot.node) {
            Some(Node::Handle(handle))
                if handle.space == space && self.handle_value(index) == value =>
            {
                Ok(index)
            }
            _ => Err(Error::BadHandle),
        }
    }

    /// Move a handle between spaces. It keeps its rights and badge.
    pub(super) fn move_handle(&mut self, value: u64, from: Index, to: Index) -> Result<u64, Error> {
        let index = self.find_handle(from, value)?;
        if from != to {
            self.recharge(index, self.slots[to].budget)?;
            on_list!(self.slots, space(from).handles, unlink(Role::Member, index));
            on_list!(
                self.slots,
                space(to).handles,
                push_back(Role::Member, index)
            );
            self.slots.handle_mut(index).space = to;
            let Handle { object, rights, .. } = *self.slots.handle(index);
            if let Some(object) = self.slots.resolve(object) {
                let counted = self.counts(from, object, rights);
                match (counted, self.counts(to, object, rights)) {
                    (false, true) => self.slots[object].references += 1,
                    (true, false) => self.release(object),
                    _ => {}
                }
            }
        }
        Ok(value)
    }

    pub(super) fn close(&mut self, index: Index) {
        let Handle {
            space,
            object,
            rights,
            ..
        } = *self.slots.handle(index);
        on_list!(
            self.slots,
            space(space).handles,
            unlink(Role::Member, index)
        );
        self.remove(index);
        if let Some(object) = self.slots.resolve(object)
            && self.counts(space, object, rights)
        {
            self.release(object);
        }
    }
}
