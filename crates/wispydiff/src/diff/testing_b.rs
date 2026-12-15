//! Read-only geometry used by the comments/inbox headless integration tests.
use super::*;

impl DiffViewer {
    /// The commit blamed for line `line` of file `file`'s head (`new_side`) or base version, once
    /// its blame has loaded.
    pub fn blamed_commit(&self, file: usize, new_side: bool, line: u32) -> Option<String> {
        match self.blames.get(&(file, new_side))? {
            blame::BlameState::Ready(blame) => blame.at(line).map(|(_, c)| c.sha.clone()),
            _ => None,
        }
    }

    /// The commit the read-only file view blames for line `line`, once its blame has loaded.
    pub fn file_view_blamed_commit(&self, line: u32) -> Option<String> {
        match self.file_view.as_ref()?.blame.as_ref()? {
            blame::BlameState::Ready(blame) => blame.at(line).map(|(_, c)| c.sha.clone()),
            _ => None,
        }
    }

    /// The real insert padding before a thread/draft/composer card.
    pub fn comment_card_indent(&self, cx: &App) -> Pixels {
        let digits = self
            .view
            .summary
            .max_line_number
            .max(1)
            .to_string()
            .len()
            .max(3) as f32;
        let column = self.char_width.unwrap_or(u_px(7.2, cx)) * digits + u_px(12., cx);
        column * 2. + u_px(24., cx)
    }
}
