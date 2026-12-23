//! Handles name objects within one space. A handle value combines a slot
//! index with a generation so an old name cannot refer to a new object.

use super::*;
use kest_abi::Error;

impl<H: Hardware> Kernel<'_, H> {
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

    /// Only a receiver keeps a channel alive. Otherwise callers could
    /// wait forever after the last receiver left. Ignore a space's handle
    /// to itself too, so its last thread can release the space.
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
