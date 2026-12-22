//! One step from the diff: review each PR of the stack with its drafts, verdict and summary, mark
//! a draft PR ready for review and merge it if wanted (was `SubmitSheet.tsx`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::component::input::{IndentInline, Input, InputEvent, InputState, OutdentInline, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    anchored, deferred, div, px, AnyElement, App, ClipboardEntry, ClipboardItem, Context, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, KeyBinding, Render, SharedString, Subscription, TestSupportExt, Window,
};
use wispy_core::drafts::{Draft, DraftKind, DraftStatus};
use wispy_core::github::Verdict;
use wispy_core::merge::{MergeInfo, MergeMethod, MergeOutcome, MergeRequest};
use wispy_core::review::{Outcome, Plan, Planned};

use crate::backend::{Backend, OpenedStack, PrPlan, SubmitPlan};
use crate::diff::assistant::AssistantPanelEvent;
use crate::logic::comments::line_label;
use crate::logic::stack_tree::guides;
use crate::session::Session;
use crate::ui::{button, floating, key_label, link_button, palette, status_badge, u, BadgeKind};

gpui_kit::actions!(sheet, [CloseSheet, SubmitAll, ToggleMerge, ToggleReady, VerdictComment, VerdictApprove, VerdictChanges, NextField, PrevField]);

pub fn bind_keys(cx: &mut App) {
    let ctx = Some("SubmitSheet");
    cx.bind_keys([
        KeyBinding::new("escape", CloseSheet, ctx),
        KeyBinding::new("secondary-enter", SubmitAll, ctx),
        KeyBinding::new("secondary-shift-m", ToggleMerge, ctx),
        KeyBinding::new("secondary-shift-r", ToggleReady, ctx),
        KeyBinding::new("secondary-1", VerdictComment, ctx),
        KeyBinding::new("secondary-2", VerdictApprove, ctx),
        KeyBinding::new("secondary-3", VerdictChanges, ctx),
        KeyBinding::new("tab", NextField, ctx),
        KeyBinding::new("shift-tab", PrevField, ctx),
    ]);
}

pub enum SheetEvent {
    Close,
    /// Something went out. `done`: everything did and nothing is left to send.
    Submitted { fresh: OpenedStack, done: bool, message: String },
}

#[derive(Clone)]
enum Result_ {
    Sending,
    Done(Outcome),
    Error(String),
}

#[derive(Clone)]
enum ReadyResult {
    Sending,
    Done,
    Error(String),
}

#[derive(Clone)]
enum MergeResult {
    Sending,
    Done(MergeOutcome),
    Error(String),
}

/// Merging a PR along with its review: what GitHub says about it, and the commit message.
struct Merge {
    info: Option<MergeInfo>,
    error: Option<String>,
    method: MergeMethod,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
}

fn method_label(m: MergeMethod) -> &'static str {
    match m {
        MergeMethod::Squash => "Squash and merge",
        MergeMethod::Merge => "Merge commit",
        MergeMethod::Rebase => "Rebase and merge",
    }
}

/// Why a PR can't be merged at all (a review can't change it), if so. A draft merges once it's
/// marked ready for review (`ready`: that goes out first).
fn merge_blocked(info: &MergeInfo, ready: bool) -> Option<&'static str> {
    if !info.open {
        Some("This PR isn't open.")
    } else if info.draft && !ready {
        Some("Draft PRs can't be merged: mark it ready for review first.")
    } else if info.methods.is_empty() {
        Some("The repository allows no merge method.")
    } else {
        None
    }
}

/// What submitting will do: merge now when green, otherwise enable auto-merge, and why.
fn merge_status(info: &MergeInfo) -> String {
    if info.draft {
        // Its real state shows only once it's ready.
        return if info.auto_merge_allowed { "Marked ready first, then merges now if green, else enables auto-merge".into() } else { "Marked ready first, then merges if green".into() };
    }
    if info.merge_state == "CLEAN" || info.merge_state == "HAS_HOOKS" {
        return "Checks green — merges now".into();
    }
    let why = match (info.merge_state.as_str(), info.checks.as_str()) {
        ("DIRTY", _) => "has conflicts".to_string(),
        ("BEHIND", _) => "branch is behind its base".to_string(),
        (_, "PENDING" | "EXPECTED") => "checks running".to_string(),
        (_, "FAILURE" | "ERROR") | ("UNSTABLE", _) => "checks failing".to_string(),
        ("BLOCKED", _) => "waiting for required reviews or checks".to_string(),
        ("", _) => "state unknown".to_string(),
        (other, _) => other.to_lowercase(),
    };
    if info.auto_merge_enabled {
        format!("Auto-merge already enabled ({why}); submitting enables it again with this message")
    } else if !info.auto_merge_allowed {
        format!("Can't merge yet ({why}), and the repository doesn't allow auto-merge")
    } else {
        format!("Enables auto-merge — {why}")
    }
}

fn plan_label(plan: &Plan, draft: &Draft) -> String {
    let name = |p: &str| p.rsplit('/').next().unwrap_or_default().to_string();
    match plan {
        Plan::Line { path, line, start_line, .. } => format!("{} {}", name(path), line_label(*start_line, Some(*line))),
        Plan::File { path, quoted: true } => format!("{} · file comment (outside the diff)", name(path)),
        Plan::File { path, .. } => format!("{} · file", name(path)),
        Plan::Outdated => format!("⚠ outdated · {} {}", name(draft.path.as_deref().unwrap_or_default()), line_label(draft.start_line, draft.line)),
        Plan::Reply => "reply".into(),
        Plan::Resolve => "resolve".into(),
        Plan::Summary => "summary".into(),
    }
}

