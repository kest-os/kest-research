//! Prints text that someone else has written.
//!
//! A terminal obeys some characters instead of showing them. They can delete
//! what is on the screen or make other text look as if Kest had printed it.

/// Print a text as it arrives. `read` returns how many bytes there were, or zero
/// at the end. What is printed next begins on a line of its own, even after a
/// failure.
pub fn copy<E>(
    mut read: impl FnMut(&mut [u8]) -> Result<usize, E>,
    mut print: impl FnMut(&str),
) -> Result<(), E> {
    let mut bytes = [0; 1024];
    // The beginning of a character whose end has not arrived yet.
    let mut kept = 0;
    let mut is_in_line = false;
    let result = loop {
        let count = match read(&mut bytes[kept..]) {
            Ok(0) => break Ok(()),
            Ok(count) => count,
            Err(failure) => break Err(failure),
        };
        let end = kept + count;
        let used = show(&bytes[..end], |text| {
            print(text);
            is_in_line = !text.ends_with('\n');
        });
        bytes.copy_within(used..end, 0);
        kept = end - used;
    };
    if kept > 0 {
        print("\u{fffd}");
    }
    if is_in_line || kept > 0 {
        print("\n");
    }
    result
}

/// Print a part of a text in UTF-8, without what a terminal obeys. Returns how many
/// bytes were used. The others begin a character whose end is in the next part.
pub fn show(part: &[u8], mut print: impl FnMut(&str)) -> usize {
    let mut used = 0;
    for chunk in part.utf8_chunks() {
        for piece in chunk.valid().split_inclusive(is_obeyed) {
            let shown = piece.trim_end_matches(is_obeyed);
            if !shown.is_empty() {
                print(shown);
            }
            // This ends a line together with the character after it.
            if !matches!(&piece[shown.len()..], "" | "\r") {
                print("\u{fffd}");
            }
        }
        used += chunk.valid().len();
        let invalid = chunk.invalid();
        let can_go_on = used + invalid.len() == part.len();
        let error = core::str::from_utf8(invalid).err();
        if can_go_on && error.is_some_and(|error| error.error_len().is_none()) {
            return used;
        }
        used += invalid.len();
        if !invalid.is_empty() {
            print("\u{fffd}");
        }
    }
    used
}

fn is_obeyed(character: char) -> bool {
    character.is_control() && !['\n', '\t'].contains(&character)
}

#[cfg(test)]
mod tests;
