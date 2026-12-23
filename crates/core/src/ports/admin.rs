use crate::CancelToken;
use std::fmt;
use std::ptr;
use std::sync::atomic::{Ordering, compiler_fence};

const CAPACITY: usize = 256;

pub struct Secret {
    buffer: Box<[u8; CAPACITY]>,
    length: usize,
}

impl Secret {
    pub fn new() -> Self {
        Self {
            buffer: Box::new([0; CAPACITY]),
            length: 0,
        }
    }

    pub fn push(&mut self, character: char) -> bool {
        let end = self.length + character.len_utf8();
        if end > CAPACITY || matches!(character, '\0' | '\n' | '\r') {
            return false;
        }
        character.encode_utf8(&mut self.buffer[self.length..end]);
        self.length = end;
        true
    }

    pub fn pop(&mut self) {
        let start = self
            .as_bytes()
            .iter()
            .rposition(|byte| !is_continuation(*byte))
            .unwrap_or(0);
        self.wipe_from(start);
    }

    pub fn clear(&mut self) {
        self.wipe_from(0);
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    pub fn char_count(&self) -> usize {
        self.as_bytes()
            .iter()
            .filter(|byte| !is_continuation(**byte))
            .count()
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buffer[..self.length]
    }

    fn wipe_from(&mut self, start: usize) {
        for byte in &mut self.buffer[start..] {
            // SAFETY: byte is a valid, aligned, exclusive reference.
            unsafe { ptr::write_volatile(byte, 0) };
        }
        compiler_fence(Ordering::SeqCst);
        self.length = start;
    }
}

fn is_continuation(byte: u8) -> bool {
    byte & 0xc0 == 0x80
}

impl Default for Secret {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.clear();
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret(..)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminAccess {
    Ready,
    NeedsPassword,
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminVerdict {
    Granted,
    Rejected(String),
    Unavailable(String),
    Cancelled,
}

pub trait AdminPort: Send + Sync {
    fn access(&self, cancel: &CancelToken) -> AdminAccess;
    fn unlock(&self, secret: &Secret, cancel: &CancelToken) -> AdminVerdict;
    fn confirm_access(&self, cancel: &CancelToken) -> AdminAccess;
    fn confirm(&self, secret: &Secret, cancel: &CancelToken) -> AdminVerdict;
    fn release(&self);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Secret {
        let mut secret = Secret::new();
        assert!(text.chars().all(|character| secret.push(character)));
        secret
    }

    #[test]
    fn characters_are_pushed_and_popped_whole() {
        let mut secret = typed("pä🔑");
        assert_eq!(secret.as_bytes(), "pä🔑".as_bytes());
        assert_eq!(secret.char_count(), 3);
        for left in ["pä", "p", "", ""] {
            secret.pop();
            assert_eq!(secret.as_bytes(), left.as_bytes());
            assert!(secret.buffer[left.len()..].iter().all(|byte| *byte == 0));
        }
        assert!(secret.is_empty());
    }

    #[test]
    fn a_full_buffer_refuses_instead_of_growing_or_splitting() {
        let mut secret = typed(&"a".repeat(CAPACITY - 1));
        let address = secret.buffer.as_ptr();
        assert!(!secret.push('ä'));
        assert!(secret.push('b'));
        assert!(!secret.push('c'));
        assert_eq!(secret.char_count(), CAPACITY);
        assert_eq!(secret.buffer.as_ptr(), address);
        let moved = secret;
        assert_eq!(moved.buffer.as_ptr(), address);
    }

    #[test]
    fn characters_that_would_end_the_line_sudo_reads_are_refused() {
        let mut secret = typed("a");
        for character in ['\0', '\n', '\r'] {
            assert!(!secret.push(character));
        }
        assert_eq!(secret.as_bytes(), b"a");
    }

    #[test]
    fn clearing_zeroes_every_byte() {
        let mut secret = typed("hunter2");
        secret.clear();
        assert!(secret.is_empty());
        assert!(secret.buffer.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn debug_never_shows_the_password() {
        assert_eq!(format!("{:?}", typed("hunter2")), "Secret(..)");
    }
}
