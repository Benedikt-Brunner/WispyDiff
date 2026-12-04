//! Read-only observations for progress/intelligence/assistant root tests.
use super::*;
impl DiffViewer {
    pub fn test_since_c(&self) -> bool {
        self.since
    }
    pub fn test_split_c(&self, file: usize) -> Option<&[SplitRow]> {
        self.split.get(&file).map(|s| s.as_slice())
    }
}
impl assistant::AssistantPanel {
    /// The answer streaming in so far, while a question is being answered.
    pub fn testing_pending_text(&self) -> Option<&str> {
        self.pending.as_ref().map(|p| p.text.as_str())
    }
    /// Where the conversation is shown (the scrolled area, without its padding).
    pub fn testing_conversation_bounds(&self) -> gpui_kit::Bounds<gpui_kit::Pixels> {
        self.scroll.bounds()
    }
}
