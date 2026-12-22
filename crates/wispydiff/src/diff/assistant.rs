//! Side-panel conversations with Claude Code or Codex about the range or the selected lines (was
//! `AssistantPanel.tsx`). The panel is kept per repo across diff viewers (a newer version of the
//! stack, a trip to the inbox): it stays open on the stack it was opened on, and an answer still
//! streaming lands in its thread. It shows the last conversation about the PRs in view, and
//! follows the view to another PR's last conversation. It's shown as the diff's sidebar or in a
//! window of its own (`crate::assistant_window`), which shows the panel of the stack in view.

mod walkthrough;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use futures::channel::mpsc;
use futures::StreamExt;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    anchored, deferred, div, px, AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    KeyBinding, Render, ScrollHandle, SharedString, Subscription, Task, TestSupportExt, Window,
};
use wispy_core::assistant::{AskedLines, AssistantModel, AssistantEvent, CommentAction, CommentOutcome, Provider, RepoRequest, Selection, Thread};
use wispy_core::github::PullRequest;
use wispy_core::context_repos::ContextState;
use wispy_core::service::{ContextOverview, NewThread};

use super::DiffViewer;
use crate::backend::Backend;
use crate::logic::file_refs::CodeRef;
use crate::markdown::{CodeRefs, RenderOptions};
use crate::session::Session;
use crate::settings;
use crate::ui::{button, icon_button, link_button, palette, u};

gpui_kit::actions!(assistant, [CloseAssistant, SelectNext, SelectPrevious, OpenBlock, NextBlock, PreviousBlock, NextLocation, PreviousLocation, ReviewNext]);

pub fn bind_keys(cx: &mut App) {
    let overview = Some("WalkOverview && !Input && !Overlay");
    let block = Some("WalkBlock && !Input && !Overlay");
    cx.bind_keys([
        KeyBinding::new("escape", CloseAssistant, Some("Assistant")),
        KeyBinding::new("j", SelectNext, overview),
        KeyBinding::new("k", SelectPrevious, overview),
        KeyBinding::new("enter", OpenBlock, overview),
        KeyBinding::new("secondary-down", NextBlock, block),
        KeyBinding::new("secondary-up", PreviousBlock, block),
        KeyBinding::new("alt-down", NextLocation, block),
        KeyBinding::new("alt-up", PreviousLocation, block),
        KeyBinding::new("secondary-enter", ReviewNext, block),
    ]);
}

const CLAUDE_MODELS: [&str; 5] = ["", "opus", "sonnet", "haiku", "fable"];
const CLAUDE_EFFORTS: [&str; 6] = ["", "low", "medium", "high", "xhigh", "max"];

fn provider_name(p: Provider) -> &'static str {
    match p {
        Provider::Claude => "Claude Code",
        Provider::Codex => "Codex",
    }
}

fn provider_id(p: Provider) -> &'static str {
    match p {
        Provider::Claude => "claude",
        Provider::Codex => "codex",
    }
}

/// "Service.php L12–18 · #2"
fn lines_label(s: &Selection) -> String {
    let file = s.path.rsplit('/').next().unwrap_or_default();
    let lines = if s.start_line == s.end_line { format!("L{}", s.start_line) } else { format!("L{}–{}", s.start_line, s.end_line) };
    format!("{file} {lines} · {}", s.pr_label)
}

/// The question being answered, the answer so far and what the assistant did to the drafts.
pub(super) struct Pending {
    thread_id: Option<String>,
    question: String,
    lines: Vec<Selection>,
    pub(super) text: String,
    comments: Vec<CommentOutcome>,
    /// The other repository the assistant waits for, while it waits.
    pub(super) waiting: Option<String>,
    /// Other repositories it asks to read, until the reviewer answers.
    pub(super) requests: Vec<RepoRequest>,
}

enum Turn {
    Question,
    Prepare(usize),
    Mail(String),
}

enum SignIn {
    Waiting(Option<String>),
    Done,
    Failed(String),
}

pub enum AssistantPanelEvent {
    Close,
    OpenRef(CodeRef),
    OpenComment(String),
    ScopeBlock(Option<(String, Vec<String>)>),
    ViewedFiles(HashSet<String>),
    WalkLocation(wispy_core::assistant::WalkthroughLocation),
    SwitchPanel,
    DraftsChanged,
    ThreadsChanged,
    /// Move the panel into a window of its own / back into the diff's sidebar.
    Detach,
    Dock,
}

/// The panels, per repo, kept by the window's `Session`. A panel lives on when it's closed (its
/// threads give the gutter markers, and an answer still streaming or an unsent question survives)
/// and across diff viewers; `open` says which are shown.
#[derive(Default)]
pub struct Panels {
    panels: HashMap<String, Entity<AssistantPanel>>,
    open: HashSet<String>,
    /// The repo of the stack in view (the one a detached window shows).
    current: Option<String>,
    /// The assistant's own window, while it's open.
    pub window: Option<gpui_kit::AnyWindowHandle>,
}

impl Panels {
    /// The panel of the stack in view (or last in view, from the inbox).
    pub fn current(&self) -> Option<Entity<AssistantPanel>> {
        self.panels.get(self.current.as_ref()?).cloned()
    }
}

impl Session {
    pub(crate) fn refresh_mail(&self, stack: String, cx: &mut Context<Self>) {
        let panels: Vec<_> = self.walkthrough.panels.values().chain(self.assistant.panels.values())
            .filter(|panel| panel.read(cx).stack_id == stack).cloned().collect();
        if panels.is_empty() { return; }
        let task = self.backend.list_assistant_threads(stack);
        cx.spawn(async move |_, cx| {
            let Ok(threads) = task.await else { return };
            for panel in panels {
                panel.update(cx, |panel, cx| {
                    for thread in &mut panel.threads {
                        if let Some(fresh) = threads.iter().find(|t| t.id == thread.id && t.agent_messages.len() > thread.agent_messages.len()) {
                            // Notes between ordinary chats wait for the next question. Only a
                            // walkthrough agent can wake the selected Assistant conversation.
                            let incoming = &fresh.agent_messages[thread.agent_messages.len()..];
                            if panel.walk.is_none() && fresh.pending_mail > thread.pending_mail && incoming.iter().any(|m| {
                                m.recipient == thread.id && threads.iter().any(|t| t.id == m.sender && t.walkthrough.is_some())
                            }) {
                                panel.new_mail.insert(thread.id.clone());
                            }
                            thread.agent_messages.clone_from(&fresh.agent_messages);
                            thread.pending_mail = fresh.pending_mail;
                            cx.notify();
                        }
                    }
                    panel.wake_agents(cx);
                });
            }
        }).detach();
    }
}

/// The assistant is shown in a window of its own rather than as the diff's sidebar (remembered).
pub fn detached(cx: &App) -> bool {
    settings::pref(cx, "assistant.placement", &["sidebar", "window"], "sidebar") == "window"
}

