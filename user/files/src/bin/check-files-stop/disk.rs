//! Forward TreeFS requests to the disk. Only the writer changes files
//! between the supervisor's sync and the stop. Hold the first successful
//! write reply until the supervisor has destroyed the writer's budget.

use core::sync::atomic::{AtomicU64, Ordering};
use kest::object::{Channel, Message};
use kest::{FOREVER, block, rights, startup, thread};

static NEXT: AtomicU64 = AtomicU64::new(0);

pub fn start() -> Channel {
    let budget = startup::budget();
    let disk = budget.channel().unwrap();
    let listen = disk.duplicate(rights::RECEIVE).unwrap();
    thread::spawn(&startup::space(), &budget, forward, listen.into_raw()).unwrap();
    disk
}

pub fn hold(events: &Channel) {
    let tell = events.duplicate(rights::CALL).unwrap();
    assert_eq!(NEXT.swap(tell.into_raw(), Ordering::Release), 0);
}

extern "C" fn forward(listen: u64) -> ! {
    let listen = Channel::from_raw(listen);
    let disk = startup::channel(block::NAME);
    loop {
        let Ok(Message::Call {
            words,
            handle,
            token,
            ..
        }) = listen.receive(FOREVER)
        else {
            kest::end_thread()
        };
        let handle = handle.map_or(0, |handle| handle.into_raw());
        let (reply, _) = disk.call_with(handle, words).unwrap();
        if words[0] == block::WRITE && reply[0] == 0 {
            let tell = NEXT.swap(0, Ordering::Acquire);
            if tell != 0 {
                Channel::from_raw(tell).call(words).unwrap();
            }
        }
        token.reply(reply).unwrap();
    }
}
