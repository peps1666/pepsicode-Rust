//! Decode assistant channel wrappers without treating ordinary text as markup.
//!
//! 1:1 port of `pepsicode/llm/assistant_text.py`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantKind {
    Final,
    Progress,
}

const MARKERS: [(&str, AssistantKind, Option<&str>); 4] = [
    ("<final>", AssistantKind::Final, Some("</final>")),
    ("[FINAL]", AssistantKind::Final, None),
    ("<progress>", AssistantKind::Progress, Some("</progress>")),
    ("[PROGRESS]", AssistantKind::Progress, None),
];

/// Strip recognized channel markers (`<final>`, `[FINAL]`, `<progress>`, `[PROGRESS]`)
/// from a complete assistant text block.
pub fn parse_assistant_text(content: &str) -> (String, Option<AssistantKind>) {
    let trimmed = content.trim();
    for (prefix, kind, closing) in MARKERS {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let mut body = rest.trim();
            if let Some(close_tag) = closing
                && let Some(stripped) = body.strip_suffix(close_tag)
            {
                body = stripped.trim_end();
            }
            return (body.to_string(), Some(kind));
        }
    }
    (trimmed.to_string(), None)
}

/// Hold only possible wrapper fragments before forwarding streaming text deltas.
#[derive(Debug, Default)]
pub struct AssistantTextStream {
    pending: String,
    decided: bool,
    closing: Option<&'static str>,
}

impl AssistantTextStream {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, text: &str) -> String {
        self.pending.push_str(text);

        if !self.decided {
            let probe = self.pending.trim_start();
            let may_still_match = probe.is_empty()
                || MARKERS
                    .iter()
                    .any(|(prefix, _, _)| prefix.starts_with(probe) && probe != *prefix);
            if may_still_match {
                return String::new();
            }
            for (prefix, _, closing) in MARKERS {
                if let Some(rest) = probe.strip_prefix(prefix) {
                    self.pending = rest.to_string();
                    self.closing = closing;
                    break;
                }
            }
            self.decided = true;
        }

        if let Some(close_tag) = self.closing {
            let probe = self.pending.trim_end();
            let max_size = probe.len().min(close_tag.len());
            for size in (1..=max_size).rev() {
                if close_tag.is_char_boundary(size)
                    && let Some(suffix) = close_tag.get(..size)
                    && probe.ends_with(suffix)
                {
                    let start = probe.len() - size;
                    let visible = self.pending[..start].to_string();
                    self.pending = self.pending[start..].to_string();
                    return visible;
                }
            }
        }

        std::mem::take(&mut self.pending)
    }

    pub fn finish(&mut self) -> String {
        let pending = std::mem::take(&mut self.pending);
        if let Some(close_tag) = self.closing {
            let trimmed_end = pending.trim_end();
            if let Some(stripped) = trimmed_end.strip_suffix(close_tag) {
                return stripped.to_string();
            }
        }
        pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_wrappers_and_plain_text() {
        assert_eq!(
            parse_assistant_text("  <final> hello world </final> "),
            ("hello world".to_string(), Some(AssistantKind::Final))
        );
        assert_eq!(
            parse_assistant_text("[PROGRESS] working on tests"),
            (
                "working on tests".to_string(),
                Some(AssistantKind::Progress)
            )
        );
        assert_eq!(
            parse_assistant_text("ordinary text"),
            ("ordinary text".to_string(), None)
        );
    }

    #[test]
    fn stream_handles_split_open_and_close_tags() {
        let mut stream = AssistantTextStream::new();
        let mut out = String::new();
        for chunk in ["  <fi", "nal>", "Hello ", "world</fi", "nal>  "] {
            out.push_str(&stream.feed(chunk));
        }
        out.push_str(&stream.finish());
        assert_eq!(out, "Hello world");
    }

    #[test]
    fn stream_passes_plain_text_without_buffering_indefinitely() {
        let mut stream = AssistantTextStream::new();
        assert_eq!(stream.feed("Hello"), "Hello");
        assert_eq!(stream.feed(" world"), " world");
        assert_eq!(stream.finish(), "");
    }
}
