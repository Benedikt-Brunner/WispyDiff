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
    /// A Claude model's name in the picker.
    pub fn testing_claude_label(&self, model: &str) -> String {
        self.claude_label(model)
    }
    /// The other repository the assistant waits for, while it waits.
    pub fn testing_waiting(&self) -> Option<&str> {
        self.pending.as_ref().and_then(|p| p.waiting.as_deref())
    }
    /// The other repositories the assistant asks to read, waiting for the reviewer's answer.
    pub fn testing_repo_requests(&self) -> Vec<wispy_core::assistant::RepoRequest> {
        self.pending.as_ref().map(|p| p.requests.clone()).unwrap_or_default()
    }
    /// The other repositories the panel shows the assistant may read.
    pub fn testing_context(&self) -> Option<&wispy_core::service::ContextOverview> {
        self.context.as_ref()
    }
    /// Where the conversation is shown (the scrolled area, without its padding).
    pub fn testing_conversation_bounds(&self) -> gpui_kit::Bounds<gpui_kit::Pixels> {
        self.scroll.bounds()
    }
}
