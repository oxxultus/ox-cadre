//! Retain replayable UTF-8, including the parser state at the beginning of the ring.
use std::collections::VecDeque;

const LIMIT: usize = 128 * 1024;

struct Block {
    sequence: u64,
    text: String,
}

#[derive(Default)]
pub(super) struct History {
    blocks: VecDeque<Block>,
    bytes: usize,
    discarded: u64,
    start: u8,
}

impl History {
    pub fn push(&mut self, sequence: u64, text: String) {
        self.bytes += text.len();
        self.blocks.push_back(Block { sequence, text });
        while self.bytes > LIMIT || self.blocks.len() > 2048 {
            let block = self.blocks.pop_front().unwrap();
            self.start = block.text.chars().fold(self.start, advance);
            self.discarded = block.sequence;
            self.bytes -= block.text.len();
        }
    }

    pub fn reopen(mut self) -> Self {
        self.discarded = 0;
        for block in &mut self.blocks {
            block.sequence = 0;
        }
        self
    }

    pub fn clear(&mut self) {
        for block in self.blocks.drain(..) {
            self.start = block.text.chars().fold(self.start, advance);
        }
        self.bytes = 0;
        self.discarded = 0;
    }

    pub fn snapshot(&self, max: usize, after: Option<u64>) -> (String, bool) {
        if let Some(cursor) = after.filter(|n| *n >= self.discarded) {
            let mut delta = String::new();
            for block in self.blocks.iter().filter(|b| b.sequence > cursor) {
                delta.push_str(&block.text);
            }
            if delta.len() <= max {
                return (delta, true);
            }
        }
        let mut text = String::with_capacity(self.bytes);
        for block in &self.blocks {
            text.push_str(&block.text);
        }
        let mut start = text.ceil_char_boundary(text.len().saturating_sub(max));
        let mut state = text[..start].chars().fold(self.start, advance);
        // A clipped OSC title, hyperlink, or CSI parameter must never render as shell output.
        while state != 0 && start < text.len() {
            let ch = text[start..].chars().next().unwrap();
            state = advance(state, ch);
            start += ch.len_utf8();
        }
        text.drain(..start);
        (text, false)
    }
}

// Keep this in sync with nextTerminalSequenceState in packages/contracts/src/terminal.ts.
// PTY reads have already been joined at UTF-8 scalar boundaries.
fn advance(mut state: u8, ch: char) -> u8 {
    if ch == '\x1b' {
        return 1;
    }
    if state == 0 || matches!(ch, '\x18' | '\x1a') {
        return 0;
    }
    if !ch.is_ascii() && state != 6 {
        for byte in ch.encode_utf8(&mut [0; 4]).bytes().skip(1) {
            state = match byte {
                0x9d => return 6,
                0x90 => 4,
                0x9b => 3,
                0x98 | 0x9e | 0x9f => 5,
                0x80..=0x9f => return 0,
                _ => state,
            };
        }
        return state;
    }
    match (state, ch) {
        (1, ' '..='/') => 2,
        (1, '[') => 3,
        (1, ']') => 6,
        (1, 'P') => 4,
        (1, 'X' | '^' | '_') => 5,
        (1 | 2, '0'..='~') | (3, '@'..='~') | (6, '\x07') => 0,
        _ => state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_replay_never_starts_inside_utf8_or_an_escape() {
        let mut h = History::default();
        h.push(1, "시작\x1b]0;title".into());
        h.push(2, " clipped\x07결과".into());
        assert_eq!(h.snapshot(15, None), ("결과".into(), false));
        assert_eq!(h.snapshot(4, None), ("과".into(), false));
        assert_eq!(h.snapshot(100, Some(1)), (" clipped\x07결과".into(), true));
        h.push(3, "a".repeat(LIMIT));
        assert!(!h.snapshot(LIMIT, Some(1)).1);
        h.push(4, "\x1b[3".into());
        h.clear();
        h.push(5, "1mDone".into());
        assert_eq!(h.snapshot(100, None).0, "Done");
    }
}