pub struct AssistantPanel {
    backend: Arc<Backend>,
    session: gpui_kit::WeakEntity<Session>,
    walk: Option<walkthrough::Walk>,
    /// The stack (PR numbers) it was opened on.
    prs: Vec<u64>,
    stack_id: String,
    lo: usize,
    hi: usize,
    /// The PRs in view (`lo..=hi`): it shows the last conversation about them.
    view_prs: Vec<u64>,
    /// "#2" or "#2–#3", for the detached window's title.
    view_label: String,
    /// Show the last conversation about the view once the threads (re)load.
    resume: bool,
    /// The window the question box was made for (a text box belongs to one window).
    home: Option<gpui_kit::AnyWindowHandle>,
    /// Shown in the assistant's own window rather than as the diff's sidebar.
    pub detached: bool,
    /// The diff's file paths and hidden ones, for file references and the filter.
    files: Vec<String>,
    hidden: Vec<String>,
    exists: HashMap<String, bool>,
    asked: HashSet<String>,
    /// Lines attached to the next question (`a` with code selected), shown above the question box.
    /// They stay when another conversation is shown, and go with the question.
    pub attached: Vec<AskedLines>,
    pub active: Option<String>,
    new_mail: HashSet<String>,
    expanded_mail: Option<usize>,
    note: Option<String>,
    pub threads: Vec<Thread>,
    pub(super) pending: Option<Pending>,
    /// The other repositories the assistant may read in the stack in view, and which stack that is.
    pub(super) context: Option<ContextOverview>,
    context_for: Option<(String, usize)>,
    _context: Option<Task<()>>,
    provider: Provider,
    model: String,
    effort: String,
    sign_in: Option<SignIn>,
    question: Entity<TextareaState>,
    codex_models: Vec<AssistantModel>,
    /// What Claude Code offers this account (`None` until discovered): the versions the aliases
    /// above stand for, and Mythos. The aliases are always there.
    claude_models: Option<Vec<AssistantModel>>,
    claude_loading: bool,
    models_loading: bool,
    models_error: Option<String>,
    /// Model and effort chosen for the active conversation's next turns (its id first).
    turn: Option<(String, String, String)>,
    /// The agent / model / effort popup.
    picker_open: bool,
    menus: crate::menu::MenuSlot,
    /// The question's placeholder needs updating (an answer started a conversation).
    placeholder_stale: bool,
    pub width: f32,
    pub(super) scroll: ScrollHandle,
    /// Glides the conversation along with the answer being written, see [`AssistantPanel::follow_step`].
    follow: Option<Follow>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AssistantPanelEvent> for AssistantPanel {}

/// Following the answer being written.
struct Follow {
    /// The offset the glide set last; anything else means the reader scrolled.
    set: gpui_kit::Pixels,
    /// The conversation changed: a step is due once it's laid out.
    dirty: bool,
    /// A step is booked for the next frame.
    scheduled: bool,
}

/// The repo's panel (created on first use, its threads loaded), kept up to date with `viewer`'s
/// view, and wired to `viewer`; shown when it's open on this stack.
pub fn attach(viewer: &mut DiffViewer, window: &mut Window, cx: &mut Context<DiffViewer>) -> (Entity<AssistantPanel>, Subscription, bool) {
    let repo = viewer.prs[0].base_repo.clone();
    let session = viewer.session.clone();
    let existing = session.read(cx).assistant.panels.get(&repo).cloned();
    let panel = match existing {
        Some(panel) => panel,
        None => {
            let (backend, width) = (viewer.backend.clone(), viewer.assistant_width);
            let prs: Vec<u64> = viewer.prs.iter().map(|p| p.number).collect();
            let panel = cx.new(|cx| AssistantPanel::new(backend, session.downgrade(), prs, width, window, cx));
            session.update(cx, |s, _| s.assistant.panels.insert(repo.clone(), panel.clone()));
            panel
        }
    };
    sync_view(viewer, &panel, cx);
    // A detached window follows the stack in view.
    session.update(cx, |s, cx| {
        if s.assistant.current.as_ref() != Some(&repo) {
            s.assistant.current = Some(repo.clone());
            cx.notify();
        }
    });
    let subscription = cx.subscribe_in(&panel, window, |this, panel, event: &AssistantPanelEvent, window, cx| match event {
        AssistantPanelEvent::Close => {
            this.assistant = None;
            forget_open(&this.session.clone(), &this.prs, cx);
            window.focus(&this.focus_handle_diff(), cx);
            cx.notify();
        }
        AssistantPanelEvent::Detach => {
            settings::set_pref(cx, "assistant.placement", "window");
            this.assistant = None;
            window.focus(&this.focus_handle_diff(), cx);
            crate::assistant_window::show(this.session.clone(), cx);
            cx.notify();
        }
        AssistantPanelEvent::Dock => {
            settings::set_pref(cx, "assistant.placement", "sidebar");
            crate::assistant_window::close(&this.session.clone(), cx);
            let repo = this.prs[0].base_repo.clone();
            this.session.update(cx, |s, _| s.assistant.open.insert(repo));
            // Back in the sidebar of the stack in view (the panel follows it).
            if this.assistant_panel.as_ref() == Some(panel) {
                panel.update(cx, |p, cx| {
                    p.rehome(window, false, cx);
                    p.focus_question(window, cx);
                });
                this.assistant = Some(panel.clone());
            }
            cx.notify();
        }
        AssistantPanelEvent::OpenRef(code_ref) => {
            let code_ref = code_ref.clone();
            this.open_ref(code_ref, window, cx);
        }
        AssistantPanelEvent::OpenComment(id) => this.open_comment(id, cx),
        AssistantPanelEvent::ScopeBlock(_) | AssistantPanelEvent::ViewedFiles(_) | AssistantPanelEvent::WalkLocation(_) => unreachable!("only walkthroughs select blocks"),
        AssistantPanelEvent::SwitchPanel => this.open_walkthrough(window, cx),
        AssistantPanelEvent::DraftsChanged => this.session.update(cx, |s, cx| s.refresh_drafts(cx)),
        // New threads: the gutter markers change.
        AssistantPanelEvent::ThreadsChanged => cx.notify(),
    });
    let shown = !detached(cx)
        && session.read(cx).assistant.open.contains(&repo)
        && viewer.prs.iter().any(|p| panel.read(cx).prs.contains(&p.number));
    if shown {
        panel.update(cx, |p, cx| p.rehome(window, false, cx));
    }
    (panel, subscription, shown)
}

/// The panel's view inputs follow the viewer (range, files, the filter).
pub fn sync_view(viewer: &DiffViewer, panel: &Entity<AssistantPanel>, cx: &mut App) {
    let (stack, lo, hi, files, hidden) = view_inputs(viewer);
    let view_prs = viewer.prs[lo..=hi].iter().map(|p| p.number).collect();
    let range_label = viewer.range_label();
    panel.update(cx, |p, cx| p.set_view(stack, lo, hi, view_prs, range_label, files, hidden, cx));
}

/// Closes the panel for this stack's repo (it lives on, hidden).
pub fn forget_open(session: &Entity<Session>, prs: &[PullRequest], cx: &mut App) {
    if let Some(repo) = prs.first().map(|p| p.base_repo.clone()) {
        session.update(cx, |s, _| {
            s.walkthrough.open.remove(&repo);
            s.assistant.open.remove(&repo);
        });
    }
}

fn view_inputs(viewer: &DiffViewer) -> (String, usize, usize, Vec<String>, Vec<String>) {
    let filtered = viewer.filtered();
    let files = viewer.view.summary.files.iter().map(|f| f.path.clone()).collect();
    let hidden = viewer.view.summary.files.iter().enumerate().filter(|(i, _)| filtered[*i]).map(|(_, f)| f.path.clone()).collect();
    (viewer.stack_id.clone(), viewer.lo, viewer.hi, files, hidden)
}

/// Opens the panel on `thread`, or on the last conversation about the PRs in view; `lines` (the
/// selected code) are attached to the next question. Shown in the sidebar, or in the assistant's
/// window when it's detached (returns whether it's in the sidebar).
pub fn open(viewer: &mut DiffViewer, panel: &Entity<AssistantPanel>, lines: Option<AskedLines>, thread: Option<String>, window: &mut Window, cx: &mut Context<DiffViewer>) -> bool {
    let repo = viewer.prs[0].base_repo.clone();
    viewer.session.update(cx, |s, _| {
        s.walkthrough.open.remove(&repo);
        s.assistant.open.insert(repo);
    });
    let prs: Vec<u64> = viewer.prs.iter().map(|p| p.number).collect();
    sync_view(viewer, panel, cx);
    let docked = !detached(cx);
    panel.update(cx, |p, cx| {
        p.prs = prs;
        p.resume = false;
        if let Some(lines) = lines {
            if !p.attached.iter().any(|(s, _)| *s == lines.0) {
                p.attached.push(lines);
            }
        }
        if docked {
            p.rehome(window, false, cx);
            p.menus.close(window, cx);
        }
        match thread {
            Some(id) => p.show_thread(Some(id), cx),
            None => {
                // Again once the list is fresh (a newer conversation may be missing from it).
                p.resume = true;
                p.follow_view(cx);
                p.scroll.scroll_to_bottom();
            }
        }
        p.note = None;
        p.sign_in = None;
        p.load_threads(cx);
        if docked {
            p.update_placeholder(window, cx);
            p.focus_question(window, cx);
        }
        cx.notify();
    });
    if !docked {
        crate::assistant_window::show(viewer.session.clone(), cx);
    }
    docked
}

/// The assistant thread asked about head line `line` of `path`, if any (a gutter marker).
pub fn marker_at(viewer: &DiffViewer, path: &str, line: u32, cx: &App) -> Option<String> {
    let repo = &viewer.prs.first()?.base_repo;
    let panel = viewer.session.read(cx).assistant.panels.get(repo)?;
    let files = &viewer.view.summary.files;
    panel.read(cx).threads.iter().find_map(|t| {
        t.asked_lines().find_map(|a| {
            let (from, to) = (a.head_start?, a.head_end?);
            let file = files.iter().find(|f| f.path == a.path || f.pr_paths.iter().any(|(_, p)| *p == a.path))?;
            (file.path == path && line >= from && line <= to).then(|| t.id.clone())
        })
    })
}

impl DiffViewer {
    /// A draft's line can move, or be shared by several comments. Jump to its list insert by ID.
    pub(super) fn open_comment(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(shown) = self.s(cx).drafts.iter().find(|d| d.draft.id == id) else { return };
        let pr = shown.pr_index as usize;
        let path = shown.path.as_ref().or(shown.draft.path.as_ref());
        let file = path.and_then(|p| super::file_index_for(&self.view.summary.files, p));
        let thread = shown.draft.thread_id.clone();
        let key = thread.as_ref().map_or_else(|| format!("draft:{id}"), |thread| format!("thread:{thread}"));
        // A later PR can remove the line without removing the file from the combined diff.
        let missing = || file.is_none() || self.items_by_key.get(&key).and_then(|item| item.anchor.as_ref())
            .is_some_and(|anchor| wispy_core::anchors::locate(&self.view, self.hi as u8, anchor).is_none());
        if !(self.lo..=self.hi).contains(&pr) || (self.lo != self.hi || self.since) && missing() {
            self.pending_comment = Some((pr, id.to_owned()));
            self.session.update(cx, |s, cx| s.choose_range(pr, pr, None, cx));
            return;
        }
        let Some(file) = file else { return };
        self.remember(cx);
        self.file_view = None;
        if matches!(self.segment(file).mode, super::Mode::Collapsed | super::Mode::Hidden) {
            self.change_layout(cx, |this, _| this.temporary = Some(this.view.summary.files[file].path.clone()));
        }
        if let Some(thread) = thread {
            self.show_threads(std::slice::from_ref(&thread), cx);
        }
        let first = self.reveal_comment_lines(&key, cx);
        let Some(index) = self.built.items.iter().position(|item| {
            matches!(item, super::Item::Insert(i) if self.built.inserts[*i as usize].key == key)
        }) else { return };
        let row = self.built.row_of_item(index);
        let segment = self.built.segment_at(row).unwrap();
        let to = row - segment.start;
        let from = first.unwrap_or(to).min(to);
        let range = super::RowRange { file: segment.file, mode: segment.mode, from, to };
        // A negative offset on the insert leaves empty space: GPUI starts drawing at that item.
        let screen = (self.list.viewport_bounds().size.height / super::u_px(20., cx)).ceil() as u32;
        self.scroll_to_row(segment.start + from.max(to.saturating_sub(screen)), if from == 0 { 0 } else { 2 }, None, cx);
        self.set_flash(range, cx);
        self.flash_comment = Some(key);
        self.fit_comment = Some(index);
    }

    /// Map the start independently: deletions and folds can change the number of displayed rows.
    fn reveal_comment_lines(&mut self, key: &str, cx: &mut Context<Self>) -> Option<u32> {
        use super::{BaseMode, CommentKind, Mode};
        use wispy_core::anchors::locate;

        let item = self.items_by_key.get(key)?;
        let end = item.anchor.clone()?;
        let start = match &item.kind {
            CommentKind::Draft(shown) => shown.start_line,
            CommentKind::Thread { thread, .. } => thread.start_line,
            CommentKind::Composer => None,
        };
        let last = locate(&self.view, self.hi as u8, &end)?;
        let file = last.file as usize;
        let mut first = end.clone();
        first.line = start.unwrap_or(end.line);
        let location = start.and_then(|_| locate(&self.view, self.hi as u8, &first)).unwrap_or_else(|| last.clone());
        if self.segment(file).mode == Mode::Unified {
            let from = self.unified_offset(&self.built, file, &location, Some(&first), None);
            let to = self.unified_offset(&self.built, file, &last, Some(&end), None);
            let split = match (from, to) {
                (Some(a), Some(b)) => self.built.unified[&file].has_gap_between(a, b),
                _ => location.split.is_some() && last.split.is_some(),
            };
            let folds = self.folds_in_range(file, &location, Some(&last), cx);
            if split || !folds.is_empty() {
                self.change_layout(cx, |this, _| {
                    if split {
                        this.overrides.insert(this.view.summary.files[file].path.clone(), BaseMode::Split);
                    } else {
                        this.open_folds.entry(file).or_default().extend(folds);
                    }
                });
            }
        }
        match self.segment(file).mode {
            Mode::Split => location.split,
            Mode::Unified => self.unified_offset(&self.built, file, &location, Some(&first), None),
            _ => None,
        }
    }

    pub(super) fn fit_comment_card(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(super::Item::Insert(i)) = self.built.items.get(index) else { return };
        if self.flash_comment.as_ref() != Some(&self.built.inserts[*i as usize].key) { return; }
        let viewport = self.list.viewport_bounds();
        let header = super::u_px(super::rows::HEADER, cx);
        let space = match self.list.bounds_for_item(index) {
            Some(card) if card.bottom() <= viewport.bottom() => return,
            Some(card) => (viewport.size.height - card.size.height).max(header),
            // A very tall intervening insert can put the target beyond the measured rows.
            None => header,
        };
        let top = self.scroll_to_item_delta(index, -space);
        self.record_anchor_from(top);
        cx.notify();
    }