pub struct SubmitSheet {
    session: Entity<Session>,
    backend: Arc<Backend>,
    stack_id: String,
    shown: (usize, usize),
    plan: Option<SubmitPlan>,
    error: Option<String>,
    // Per PR, by number: the PRs listed (a whole tree of them) can change between loads.
    verdicts: HashMap<u64, Verdict>,
    summaries: HashMap<u64, Entity<TextareaState>>,
    results: HashMap<u64, Result_>,
    merges: HashMap<u64, Merge>,
    merge_results: HashMap<u64, MergeResult>,
    /// Draft PRs to mark ready for review on submit.
    ready: HashSet<u64>,
    ready_results: HashMap<u64, ReadyResult>,
    submitting: bool,
    /// The PR whose field has the focus (keys act on it).
    focused: Option<u64>,
    menus: crate::menu::MenuSlot,
    body_scroll: gpui_kit::ScrollHandle,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SheetEvent> for SubmitSheet {}

impl SubmitSheet {
    /// The current verdict for PR `number`, including the default before it is edited.
    pub fn verdict(&self, number: u64) -> Verdict {
        self.verdicts.get(&number).copied().unwrap_or(Verdict::Comment)
    }

    /// The PRs listed, top of the sheet first (a tree's PRs depth-first).
    pub fn listed(&self) -> Vec<u64> {
        self.plan.as_ref().map_or_else(Vec::new, |p| p.prs.iter().map(|pr| pr.pr.number).collect())
    }

    /// The PR whose field has the focus.
    pub fn focused(&self) -> Option<u64> {
        self.focused
    }

    /// Whether a dropdown is currently taking keyboard input.
    pub fn menu_is_open(&self) -> bool {
        self.menus.is_open()
    }

    pub fn new(session: Entity<Session>, stack_id: String, shown: (usize, usize), window: &mut Window, cx: &mut Context<Self>) -> Self {
        let backend = session.read(cx).backend.clone();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut sheet = SubmitSheet {
            session,
            backend,
            stack_id,
            shown,
            plan: None,
            error: None,
            verdicts: HashMap::new(),
            summaries: HashMap::new(),
            results: HashMap::new(),
            merges: HashMap::new(),
            merge_results: HashMap::new(),
            ready: HashSet::new(),
            ready_results: HashMap::new(),
            submitting: false,
            focused: None,
            menus: Default::default(),
            body_scroll: gpui_kit::ScrollHandle::new(),
            focus,
            _subscriptions: Vec::new(),
        };
        sheet.load(true, window, cx);
        sheet
    }

    fn load(&mut self, focus_first: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let task = self.backend.prepare_submit(self.stack_id.clone());
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = cx.update_window(handle, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(plan) => {
                            this.ensure_fields(&plan, window, cx);
                            this.plan = Some(plan);
                            if focus_first {
                                this.focus_first(window, cx);
                            }
                        }
                        Err(err) => this.error = Some(err),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn ensure_fields(&mut self, plan: &SubmitPlan, window: &mut Window, cx: &mut Context<Self>) {
        for number in plan.prs.iter().map(|pr| pr.pr.number) {
            if self.summaries.contains_key(&number) {
                continue;
            }
            let summary = cx.new(|cx| TextareaState::new(window, cx).submit_on_enter(true).auto_grow(2, 8).placeholder("Summary (optional)"));
            let sub = cx.subscribe_in(&summary, window, move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, secondary: false } => this.submit(vec![number], window, cx),
                InputEvent::Focus => this.focus_pr(number),
                InputEvent::Change => cx.notify(),
                _ => {}
            });
            self._subscriptions.push(sub);
            self.summaries.insert(number, summary);
        }
    }

    /// The listed PRs shown in the diff (the open stack's `shown` range), in order.
    fn on_screen(&self) -> Vec<u64> {
        let Some(plan) = &self.plan else { return Vec::new() };
        let (lo, hi) = self.shown;
        plan.prs.iter().filter(|pr| pr.stack_id == plan.stack.stack_id && (lo..=hi).contains(&pr.pr_index)).map(|pr| pr.pr.number).collect()
    }

    /// Keyboard first: start in the summary of the first on-screen PR with drafts (else the lowest).
    fn focus_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on_screen = self.on_screen();
        let with_drafts = on_screen.iter().copied().find(|n| !self.planned_for(*n).is_empty());
        let Some(number) = with_drafts.or(on_screen.first().copied()).or(self.listed().first().copied()) else { return };
        if let Some(summary) = self.summaries.get(&number) {
            summary.update(cx, |s, cx| s.focus(window, cx));
            self.focus_pr(number);
        }
    }

    fn entry(&self, number: u64) -> Option<&PrPlan> {
        self.plan.as_ref().and_then(|p| p.prs.iter().find(|pr| pr.pr.number == number))
    }

    fn planned_for(&self, number: u64) -> &[Planned] {
        self.entry(number).map_or(&[], |pr| pr.planned.as_slice())
    }

    /// GitHub lets the author of a PR only comment on it.
    fn own(&self, number: u64) -> bool {
        self.plan.as_ref().is_some_and(|p| self.entry(number).is_some_and(|pr| pr.pr.author == p.viewer))
    }

    fn blocked(&self, number: u64) -> bool {
        self.planned_for(number).iter().any(|p| matches!(p.plan, Plan::Outdated))
    }

    /// What PR `number`'s summary field says.
    pub fn summary_text(&self, number: u64, cx: &App) -> String {
        self.summaries.get(&number).map(|s| s.read(cx).value().trim().to_string()).unwrap_or_default()
    }

