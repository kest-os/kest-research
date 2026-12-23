//! Shows a program one directory of a file store as if it were all of it.
//!
//! This program stands between the file store and one client, and both sides
//! use the [files contract](kest::files). Whoever starts the client gives it
//! the channel of this program instead of the store's. The path of the
//! directory is the argument, and what is missing of it is created.
//!
//! Anyone can guess the number of a file, so a number alone gives no access.
//! Before each request this program asks the store where the file is, and
//! passes the request on only if the way up leads through the directory.
//! Another client of the store could move the file away just after that. Then
//! the request still reaches it, as if it had come a moment earlier.
//!
//! The client's memory goes to the store itself. So the contents of files
//! never pass through here, and the store checks lengths and names as always.
#![no_std]
#![no_main]

use kest::files::{
    ATTACH, Attached, DESCRIBE, FIND, Facts, Failure, File, Files, Kind, LIST, READ, REMOVE,
    RENAME, RESIZE, Result, SYNC, WRITE,
};
use kest::object::{Channel, Memory, Message};
use kest::{Error, FOREVER, startup};

kest::main!(main);

/// The name under which this program receives the file store.
const STORE: &str = "store";
const NO_STORE: u64 = 1;

struct View<'a> {
    store: Files<'a>,
    /// Holds the names in the path while this program looks them up.
    names: &'a Memory,
    path: &'a [u8],
    /// The badge of the client whose memory is attached, and the directory
    /// that it takes for the root. Before there is one, the store would carry
    /// out requests with the memory for names, so they must not get that far.
    client: Option<(u64, File)>,
}

fn main() -> u64 {
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    let store = Channel::from_raw(startup::require(STORE));
    let space = startup::space();
    let Ok(names) = startup::budget().memory(1) else {
        return NO_STORE;
    };
    let Ok(store) = Files::new(store, &space, &names) else {
        return NO_STORE;
    };
    let mut view = View {
        store,
        names: &names,
        path: startup::arguments(),
        client: None,
    };
    view.serve(&listen) as u64
}

impl View<'_> {
    /// Answer the client until nobody can call any more.
    fn serve(&mut self, listen: &Channel) -> Error {
        loop {
            let (badge, words, handle, token) = match listen.receive(FOREVER) {
                Ok(Message::Call {
                    badge,
                    words,
                    handle,
                    token,
                }) => (badge, words, handle, token),
                Ok(_) => continue,
                Err(error) => return error,
            };
            let result = if words[0] == ATTACH {
                let memory = handle.map(|handle| Memory::from_raw(handle.into_raw()));
                let attached = self.attach(badge, memory);
                attached.map(|attached| [attached.pages, attached.provider, 0])
            } else {
                match self.client {
                    Some((client, top)) if client == badge => self.perform(top, words),
                    _ => Err(Failure::NotAttached),
                }
            };
            // A client that has ended no longer cares.
            let _ = token.reply(match result {
                Ok([a, b, c]) => [0, a, b, c],
                Err(failure) => [failure as u64, 0, 0, 0],
            });
        }
    }

    /// Find the directory, and then let the store use the client's memory.
    ///
    /// The client attaches again after another store took over, which has new
    /// numbers for everything. So this is the time to look.
    fn attach(&mut self, badge: u64, memory: Option<Memory>) -> Result<Attached> {
        let memory = memory.filter(|memory| memory.pages().is_ok());
        let memory = memory.ok_or(Failure::Invalid)?;
        self.client = None;
        let before = self.store.attach(self.names)?;
        let mut directory = File::ROOT;
        for name in self.path.split(|&byte| byte == b'/') {
            if name.is_empty() {
                continue;
            }
            let (next, facts) = self.store.find(directory, name, Some(Kind::Directory))?;
            if facts.kind != Kind::Directory {
                return Err(Failure::Invalid);
            }
            directory = next;
        }
        let attached = self.store.attach_for_good(memory)?;
        // Another store may have taken over just now. In that one the number
        // can name any directory. The client has to attach once more.
        if attached.provider != before.provider {
            return Err(Failure::Lost);
        }
        self.client = Some((badge, directory));
        Ok(attached)
    }

    fn perform(&self, top: File, words: [u64; 4]) -> Result<[u64; 3]> {
        let [request, a, b, c] = words;
        let file = File(a);
        match request {
            FIND | LIST => {
                let directory = self.directory(top, file)?;
                self.store.ask([request, directory.0, b, c])
            }
            DESCRIBE => {
                let Facts {
                    kind,
                    size,
                    directory,
                } = self.store.describe(self.directory(top, file)?)?;
                let at_top = file == File::ROOT || directory == top;
                let directory = if at_top { File::ROOT } else { directory };
                Ok([size, kind as u64, directory.0])
            }
            READ | WRITE | RESIZE | REMOVE => {
                self.check(top, file)?;
                self.store.ask(words)
            }
            RENAME => {
                self.check(top, file)?;
                let directory = self.directory(top, File(b))?;
                self.store.ask([request, a, directory.0, c])
            }
            SYNC => self.store.ask(words),
            _ => Err(Failure::Invalid),
        }
    }

    /// The directory that the client means, if it may use it.
    fn directory(&self, top: File, file: File) -> Result<File> {
        if file == File::ROOT {
            return Ok(top);
        }
        self.check(top, file).map(|()| file)
    }

    /// Refuse a file or directory that is not below the client's root. The
    /// client learns no more than that there is no such file.
    fn check(&self, top: File, file: File) -> Result<()> {
        if file == File::ROOT {
            return Err(Failure::Invalid);
        }
        let mut at = file;
        while at != File::ROOT {
            at = self.store.describe(at)?.directory;
            if at == top {
                return Ok(());
            }
        }
        Err(Failure::NotFound)
    }
}