    /// A file reference in an answer: the file's header for a whole file in the diff, else a jump.
    pub fn open_ref(&mut self, r: CodeRef, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.view.summary.files.iter().position(|f| f.path == r.path);
        if let (None, Some(file)) = (r.line, file) {
            if self.built.segments[file].mode != super::layout::Mode::Hidden {
                self.remember(cx);
                let start = self.built.segments[file].start;
                self.scroll_to_row(start, 0, Some(file), cx);
                return;
            }
        }
        self.jump(&r.path, r.line.unwrap_or(0), r.end, None, window, cx);
    }
}

impl AssistantPanel {
    fn new(backend: Arc<Backend>, session: gpui_kit::WeakEntity<Session>, prs: Vec<u64>, width: f32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let provider = if settings::pref(cx, "assistant.provider", &["claude", "codex"], "claude") == "codex" { Provider::Codex } else { Provider::Claude };
        let model = settings::get::<String>(cx, &format!("assistant.model.{}", provider_id(provider))).unwrap_or_default();
        let effort = settings::get::<String>(cx, &format!("assistant.effort.{}", provider_id(provider))).unwrap_or_default();
        let (question, subscriptions) = Self::question_box(window, cx);
        AssistantPanel {
            backend,
            session,
            walk: None,
            prs,
            stack_id: String::new(),
            lo: 0,
            hi: 0,
            view_prs: Vec::new(),
            view_label: String::new(),
            resume: false,
            home: Some(window.window_handle()),
            detached: false,
            files: Vec::new(),
            hidden: Vec::new(),
            exists: HashMap::new(),
            asked: HashSet::new(),
            attached: Vec::new(),
            active: None,
            new_mail: HashSet::new(),
            expanded_mail: None,
            note: None,
            threads: Vec::new(),
            pending: None,
            context: None,
            context_for: None,
            _context: None,
            provider,
            model,
            effort,
            sign_in: None,
            question,
            codex_models: Vec::new(),
            claude_models: None,
            claude_loading: false,
            models_loading: false,
            models_error: None,
            turn: None,
            picker_open: false,
            menus: Default::default(),
            placeholder_stale: false,
            width,
            scroll: ScrollHandle::new(),
            follow: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// The question box, made for `window` (its caret blinks with that window's focus).
    fn question_box(window: &mut Window, cx: &mut Context<Self>) -> (Entity<TextareaState>, Vec<Subscription>) {
        let question = cx.new(|cx| TextareaState::new(window, cx).submit_on_enter(true).auto_grow(3, 12).placeholder("Ask… (↵ to send, ⇧↵ for a new line)"));
        let subscriptions = vec![cx.subscribe_in(&question, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = event {
                this.send(window, cx);
            } else if matches!(event, InputEvent::Change) && this.question.read(cx).value().is_empty() {
                this.wake_agents(cx);
            }
        })];
        (question, subscriptions)
    }

    /// Moves the panel into `window` (the sidebar's or the assistant's own): the question box is
    /// made anew there, keeping what was typed.
    pub fn rehome(&mut self, window: &mut Window, detached: bool, cx: &mut Context<Self>) {
        self.detached = detached;
        if self.home == Some(window.window_handle()) {
            cx.notify();
            return;
        }
        self.home = Some(window.window_handle());
        let text = self.question.read(cx).value().to_string();
        let (question, subscriptions) = Self::question_box(window, cx);
        question.update(cx, |q, cx| q.set_value(text, window, cx));
        self.question = question;
        self._subscriptions = subscriptions;
        // Menus belong to the window they opened in.
        self.menus = Default::default();
        self.picker_open = false;
        self.follow = None;
        self.update_placeholder(window, cx);
        cx.notify();
    }

    /// Shows conversation `id` (None: a new one), from its latest message.
    fn show_thread(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.active = id;
        self.expanded_mail = None;
        self.note = None;
        self.sign_in = None;
        self.follow = None;
        self.placeholder_stale = true;
        self.scroll.scroll_to_bottom();
        if self.walk.is_none() { self.wake_agents(cx); }
        cx.notify();
    }

    /// Shows the last conversation about the PRs in view, unless the one shown is about them too
    /// (or a question is being answered). None about them: a new conversation.
    fn follow_view(&mut self, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            return;
        }
        let about_view = |t: &Thread| t.prs.iter().any(|n| self.view_prs.contains(n));
        if self.active.as_ref().and_then(|id| self.threads.iter().find(|t| t.id == *id)).is_some_and(about_view) {
            return;
        }
        let latest = self
            .threads
            .iter()
            .filter(|t| about_view(t))
            .max_by_key(|t| (t.messages.last().map_or(t.created_at, |m| m.at), t.created_at))
            .map(|t| t.id.clone());
        if latest != self.active {
            self.show_thread(latest, cx);
        }
    }

    /// The PRs in view (tests).
    pub fn view_prs(&self) -> &[u64] {
        &self.view_prs
    }

    /// The PRs in view, as "#2" or "#2–#3".
    pub fn view_label(&self) -> &str {
        &self.view_label
    }

    pub fn set_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.width = width;
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn set_view(&mut self, stack: String, lo: usize, hi: usize, view_prs: Vec<u64>, range_label: String, files: Vec<String>, hidden: Vec<String>, cx: &mut Context<Self>) {
        if self.files != files {
            self.exists.clear();
            self.asked.clear();
        }
        let new_stack = self.stack_id != stack;
        let moved = new_stack || self.view_prs != view_prs;
        self.stack_id = stack;
        self.lo = lo;
        self.hi = hi;
        self.view_prs = view_prs;
        self.view_label = range_label.clone();
        self.files = files;
        self.hidden = hidden;
        if moved {
            // The lines attached belong to the PRs left behind.
            self.attached.clear();
        }
        if new_stack {
            self.new_mail.clear();
            self.resume = true;
            self.load_threads(cx);
        } else if moved {
            self.follow_view(cx);
        }
        if self.context_for.as_ref() != Some(&(self.stack_id.clone(), self.hi)) {
            self.load_context(cx);
        }
        cx.notify();
    }

    /// Answers the assistant's request to read another repository.
    pub(super) fn answer_request(&mut self, id: &str, allow: bool, cx: &mut Context<Self>) {
        if let Some(pending) = self.pending.as_mut() {
            pending.requests.retain(|r| r.id != id);
        }
        self.backend.answer_repo_request(id, allow);
        cx.notify();
    }

    /// Stops letting the assistant read a repository the reviewer allowed.
    pub(super) fn forget_context(&mut self, name: String, cx: &mut Context<Self>) {
        let forgotten = self.backend.forget_context(self.stack_id.clone(), name);
        self._context = Some(cx.spawn(async move |this, cx| {
            if let Err(e) = forgotten.await {
                eprintln!("forget context: {e}");
            }
            let _ = this.update(cx, |this, cx| this.load_context(cx));
        }));
    }

    /// Reads which other repositories the assistant may read here (starting their downloads), and
    /// reads it again once the downloads have ended.
    fn load_context(&mut self, cx: &mut Context<Self>) {
        let at = (self.stack_id.clone(), self.hi);
        self.context_for = Some(at.clone());
        if at.0.is_empty() {
            return;
        }
        let backend = self.backend.clone();
        let overview = backend.context_overview(at.0.clone());
        self._context = Some(cx.spawn(async move |this, cx| {
            let show = |overview: ContextOverview, cx: &mut gpui_kit::AsyncApp| {
                let downloading = overview.contexts.iter().any(|c| matches!(c.state, ContextState::Fetching | ContextState::Missing));
                let current = this.update(cx, |this, cx| {
                    if this.context_for.as_ref() == Some(&at) {
                        this.context = Some(overview);
                        cx.notify();
                    }
                    this.context_for.as_ref() == Some(&at)
                });
                current.unwrap_or(false) && downloading
            };
            let Ok(overview) = overview.await else { return };
            if show(overview, cx) {
                if let Ok(overview) = backend.wait_contexts(at.0.clone()).await {
                    show(overview, cx);
                }
            }
        }));
    }

    /// "Ask…" for a new conversation, "Follow up…" in one.
    fn update_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = if self.active.is_some() { "Follow up… (↵ to send, ⇧↵ for a new line)" } else { "Ask… (↵ to send, ⇧↵ for a new line)" };
        self.question.update(cx, |q, cx| q.set_placeholder(text, window, cx));
    }

    fn sync_mail(&self, cx: &mut Context<Self>) {
        let Some(session) = self.session.upgrade() else { return };
        let stack = self.stack_id.clone();
        cx.defer(move |cx| session.update(cx, |s, cx| s.refresh_mail(stack, cx)));
    }