    /// The planner's summary of this PR, or else its open findings: only those linked to comments
    /// going out on it belong there. With the label of the link that fills it in.
    fn walkthrough_summary(&self, number: u64, cx: &App) -> Option<(&'static str, String)> {
        let panel = self.session.read(cx).walkthrough.current()?;
        let panel = panel.read(cx);
        let planner = panel.planner()?;
        if !planner.prs.contains(&number) || self.submitting || !self.summary_text(number, cx).is_empty() { return None; }
        if let Some(text) = planner.summaries.get(&number) { return Some(("Use walkthrough summary", text.clone())); }
        let ids: HashSet<_> = self.planned_for(number).iter().filter(|d| !matches!(d.plan, Plan::Outdated)).map(|d| &d.draft.id).collect();
        if ids.is_empty() { return None; }
        let lines: Vec<_> = panel.latest_findings().into_iter().filter(|(_, f)| f.status == "open" && f.draft.as_ref().is_some_and(|id| ids.contains(id)))
            .map(|(_, f)| format!("- {}", f.title)).collect();
        (!lines.is_empty()).then(|| ("Use walkthrough findings as summary", lines.join("\n")))
    }

    fn has_review_work(&self, number: u64, cx: &App) -> bool {
        !self.planned_for(number).is_empty() || self.verdict(number) != Verdict::Comment || !self.summary_text(number, cx).is_empty()
    }

    /// PR `number` is a draft.
    pub fn is_draft(&self, number: u64) -> bool {
        self.entry(number).is_some_and(|pr| pr.pr.draft)
    }

    /// Marking draft PR `number` ready for review was asked for.
    pub fn wants_ready(&self, number: u64) -> bool {
        self.ready.contains(&number) && self.is_draft(number)
    }

    /// Merging was asked for and can go ahead (a commit title is needed unless rebasing).
    fn wants_merge(&self, number: u64, cx: &App) -> bool {
        let ready = self.wants_ready(number);
        self.merges.get(&number).is_some_and(|m| {
            m.info.as_ref().is_some_and(|info| merge_blocked(info, ready).is_none()) && (m.method == MergeMethod::Rebase || !m.title.read(cx).value().trim().is_empty())
        })
    }

    fn has_work(&self, number: u64, cx: &App) -> bool {
        self.has_review_work(number, cx) || self.wants_ready(number) || self.wants_merge(number, cx)
    }

    /// The submit button's label: "Submit" when one PR (or none) would go out, "Submit N" for some
    /// of the listed PRs, "Submit all" only when every listed PR has something to send.
    pub fn submit_label(&self, cx: &App) -> String {
        let listed = self.listed();
        let sending = listed.iter().filter(|&&n| self.has_work(n, cx) && !self.blocked(n)).count();
        match sending {
            0 | 1 => "Submit".into(),
            n if n == listed.len() => "Submit all".into(),
            n => format!("Submit {n}"),
        }
    }

    /// Turns marking draft PR `number` ready for review on or off (nothing for a PR that isn't one).
    fn toggle_ready(&mut self, number: u64, cx: &mut Context<Self>) {
        if !self.is_draft(number) {
            return;
        }
        if !self.ready.remove(&number) {
            self.ready.insert(number);
        }
        cx.notify();
    }

    /// A field of PR `number` got the focus: keys act on that PR, and its section scrolls into view.
    fn focus_pr(&mut self, number: u64) {
        self.focused = Some(number);
        if let Some(position) = self.listed().iter().position(|n| *n == number) {
            self.body_scroll.scroll_to_item(position);
        }
    }

