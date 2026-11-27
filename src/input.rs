use std::io::{self, Write};

pub(crate) const PASTE_START: &[u8] = b"\x1b[200~";
pub(crate) const PASTE_END: &[u8] = b"\x1b[201~";
/// A short paste frame; never append Enter. Caller provides a locally generated
/// or validated remote path, never arbitrary terminal input.
pub(crate) fn write_path(writer: &mut impl Write, path: &str) -> io::Result<()> {
    writer.write_all(&[PASTE_START, path.as_bytes(), PASTE_END].concat())
}

// Legacy Ctrl+V, Kitty CSI-u, and xterm modifyOtherKeys respectively.
const KEYS: &[&[u8]] = &[b"\x16", b"\x1b[118;5u", b"\x1b[27;5;118~"];

#[derive(Default)]
pub(crate) struct Input {
    pending: Vec<u8>,
    in_paste: bool,
}

impl Input {
    pub(crate) fn pending(&self) -> bool {
        !self.pending.is_empty()
    }

    // Do not leave a standalone Escape key waiting for another keystroke.
    pub(crate) fn flush(&mut self, writer: &mut impl Write) -> io::Result<()> {
        writer.write_all(&self.pending)?;
        self.pending.clear();
        Ok(())
    }

    pub(crate) fn feed<W: Write>(
        &mut self,
        bytes: &[u8],
        writer: &mut W,
        mut paste: impl FnMut(&mut W, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(bytes);
        let mut i = 0;
        let mut start = 0;
        while i < data.len() {
            let rest = &data[i..];
            let delimiter = if self.in_paste {
                PASTE_END
            } else {
                PASTE_START
            };
            if rest.starts_with(delimiter) {
                self.in_paste = !self.in_paste;
                i += delimiter.len();
            } else if !self.in_paste
                && let Some(key) = KEYS.iter().find(|key| rest.starts_with(key))
            {
                writer.write_all(&data[start..i])?;
                paste(writer, key)?;
                i += key.len();
                start = i;
            } else if delimiter.starts_with(rest)
                || (!self.in_paste && KEYS.iter().any(|key| key.starts_with(rest)))
            {
                break; // possible split CSI sequence; defer this suffix only
            } else {
                i += 1;
            }
        }
        writer.write_all(&data[start..i])?;
        self.pending.extend_from_slice(&data[i..]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_respect_order_boundaries_and_bracketed_text() {
        let data =
            b"a\x16b\x1b[200~paste\x16\x1b[118;5u\n\x1b[201~\x1b[118;5u\x1b[27;5;118~\x1b[A!\x1b";
        let expected = b"a#b\x1b[200~paste\x16\x1b[118;5u\n\x1b[201~##\x1b[A!\x1b";
        for size in 1..=data.len() {
            let mut result = Vec::new();
            let mut input = Input::default();
            for chunk in data.chunks(size) {
                input
                    .feed(chunk, &mut result, |w, _| w.write_all(b"#"))
                    .unwrap();
            }
            input.flush(&mut result).unwrap();
            assert_eq!(result, expected);
        }
    }

    #[test]
    fn paste_finishes_before_any_subsequent_enter_in_the_same_read() {
        let mut result = Vec::new();
        Input::default()
            .feed(b"before\x16\rafter", &mut result, |w, _| {
                write_path(w, "/tmp/fixture.png")
            })
            .unwrap();
        assert_eq!(result, b"before\x1b[200~/tmp/fixture.png\x1b[201~\rafter");
    }

    #[test]
    fn no_image_can_forward_original_extended_key() {
        let mut result = Vec::new();
        let data = b"\x1b[118;5u";
        Input::default()
            .feed(data, &mut result, |w, key| w.write_all(key))
            .unwrap();
        assert_eq!(result, data);
    }
}
