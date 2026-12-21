pub fn starts() -> impl FnMut(u8) -> bool {
    let mut in_word = false;
    move |byte| {
        // The C locale includes vertical tab among its six separators.
        let word = !matches!(byte, b' ' | b'\t'..=b'\r');
        let start = word && !in_word;
        in_word = word;
        start
    }
}
