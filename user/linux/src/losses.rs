//! Changes that were lost with the store before anyone synced them.
//!
//! Linux tells everyone who syncs an open file about a write that failed
//! since they last asked. Someone who opens the file later still hears about
//! it if nobody else has. This does the same for the whole store, since its
//! provider takes everything along when it ends.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Losses {
    /// Something changed after the last sync.
    unsynced: bool,
    count: u64,
    /// Someone has heard about the last loss.
    told: bool,
}

impl Losses {
    pub const NONE: Self = Self {
        unsynced: false,
        count: 0,
        told: true,
    };

    pub fn changed(&mut self) {
        self.unsynced = true;
    }

    pub fn synced(&mut self) {
        self.unsynced = false;
    }

    /// The provider was replaced.
    pub fn restarted(&mut self) {
        if self.unsynced {
            self.unsynced = false;
            self.count += 1;
            self.told = false;
        }
    }

    /// What a file that is opened now remembers.
    pub fn known(&self) -> u64 {
        self.count - u64::from(!self.told)
    }

    /// Whether something was lost that a file does not know of, which it
    /// does from now on.
    pub fn tell(&mut self, known: &mut u64) -> bool {
        let news = *known != self.count;
        if news {
            *known = self.count;
            self.told = true;
        }
        news
    }
}

#[cfg(test)]
#[test]
fn every_open_file_hears_about_a_loss_once() {
    let mut losses = Losses::NONE;
    let (mut early, mut late) = (losses.known(), losses.known());
    losses.changed();
    losses.synced();
    losses.restarted();
    assert!(!losses.tell(&mut early), "everything was synced");

    losses.changed();
    losses.restarted();
    // Opened after the loss, but nobody has heard of it.
    let mut new = losses.known();
    for known in [&mut new, &mut early, &mut late] {
        assert!(losses.tell(known));
        assert!(!losses.tell(known), "only once");
    }
    let mut newer = losses.known();
    assert!(!losses.tell(&mut newer), "others have heard");

    losses.changed();
    losses.restarted();
    losses.changed();
    losses.synced();
    assert!(losses.tell(&mut newer), "syncing the rest hides nothing");
}
