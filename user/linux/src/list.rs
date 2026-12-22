//! A list with a fixed capacity, for a program without a heap.

pub struct List<T, const N: usize> {
    items: [Option<T>; N],
    length: usize,
}

impl<T, const N: usize> List<T, N> {
    pub const EMPTY: Self = Self {
        items: [const { None }; N],
        length: 0,
    };

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// How many more fit.
    pub fn room(&self) -> usize {
        N - self.length
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        self.items[..self.length].get(index)?.as_ref()
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        self.items[..self.length].get_mut(index)?.as_mut()
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.items[..self.length].iter().flatten()
    }

    /// The first index whose item does not satisfy `before`. All that do
    /// must come first.
    pub fn partition_point(&self, before: impl Fn(&T) -> bool) -> usize {
        self.items[..self.length].partition_point(|item| item.as_ref().is_some_and(&before))
    }

    /// Insert before `index`, or give the item back if the list is full.
    pub fn insert(&mut self, index: usize, item: T) -> Result<(), T> {
        if self.length == N || index > self.length {
            return Err(item);
        }
        self.length += 1;
        self.items[self.length - 1] = Some(item);
        self.items[index..self.length].rotate_right(1);
        Ok(())
    }

    pub fn remove(&mut self, index: usize) -> Option<T> {
        let item = self.items[..self.length].get_mut(index)?.take();
        self.items[index..self.length].rotate_left(1);
        self.length -= 1;
        item
    }
}

#[cfg(test)]
#[test]
fn a_list_keeps_its_order_and_its_limit() {
    let mut list = List::<u32, 4>::EMPTY;
    for (index, value) in [(0, 30), (0, 10), (1, 20), (3, 40)] {
        list.insert(index, value).unwrap();
    }
    assert_eq!(list.insert(0, 50), Err(50));
    assert!(list.iter().eq(&[10, 20, 30, 40]));
    assert_eq!(list.partition_point(|&value| value < 25), 2);
    assert_eq!(list.remove(1), Some(20));
    assert_eq!(list.remove(3), None);
    assert!(list.iter().eq(&[10, 30, 40]));
    assert_eq!((list.len(), list.room()), (3, 1));
    assert_eq!(list.insert(4, 1), Err(1), "a gap");
}