    fn load_threads(&mut self, cx: &mut Context<Self>) {
        let task = self.backend.list_assistant_threads(self.stack_id.clone());
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.walk.is_some() {
                    this.restore_walk(result, cx);
                    return;
                }
                let Ok(mut threads) = result else { return };
                threads.retain(|t| t.walkthrough.is_none());
                this.threads = threads;
                let gone = this.active.as_ref().is_some_and(|id| !this.threads.iter().any(|t| t.id == *id));
                if std::mem::take(&mut this.resume) || gone {
                    this.follow_view(cx);
                }
                cx.emit(AssistantPanelEvent::ThreadsChanged);
                cx.notify();
            });
        })
        .detach();
    }

    fn remember(&mut self, key: &str, value: String, cx: &mut Context<Self>) {
        settings::set(cx, &format!("assistant.{key}.{}", provider_id(self.provider)), value.clone());
        if key == "model" {
            self.model = value;
        } else {
            self.effort = value;
        }
        cx.notify();
    }

    fn change_provider(&mut self, provider: Provider, _window: &mut Window, cx: &mut Context<Self>) {
        self.provider = provider;
        settings::set_pref(cx, "assistant.provider", provider_id(provider));
        self.model = settings::get::<String>(cx, &format!("assistant.model.{}", provider_id(provider))).unwrap_or_default();
        self.effort = settings::get::<String>(cx, &format!("assistant.effort.{}", provider_id(provider))).unwrap_or_default();
        match provider {
            Provider::Codex => self.load_codex_models(cx),
            Provider::Claude => self.load_claude_models(cx),
        }
        cx.notify();
    }

    /// The agent, model and effort the next turn uses: an open conversation's (its agent is fixed;
    /// model and effort as last changed for it), or for a new one the remembered choice.
    fn choice(&self) -> (Provider, String, String) {
        match self.active.as_ref().and_then(|id| self.threads.iter().find(|t| t.id == *id)) {
            Some(t) => {
                let (model, effort) = match &self.turn {
                    Some((id, m, e)) if *id == t.id => (m.clone(), e.clone()),
                    _ => (t.model.clone().unwrap_or_default(), t.effort.clone().unwrap_or_default()),
                };
                (t.provider, model, effort)
            }
            None => (self.provider, self.model.clone(), self.effort.clone()),
        }
    }

    fn set_model(&mut self, model: String, cx: &mut Context<Self>) {
        if self.choice().0 == Provider::Codex && !self.codex_efforts(&model).contains(&self.choice().2) {
            self.set_effort(String::new(), cx);
        }
        match self.active.clone() {
            Some(id) => self.turn = Some((id, model, self.choice().2)),
            None => self.remember("model", model, cx),
        }
        cx.notify();
    }

    fn set_effort(&mut self, effort: String, cx: &mut Context<Self>) {
        match self.active.clone() {
            Some(id) => self.turn = Some((id, self.choice().1, effort)),
            None => self.remember("effort", effort, cx),
        }
        cx.notify();
    }

    fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_open = !self.picker_open;
        if self.picker_open {
            match self.choice().0 {
                Provider::Codex => self.load_codex_models(cx),
                Provider::Claude => self.load_claude_models(cx),
            }
        }
        self.focus_question(window, cx);
        cx.notify();
    }

    fn load_codex_models(&mut self, cx: &mut Context<Self>) {
        if self.models_loading || !self.codex_models.is_empty() { return; }
        self.models_loading = true;
        self.models_error = None;
        let task = self.backend.codex_models();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.models_loading = false;
                match result {
                    Ok(models) => this.codex_models = models,
                    Err(error) => this.models_error = Some(error),
                }
                cx.notify();
            });
        }).detach();
    }

    /// Asks Claude Code which models the account has, each time the picker opens: an updated CLI can
    /// point its aliases at newer versions. What it said before stays meanwhile, or if it fails.
    fn load_claude_models(&mut self, cx: &mut Context<Self>) {
        if self.claude_loading { return; }
        self.claude_loading = true;
        let task = self.backend.claude_models();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.claude_loading = false;
                if let Ok(models) = result { this.claude_models = Some(models); }
                cx.notify();
            });
        }).detach();
    }

    /// A Claude model as the picker names it: with the version Claude Code says it runs, once known.
    pub(super) fn claude_label(&self, model: &str) -> String {
        let known = self.claude_models.iter().flatten().find(|m| if model.is_empty() { m.is_default } else { m.model == model });
        match known {
            Some(known) => known.display_name.clone(),
            None if model.is_empty() => "Default".into(),
            None if CLAUDE_MODELS.contains(&model) => capitalize(model),
            None => model.into(),
        }
    }

    fn codex_efforts(&self, model: &str) -> Vec<String> {
        let selected = self.codex_models.iter().find(|m| m.model == model)
            .or_else(|| if model.is_empty() { self.codex_models.iter().find(|m| m.is_default) } else { None });
        let mut efforts = vec![String::new()];
        if let Some(selected) = selected {
            efforts.extend(selected.supported_reasoning_efforts.iter().map(|e| e.reasoning_effort.clone()));
        }
        efforts
    }

    /// The agent / model / effort popup is open (tests).
    pub fn picker_is_open(&self) -> bool {
        self.picker_open
    }

    /// Typing goes on in the question after the chip or the popup was clicked (a click in the
    /// panel otherwise leaves the focus on the panel).
    pub fn focus_question(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.question.update(cx, |q, cx| q.focus(window, cx));
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let question = self.question.read(cx).value().trim().to_string();
        if question.is_empty() || self.pending.is_some() || self.planner_busy() {
            return;
        }
        let (provider, model, effort) = self.choice();
        let choice = (provider, (!model.is_empty()).then_some(model), (!effort.is_empty()).then_some(effort));
        self.picker_open = false;
        let lines = std::mem::take(&mut self.attached);
        self.ask(question, lines, choice, Turn::Question, cx);
        self.question.update(cx, |q, cx| q.set_value(String::new(), window, cx));
    }

    fn ask(&mut self, question: String, lines: Vec<AskedLines>, choice: (Provider, Option<String>, Option<String>), turn: Turn, cx: &mut Context<Self>) {
        let thread_id = match &turn {
            Turn::Question => self.active.clone(),
            Turn::Prepare(_) => None,
            Turn::Mail(id) => Some(id.clone()),
        };
        let shown_lines = lines.iter().map(|(s, _)| s.clone()).collect();
        let pending = Pending { thread_id: thread_id.clone(), question: question.clone(), lines: shown_lines, text: String::new(), comments: Vec::new(), waiting: None, requests: Vec::new() };
        let (block, role) = if let Turn::Prepare(index) = turn {
            let planner = self.planner().unwrap();
            let id = planner.block_ids[index].clone();
            let plan = planner.plan.clone().unwrap();
            self.walk.as_mut().unwrap().background.insert(id.clone(), pending);
            (Some(id), Some(wispy_core::assistant::WalkthroughRole::Block { plan, index }))
        } else if let Turn::Mail(id) = &turn {
            let thread = self.threads.iter().find(|t| t.id == *id).unwrap();
            if self.active.as_ref() == Some(id) {
                self.pending = Some(pending);
            } else {
                self.walk.as_mut().unwrap().background.insert(id.clone(), pending);
            }
            (thread.walkthrough.as_ref().map(|_| id.clone()), thread.walkthrough.clone())
        } else {
            self.pending = Some(pending);
            (self.walk_agent().map(str::to_owned), self.walk.as_ref().map(|walk| walk.role.clone()))
        };
        // Files hidden by the filter are named to the assistant but their diff is left out.
        // A follow-up goes on with the model and effort chosen now (the agent stays).
        let foreground = matches!(turn, Turn::Question);
        let retune = (thread_id.is_some() && foreground).then(|| (choice.1.clone(), choice.2.clone()));
        let question = (!matches!(turn, Turn::Mail(_))).then_some(question);
        let new_thread = thread_id.is_none().then(|| NewThread {
            provider: choice.0,
            model: choice.1,
            effort: choice.2,
            hidden: if self.walk.is_some() { Vec::new() } else { self.hidden.clone() },
        });
        let (tx, mut rx) = mpsc::unbounded::<AssistantEvent>();
        let task = self.backend.ask_assistant(self.stack_id.clone(), self.lo, self.hi, thread_id, new_thread, retune, lines, question, role, move |event| {
            let _ = tx.unbounded_send(event);
        });
        // A block can leave the foreground and come back while the same turn streams.
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                let alive = this.update(cx, |this, cx| {
                    let background = block.as_deref().filter(|id| Some(*id) != this.walk_agent());
                    let pending = match background {
                        Some(id) => this.walk.as_mut().unwrap().background.get_mut(id),
                        None => this.pending.as_mut(),
                    };
                    let Some(pending) = pending else { return };
                    match event {
                        AssistantEvent::Delta { text } => pending.text.push_str(&text),
                        AssistantEvent::Text { text } => pending.text = text,
                        AssistantEvent::Context { name, waiting } => pending.waiting = waiting.then_some(name),
                        AssistantEvent::RepoRequest { request, open } => {
                            pending.requests.retain(|r| r.id != request.id);
                            if open {
                                pending.requests.push(request);
                            }
                            cx.notify();
                        }
                        AssistantEvent::Comment { outcome } => {
                            // The assistant changed the drafts mid-answer: show them right away.
                            let ok = outcome.error.is_none();
                            pending.comments.push(outcome);
                            if ok {
                                cx.emit(AssistantPanelEvent::DraftsChanged);
                            }
                        }
                        _ => {}
                    }
                    if background.is_none() {
                        this.follow_changed();
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let background = block.as_deref().filter(|id| Some(*id) != this.walk_agent());
                if let Some(id) = background {
                    this.walk.as_mut().unwrap().background.remove(id);
                }
                let first_plan = result.as_ref().is_ok_and(|t| t.plan.is_some() && !t.messages.last().is_some_and(|m| m.error))
                    && this.planner().and_then(|t| t.plan.as_ref()).is_none();
                match result {
                    Ok(thread) => {
                        if background.is_none() {
                            this.placeholder_stale = true;
                            let comments = thread.messages.last().map(|m| m.comments.clone()).unwrap_or_default();
                            this.note = (!comments.is_empty()).then(|| comments_note(&comments));
                            this.active = Some(thread.id.clone());
                        }
                        this.reconcile_plan(&thread, cx);
                        this.refresh_notes(&thread, cx);
                        this.threads.retain(|t| t.id != thread.id);
                        if !thread.agent_messages.is_empty() { this.sync_mail(cx); }
                        this.threads.push(thread);
                    }
                    Err(err) => this.note = Some(err),
                }
                cx.notify();
                if background.is_none() { this.pending = None; }
                if this.walk.is_some() { this.turn_finished(&turn, cx); } else { this.wake_agents(cx); }
                if background.is_some() { return; }
                if first_plan { this.prepare_ahead(0, cx); }
                // A list read while the answer was streaming lacks it.
                if this.walk.is_none() {
                    this.load_threads(cx);
                }
                // A download it waited for may have ended meanwhile.
                this.load_context(cx);
                this.follow_changed();
            });
        }).detach();
        if !foreground { return; }
        // The question just sent glides into view even if the conversation was scrolled up, and the
        // answer follows it.
        self.follow = Some(Follow { set: self.scroll.offset().y, dirty: true, scheduled: false });
        cx.notify();
    }

    fn start_sign_in(&mut self, provider: Provider, cx: &mut Context<Self>) {
        self.sign_in = Some(SignIn::Waiting(None));
        let (tx, mut rx) = mpsc::unbounded::<String>();
        let task = self.backend.sign_in_assistant(provider, move |url| {
            let _ = tx.unbounded_send(url);
        });
        cx.spawn(async move |this, cx| {
            while let Some(url) = rx.next().await {
                let _ = this.update(cx, |this, cx| {
                    this.sign_in = Some(SignIn::Waiting(Some(url)));
                    cx.notify();
                });
            }
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.sign_in = Some(match result {
                    Ok(()) => SignIn::Done,
                    Err(e) => SignIn::Failed(e),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn ask_again(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.active.as_ref().and_then(|id| self.threads.iter().find(|t| t.id == *id)).cloned() else { return };
        let Some(last) = thread.messages.iter().rev().find(|m| m.role != "assistant") else { return };
        if self.pending.is_some() {
            return;
        }
        self.sign_in = None;
        if last.role == "system" {
            self.ask("Automatic follow-up".into(), Vec::new(), (thread.provider, None, None), Turn::Mail(thread.id), cx);
            return;
        }
        // Its lines are marked in the gutter already.
        let lines = last.lines.iter().map(|s| (s.clone(), None)).collect();
        self.ask(last.text.clone(), lines, (thread.provider, thread.model.clone(), thread.effort.clone()), Turn::Question, cx);
    }

    fn delete(&mut self, id: String, cx: &mut Context<Self>) {
        let task = self.backend.delete_assistant_thread(id.clone());
        cx.background_executor().spawn(async move {
            let _ = task.await;
        })
        .detach();
        self.threads.retain(|t| t.id != id);
        self.active = None;
        self.follow = None;
        cx.notify();
    }

    /// References resolve to files of the diff (a bare name if only one file has it), or other
    /// files of the head, checked in batches (until a path's answer is back it isn't a link).
    fn code_refs(&self, cx: &mut Context<Self>) -> CodeRefs {
        let files = Rc::new(self.files.clone());
        let exists = Rc::new(self.exists.clone());
        let weak = cx.entity().downgrade();
        let resolve_weak = weak.clone();
        CodeRefs {
            resolve: Rc::new(move |r: &CodeRef| {
                let known = |path: &str| -> Option<String> {
                    if files.iter().any(|f| f == path) {
                        return Some(path.to_string());
                    }
                    let suffix = format!("/{path}");
                    let matches: Vec<&String> = files.iter().filter(|f| f.ends_with(&suffix)).collect();
                    (matches.len() == 1).then(|| matches[0].clone())
                };
                let stripped = r.path.strip_prefix("a/").or_else(|| r.path.strip_prefix("b/")).unwrap_or(&r.path).to_string();
                if let Some(path) = known(&r.path).or_else(|| known(&stripped)) {
                    return Some(CodeRef { path, ..r.clone() });
                }
                match exists.get(&r.path) {
                    Some(true) => Some(r.clone()),
                    Some(false) => None,
                    None => {
                        let path = r.path.clone();
                        let weak = resolve_weak.clone();
                        CHECKS.with(|c| c.borrow_mut().push((weak, path)));
                        None
                    }
                }
            }),
            open: Rc::new(move |r: &CodeRef, _: &mut Window, cx: &mut App| {
                let r = r.clone();
                let _ = weak.update(cx, |_, cx| cx.emit(AssistantPanelEvent::OpenRef(r)));
            }),
        }
    }

    /// Asks the backend which of the paths seen while rendering are files of the head.
    fn check_paths(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        let paths: Vec<String> = CHECKS.with(|c| {
            let mut c = c.borrow_mut();
            let (mine, rest): (Vec<_>, Vec<_>) = c.drain(..).partition(|(w, _)| w == &me);
            *c = rest;
            mine.into_iter().map(|(_, p)| p).collect()
        });
        let paths: Vec<String> = paths.into_iter().filter(|p| self.asked.insert(p.clone())).collect();
        if paths.is_empty() {
            return;
        }
        let task = self.backend.existing_files(self.stack_id.clone(), self.hi, paths.clone());
        cx.spawn(async move |this, cx| {
            if let Ok(found) = task.await {
                let _ = this.update(cx, |this, cx| {
                    for p in paths {
                        let there = found.contains(&p);
                        this.exists.insert(p, there);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn render_options(&self, cx: &mut Context<Self>) -> RenderOptions {
        let mut opts = crate::ui::markdown_options(&self.backend, cx);
        opts.refs = Some(self.code_refs(cx));
        opts.image = Some(crate::ui::image_resolver());
        opts
    }

    fn reload_advice(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let planner = self.planner()?;
        let session = self.session.upgrade()?;
        let state = session.read(cx);
        let new = state.newer.as_ref()?;
        let index = new.prs.iter().position(|p| Some(&p.number) == planner.prs.last())?;
        let revision = &new.snapshot.heads[index];
        let key = format!("walkthrough.{}.later", planner.id);
        if settings::get::<String>(cx, &key).as_ref() == Some(revision) { return None; }
        if planner.walkthrough_head.as_ref() == Some(revision) { return None; }
        let url = format!("https://github.com/{}/compare/{}...{}", planner.repo, planner.walkthrough_head.as_ref()?, revision);
        let revision = revision.clone();
        let p = palette(cx).clone();
        Some(div().flex().flex_col().p(u(10.)).gap(u(6.)).bg(p.bg_elevated).border_b_1().border_color(p.border)
            .child(div().font_weight(FontWeight::SEMIBOLD).child("New commits available"))
            .child(div().text_size(u(12.)).child("Load the latest version to check which blocks need another look."))
            .child(div().flex().flex_wrap().gap(u(6.))
                .child(button("Load latest", true, cx).id("walkthrough-load").on_click(cx.listener(move |_, _, _, cx| {
                    session.update(cx, |s, cx| s.load_newer(cx));
                })).test_support())
                .child(button("Later", false, cx).id("walkthrough-later").on_click(cx.listener(move |_, _, _, cx| {
                    settings::set(cx, &key, &revision);
                    cx.notify();
                })).test_support())
                .child(button("View changes ↗", false, cx).id("walkthrough-compare").on_click(cx.listener(move |this, _, _, cx| {
                    if let Err(e) = this.backend.open_url(url.clone()) { this.note = Some(e); cx.notify(); }
                })).test_support())).into_any_element())
    }

    fn agent_mail(&self, thread: &Thread, cx: &Context<Self>) -> Option<AnyElement> {
        let count = thread.agent_messages.len();
        if count == 0 { return None; }
        let p = palette(cx).clone();
        let index = self.expanded_mail.unwrap_or(count - 1).min(count - 1);
        let message = &thread.agent_messages[index];
        let sent = message.sender == thread.id;
        let peer = if sent { &message.recipient } else { &message.sender };
        let conversation = self.threads.iter().find(|t| t.id == *peer);
        let title: Option<String> = conversation.filter(|t| t.walkthrough.is_none()).and_then(|t| t.messages.first())
            .map(|m| m.text.lines().next().unwrap_or_default().chars().take(40).collect());
        let name = match conversation.and_then(|t| t.walkthrough.as_ref()) {
            Some(wispy_core::assistant::WalkthroughRole::Planner) => "Planner",
            Some(wispy_core::assistant::WalkthroughRole::Block { plan, index }) => &plan.blocks[*index].title,
            _ if peer.starts_with("revision:") => "New commits",
            _ if peer.starts_with("loaded:") => "Reload",
            _ if peer.starts_with("github:") => "GitHub review",
            _ => title.as_deref().unwrap_or("Assistant"),
        };
        let expanded = self.expanded_mail.is_some();
        let direction = if sent { "To" } else { "From" };
        Some(div().flex().flex_col().gap(u(4.)).text_size(u(12.))
            .child(div().id("agent-mail").text_color(p.accent).cursor_pointer().text_ellipsis()
                .child(format!("{}  {direction} {name} · {} of {count}", if expanded { "▾" } else { "▸" }, index + 1))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.expanded_mail = (!expanded).then_some(index);
                    cx.notify();
                })).test_support())
            .when(expanded, |d| d.child(message.text.clone())
                .when_some(message.original_text.clone(), |d, text| d.child(div().text_color(p.fg_muted).child(format!("Your request: {text}"))))
                .when_some(conversation.filter(|_| self.walk.is_none() && self.pending.is_none()), |d, peer| {
                    let id = peer.id.clone();
                    d.child(link_button("Open conversation", cx).id("agent-mail-peer")
                        .on_click(cx.listener(move |this, _, window, cx| this.pick("assistant-threads", id.clone(), window, cx))).test_support())
                })
                .child(div().flex().gap(u(6.)).children([("Previous", index.checked_sub(1)), ("Next", (index + 1 < count).then_some(index + 1))].into_iter().filter_map(|(label, target)| {
                    let target = target?;
                    Some(button(label, false, cx).id(label).on_click(cx.listener(move |this, _, _, cx| {
                        this.expanded_mail = Some(target);
                        cx.notify();
                    })))
                })))).into_any_element())
    }

    fn comment_cards(&self, id: &str, comments: &[CommentOutcome], cx: &Context<Self>) -> AnyElement {
        let p = palette(cx).clone();
        let session = self.session.upgrade();
        let drafts = session.as_ref().map(|s| s.read(cx).drafts.as_slice()).unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap(u(3.))
            .children(comments.iter().enumerate().map(|(i, c)| {
                let draft = c.draft.as_ref().and_then(|id| drafts.iter().find(|d| d.draft.id == *id));
                let (status, color) = match c.action {
                    _ if c.error.is_some() => ("Failed", p.del_fg),
                    CommentAction::Delete => ("Deleted", p.fg_muted),
                    _ if draft.is_none() => ("Closed", p.fg_muted),
                    CommentAction::Suggest if draft.is_some_and(|d| d.draft.is_pending()) => ("Accepted", p.add_fg),
                    CommentAction::Suggest => ("Suggested", p.accent),
                    CommentAction::SuggestResolve if draft.is_some_and(|d| !d.draft.is_pending()) => ("Suggest resolve", p.accent),
                    CommentAction::Resolve | CommentAction::SuggestResolve => ("Resolves on submit", p.add_fg),
                    CommentAction::Propose if draft.and_then(|d| d.draft.change.as_ref()).is_some_and(|change| Some(&change.id) == c.target.as_ref()) => ("Proposed", p.accent),
                    CommentAction::Propose => ("Closed", p.fg_muted),
                    CommentAction::Add => ("Draft added", p.add_fg),
                    CommentAction::Edit => ("Updated", p.add_fg),
                };
                let label = c.error.as_ref().or(c.label.as_ref()).or(c.path.as_ref()).or(c.target.as_ref()).cloned().unwrap_or_default();
                let short = label.rsplit('/').next().unwrap_or(&label).replace(" (whole file)", "").replace(" in #", " · #");
                div()
                    .id(SharedString::from(format!("comment-ref-{id}-{i}")))
                    .flex()
                    .items_center().gap(u(8.)).px(u(6.)).py(u(3.)).rounded(u(4.))
                    .bg(p.bg_elevated).text_size(u(12.))
                    .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(color).child(status))
                    .child(div().flex_1().min_w_0().text_color(p.fg_muted)
                        .when(c.error.is_none(), |d| d.font_family(crate::ui::mono_family(cx)).text_ellipsis())
                        .child(if c.error.is_some() { label.clone() } else { short }))
                    .when_some(draft, |d, shown| {
                        let id = shown.draft.id.clone();
                        d.cursor_pointer().hover(|d| d.bg(p.selection)).child("↗")
                            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx))
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(AssistantPanelEvent::OpenComment(id.clone()))))
                    })
                    .test_support()
            }))
            .into_any_element()
    }

    fn dropdown(&self, id: &'static str, label: String, options: Vec<(String, String)>, enabled: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx).clone();
        let menu = self.menus.get(id).filter(|_| enabled);
        let selected = options.iter().position(|(_, text)| *text == label);
        let (values, labels): (Vec<String>, Vec<SharedString>) = options.into_iter().map(|(v, t)| (v, t.into())).unzip();
        div()
            .id(id)
            .relative()
            .px(u(8.))
            .py(u(3.))
            .rounded(u(4.))
            .border_1()
            .border_color(p.border)
            .bg(p.bg_elevated)
            .text_size(u(12.))
            .when(!enabled, |d| d.opacity(0.6))
            .when(enabled, |d| d.cursor_pointer())
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .child(format!("{label} ▾"))
            .on_click(cx.listener(move |this, _, window, cx| {
                if !enabled {
                    return;
                }
                let values = values.clone();
                this.menus.toggle(
                    id,
                    labels.clone(),
                    selected,
                    |this: &mut Self| &mut this.menus,
                    move |this, i, window, cx| {
                        if let Some(value) = values.get(i) {
                            this.pick(id, value.clone(), window, cx);
                        }
                    },
                    window,
                    cx,
                );
                cx.notify();
            }))
            .when_some(menu, |d, menu| d.child(deferred(anchored().child(div().mt(u(20.)).child(menu)))))
            .test_support()
            .into_any_element()
    }

    /// The conversation changed while following the answer.
    fn follow_changed(&mut self) {
        if let Some(follow) = &mut self.follow {
            follow.dirty = true;
        }
    }

    /// The conversation body's child holding the latest question: the pending one while it's being
    /// answered (the last child), then the thread's last question — the same child index, so the
    /// glide carries on across the answer's completion.
    fn question_child(&self) -> Option<usize> {
        let thread = self.active.as_ref().and_then(|id| self.threads.iter().find(|t| t.id == *id));
        let messages = thread.map_or(0, |t| t.messages.len());
        if self.pending.as_ref().is_some_and(|pd| pd.thread_id == self.active) {
            return Some(messages);
        }
        thread?.messages.iter().rposition(|m| m.role == "user")
    }

    /// One frame of following the answer: glides towards the bottom, but no further than the latest
    /// question at the top, so a long answer never pushes its question out of view. Ends once the
    /// answer is in and the glide has arrived, or as soon as the reader scrolls themselves.
    fn follow_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(follow) = &mut self.follow else { return };
        follow.scheduled = false;
        follow.dirty = false;
        let set = follow.set;
        let current = self.scroll.offset().y;
        let max = self.scroll.max_offset().y;
        // The reader scrolled (wheel, scrollbar, keys) — unless layout only clamped the offset
        // because the content got shorter.
        let clamped = set < current && (current + max).abs() < px(0.5);
        if (current - set).abs() > px(0.5) && !clamped {
            self.follow = None;
            return;
        }
        // Child bounds are where the children are laid out, before scrolling.
        let anchored = self.question_child().and_then(|ix| Some((self.scroll.bounds_for_item(0)?, self.scroll.bounds_for_item(ix)?)));
        let Some((first, question)) = anchored else {
            // Not laid out (yet): the next render tries again.
            if self.pending.is_none() {
                self.follow = None;
            }
            return;
        };
        let target = (-max).max(first.top() - question.top()).min(px(0.));
        let distance = target - current;
        // Most of the way in a few frames, but never more than a tenth of the panel per frame.
        let cap = self.scroll.bounds().size.height.max(px(100.)) / 10.;
        let magnitude = distance.abs().min(cap).min((distance.abs() * 0.2).max(px(2.)));
        let next = if distance.abs() < px(0.5) { target } else if distance < px(0.) { current - magnitude } else { current + magnitude };
        let Some(follow) = &mut self.follow else { return };
        if next != current {
            self.scroll.set_offset(gpui_kit::point(self.scroll.offset().x, next));
            follow.set = next;
            follow.scheduled = true;
            cx.on_next_frame(window, |this, window, cx| this.follow_step(window, cx));
            cx.notify();
        } else if self.pending.is_none() {
            self.follow = None;
        }
    }

    fn pick(&mut self, menu: &str, value: String, window: &mut Window, cx: &mut Context<Self>) {
        match menu {
            "assistant-threads" => {
                self.resume = false;
                self.show_thread((!value.is_empty()).then_some(value), cx);
                self.update_placeholder(window, cx);
                self.question.update(cx, |q, cx| q.focus(window, cx));
            }
            _ => {}
        }
        cx.notify();
    }
}

/// Text shown as is (a question, an error, a URL), selectable.
fn plain_text(id: SharedString, text: &str, opts: &RenderOptions) -> AnyElement {
    let html: String = crate::logic::file_refs::escape_html(text).replace('\n', "<br>");
    crate::markdown::html(id, &format!("<p>{html}</p>"), opts)
}

thread_local! {
    /// Paths seen while rendering answers that need an existence check.
    static CHECKS: std::cell::RefCell<Vec<(gpui_kit::WeakEntity<AssistantPanel>, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// "Added 2 draft comments · updated 1 · 1 failed"
fn comments_note(comments: &[CommentOutcome]) -> String {
    let count = |action: CommentAction| comments.iter().filter(|c| c.error.is_none() && c.action == action).count();
    let mut parts: Vec<String> = Vec::new();
    for (verb, action) in [("Added", CommentAction::Add), ("Updated", CommentAction::Edit), ("Deleted", CommentAction::Delete)] {
        let n = count(action);
        if n == 0 {
            continue;
        }
        if parts.is_empty() {
            parts.push(format!("{verb} {n} draft comment{}", if n == 1 { "" } else { "s" }));
        } else {
            parts.push(format!("{} {n}", verb.to_lowercase()));
        }
    }
    let suggested = count(CommentAction::Suggest);
    if suggested > 0 {
        parts.push(format!("Suggested {suggested} comment{}", if suggested == 1 { "" } else { "s" }));
    }
    let proposed = count(CommentAction::Propose);
    if proposed > 0 {
        parts.push(format!("Proposed {proposed} change{}", if proposed == 1 { "" } else { "s" }));
    }
    for (action, label) in [(CommentAction::Resolve, "to resolve on submit"), (CommentAction::SuggestResolve, "suggested for resolution")] {
        let n = count(action);
        if n > 0 { parts.push(format!("{n} thread{} {label}", if n == 1 { "" } else { "s" })); }
    }
    let failed = comments.iter().filter(|c| c.error.is_some()).count();
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    parts.join(" · ")
}

impl Focusable for AssistantPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl AssistantPanel {
    fn panel_tabs(&self, cx: &Context<Self>) -> gpui_kit::Div {
        let p = palette(cx).clone();
        let walking = self.walk.is_some();
        let detached = self.detached;
        let progress = self.session.upgrade().and_then(|s| s.read(cx).repo())
            .and_then(|repo| settings::get::<String>(cx, &format!("walkthrough.progress.{repo}{:?}", self.view_prs)));
        let label = progress.map_or_else(|| "Walkthrough".to_string(), |p| format!("Walkthrough {p}"));
        div().flex().flex_none().items_center().gap(u(4.)).px(u(8.)).pt(u(6.))
            .children([("assistant-tab", "Assistant".to_string(), !walking), ("walkthrough-button", label, walking)].into_iter().map(|(id, name, current)| {
                div().id(id).min_w(px(0.)).text_ellipsis().text_size(u(12.)).px(u(8.)).py(u(4.)).rounded(u(5.)).child(name)
                    .when(current, |d| d.bg(p.selection).font_weight(FontWeight::SEMIBOLD))
                    .when(!current, |d| d.text_color(p.fg_muted).cursor_pointer().hover(|d| d.bg(p.bg_elevated))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(AssistantPanelEvent::SwitchPanel))))
                    .test_support()
            }))
            .child(div().flex_1())
            .child(if detached {
                icon_button("assistant-dock", "panel-right", "Dock", cx)
            } else {
                icon_button("assistant-detach", "picture-in-picture-2", "Pop out", cx)
            }.on_click(cx.listener(move |_, _, _, cx| cx.emit(if detached { AssistantPanelEvent::Dock } else { AssistantPanelEvent::Detach }))).test_support())
            .when(!detached, |d| d.child(icon_button(if walking { "walkthrough-close" } else { "assistant-close" }, "close", "Close", cx)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(AssistantPanelEvent::Close))).test_support()))
    }
}