    /// Turns merging a PR on (asking GitHub how it would merge) or off.
    fn toggle_merge(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((stack_id, index)) = self.entry(number).map(|pr| (pr.stack_id.clone(), pr.pr_index)) else { return };
        if self.merges.remove(&number).is_some() {
            cx.notify();
            return;
        }
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Commit title"));
        let body = cx.new(|cx| TextareaState::new(window, cx).submit_on_enter(true).auto_grow(2, 6).placeholder("Commit message (optional)"));
        self._subscriptions.push(cx.subscribe_in(&title, window, move |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { shift: false, secondary: false } => this.submit(vec![number], window, cx),
            InputEvent::Focus => this.focus_pr(number),
            _ => cx.notify(),
        }));
        self._subscriptions.push(cx.subscribe_in(&body, window, move |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { shift: false, secondary: false } => this.submit(vec![number], window, cx),
            InputEvent::Focus => this.focus_pr(number),
            _ => cx.notify(),
        }));
        self.merges.insert(number, Merge { info: None, error: None, method: MergeMethod::Squash, title, body });
        // A draft merges only once it's ready for review: that goes with it.
        if self.is_draft(number) {
            self.ready.insert(number);
        }
        let task = self.backend.merge_info(stack_id, index);
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = cx.update_window(handle, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let Some(merge) = this.merges.get_mut(&number) else { return };
                    match result {
                        Ok(info) => {
                            merge.method = info.methods.first().copied().unwrap_or(MergeMethod::Squash);
                            let (t, b) = (info.title.clone(), info.body.clone());
                            merge.title.update(cx, |s, cx| s.set_value(t, window, cx));
                            merge.body.update(cx, |s, cx| s.set_value(b, window, cx));
                            merge.info = Some(info);
                        }
                        Err(err) => merge.error = Some(err),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    /// Submits the review of each PR in `numbers` that has something to send.
    fn submit(&mut self, numbers: Vec<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = &self.plan else { return };
        if self.submitting {
            return;
        }
        self.submitting = true;
        let fresh = plan.stack.clone();
        // Work this submit leaves behind: other PRs' drafts, verdicts or summaries, or PRs held back.
        let mut done = !self.listed().into_iter().any(|n| self.has_work(n, cx) && (!numbers.contains(&n) || self.blocked(n)));
        struct Job {
            stack_id: String,
            index: usize,
            number: u64,
            review: Option<(Verdict, Option<String>)>,
            ready: bool,
            merge: Option<MergeRequest>,
        }
        let jobs: Vec<Job> = plan
            .prs
            .iter()
            .filter(|pr| numbers.contains(&pr.pr.number))
            .map(|pr| (pr.pr.number, pr.stack_id.clone(), pr.pr_index))
            .filter(|&(n, _, _)| self.has_work(n, cx) && !self.blocked(n))
            .map(|(n, stack_id, index)| Job {
                stack_id,
                index,
                number: n,
                review: self.has_review_work(n, cx).then(|| {
                    let summary = self.summary_text(n, cx);
                    (self.verdict(n), (!summary.is_empty()).then_some(summary))
                }),
                ready: self.wants_ready(n),
                merge: self.wants_merge(n, cx).then(|| {
                    let m = &self.merges[&n];
                    MergeRequest { method: m.method, title: m.title.read(cx).value().to_string(), body: m.body.read(cx).value().to_string() }
                }),
            })
            .collect();
        let backend = self.backend.clone();
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let mut said: Vec<String> = Vec::new();
            for job in jobs {
                if let Some((verdict, summary)) = job.review {
                    let _ = this.update(cx, |this, cx| {
                        this.results.insert(job.number, Result_::Sending);
                        cx.notify();
                    });
                    match backend.submit_review(job.stack_id.clone(), job.index, verdict, summary).await {
                        Ok(outcome) => {
                            let incomplete = !outcome.failed.is_empty() || outcome.unknown > 0;
                            let _ = cx.update_window(handle, |_, window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.results.insert(job.number, Result_::Done(outcome));
                                    // Sent: the verdict and summary don't go out again with a later submit.
                                    this.verdicts.remove(&job.number);
                                    if let Some(s) = this.summaries.get(&job.number) {
                                        s.update(cx, |s, cx| s.set_value(String::new(), window, cx));
                                    }
                                    cx.notify();
                                });
                            });
                            if !said.iter().any(|s| s == "Review submitted") {
                                said.insert(0, "Review submitted".into());
                            }
                            if incomplete {
                                // Not merged on top of a review that didn't fully go out.
                                done = false;
                                continue;
                            }
                        }
                        Err(err) => {
                            let _ = this.update(cx, |this, cx| {
                                this.results.insert(job.number, Result_::Error(err));
                                cx.notify();
                            });
                            done = false;
                            continue;
                        }
                    }
                }
                if job.ready {
                    let _ = this.update(cx, |this, cx| {
                        this.ready_results.insert(job.number, ReadyResult::Sending);
                        cx.notify();
                    });
                    match backend.mark_ready(job.stack_id.clone(), job.index).await {
                        Ok(()) => {
                            let _ = this.update(cx, |this, cx| {
                                this.ready_results.insert(job.number, ReadyResult::Done);
                                this.ready.remove(&job.number);
                                // No longer a draft here either, should anything be left to send.
                                if let Some(pr) = this.plan.as_mut().and_then(|p| p.prs.iter_mut().find(|pr| pr.pr.number == job.number)) {
                                    pr.pr.draft = false;
                                }
                                if let Some(info) = this.merges.get_mut(&job.number).and_then(|m| m.info.as_mut()) {
                                    info.draft = false;
                                }
                                this.session.update(cx, |s, cx| s.marked_ready(job.number, cx));
                                cx.notify();
                            });
                            said.push(format!("#{} ready for review", job.number));
                        }
                        Err(err) => {
                            let _ = this.update(cx, |this, cx| {
                                this.ready_results.insert(job.number, ReadyResult::Error(err));
                                cx.notify();
                            });
                            // Not merged while it's still a draft.
                            done = false;
                            continue;
                        }
                    }
                }
                let Some(request) = job.merge else { continue };
                let _ = this.update(cx, |this, cx| {
                    this.merge_results.insert(job.number, MergeResult::Sending);
                    cx.notify();
                });
                match backend.merge_pr(job.stack_id.clone(), job.index, request).await {
                    Ok(outcome) => {
                        let _ = this.update(cx, |this, cx| {
                            this.merge_results.insert(job.number, MergeResult::Done(outcome));
                            this.merges.remove(&job.number);
                            if outcome == MergeOutcome::AutoMergeEnabled {
                                this.session.update(cx, |s, cx| s.auto_merge_enabled(job.number, cx));
                            }
                            cx.notify();
                        });
                        said.push(match outcome {
                            MergeOutcome::Merged => format!("#{} merged", job.number),
                            MergeOutcome::AutoMergeEnabled => format!("Auto-merge enabled for #{}", job.number),
                        });
                    }
                    Err(err) => {
                        let _ = this.update(cx, |this, cx| {
                            this.merge_results.insert(job.number, MergeResult::Error(err));
                            cx.notify();
                        });
                        done = false;
                    }
                }
            }
            let message = if said.is_empty() { "Review submitted".to_string() } else { said.join(" · ") };
            let _ = cx.update_window(handle, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.submitting = false;
                    cx.emit(SheetEvent::Submitted { fresh: fresh.clone(), done, message });
                    if !done {
                        // What's left to send for the other PRs (posted drafts drop out).
                        this.load(false, window, cx);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn submit_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let all = self.listed();
        self.submit(all, window, cx);
    }

    fn set_verdict(&mut self, verdict: Verdict, cx: &mut Context<Self>) {
        let Some(plan) = &self.plan else { return };
        if self.submitting {
            return;
        }
        let first = || plan.prs.iter().find(|pr| !pr.planned.is_empty()).or(plan.prs.first()).map(|pr| pr.pr.number);
        let Some(number) = self.focused.or_else(first) else { return };
        if verdict == Verdict::Comment || !self.own(number) {
            self.verdicts.insert(number, verdict);
            cx.notify();
        }
    }

    pub fn close_from_backdrop(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.submitting {
            cx.emit(SheetEvent::Close);
        }
    }

    /// The fields Tab moves through: every PR's summary and merge fields, in order, with their PR.
    fn fields(&self, cx: &App) -> Vec<(u64, FocusHandle)> {
        let mut out = Vec::new();
        for n in self.listed() {
            if let Some(s) = self.summaries.get(&n) {
                out.push((n, s.focus_handle(cx)));
            }
            if let Some(m) = self.merges.get(&n) {
                if m.info.as_ref().is_some_and(|info| merge_blocked(info, self.wants_ready(n)).is_none()) && m.method != MergeMethod::Rebase {
                    out.push((n, m.title.focus_handle(cx)));
                    out.push((n, m.body.focus_handle(cx)));
                }
            }
        }
        out
    }

    fn move_field(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let fields = self.fields(cx);
        if fields.is_empty() {
            return;
        }
        let at = fields.iter().position(|(_, f)| f.contains_focused(window, cx)).unwrap_or(fields.len() - 1);
        let next = if back { (at + fields.len() - 1) % fields.len() } else { (at + 1) % fields.len() };
        let (number, field) = &fields[next];
        window.focus(field, cx);
        // Not left to the field's focus event: one scrolled out of view doesn't get it.
        self.focus_pr(*number);
        cx.notify();
    }

    fn resolve_outdated(&mut self, id: String, as_file: bool, window: &mut Window, cx: &mut Context<Self>) {
        let task = if as_file { self.backend.update_draft(id, None, Some(true)) } else {
            let delete = self.backend.delete_draft(id);
            let handle = window.window_handle();
            cx.spawn(async move |this, cx| {
                let _ = delete.await;
                let _ = cx.update_window(handle, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.load(false, window, cx));
                });
            })
            .detach();
            return;
        };
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let _ = task.await;
            let _ = cx.update_window(handle, |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.load(false, window, cx));
            });
        })
        .detach();
    }

    /// Images pasted into a summary go in as Markdown (uploaded when submitting).
    fn paste_into_summary(&mut self, number: u64, item: &ClipboardItem, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let images: Vec<_> = item
            .entries()
            .iter()
            .filter_map(|e| match e {
                ClipboardEntry::Image(i) => Some((crate::diff::inserts::image_type(i.format), i.bytes.clone())),
                _ => None,
            })
            .collect();
        if images.is_empty() {
            return false;
        }
        let tasks: Vec<_> = images.into_iter().map(|(t, b)| self.backend.save_image_data(t, b)).collect();
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let mut md = Vec::new();
            for t in tasks {
                match t.await {
                    Ok(m) => md.push(m),
                    Err(e) => {
                        let _ = this.update(cx, |this, cx| {
                            this.results.insert(number, Result_::Error(format!("Couldn't paste the image: {e}")));
                            cx.notify();
                        });
                    }
                }
            }
            let _ = cx.update_window(handle, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if let Some(s) = this.summaries.get(&number) {
                        let text = md.join("\n");
                        s.update(cx, |s, cx| s.insert(text, window, cx));
                    }
                });
            });
        })
        .detach();
        true
    }

    /// PR `index` of the sheet's list, after its tree guide (`├─ `…; empty unless the stack branches).
    fn render_pr(&mut self, index: usize, guide: String, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx).clone();
        let plan = self.plan.as_ref().unwrap();
        let pr = plan.prs[index].pr.clone();
        let number = pr.number;
        let planned = self.planned_for(number).to_vec();
        let own = self.own(number);
        let verdict = self.verdict(number);
        let verdict_label = match verdict {
            Verdict::Comment => "Comment",
            Verdict::Approve => "Approve",
            Verdict::RequestChanges => "Request changes",
        };
        let can_submit = !self.submitting && self.has_work(number, cx) && !self.blocked(number);
        let verdict_menu = self.menus.get(&format!("verdict-{number}")).filter(|_| !own && !self.submitting);
        let merge_on = self.merges.contains_key(&number);
        let draft = self.is_draft(number);
        let ready_on = self.wants_ready(number);
        let summary = self.summaries.get(&number).cloned();
        let weak = cx.entity().downgrade();
        let verdict_tip = if own {
            "Your own PR: GitHub only lets you comment".to_string()
        } else {
            format!("{} Comment · {} Approve · {} Request changes", key_label("1"), key_label("2"), key_label("3"))
        };
        div()
            .flex()
            .flex_col()
            .gap(u(8.))
            .p(u(12.))
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(u(8.))
                    .text_size(u(13.))
                    .when(!guide.is_empty(), |d| d.child(div().flex_none().font_family(crate::ui::mono_family(cx)).text_color(p.fg_muted).whitespace_nowrap().child(guide)))
                    .child(div().text_color(p.fg_muted).child(format!("#{}", pr.number)))
                    .child(div().flex_1().min_w(px(0.)).font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().overflow_hidden().text_ellipsis().child(pr.title.clone()))
                    .when(draft, |d| d.child(status_badge("draft", BadgeKind::Plain, cx).flex_none()))
                    .child(div().text_size(u(12.)).text_color(p.fg_muted).child(format!("{} item{}", planned.len(), if planned.len() == 1 { "" } else { "s" })))
                    .child(
                        div()
                            .id(("verdict", index))
                            .relative()
                            .px(u(8.))
                            .py(u(3.))
                            .rounded(u(4.))
                            .border_1()
                            .border_color(p.border)
                            .text_size(u(12.))
                            .when(own || self.submitting, |d| d.opacity(0.6))
                            .when(!own && !self.submitting, |d| d.cursor_pointer())
                            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(verdict_tip.clone()).build(window, cx))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if own || this.submitting {
                                    return;
                                }
                                let verdicts = [Verdict::Comment, Verdict::Approve, Verdict::RequestChanges];
                                let selected = verdicts.iter().position(|v| *v == verdict);
                                this.menus.toggle(
                                    format!("verdict-{number}"),
                                    vec!["Comment".into(), "Approve".into(), "Request changes".into()],
                                    selected,
                                    |this: &mut Self| &mut this.menus,
                                    move |this, i, _, _| {
                                        this.verdicts.insert(number, verdicts[i]);
                                    },
                                    window,
                                    cx,
                                );
                                cx.notify();
                            }))
                            .child(format!("{verdict_label} ▾"))
                            .when_some(verdict_menu, |d, menu| d.child(deferred(anchored().child(div().mt(u(22.)).child(menu))))),
                    )
                    .when(draft, |d| {
                        d.child(
                            div()
                                .id(("ready-toggle", index))
                                .flex()
                                .items_center()
                                .gap(u(4.))
                                .text_size(u(12.))
                                .map(|d| if self.submitting { d.opacity(0.6) } else { d.cursor_pointer() })
                                .tooltip({
                                    let tip = format!("Mark #{} ready for review after submitting ({})", pr.number, key_label("⇧R"));
                                    move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.submitting {
                                        this.toggle_ready(number, cx)
                                    }
                                }))
                                .child(div().size(u(12.)).rounded(u(3.)).border_1().border_color(p.fg_muted).when(ready_on, |d| d.bg(p.accent)))
                                .child("Ready for review"),
                        )
                    })
                    .child(
                        div()
                            .id(("merge-toggle", index))
                            .flex()
                            .items_center()
                            .gap(u(4.))
                            .text_size(u(12.))
                            .map(|d| if self.submitting { d.opacity(0.6) } else { d.cursor_pointer() })
                            .tooltip({
                                let tip = format!("Merge #{} after submitting ({})", pr.number, key_label("⇧M"));
                                move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if !this.submitting {
                                    this.toggle_merge(number, window, cx)
                                }
                            }))
                            .child(div().size(u(12.)).rounded(u(3.)).border_1().border_color(p.fg_muted).when(merge_on, |d| d.bg(p.accent)))
                            .child("Merge"),
                    )
                    .child(
                        button(format!("Submit #{}", pr.number), false, cx)
                            .id(("submit-pr", index))
                            .when(!can_submit, |d| d.opacity(0.5).cursor_default())
                            .tooltip({
                                let tip = format!("Submit only #{} (↵ in its summary)", pr.number);
                                move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if can_submit {
                                    this.submit(vec![number], window, cx)
                                }
                            })),
                    ),
            )
            .when_some(self.walkthrough_summary(number, cx), |d, (label, text)| d.child(
                link_button(label, cx).id(("walkthrough-summary", index))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !this.submitting && this.summary_text(number, cx).is_empty() {
                            this.summaries[&number].update(cx, |s, cx| { s.set_value(text.clone(), window, cx); s.focus(window, cx); });
                        }
                    })).test_support()))
            .children(summary.map(|s| {
                Textarea::new(&s).disabled(self.submitting).on_paste(move |item, window, cx| weak.update(cx, |this, cx| this.paste_into_summary(number, item, window, cx)).unwrap_or(false))
            }))
            .children(self.render_merge(index, number, cx))
            .child(div().flex().flex_col().gap(u(4.)).children(planned.iter().map(|planned| {
                let draft = planned.draft.clone();
                let outdated = matches!(planned.plan, Plan::Outdated);
                let body = if draft.kind == DraftKind::Resolve { "resolve thread".to_string() } else { draft.body.clone() };
                let (file_id, discard_id) = (draft.id.clone(), draft.id.clone());
                div()
                    .flex()
                    .items_start()
                    .gap(u(8.))
                    .text_size(u(12.))
                    .child(div().flex_none().w(u(180.)).text_color(if outdated { p.pr(1) } else { p.fg_muted }).child(plan_label(&planned.plan, &draft)))
                    .child(div().flex_1().min_w(px(0.)).max_h(u(60.)).overflow_hidden().child(body))
                    .when(outdated, |d| {
                        d.child(button("Post as file comment", false, cx).id(SharedString::from(format!("as-file-{file_id}"))).on_click(cx.listener(
                            move |this, _, window, cx| this.resolve_outdated(file_id.clone(), true, window, cx),
                        )))
                        .child(button("Discard", false, cx).id(SharedString::from(format!("discard-{discard_id}"))).on_click(cx.listener(
                            move |this, _, window, cx| this.resolve_outdated(discard_id.clone(), false, window, cx),
                        )))
                    })
                    .when(draft.status == DraftStatus::Failed, |d| d.child(div().text_color(p.del_fg).child(draft.error.clone().unwrap_or_default())))
            })))
            .when(self.blocked(number), |d| d.child(note("Decide on the outdated comments before this PR can be submitted.", &p)))
            .children(self.results.get(&number).map(|r| match r {
                Result_::Sending => note("Sending…", &p),
                Result_::Error(m) => div().text_size(u(12.)).text_color(p.del_fg).child(m.clone()).into_any_element(),
                Result_::Done(outcome) => {
                    if !outcome.failed.is_empty() {
                        let reasons: Vec<String> = outcome.failed.iter().map(|f| f.1.clone()).collect();
                        div().text_size(u(12.)).text_color(p.del_fg).child(format!("{} rejected: {}", outcome.failed.len(), reasons.join("; "))).into_any_element()
                    } else if outcome.unknown > 0 {
                        div().text_size(u(12.)).text_color(p.add_fg).child(format!("Sent; {} not confirmed yet — checked before the next submit", outcome.unknown)).into_any_element()
                    } else {
                        div().text_size(u(12.)).text_color(p.add_fg).child("Posted ✓").into_any_element()
                    }
                }
            }))
            .children(self.ready_results.get(&number).map(|r| match r {
                ReadyResult::Sending => note("Marking ready for review…", &p),
                ReadyResult::Error(m) => div().text_size(u(12.)).text_color(p.del_fg).child(format!("Still a draft: {m}")).into_any_element(),
                ReadyResult::Done => div().text_size(u(12.)).text_color(p.add_fg).child("Ready for review ✓").into_any_element(),
            }))
            .children(self.merge_results.get(&number).map(|r| match r {
                MergeResult::Sending => note("Merging…", &p),
                MergeResult::Error(m) => div().text_size(u(12.)).text_color(p.del_fg).child(format!("Not merged: {m}")).into_any_element(),
                MergeResult::Done(MergeOutcome::Merged) => div().text_size(u(12.)).text_color(p.add_fg).child("Merged ✓").into_any_element(),
                MergeResult::Done(MergeOutcome::AutoMergeEnabled) => {
                    div().text_size(u(12.)).text_color(p.add_fg).child("Auto-merge enabled ✓ — merges once it's green").into_any_element()
                }
            }))
            .into_any_element()
    }

    /// Where and how PR `number` (`index` of the list) merges, with its commit message to edit.
    fn render_merge(&mut self, index: usize, number: u64, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = palette(cx).clone();
        let merge = self.merges.get(&number)?;
        if let Some(error) = &merge.error {
            return Some(div().text_size(u(12.)).text_color(p.del_fg).child(format!("Can't check how #{number} merges: {error}")).into_any_element());
        }
        let Some(info) = merge.info.clone() else { return Some(note(&format!("Checking how #{number} merges…"), &p)) };
        let blocked = merge_blocked(&info, self.wants_ready(number));
        let elsewhere = info.base_ref != info.default_branch;
        let method = merge.method;
        let (title, body) = (merge.title.clone(), merge.body.clone());
        let method_menu = self.menus.get(&format!("method-{number}")).filter(|_| !self.submitting);
        let status = blocked.map(String::from).unwrap_or_else(|| merge_status(&info));
        Some(
            div()
                .flex()
                .flex_col()
                .gap(u(6.))
                .p(u(8.))
                .rounded(u(6.))
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(u(6.))
                        .text_size(u(12.))
                        .child("Merge into")
                        .child(div().font_family(crate::ui::mono_family(cx)).text_color(if elsewhere { p.pr(1) } else { p.fg }).child(info.base_ref.clone()))
                        .when(elsewhere, |d| d.child(status_badge(format!("not {}", info.default_branch), BadgeKind::Warn, cx)))
                        .when(blocked.is_none(), |d| {
                            d.child(
                                div()
                                    .id(("method", index))
                                    .relative()
                                    .px(u(8.))
                                    .py(u(2.))
                                    .rounded(u(4.))
                                    .border_1()
                                    .border_color(p.border)
                                    .map(|d| if self.submitting { d.opacity(0.6) } else { d.cursor_pointer() })
                                    .child(format!("{} ▾", method_label(method)))
                                    .on_click({
                                        let methods = info.methods.clone();
                                        cx.listener(move |this, _, window, cx| {
                                            if this.submitting {
                                                return;
                                            }
                                            let methods = methods.clone();
                                            let labels = methods.iter().map(|m| SharedString::from(method_label(*m))).collect();
                                            let selected = methods.iter().position(|m| *m == method);
                                            this.menus.toggle(
                                                format!("method-{number}"),
                                                labels,
                                                selected,
                                                |this: &mut Self| &mut this.menus,
                                                move |this, i, _, _| {
                                                    if let (Some(merge), Some(m)) = (this.merges.get_mut(&number), methods.get(i)) {
                                                        merge.method = *m;
                                                    }
                                                },
                                                window,
                                                cx,
                                            );
                                            cx.notify();
                                        })
                                    })
                                    .when_some(method_menu, |d, menu| d.child(deferred(anchored().child(div().mt(u(20.)).child(menu))))),
                            )
                        })
                        .child(div().text_color(p.fg_muted).child(status)),
                )
                .when(blocked.is_none() && method != MergeMethod::Rebase, |d| d.child(Input::new(&title).disabled(self.submitting)).child(Textarea::new(&body).disabled(self.submitting)))
                .into_any_element(),
        )
    }
}

