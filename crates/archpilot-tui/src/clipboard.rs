use std::io::{self, Write};

use anyhow::{Context, Result};
use base64::Engine as _;

pub trait ClipboardBackend {
    fn copy(&mut self, value: &str) -> Result<()>;
}

pub struct SystemClipboard;

impl ClipboardBackend for SystemClipboard {
    fn copy(&mut self, value: &str) -> Result<()> {
        let sequence = osc52(value);
        io::stdout()
            .write_all(sequence.as_bytes())
            .context("write OSC52 clipboard sequence")?;
        io::stdout()
            .flush()
            .context("flush OSC52 clipboard sequence")?;
        if let Ok(mut clipboard) = arboard::Clipboard::new() {
            let _ = clipboard.set_text(value.to_owned());
        }
        Ok(())
    }
}

#[must_use]
pub fn osc52(value: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(value);
    let sequence = format!("\u{1b}]52;c;{encoded}\u{7}");
    if std::env::var_os("TMUX").is_some() {
        format!("\u{1b}Ptmux;\u{1b}{sequence}\u{1b}\\")
    } else {
        sequence
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_utf8_for_osc52() {
        assert!(osc52("hello 世界").contains("aGVsbG8g5LiW55WM"));
    }
}