impl Render for AssistantPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx).clone();
        if std::mem::take(&mut self.placeholder_stale) {
            self.update_placeholder(window, cx);
        }
        // A change to the conversation (a delta, the finished answer) moves the glide on once laid out.
        if let Some(follow) = self.follow.as_mut().filter(|f| f.dirty && !f.scheduled) {
            follow.scheduled = true;
            cx.on_next_frame(window, |this, window, cx| this.follow_step(window, cx));
        }
        let opts = self.render_options(cx);
        if let Some(history) = self.walk_history(&opts, cx) { return history; }
        let active = self.active.as_ref().and_then(|id| self.threads.iter().find(|t| t.id == *id)).cloned();
        let messages: Vec<AnyElement> = active
            .as_ref()
            .map(|t| {
                let last = t.messages.len().saturating_sub(1);
                t.messages
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        // Keep the child index used by the scroll follower, but hide the automatic kickoff.
                        if i == 0 && self.walk.is_some() { return div().into_any_element(); }
                        if m.role == "system" { return div().text_color(p.fg_muted).text_size(u(12.)).child("Automatic follow-up").into_any_element(); }
                        let body = if m.role == "assistant" && !m.error {
                            crate::markdown::markdown(SharedString::from(format!("msg-{}-{i}", t.id)), &m.text, false, &opts)
                        } else {
                            // Plain text, selectable like the answers.
                            plain_text(SharedString::from(format!("msg-{}-{i}", t.id)), &m.text, &opts)
                        };
                        let sign_in = m.sign_in && i == last && self.pending.is_none();
                        div()
                            .flex()
                            .flex_col()
                            .gap(u(6.))
                            .p(u(10.))
                            .rounded(u(6.))
                            .when(m.role == "user", |d| d.bg(p.selection.opacity(0.5)))
                            .when(m.error, |d| d.text_color(p.del_fg))
                            .when(!m.lines.is_empty(), |d| d.child(asked_lines(&m.lines, cx)))
                            .child(body)
                            .when(!m.comments.is_empty(), |d| d.child(self.comment_cards(&format!("{}-{i}", t.id), &m.comments, cx)))
                            .when(sign_in, |d| d.child(self.render_sign_in(t.provider, cx)))
                            .when(self.walk.is_some() && m.error && !sign_in && i == last && self.pending.is_none(), |d| {
                                d.child(button(if m.text == "Interrupted" { "Resume" } else { "Retry" }, false, cx).id("walkthrough-retry")
                                    .on_click(cx.listener(|this, _, _, cx| this.ask_again(cx))).test_support())
                                    .when(t.session.is_some(), |d| d.child(button("Retry in fresh session", false, cx).id("walkthrough-fresh")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let Some(id) = this.active.clone() else { return };
                                            let task = this.backend.reset_walkthrough_session(id.clone());
                                            cx.spawn(async move |this, cx| {
                                                let result = task.await;
                                                let _ = this.update(cx, |this, cx| {
                                                    if this.active.as_ref() != Some(&id) { return; }
                                                    match result {
                                                        Ok(()) => this.ask_again(cx),
                                                        Err(error) => { this.note = Some(error); cx.notify(); }
                                                    }
                                                });
                                            }).detach();
                                        })).test_support()))
                            })
                            .into_any_element()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let pending = self.pending.as_ref().filter(|pd| pd.thread_id == self.active).map(|pd| {
            let answer = if pd.text.is_empty() {
                div().text_color(p.fg_muted).child("Thinking…").into_any_element()
            } else {
                crate::markdown::markdown("streaming", &pd.text, false, &opts)
            };
            let waiting = pd.waiting.as_ref().map(|name| {
                div().id("assistant-waiting").text_size(u(12.)).text_color(p.fg_muted).child(format!("Waiting for {name} to download…")).test_support()
            });
            div()
                .flex()
                .flex_col()
                .gap(u(8.))
                .when(self.walk.is_none() || pd.thread_id.is_some(), |d| d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(u(6.))
                        .p(u(10.))
                        .rounded(u(6.))
                        .bg(p.selection.opacity(0.5))
                        .when(!pd.lines.is_empty(), |d| d.child(asked_lines(&pd.lines, cx)))
                        .child(plain_text("pending-question".into(), &pd.question, &opts)),
                ))
                .child(
                    div()
                        .p(u(10.))
                        .flex()
                        .flex_col()
                        .gap(u(6.))
                        .child(answer)
                        .children(waiting)
                        .children(pd.requests.iter().enumerate().map(|(i, request)| self.render_request(i, request, cx)))
                        .when(!pd.comments.is_empty(), |d| d.child(self.comment_cards("pending", &pd.comments, cx))),
                )
        });
        let about = self.view_label.clone();
        let empty_hint = if self.attached.is_empty() {
            format!("Ask about {}. Select code and press a to ask about specific lines.", self.view_label)
        } else {
            "Ask about the attached lines.".to_string()
        };
        let thread_options: Vec<(String, String)> = std::iter::once((String::new(), "New conversation".to_string()))
            .chain(self.threads.iter().map(|t| (t.id.clone(), t.messages.first().map(|m| m.text.chars().take(40).collect()).unwrap_or_else(|| "…".into()))))
            .collect();
        let thread_label = active.as_ref().and_then(|t| t.messages.first()).map(|m| m.text.chars().take(40).collect()).unwrap_or_else(|| "New conversation".to_string());
        let fresh = active.is_none();
        let busy = self.pending.is_some();
        let walking = self.walk.is_some();
        let delete_id = active.as_ref().filter(|_| !walking).map(|t| t.id.clone());
        let detached = self.detached;
        let el = div()
            .key_context(if self.in_block() { "Assistant WalkBlock" } else if walking { "Assistant WalkOverview" } else { "Assistant" })
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.move_block(1, false, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.move_block(-1, false, cx)))
            .on_action(cx.listener(|this, _: &OpenBlock, _, cx| this.move_block(0, true, cx)))
            .on_action(cx.listener(|this, _: &NextBlock, _, cx| this.move_block(1, true, cx)))
            .on_action(cx.listener(|this, _: &PreviousBlock, _, cx| this.move_block(-1, true, cx)))
            .on_action(cx.listener(|this, _: &NextLocation, _, cx| this.step_location(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousLocation, _, cx| this.step_location(-1, cx)))
            .on_action(cx.listener(|this, _: &ReviewNext, _, cx| this.finish_block(false, true, cx)))
            // Its own window is closed with the window's button, not Escape.
            .on_action(cx.listener(|this, _: &CloseAssistant, _, cx| {
                if this.in_block() {
                    this.walk_overview(cx);
                } else if !this.detached {
                    cx.emit(AssistantPanelEvent::Close)
                }
            }))
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Escape, window, cx| {
                cx.stop_propagation();
                // An open menu closes first.
                if this.picker_open {
                    this.picker_open = false;
                    cx.notify();
                } else if this.menus.is_open() {
                    this.menus.close(window, cx);
                    cx.notify();
                } else if this.in_block() {
                    this.walk_overview(cx);
                } else if !this.detached {
                    cx.emit(AssistantPanelEvent::Close)
                }
            }))
            .relative()
            .map(|d| if detached { d.flex_1().min_h(px(0.)).w_full() } else { d.flex_none().w(u(self.width)).h_full().border_l_1() })
            .flex()
            .flex_col()
            .bg(p.bg_sidebar)
            .border_color(p.border)
            .font_family(crate::ui::sans_family(cx))
            .text_size(u(13.))
            .child(self.panel_tabs(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(u(4.))
                    .p(u(8.))
                    .border_b_1()
                    .border_color(p.border)
                    .when(walking, |d| d.child(self.walk_header(cx)))
                    .when(!walking, |d| d.child(div().flex_1().min_w(px(0.)).child(self.dropdown("assistant-threads", thread_label, thread_options, true, cx))))
                    .when(!walking && !fresh, |d| {
                        d.child(icon_button("assistant-new", "plus", "New thread", cx).on_click(cx.listener(|this, _, window, cx| {
                            this.resume = false;
                            this.show_thread(None, cx);
                            this.update_placeholder(window, cx);
                            this.focus_question(window, cx);
                        })).test_support())
                    })
                    .when_some(delete_id, |d, id| d.child(icon_button("assistant-delete", "trash", "Delete thread", cx).on_click(cx.listener(move |this, _, _, cx| this.delete(id.clone(), cx))).test_support())),
            )
            .when(walking, |d| d.children(self.reload_advice(cx)))
            .when(walking && !self.in_block(), |d| d.child(self.walk_controls(&opts, cx)))
            .child(
                div().relative().flex_1().min_h(px(0.)).flex().flex_col().child(
                div()
                    .id("assistant-body")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(u(10.))
                    .flex()
                    .flex_col()
                    .gap(u(8.))
                    .children(messages)
                    .children(pending)
                    .children(active.as_ref().and_then(|t| self.agent_mail(t, cx)))
                    .when(!walking && fresh && self.pending.is_none(), |d| d.child(div().text_color(p.fg_muted).child(empty_hint))),
                )
                .child(gpui_kit::base::Scrollbar::vertical(&self.scroll))
                .when(self.in_block(), |chat| self.block_split(chat, &opts, cx)),
            )
            .when_some(self.note.clone(), |d, note| d.child(div().px(u(10.)).py(u(4.)).text_size(u(12.)).text_color(p.fg_muted).child(note)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(u(6.))
                    .p(u(8.))
                    .border_t_1()
                    .border_color(p.border)
                    .when(fresh && self.attached.is_empty(), |d| d.child(div().text_size(u(11.)).text_color(p.fg_muted).child(about)))
                    .when(!self.attached.is_empty(), |d| d.child(self.render_attached(cx)))
                    .children(self.render_context(cx))
                    .when(!walking || !fresh || busy, |d| d.child(self.render_composer(busy, cx))),
            );
        self.check_paths(cx);
        el.into_any_element()
    }
}

