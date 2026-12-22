//! Keeps notes in a file. An ordinary Linux program.
//!
//! `notes-linux TEXT` adds a note. Without one it shows them all.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};

const FILE: &str = "notes.txt";

fn main() -> std::io::Result<()> {
    let text = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    if !text.is_empty() {
        let mut file = OpenOptions::new().append(true).create(true).open(FILE)?;
        writeln!(file, "{text}")?;
        return file.sync_all();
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
