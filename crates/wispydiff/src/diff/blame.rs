//! Blame mode (`⇧B`): a column before each row's gutter naming the commit that last changed the
//! line (its head version; side by side, the base version on the left). A click on it opens the
//! PR the commit was merged through on GitHub, or else the commit.

use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::{div, px, AnyElement, App, ClickEvent, Context, ElementId, Hsla, MouseButton, Pixels, SharedString, TestSupportExt, WeakEntity, Window};
use wispy_core::blame::Blame;

use super::{u_px, DiffViewer, ToggleBlame};
use crate::diff::rows::blend;
use crate::ui::{palette, u};

/// The blame column's width (CSS px).
pub const BLAME_WIDTH: f32 = 280.;

pub enum BlameState {
    Loading,
    Ready(Arc<Blame>),
    Failed(SharedString),
}

impl DiffViewer {
    /// The room the blame column takes before each row's gutter (none while blame is off).
    pub fn blame_width(&self, cx: &App) -> Pixels {
        if self.blame_on { u_px(BLAME_WIDTH, cx) } else { px(0.) }
    }

    pub(super) fn on_toggle_blame(&mut self, _: &ToggleBlame, _: &mut Window, cx: &mut Context<Self>) {
        if !self.keys_ok() {
            return;
        }
        self.set_blame(!self.blame_on, cx);
    }

    pub fn set_blame(&mut self, on: bool, cx: &mut Context<Self>) {
        self.blame_on = on;
        self.list.remeasure();
        cx.notify();
    }

    /// The blame of file `file`'s head (`new_side`) or base version, loading it when missing.
    pub fn blame_of(&mut self, file: usize, new_side: bool, cx: &mut Context<Self>) -> &BlameState {
        let key = (file, new_side);
        if let std::collections::hash_map::Entry::Vacant(entry) = self.blames.entry(key) {
            entry.insert(BlameState::Loading);
            let view_id = self.view_id.clone();
            let task = self.backend.blame(view_id.clone(), file, new_side);
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
                    if this.view_id != view_id {
                        return;
                    }
                    let state = match result {
                        Ok(blame) => BlameState::Ready(blame),
                        Err(err) => BlameState::Failed(err.into()),
                    };
                    this.blames.insert(key, state);
                    cx.notify();
                });
            })
            .detach();
        }
        &self.blames[&key]
    }

    /// Opens commit `sha` on GitHub: the PR it closed (or came in through), else the commit.
    pub fn open_blamed(&mut self, sha: String, cx: &mut Context<Self>) {
        let task = self.backend.open_commit(self.view_id.clone(), sha);
        cx.background_spawn(async move {
            if let Err(err) = task.await {
                eprintln!("opening the blamed commit: {err}");
            }
        })
        .detach();
    }

    /// The blame cell of a row showing line `line` of a file's head (`new_side`) or base version.
    /// The first line of each run of one commit names it; `previous` is the line on that side in
    /// the row above, if that row shows one.
    pub fn blame_cell(&mut self, file: usize, new_side: bool, line: Option<u32>, previous: Option<u32>, row_index: u32, cx: &mut Context<Self>) -> AnyElement {
        let id = ElementId::from(("blame", row_index as usize * 2 + new_side as usize));
        let state = line.map(|_| self.blame_of(file, new_side, cx).shown());
        render_blame_cell(id, state.as_ref(), line, previous, cx.entity().downgrade(), cx)
    }
}

impl BlameState {
    /// The blame, or `Err` while loading (`None`) or after failing (why).
    pub fn shown(&self) -> Result<Arc<Blame>, Option<SharedString>> {
        match self {
            BlameState::Ready(blame) => Ok(blame.clone()),
            BlameState::Loading => Err(None),
            BlameState::Failed(err) => Err(Some(err.clone())),
        }
    }
}

/// A blame cell (see `DiffViewer::blame_cell`): empty without a `line` (or `state`); a click opens
/// the blamed commit through `viewer`.
pub fn render_blame_cell(
    id: ElementId,
    state: Option<&Result<Arc<Blame>, Option<SharedString>>>,
    line: Option<u32>,
    previous: Option<u32>,
    viewer: WeakEntity<DiffViewer>,
    cx: &App,
) -> AnyElement {
    let p = palette(cx).clone();
    let width = u(BLAME_WIDTH);
    let cell = || div().id(id.clone()).w(width).flex_none().h_full().flex().items_center().overflow_hidden().bg(blend(p.bg, p.fg, 0.03)).border_r_1().border_color(p.border);
    let (Some(line), Some(state)) = (line, state) else { return cell().test_support().into_any_element() };
    let first_shown = previous.is_none();
    let blame = match state {
        Ok(blame) => blame.clone(),
        Err(failure) => {
            let label = match failure {
                None => "blaming…",
                Some(_) => "no blame",
            };
            return cell()
                .px(u(8.))
                .text_size(u(11.))
                .text_color(p.fg_muted)
                .font_family(crate::ui::sans_family(cx))
                .when(first_shown, |d| d.child(label))
                .when_some(failure.clone(), |d, err| d.tooltip(tooltip(format!("Blame unavailable: {err}"))))
                .test_support().into_any_element();
        }
    };
    let Some((chunk, commit)) = blame.at(line) else { return cell().test_support().into_any_element() };
    let starts = previous.is_none_or(|prev| blame.at(prev).is_none_or(|(c, _)| c.start != chunk.start));
    let sha = commit.sha.clone();
    let short: String = sha.chars().take(8).collect();
    let date = chrono::DateTime::from_timestamp(commit.time, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let title = format!(
        "{short} · {} · {}\n{}\n\nClick to open it on GitHub (the PR it was merged through, if any)",
        commit.author,
        crate::logic::time::exact_local(commit.time),
        commit.summary
    );
    let age = age_color(&blame, commit.time, &p);
    let muted = p.fg_muted;
    cell()
        .cursor_pointer()
        .hover(|d| d.bg(blend(p.bg, p.accent, 0.12)))
        .when(starts && previous.is_some(), |d| d.border_t_1())
        .tooltip(tooltip(title))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_: &ClickEvent, _, cx| {
            cx.stop_propagation();
            let _ = viewer.update(cx, |this, cx| this.open_blamed(sha.clone(), cx));
        })
        .child(div().w(u(3.)).flex_none().h_full().bg(age))
        .when(starts, |d| {
            d.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .gap(u(6.))
                    .px(u(6.))
                    .text_size(u(11.))
                    .font_family(crate::ui::sans_family(cx))
                    .whitespace_nowrap()
                    .child(div().flex_none().max_w(u(80.)).overflow_hidden().text_ellipsis().text_color(muted).child(commit.author.clone()))
                    .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().child(commit.summary.clone()))
                    .child(div().flex_none().text_color(muted).child(date)),
            )
        })
        .test_support().into_any_element()
}

/// The age stripe: the file's newest commit in the accent colour, fading to nothing for its oldest.
fn age_color(blame: &Blame, time: i64, p: &crate::theme::Palette) -> Hsla {
    let (oldest, newest) = blame.commits.iter().fold((i64::MAX, i64::MIN), |(lo, hi), c| (lo.min(c.time), hi.max(c.time)));
    let span = (newest - oldest).max(1) as f32;
    let fresh = (time - oldest) as f32 / span;
    p.accent.opacity(0.1 + 0.8 * fresh)
}

fn tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> gpui_kit::AnyView + 'static {
    let text: SharedString = text.into();
    move |window, cx| gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
}