/// The lines a question was asked about, above it.
fn asked_lines(lines: &[Selection], cx: &App) -> AnyElement {
    let p = palette(cx).clone();
    div()
        .flex()
        .flex_wrap()
        .gap(u(6.))
        .text_size(u(11.))
        .font_family(crate::ui::mono_family(cx))
        .text_color(p.fg_muted)
        .children(lines.iter().map(lines_label))
        .into_any_element()
}

impl AssistantPanel {
    /// The lines attached to the next question: each jumps to its lines, × takes it off.
    fn render_attached(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx).clone();
        div()
            .id("assistant-attached")
            .flex()
            .flex_wrap()
            .gap(u(6.))
            .children(self.attached.iter().enumerate().map(|(i, (s, _))| {
                let target = CodeRef { path: s.path.clone(), line: s.head_start, end: s.head_end.filter(|e| Some(*e) != s.head_start) };
                div()
                    .flex()
                    .items_center()
                    .gap(u(6.))
                    .px(u(8.))
                    .py(u(2.))
                    .rounded(u(6.))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.bg_elevated)
                    .text_size(u(11.))
                    .child(
                        div()
                            .id(SharedString::from(format!("assistant-lines-{i}")))
                            .font_family(crate::ui::mono_family(cx))
                            .cursor_pointer()
                            .child(lines_label(s))
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(AssistantPanelEvent::OpenRef(target.clone())))),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("assistant-unattach-{i}")))
                            .text_color(p.fg_muted)
                            .cursor_pointer()
                            .hover(|d| d.text_color(p.fg))
                            .child("×")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if i < this.attached.len() {
                                    this.attached.remove(i);
                                }
                                this.focus_question(window, cx);
                                cx.notify();
                            }))
                            .test_support(),
                    )
            }))
            .into_any_element()
    }

    /// The other repositories the reviewer let the assistant read, a quiet line above the
    /// question: each name, how far its download is, in its tooltip which commit it's at, and a ×
    /// that forgets it.
    fn render_context(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let overview = self.context.as_ref().filter(|o| !o.contexts.is_empty())?;
        let p = palette(cx).clone();
        let entries = overview.contexts.iter().enumerate().map(|(i, status)| {
            let entry = &status.entry;
            let (suffix, tip) = match &status.state {
                ContextState::Ready { commit, .. } => (String::new(), format!("{} · {}", entry.label(), &commit[..commit.len().min(12)])),
                ContextState::Fetching | ContextState::Missing => (" (downloading…)".to_string(), format!("{} · downloading", entry.label())),
                ContextState::Failed { error } => (" (unavailable)".to_string(), format!("{} · {error}", entry.label())),
            };
            let tip = format!("{tip}\nAllowed by you for this repository's reviews");
            let name = entry.name.clone();
            let forget = div()
                .id(SharedString::from(format!("assistant-context-forget-{i}")))
                .px(u(2.))
                .cursor_pointer()
                .hover(|d| d.text_color(p.fg))
                .child("×")
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Don't let the assistant read it any more").build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| this.forget_context(name.clone(), cx)))
                .test_support();
            div()
                .flex()
                .items_center()
                .child(
                    div()
                        .id(SharedString::from(format!("assistant-context-{i}")))
                        .when(matches!(status.state, ContextState::Failed { .. }), |d| d.text_color(p.del_fg))
                        .child(format!("{}{suffix}", entry.name))
                        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                        .test_support(),
                )
                .child(forget)
        });
        let mut names = div().flex().flex_wrap().gap(u(4.));
        for (i, entry) in entries.enumerate() {
            if i > 0 {
                names = names.child(div().child("·"));
            }
            names = names.child(entry);
        }
        Some(
            div()
                .id("assistant-context")
                .flex()
                .flex_col()
                .gap(u(2.))
                .px(u(2.))
                .text_size(u(11.))
                .text_color(p.fg_muted)
                .child(div().flex().gap(u(4.)).child("Context:").child(names))
                .test_support()
                .into_any_element(),
        )
    }

    /// The assistant's request to read another repository: what and why, Allow / Don't allow.
    fn render_request(&self, i: usize, request: &RepoRequest, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx).clone();
        let entry = &request.entry;
        let paths = match entry.paths.is_empty() {
            true => String::new(),
            false => format!(" (only {})", entry.paths.join(", ")),
        };
        let (allow, deny) = (request.id.clone(), request.id.clone());
        div()
            .id(SharedString::from(format!("assistant-request-{i}")))
            .flex()
            .flex_col()
            .gap(u(6.))
            .p(u(8.))
            .rounded(u(6.))
            .border_1()
            .border_color(p.accent)
            .text_size(u(12.))
            .child(div().child(format!("The assistant asks to read {}{paths}.", entry.label())))
            .when(!request.reason.is_empty(), |d| d.child(div().text_color(p.fg_muted).child(request.reason.clone())))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(u(8.))
                    .child(
                        button("Allow", true, cx)
                            .id(SharedString::from(format!("assistant-request-allow-{i}")))
                            .on_click(cx.listener(move |this, _, _, cx| this.answer_request(&allow, true, cx)))
                            .test_support(),
                    )
                    .child(
                        button("Don't allow", false, cx)
                            .id(SharedString::from(format!("assistant-request-deny-{i}")))
                            .on_click(cx.listener(move |this, _, _, cx| this.answer_request(&deny, false, cx)))
                            .test_support(),
                    )
                    .child(div().text_size(u(11.)).text_color(p.fg_muted).child("Stays readable in this repository's reviews")),
            )
            .test_support()
            .into_any_element()
    }

    /// The question box as one card: the text, then the agent / model / effort chip and send.
    fn render_composer(&mut self, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx).clone();
        let (provider, model, effort) = self.choice();
        let empty = self.question.read(cx).value().trim().is_empty();
        let part = |text: String, set: bool| div().text_color(if set { p.fg } else { p.fg_muted }).child(text);
        let chip = div()
            .id("assistant-agent")
            .flex()
            .items_center()
            .gap(u(5.))
            .px(u(8.))
            .py(u(3.))
            .rounded(u(6.))
            .text_size(u(12.))
            .cursor_pointer()
            .when(self.picker_open, |d| d.bg(p.selection))
            .hover(|d| d.bg(p.selection))
            .when(!self.picker_open, |d| d.tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Agent, model and reasoning effort").build(window, cx)))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_picker(window, cx)))
            .child(div().size(u(7.)).rounded_full().bg(if provider == Provider::Claude { p.pr(1) } else { p.add_fg }))
            .child(div().text_color(p.fg).child(provider_name(provider)))
            .child(div().text_color(p.fg_muted).child("·"))
            .child(part(if model.is_empty() { "default model".into() } else if provider == Provider::Claude { self.claude_label(&model) } else { model.clone() }, !model.is_empty()))
            .child(div().text_color(p.fg_muted).child("·"))
            .child(part(if effort.is_empty() { "default effort".into() } else { effort.clone() }, !effort.is_empty()))
            .child(div().text_color(p.fg_muted).child("▾"))
            .test_support();
        let send = div()
            .id("assistant-send")
            .size(u(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(p.accent)
            .text_color(p.bg_elevated)
            .font_weight(gpui_kit::FontWeight::BOLD)
            .child(if busy { "…" } else { "↑" })
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Ask (↵)").build(window, cx))
            .map(|d| if busy || empty { d.opacity(0.4).cursor_default() } else { d.cursor_pointer() })
            .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)));
        div()
            .flex()
            .flex_col()
            .rounded(u(10.))
            .border_1()
            .border_color(p.border)
            .bg(p.bg_elevated)
            .child(div().px(u(4.)).pt(u(2.)).child(Textarea::new(&self.question).appearance(false)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(u(6.))
                    .px(u(6.))
                    .pb(u(6.))
                    .child(div().flex_1())
                    .child(div().relative().child(chip).when(self.picker_open, |d| d.child(self.render_picker(cx))))
                    .child(send),
            )
            .into_any_element()
    }

    /// The agent / model / effort popup, above the chip. A conversation keeps its agent (only the
    /// CLI that started a session can resume it); model and effort apply to its next turns.
    fn render_picker(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx).clone();
        let (provider, model, effort) = self.choice();
        let locked = self.active.is_some();
        let heading = |text: &'static str| div().px(u(10.)).pt(u(8.)).pb(u(4.)).text_size(u(11.)).text_color(p.fg_muted).child(text);
        let row = |id: SharedString, label: String, on: bool, enabled: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(u(8.))
                .mx(u(4.))
                .px(u(8.))
                .py(u(4.))
                .rounded(u(5.))
                .text_size(u(12.))
                .map(|d| if enabled { d.cursor_pointer().hover(|d| d.bg(p.selection)) } else { d.opacity(0.45) })
                .child(div().flex_1().min_w(px(0.)).child(label))
                .child(div().w(u(12.)).text_color(p.accent).child(if on { "✓" } else { "" }))
        };
        let agents = [(Provider::Claude, "Claude Code"), (Provider::Codex, "Codex")].into_iter().map(|(which, name)| {
            let enabled = !locked || which == provider;
            row(SharedString::from(format!("agent-{}", provider_id(which))), name.to_string(), which == provider, enabled).on_click(cx.listener(move |this, _, window, cx| {
                if this.active.is_none() && this.provider != which {
                    this.change_provider(which, window, cx);
                }
                this.focus_question(window, cx);
            }))
        });
        let models: Vec<AnyElement> = if provider == Provider::Claude {
            let mut choices: Vec<(String, String)> = CLAUDE_MODELS.iter()
                .map(|m| (m.to_string(), self.claude_label(m)))
                .collect();
            // Mythos only for accounts Claude Code offers it to.
            let discovered = self.claude_models.as_deref();
            if let Some(mythos) = discovered.and_then(wispy_core::assistant::mythos) {
                choices.push((mythos.model.clone(), mythos.display_name.clone()));
            }
            if !model.is_empty() && !choices.iter().any(|(value, _)| *value == model) {
                let label = if discovered.is_some_and(|ms| !ms.iter().any(|m| m.model == model)) { format!("{model} (unavailable)") } else { self.claude_label(&model) };
                choices.push((model.clone(), label));
            }
            choices.into_iter().map(|(value, label)| {
                row(SharedString::from(format!("model-{value}")), label, model == value, true)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_model(value.clone(), cx);
                        this.focus_question(window, cx);
                    }))
                    .test_support()
                    .into_any_element()
            }).collect()
        } else {
            let mut choices = vec![(String::new(), "Default".to_string())];
            choices.extend(self.codex_models.iter().map(|m| (m.model.clone(), m.display_name.clone())));
            // Keep saved choices visible so an unavailable model can be replaced with Default.
            if !model.is_empty() && !choices.iter().any(|(value, _)| *value == model) {
                choices.push((model.clone(), format!("{model} (unavailable)")));
            }
            let mut rows: Vec<AnyElement> = choices.into_iter().map(|(value, label)| {
                row(SharedString::from(format!("model-{value}")), label, model == value, true)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_model(value.clone(), cx);
                        this.focus_question(window, cx);
                    })).test_support().into_any_element()
            }).collect();
            if self.models_loading {
                rows.push(div().px(u(12.)).text_size(u(11.)).text_color(p.fg_muted).child("Loading models…").into_any_element());
            } else if let Some(error) = &self.models_error {
                rows.push(div().px(u(12.)).text_size(u(11.)).text_color(p.fg_muted).child(error.clone()).into_any_element());
            } else if self.codex_models.is_empty() {
                rows.push(div().px(u(12.)).text_size(u(11.)).text_color(p.fg_muted).child("No models available").into_any_element());
            }
            rows
        };
        let efforts = if provider == Provider::Claude { CLAUDE_EFFORTS.iter().map(|e| e.to_string()).collect() } else { self.codex_efforts(&model) };
        let efforts = efforts.into_iter().map(|e| {
            let value = e.to_string();
            let label = match e.as_str() {
                "" => "Default".to_string(),
                "xhigh" => "Extra high".to_string(),
                e => capitalize(e),
            };
            row(SharedString::from(format!("effort-{e}")), label, effort == e, true).on_click(cx.listener(move |this, _, window, cx| {
                this.set_effort(value.clone(), cx);
                this.focus_question(window, cx);
            })).test_support()
        });
        gpui_kit::deferred(
            div().absolute().right_0().bottom(gpui_kit::relative(1.)).mb(u(6.)).child(
                div()
                    .id("assistant-picker")
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.picker_open = false;
                        cx.notify();
                    }))
                    .w(u(340.))
                    .flex()
                    .rounded(u(10.))
                    .border_1()
                    .border_color(p.floating_border.unwrap_or(p.border))
                    .bg(p.bg_elevated)
                    .when(p.shadows, |d| d.shadow_lg())
                    .pb(u(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(heading("Agent"))
                            .children(agents)
                            .when(locked, |d| d.child(div().px(u(12.)).pt(u(2.)).text_size(u(11.)).text_color(p.fg_muted).child("Fixed for this conversation")))
                            .child(heading("Model"))
                            .child(div().id("assistant-models").max_h(u(280.)).overflow_y_scroll().children(models)),
                    )
                    .child(
                        div()
                            .w(u(130.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .border_l_1()
                            .border_color(p.border)
                            .child(heading("Reasoning"))
                            .children(efforts)
                            .child(heading("Use for new…"))
                            .children([("walkthrough.planner", "Planners"), ("walkthrough.block", "Blocks")].into_iter().map(|(key, label)| {
                                let selected = settings::get(cx, key) == Some(self.choice());
                                row(key.into(), label.into(), selected, true).on_click(cx.listener(move |this, _, _, cx| {
                                    settings::set(cx, key, (!selected).then(|| this.choice()));
                                    cx.notify();
                                })).test_support()
                            })),
                    ),
            ),
        )
        .with_priority(1)
        .into_any_element()
    }

    fn render_sign_in(&self, provider: Provider, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx).clone();
        let row = div().flex().items_center().gap(u(8.)).text_size(u(12.));
        match &self.sign_in {
            None => row
                .child(button(format!("Sign in to {} again", provider_name(provider)), true, cx).id("assistant-sign-in").on_click(cx.listener(move |this, _, _, cx| this.start_sign_in(provider, cx))).test_support())
                .into_any_element(),
            Some(SignIn::Waiting(url)) => row
                .child(if url.is_some() { "Finish signing in in your browser…" } else { "Starting sign-in…" })
                .when_some(url.clone(), |d, url| d.child(div().text_color(p.fg_muted).child(plain_text("sign-in-url".into(), &url, &crate::ui::markdown_options(&self.backend, cx)))))
                .into_any_element(),
            Some(SignIn::Done) => row
                .child("Signed in.")
                .child(button("Ask again", true, cx).id("assistant-ask-again").on_click(cx.listener(|this, _, _, cx| this.ask_again(cx))).test_support())
                .into_any_element(),
            Some(SignIn::Failed(message)) => row
                .child(div().text_color(p.del_fg).child(message.clone()))
                .child(link_button("try again", cx).id("assistant-retry-sign-in").on_click(cx.listener(move |this, _, _, cx| this.start_sign_in(provider, cx))))
                .into_any_element(),
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}
