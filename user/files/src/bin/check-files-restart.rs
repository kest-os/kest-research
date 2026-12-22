//! Replace only the disk driver while the file store has unsynced changes.
#![no_std]
#![no_main]

use kest::files::{self, Failure, File, Files, Kind};
use kest::object::Channel;
use kest::{block, println, startup, system};

kest::main!(main);

fn contents(store: &Files<'_>, file: File) -> [u8; 3] {
    let mut bytes = [0; 3];
    store.memory.copy_in(0, &bytes);
    assert_eq!(store.read(file, 0, bytes.len()), Ok(bytes.len()));
    store.memory.copy_out(0, &mut bytes);
    bytes
}

fn main() -> u64 {
    let space = startup::space();
    let memory = startup::budget().memory(1).unwrap();
    let channel = Channel::from_raw(startup::require(files::NAME));
    let store = Files::new(channel, &space, &memory).unwrap();
    let (file, _) = store.find(File::ROOT, b"note", Some(Kind::File)).unwrap();
    store.memory.copy_in(0, b"old");
    store.write(file, 0, 3).unwrap();
    store.sync().unwrap();
    store.memory.copy_in(0, b"new");
    store.write(file, 0, 3).unwrap();
    assert_eq!(&contents(&store, file), b"new");

    // TreeFS discovers the replacement on its next disk request. It must
    // not let a fresh driver vouch for the previous driver's writes.
    system::restart(&startup::channel(system::NAME), block::NAME).unwrap();
    assert_eq!(store.sync(), Err(Failure::Lost));
    assert_eq!(store.read(file, 0, 3), Err(Failure::NotAttached));

    store.attach(&memory).unwrap();
    let (recovered, facts) = store.find(File::ROOT, b"note", None).unwrap();
    assert_eq!(facts.size, 3);
    assert_eq!(&contents(&store, recovered), b"old");
    println!("files: recovered the last sync after disk replacement");
    0
}
