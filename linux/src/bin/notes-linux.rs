//! Keeps notes in a file. An ordinary Linux program.
//!
//! `notes-linux TEXT` adds a note. Without one it shows them all. Notes are
//! synced after writing, or by the write itself after `--sync`.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;

const FILE: &str = "notes.txt";
/// `O_SYNC`
const SYNC: i32 = 0x10_1000;

fn main() -> std::io::Result<()> {
    let mut words = std::env::args().skip(1).peekable();
    let at_once = words.next_if_eq("--sync").is_some();
    let text = words.collect::<Vec<_>>().join(" ");
    if !text.is_empty() {
        let mut options = OpenOptions::new();
        options.append(true).create(true);
        if at_once {
            options.custom_flags(SYNC);
        }
        let mut file = options.open(FILE)?;
        file.write_all(format!("{text}\n").as_bytes())?;
        return if at_once { Ok(()) } else { file.sync_all() };
    }
    match fs::read_to_string(FILE) {
        Ok(notes) => {
            for (number, note) in notes.lines().enumerate() {
                println!("{}. {note}", number + 1);
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => println!("There are no notes."),
        Err(error) => return Err(error),
    }
    Ok(())
}
