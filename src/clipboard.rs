//! Clipboard copy. The system clipboard is used for invite and new URL
//! messages. Tests use a fake that records the last text.

use std::sync::Mutex;

pub trait Clipboard: Send + Sync {
    fn copy(&self, text: &str) -> Result<(), String>;
}

pub struct SystemClipboard;

impl Clipboard for SystemClipboard {
    fn copy(&self, text: &str) -> Result<(), String> {
        let mut clipboard =
            arboard::Clipboard::new().map_err(|err| format!("clipboard unavailable: {err}"))?;
        clipboard
            .set_text(text.to_owned())
            .map_err(|err| format!("could not copy to clipboard: {err}"))
    }
}

#[derive(Debug, Default)]
pub struct FakeClipboard {
    last: Mutex<Option<String>>,
    calls: Mutex<usize>,
}

impl FakeClipboard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last(&self) -> Option<String> {
        self.last.lock().expect("clipboard lock").clone()
    }

    pub fn calls(&self) -> usize {
        *self.calls.lock().expect("clipboard lock")
    }
}

impl Clipboard for FakeClipboard {
    fn copy(&self, text: &str) -> Result<(), String> {
        *self.last.lock().expect("clipboard lock") = Some(text.to_owned());
        *self.calls.lock().expect("clipboard lock") += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_records_last_text() {
        let clipboard = FakeClipboard::new();
        clipboard.copy("hello").expect("copy");
        clipboard.copy("world").expect("copy");
        assert_eq!(clipboard.last().as_deref(), Some("world"));
        assert_eq!(clipboard.calls(), 2);
    }
}