fn note(text: &str, p: &crate::theme::Palette) -> AnyElement {
    div().text_size(u(12.)).text_color(p.fg_muted).child(text.to_string()).into_any_element()
}

impl Focusable for SubmitSheet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SubmitSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx).clone();
        let guides = self.plan.as_ref().map_or_else(Vec::new, |pl| guides(pl.prs.len(), |i| pl.prs[i].parent));
        let prs: Vec<AnyElement> = guides.into_iter().enumerate().map(|(i, guide)| self.render_pr(i, guide, cx)).collect();
        let submit_label = self.submit_label(cx);
        let suggestions: Vec<_> = self.session.read(cx).drafts.iter().enumerate()
            .filter_map(|(i, d)| (d.draft.status == DraftStatus::Suggested || d.draft.change.is_some()).then_some(i)).collect();
        floating(820., cx)
            .max_h(gpui_kit::relative(0.76))
            .key_context("SubmitSheet")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &CloseSheet, _, cx| {
                if !this.submitting {
                    cx.emit(SheetEvent::Close)
                }
            }))
            .on_action(cx.listener(|this, _: &SubmitAll, window, cx| this.submit_all(window, cx)))
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Escape, _, cx| {
                cx.stop_propagation();
                if !this.submitting {
                    cx.emit(SheetEvent::Close)
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleMerge, window, cx| {
                if !this.submitting {
                    if let Some(number) = this.focused.or_else(|| this.on_screen().first().copied()) {
                        this.toggle_merge(number, window, cx);
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleReady, _, cx| {
                if !this.submitting {
                    if let Some(number) = this.focused.or_else(|| this.on_screen().first().copied()) {
                        this.toggle_ready(number, cx);
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &VerdictComment, _, cx| this.set_verdict(Verdict::Comment, cx)))
            .on_action(cx.listener(|this, _: &VerdictApprove, _, cx| this.set_verdict(Verdict::Approve, cx)))
            .on_action(cx.listener(|this, _: &VerdictChanges, _, cx| this.set_verdict(Verdict::RequestChanges, cx)))
            .on_action(cx.listener(|this, _: &NextField, window, cx| this.move_field(false, window, cx)))
            .on_action(cx.listener(|this, _: &PrevField, window, cx| this.move_field(true, window, cx)))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                cx.stop_propagation();
                this.move_field(false, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                cx.stop_propagation();
                this.move_field(true, window, cx)
            }))
            // ⌘Enter submits all from any field (the text boxes take Enter themselves).
            .capture_action(cx.listener(|this, action: &gpui_kit::component::input::Enter, window, cx| {
                if action.secondary {
                    cx.stop_propagation();
                    this.submit_all(window, cx);
                }
            }))
            .font_family(crate::ui::sans_family(cx))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .px(u(16.))
                    .py(u(10.))
                    .border_b_1()
                    .border_color(p.border)
                    .child(div().text_size(u(14.)).font_weight(FontWeight::SEMIBOLD).child("Submit review"))
                    .child(link_button("close", cx).id("sheet-close").on_click(cx.listener(|this, _, _, cx| {
                        if !this.submitting {
                            cx.emit(SheetEvent::Close)
                        }
                    }))),
            )
            .when(!suggestions.is_empty(), |d| {
                let count = suggestions.len();
                let noun = if count == 1 { "suggestion" } else { "suggestions" };
                let links = gpui_kit::uniform_list("sheet-suggestions", count, cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    let drafts = &this.session.read(cx).drafts;
                    range.filter_map(|row| {
                        let shown = drafts.get(suggestions[row])?;
                        let draft = &shown.draft;
                        let id = draft.id.clone();
                        let path = shown.path.as_ref().or(draft.path.as_ref()).map_or("file", String::as_str);
                        let line = line_label(shown.start_line, shown.line);
                        let preview = match &draft.change {
                            Some(change) if change.body.is_none() => format!("Removal suggested: {}", change.reason),
                            Some(change) => format!("Edit suggested: {}", change.reason),
                            None => draft.body.lines().next().unwrap_or_default().to_string(),
                        };
                        Some(link_button(format!("#{} · {path} {line} — {preview}", draft.pr), cx)
                            .id(SharedString::from(format!("sheet-suggestion-{id}"))).test_support()
                            .h(u(22.)).whitespace_nowrap().overflow_hidden().text_ellipsis()
                            .when(this.submitting, |d| d.opacity(0.6).cursor_default())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let session = this.session.read(cx);
                                if this.submitting || !session.drafts.iter().any(|d| d.draft.id == id && (d.draft.status == DraftStatus::Suggested || d.draft.change.is_some())) {
                                    return;
                                }
                                // Every viewer subscribes to its repo’s Assistant, even when closed.
                                if let Some(panel) = session.assistant.current() {
                                    cx.emit(SheetEvent::Close);
                                    panel.update(cx, |_, cx| cx.emit(AssistantPanelEvent::OpenComment(id.clone())));
                                }
                            })))
                    }).collect()
                })).w_full().h(u((count.min(3) * 22) as f32));
                d.child(div().px(u(16.)).py(u(8.)).text_size(u(12.)).text_color(p.fg_muted)
                    .child(format!("{count} pending {noun} won’t be submitted. Existing drafts will be sent as written."))
                    .child(links))
            })
            .when_some(self.error.clone(), |d, error| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(u(10.))
                        .p(u(12.))
                        .text_size(u(12.))
                        .text_color(p.del_fg)
                        .child(format!("Can't reach GitHub to prepare the review: {error}. Your drafts are safe locally."))
                        .child(button("Retry", false, cx).id("sheet-retry").on_click(cx.listener(|this, _, window, cx| this.load(true, window, cx)))),
                )
            })
            .when(self.plan.is_none() && self.error.is_none(), |d| d.child(div().p(u(16.)).text_size(u(13.)).text_color(p.fg_muted).child("Checking the stack on GitHub…")))
            .when(self.plan.is_some(), |d| {
                d.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h(px(0.))
                        .flex()
                        .flex_col()
                        .child(div().id("sheet-body").flex_1().min_h(px(0.)).overflow_y_scroll().track_scroll(&self.body_scroll).children(prs))
                        .child(gpui_kit::base::Scrollbar::vertical(&self.body_scroll)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(u(10.))
                        .px(u(16.))
                        .py(u(10.))
                        .border_t_1()
                        .border_color(p.border)
                        .child(div().flex_1().min_w(px(0.)).whitespace_normal().text_size(u(11.)).text_color(p.fg_muted).child(format!(
                            "{} comment · {} approve · {} request changes · {} ready for review · {} merge · ⇥ next field · ↵ submit PR · {} all",
                            key_label("1"),
                            key_label("2"),
                            key_label("3"),
                            key_label("⇧R"),
                            key_label("⇧M"),
                            key_label("↵")
                        )))
                        .child(button(submit_label.clone(), true, cx).id("submit-all").flex_none().when(self.submitting, |d| d.opacity(0.6).cursor_default()).tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(format!("{submit_label} ({})", key_label("↵"))).build(window, cx)).on_click(cx.listener(|this, _, window, cx| this.submit_all(window, cx)))),
                )
            })
    }
}
