//! A range's walkthrough uses the same streaming chat, model picker and review tools as Assistant.
use super::*;
use gpui_kit::component::input::{self, Input, InputState};
use wispy_core::assistant::{Impact, WalkthroughBlock, WalkthroughLocation, WalkthroughPlan, WalkthroughRole};
use wispy_core::drafts::DraftStatus;
use wispy_core::github::Side;

#[derive(Clone, Copy, PartialEq)]
enum Filter { All, Remaining, Attention }

// The panel can move between windows. Keep the query on the panel but the input
// (including its focus and caret subscriptions) in the window rendering it.
#[derive(IntoElement)]
struct BlockSearch(Entity<AssistantPanel>);

impl RenderOnce for BlockSearch {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(("block-search", self.0.entity_id()), cx, |window, cx| {
            let query = self.0.read(cx).walk.as_ref().unwrap().query.clone();
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search titles and paths"));
            input.update(cx, |s, cx| s.set_value(query, window, cx));
            let sub = cx.subscribe(&input, move |_, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    self.0.update(cx, |panel, cx| {
                        panel.walk.as_mut().unwrap().query = input.read(cx).value().to_string();
                        panel.reset_selection(cx);
                    });
                }
            });
            (input, sub)
        });
        Input::new(&state.read(cx).0)
    }
}

pub(super) struct Walk {
    pub(super) role: WalkthroughRole,
    head: String,
    loading: bool,
    start: bool,
    selected: usize,
    query: String,
    filter: Filter,
    block_id: Option<String>,
    location: usize,
    scroll: gpui_kit::UniformListScrollHandle,
    reviewed: HashSet<String>,
    changed: HashSet<String>,
    checking: HashSet<String>,
    history: Vec<Thread>,
    history_index: Option<usize>,
    finding_index: Option<usize>,
    activity: Option<i64>,
    confirm_regenerate: bool,
    skipped: HashSet<String>,
    opened: HashSet<String>,
    paused: bool,
    attempted: HashMap<String, i64>,
    preparing: HashSet<usize>,
    pub(super) background: HashMap<String, Pending>,
    queue: std::collections::VecDeque<usize>,
}

impl Walk {
    fn apply_assessments(&mut self, planner: &Thread, threads: &[Thread], cx: &mut App) {
        let key = format!("walkthrough.{}", planner.id);
        // An unfinished check on an older head cannot be cleared by a later cosmetic patch.
        if settings::get::<String>(cx, &format!("{key}.head")).as_ref() != Some(&self.head) {
            self.changed.extend(self.checking.drain());
            settings::set(cx, &format!("{key}.head"), &self.head);
        }
        for id in &planner.changed_blocks {
            if settings::get::<String>(cx, &format!("walkthrough.{id}.decision")).as_ref() == Some(&self.head) { continue; }
            if !self.reviewed.contains(id) && !self.skipped.contains(id) { continue; }
            let Some(a) = threads.iter().find(|t| &t.id == id).and_then(|t| t.assessment.as_ref()) else {
                self.checking.insert(id.clone());
                continue;
            };
            self.checking.remove(id);
            if a.impact == Impact::NeedsReview { self.changed.insert(id.clone()); }
        }
        self.reviewed.retain(|id| !self.changed.contains(id));
        self.skipped.retain(|id| !self.changed.contains(id));
        settings::set(cx, &format!("{key}.checking"), &self.checking);
        settings::set(cx, &format!("{key}.reviewed"), &self.reviewed);
        settings::set(cx, &format!("{key}.skipped"), &self.skipped);
        settings::set(cx, &format!("{key}.changed"), &self.changed);
    }
}

fn assessment_label(thread: &Thread) -> Option<String> {
    let a = thread.assessment.as_ref()?;
    let label = match a.impact {
        Impact::FeedbackApplied => "Feedback applied",
        Impact::Mechanical => "Mechanical change",
        Impact::NoImpact => "No impact",
        Impact::NeedsReview => "Significant change",
    };
    Some(format!("{label} · {}", a.reason))
}

const PLACEMENT: &str = "walkthrough.placement";
const MARK_VIEWED: &str = "walkthrough.markViewed";

fn scope(block: &WalkthroughBlock) -> (String, Vec<String>) {
    (block.title.clone(), block.files.iter().map(|l| l.path().to_owned()).collect())
}

// List rows open the block, so keep link labels but leave interactive links to the detail view.
fn preview(text: &str) -> String {
    ::markdown::to_mdast(text, &::markdown::ParseOptions::gfm())
        .map(|node| node.to_string().replace('\n', " "))
        .unwrap_or_else(|_| text.to_owned())
}

impl DiffViewer {
    pub(crate) fn open_walkthrough(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_walk(true, window, cx);
    }

    pub(crate) fn follow_walkthrough(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.s(cx).walkthrough.window.is_some() || self.s(cx).walkthrough.open.contains(&self.prs[0].base_repo) {
            self.show_walk(false, window, cx);
        }
    }

    fn show_walk(&mut self, start: bool, window: &mut Window, cx: &mut Context<Self>) {
        let prs: Vec<_> = self.prs.iter().map(|p| p.number).collect();
        let key = format!("{}:{:?}", self.stack_id, &prs[self.lo..=self.hi]);
        let panel = self.s(cx).walkthrough.panels.get(&key).cloned().unwrap_or_else(|| {
            let panel = cx.new(|cx| {
                let mut p = AssistantPanel::new(self.backend.clone(), self.session.downgrade(), prs, self.assistant_width, window, cx);
                p.walk = Some(Walk {
                    role: WalkthroughRole::Planner,
                    head: self.prs[self.hi].head_sha.clone(),
                    loading: true,
                    start,
                    selected: 0,
                    query: String::new(),
                    filter: Filter::All,
                    block_id: None,
                    location: 0,
                    scroll: gpui_kit::UniformListScrollHandle::new(),
                    reviewed: HashSet::new(),
                    changed: HashSet::new(),
                    checking: HashSet::new(),
                    history: Vec::new(),
                    history_index: None,
                    finding_index: None,
                    activity: None,
                    confirm_regenerate: false,
                    skipped: HashSet::new(),
                    opened: HashSet::new(),
                    paused: false,
                    attempted: HashMap::new(),
                    preparing: HashSet::new(),
                    background: HashMap::new(),
                    queue: Default::default(),
                });
                p
            });
            self.session.update(cx, |s, _| s.walkthrough.panels.insert(key.clone(), panel.clone()));
            panel
        });
        sync_view(self, &panel, cx);
        self.walkthrough_subscription = Some(cx.subscribe_in(&panel, window, |this, panel, event: &AssistantPanelEvent, window, cx| {
            match event {
                AssistantPanelEvent::Close | AssistantPanelEvent::Detach => {
                    this.assistant = None;
                    this.session.update(cx, |s, _| s.walkthrough.open.remove(&this.prs[0].base_repo));
                    window.focus(&this.focus_handle_diff(), cx);
                    if matches!(event, AssistantPanelEvent::Detach) {
                        settings::set_pref(cx, PLACEMENT, "window");
                        crate::assistant_window::show_walkthrough(this.session.clone(), cx);
                    } else {
                        this.scope_block(None, cx);
                    }
                }
                AssistantPanelEvent::Dock => {
                    this.session.update(cx, |s, _| s.walkthrough.open.insert(this.prs[0].base_repo.clone()));
                    settings::set_pref(cx, PLACEMENT, "sidebar");
                    crate::assistant_window::close_walkthrough(&this.session, cx);
                    panel.update(cx, |p, cx| p.rehome(window, false, cx));
                    this.assistant = Some(panel.clone());
                }
                AssistantPanelEvent::OpenRef(r) => this.open_ref(r.clone(), window, cx),
                AssistantPanelEvent::OpenComment(id) => this.open_comment(id, cx),
                AssistantPanelEvent::ScopeBlock(block) => this.scope_block(block.clone(), cx),
                AssistantPanelEvent::ViewedFiles(paths) => {
                    let files: Vec<_> = this.view.summary.files.iter().filter(|f| paths.contains(&f.path) && !this.is_viewed(&f.content_key, cx))
                        .map(|f| (f.path.clone(), f.content_key.clone())).collect();
                    let files = std::rc::Rc::new(files);
                    this.session.update(cx, |s, cx| {
                        for (i, (path, key)) in files.iter().enumerate() {
                            let rest = files.clone();
                            let session = cx.entity().downgrade();
                            let view = this.view_id.clone();
                            let later: crate::session::Later = std::rc::Rc::new(move |_, cx| {
                                let _ = session.update(cx, |s, cx| {
                                    if s.shown.as_ref().is_some_and(|shown| shown.view_id == view) {
                                        for (_, key) in &rest[i..] { s.set_viewed(key, true, cx); }
                                    }
                                });
                            });
                            if !s.confirm_viewed(path, key, later, cx) { break; }
                            s.set_viewed(key, true, cx);
                        }
                    });
                }
                AssistantPanelEvent::WalkLocation(location) => {
                    let Some(file) = this.view.summary.files.iter().position(|f| f.path == location.path()) else { return };
                    this.remember(cx);
                    this.file_view = None;
                    if this.built.segments[file].mode == super::super::Mode::Hidden {
                        if let Some(WalkthroughRole::Block { plan, index }) = panel.read(cx).walk.as_ref().map(|w| &w.role) {
                            this.scope_block(Some(scope(&plan.blocks[*index])), cx);
                        }
                    }
                    match location {
                        WalkthroughLocation::File(_) => {
                            this.flash = None;
                            this.go_to_file(file, true, cx);
                        }
                        WalkthroughLocation::Lines { side, start_line, end_line, .. } => this.jump_to_range(file, *side, *start_line, *end_line, cx),
                    }
                }
                AssistantPanelEvent::SwitchPanel => this.open_assistant(None, window, cx),
                AssistantPanelEvent::DraftsChanged => this.session.update(cx, |s, cx| s.refresh_drafts(cx)),
                AssistantPanelEvent::Resized => {}
            }
            cx.notify();
        }));
        self.session.update(cx, |s, cx| {
            if s.walkthrough.current.as_ref() != Some(&key) {
                s.walkthrough.current = Some(key);
                cx.notify();
            }
        });
        let detached = settings::pref(cx, PLACEMENT, &["sidebar", "window"], "sidebar") == "window";
        let lines = start.then(|| self.selection_context(cx)).flatten();
        panel.update(cx, |p, cx| {
            if let Some(lines) = lines {
                if !p.attached.iter().any(|(s, _)| *s == lines.0) { p.attached.push(lines); }
            }
            if start {
                p.start_walk(cx);
                if let Some(WalkthroughRole::Block { index, plan }) = p.walk.as_ref().map(|w| &w.role) {
                    let block = &plan.blocks[*index];
                    cx.emit(AssistantPanelEvent::ScopeBlock(Some(scope(block))));
                    p.step_location(0, cx);
                }
            }
            if !detached {
                p.rehome(window, false, cx);
                p.width = self.assistant_width;
                if start { window.focus(&p.focus, cx); }
            }
        });
        if !detached {
            self.session.update(cx, |s, _| {
                s.assistant.open.remove(&self.prs[0].base_repo);
                s.walkthrough.open.insert(self.prs[0].base_repo.clone());
            });
            self.panel = None;
            self.assistant = Some(panel);
        } else if start {
            crate::assistant_window::show_walkthrough(self.session.clone(), cx);
        }
        cx.notify();
    }
}

impl AssistantPanel {
    pub(crate) fn planner(&self) -> Option<&Thread> {
        self.threads.iter().find(|t| t.walkthrough == Some(WalkthroughRole::Planner))
    }

    fn save_progress(&self, cx: &App) {
        let Some(planner) = self.planner() else { return };
        let reviewed = &self.walk.as_ref().unwrap().reviewed;
        let total = planner.block_ids.len();
        let done = planner.block_ids.iter().filter(|id| reviewed.contains(*id)).count();
        let progress = (total > 0).then(|| format!("{done}/{total}"));
        settings::set(cx, &format!("walkthrough.progress.{}{:?}", planner.repo, planner.prs), &progress);
        for number in &planner.prs {
            settings::set(cx, &format!("walkthrough.inbox.{}#{number}", planner.repo), &progress);
        }
    }

    pub(super) fn planner_busy(&self) -> bool {
        self.walk.as_ref().is_some_and(|w| w.loading || (!self.in_block() && !w.preparing.is_empty()))
    }

    fn block_thread(&self, index: usize) -> Option<&Thread> {
        let id = self.planner()?.block_ids.get(index)?;
        self.threads.iter().find(|t| t.id == *id)
    }

    pub(super) fn walk_agent(&self) -> Option<&str> {
        self.walk.as_ref()?.block_id.as_deref().or(self.active.as_deref())
    }

    // A delegated regrouping can finish while a block is open. Never transfer its
    // discussion or reviewed mark to the new occupant of its former slot.
    pub(super) fn reconcile_plan(&mut self, thread: &Thread, cx: &mut Context<Self>) {
        let Some(plan) = &thread.plan else { return };
        let Some(previous) = self.planner() else { return };
        if previous.plan == thread.plan { return; }
        let walk = self.walk.as_mut().unwrap();
        walk.queue.clear();
        walk.selected = walk.selected.min(plan.blocks.len().saturating_sub(1));
        if let Some(id) = &walk.block_id {
            let slot = thread.block_ids.iter().position(|b| b == id);
            settings::set(cx, &format!("walkthrough.{}.block", thread.id), slot.map(|_| id));
            if let Some(index) = slot {
                walk.selected = index;
                walk.role = WalkthroughRole::Block { plan: plan.clone(), index };
            }
        }
    }

    pub(super) fn wake_agents(&mut self, cx: &mut Context<Self>) {
        let Some(walk) = &self.walk else {
            // Only mail received during this run can start a regular chat. Never
            // switch conversations or consume attachments on the reviewer's behalf.
            if self.new_mail.is_empty() || self.pending.is_some() || !self.attached.is_empty() || !self.question.read(cx).value().trim().is_empty() { return; }
            let Some(id) = self.active.clone().filter(|id| self.new_mail.remove(id)) else { return };
            let Some(t) = self.threads.iter().find(|t| t.id == id && t.prs == self.view_prs && t.pending_mail > 0 && !t.messages.last().is_some_and(|m| m.error)) else { return };
            self.ask("Automatic follow-up".into(), Vec::new(), (t.provider, None, None), Turn::Mail(id), cx);
            return;
        };
        if walk.loading || walk.paused { return; }
        let Some(planner) = self.planner() else { return };
        let mut free = 2usize.saturating_sub(walk.background.len());
        let mut ready = Vec::new();
        for t in &self.threads {
            if t.pending_mail <= *walk.attempted.get(&t.id).unwrap_or(&0) || walk.background.contains_key(&t.id)
                || t.messages.last().is_some_and(|m| m.error) { continue; }
            if t.id == planner.id {
                if !walk.preparing.is_empty() { continue; }
            } else if !planner.block_ids.contains(&t.id) { continue; }
            if self.active.as_ref() == Some(&t.id) {
                if self.pending.is_some() || !self.question.read(cx).value().trim().is_empty() || !self.attached.is_empty() { continue; }
            } else if free == 0 { continue; } else { free -= 1; }
            ready.push((t.id.clone(), t.pending_mail, t.provider));
        }
        for (id, seq, provider) in ready {
            self.walk.as_mut().unwrap().attempted.insert(id.clone(), seq);
            self.ask("Automatic follow-up".into(), Vec::new(), (provider, None, None), Turn::Mail(id), cx);
            cx.notify();
        }
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        let Some(planner) = self.planner() else { return };
        let key = format!("walkthrough.{}.paused", planner.id);
        let walk = self.walk.as_mut().unwrap();
        walk.paused = !walk.paused;
        settings::set(cx, &key, walk.paused);
        self.wake_agents(cx);
        self.prepare_next(cx);
    }

    fn unstarted(&self, index: usize) -> bool {
        let id = &self.planner().unwrap().block_ids[index];
        self.block_thread(index).is_none() && !self.walk.as_ref().unwrap().background.contains_key(id)
    }

    fn decide_change(&mut self, apply: bool, cx: &mut Context<Self>) {
        if self.planner_busy() || self.pending.is_some() { return; }
        let Some(planner) = self.planner() else { return };
        let Some(change) = &planner.plan_change else { return };
        let task = self.backend.decide_plan_change(planner.id.clone(), change.id.clone(), apply);
        self.walk.as_mut().unwrap().loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.walk.as_mut().unwrap().loading = false;
                match result {
                    Ok(thread) => {
                        this.threads.retain(|t| t.id != thread.id);
                        this.threads.push(thread);
                        this.save_progress(cx);
                    }
                    Err(error) => this.note = Some(error),
                }
                cx.notify();
            });
        }).detach();
    }

    fn prepare_all(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.planner().and_then(|t| t.plan.as_ref()) else { return };
        let remaining = (0..plan.blocks.len()).filter(|&i| self.unstarted(i)).collect();
        self.walk.as_mut().unwrap().queue = remaining;
        self.prepare_next(cx);
    }

    pub(super) fn prepare_ahead(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.planner().is_some_and(|p| index < p.block_ids.len()) || !self.unstarted(index) { return; }
        let queue = &mut self.walk.as_mut().unwrap().queue;
        queue.retain(|i| *i != index);
        queue.push_front(index);
        self.prepare_next(cx);
    }

    pub(super) fn turn_finished(&mut self, turn: &Turn, cx: &mut Context<Self>) {
        if let Some(planner) = self.threads.iter().find(|t| t.walkthrough == Some(WalkthroughRole::Planner) && !t.changed_blocks.is_empty()) {
            self.walk.as_mut().unwrap().apply_assessments(planner, &self.threads, cx);
        }
        self.save_progress(cx);
        if let Turn::Prepare(index) = turn { self.walk.as_mut().unwrap().preparing.remove(index); }
        self.wake_agents(cx);
        self.prepare_next(cx);
    }

    // Reserve room for a foreground question while the rest of the plan is being prepared.
    fn prepare_next(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let walk = self.walk.as_ref().unwrap();
        if walk.paused || (!self.in_block() && self.pending.is_some()) || self.planner().is_some_and(|p| walk.background.contains_key(&p.id)) { return; }
        while self.walk.as_ref().unwrap().background.len() < 2 {
            let Some(index) = self.walk.as_mut().unwrap().queue.pop_front() else { return };
            self.walk.as_mut().unwrap().preparing.insert(index);
            let choice = self.walk_defaults("walkthrough.block", cx);
            self.ask("Review this block.".into(), Vec::new(), choice, Turn::Prepare(index), cx);
        }
    }

    pub(super) fn restore_walk(&mut self, result: Result<Vec<Thread>, String>, cx: &mut Context<Self>) {
        let walk = self.walk.as_mut().unwrap();
        walk.loading = false;
        cx.notify();
        let mut threads = match result {
            Ok(threads) => threads,
            Err(error) => { self.note = Some(error); return; }
        };
        threads.retain(|t| t.prs == self.view_prs && t.walkthrough.is_some());
        walk.history = threads.iter().filter(|t| t.archived || t.walkthrough_head.as_ref() != Some(&walk.head)).cloned().collect();
        threads.retain(|t| !t.archived && t.walkthrough_head.as_ref() == Some(&walk.head));
        self.threads = threads;
        let start = walk.start;
        if let Some(planner) = self.threads.iter().find(|t| t.walkthrough == Some(WalkthroughRole::Planner)) {
            let key = format!("walkthrough.{}", planner.id);
            let id = planner.id.clone();
            let saved = settings::get::<String>(cx, &format!("{key}.block"));
            let index = saved.map_or_else(|| settings::get::<usize>(cx, &format!("{key}.block")), |id| planner.block_ids.iter().position(|b| *b == id));
            let walk = self.walk.as_mut().unwrap();
            walk.reviewed = settings::get(cx, &format!("{key}.reviewed")).unwrap_or_default();
            walk.skipped = settings::get(cx, &format!("{key}.skipped")).unwrap_or_default();
            walk.changed = settings::get(cx, &format!("{key}.changed")).unwrap_or_default();
            walk.checking = settings::get(cx, &format!("{key}.checking")).unwrap_or_default();
            walk.apply_assessments(planner, &self.threads, cx);
            walk.opened = settings::get(cx, &format!("{key}.opened")).unwrap_or_default();
            walk.paused = settings::get(cx, &format!("{key}.paused")).unwrap_or_default();
            // Only an explicit open or a reload in this session may start paid work.
            let loaded = start || self.session.upgrade().is_some_and(|s| s.read(cx).loaded_revision.as_ref() == Some(&self.stack_id));
            if !walk.paused {
                walk.attempted = self.threads.iter().filter(|t| !loaded || !t.agent_messages.iter().any(|m| {
                    m.seq == t.pending_mail && m.sender.starts_with("loaded:")
                })).map(|t| (t.id.clone(), t.pending_mail)).collect();
            }
            self.show_thread(Some(id), cx);
            self.save_progress(cx);
            if let Some(index) = index {
                self.walk_block(index, false, cx);
            }
            if loaded { self.wake_agents(cx); }
        } else if start {
            self.start_walk(cx);
        }
    }

    fn regenerate(&mut self, cx: &mut Context<Self>) {
        let Some(planner) = self.planner() else { return };
        let task = self.backend.archive_walkthrough(planner.id.clone());
        let walk = self.walk.as_mut().unwrap();
        walk.loading = true;
        walk.confirm_regenerate = false;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let walk = this.walk.as_mut().unwrap();
                walk.loading = false;
                match result {
                    Err(error) => this.note = Some(error),
                    Ok(archived) => {
                        walk.history.extend(archived);
                        walk.queue.clear();
                        walk.reviewed.clear();
                        walk.changed.clear();
                        walk.checking.clear();
                        walk.skipped.clear();
                        walk.opened.clear();
                        walk.attempted.clear();
                        walk.finding_index = None;
                        walk.activity = None;
                        walk.query.clear();
                        walk.filter = Filter::All;
                        walk.selected = 0;
                        this.threads.clear();
                        this.show_thread(None, cx);
                        cx.emit(AssistantPanelEvent::DraftsChanged);
                        this.start_walk(cx);
                    }
                }
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn walk_history(&self, opts: &RenderOptions, cx: &Context<Self>) -> Option<AnyElement> {
        let walk = self.walk.as_ref()?;
        let index = walk.history_index?;
        let t = walk.history.get(index)?;
        let title = match &t.walkthrough {
            Some(WalkthroughRole::Block { plan, index }) => plan.blocks[*index].title.clone(),
            _ => "Planner".into(),
        };
        let p = palette(cx).clone();
        Some(div().map(|d| if self.detached { d.flex_1().min_h(px(0.)).w_full() } else { d.flex_none().w(u(self.width)).h_full().border_l_1() })
            .border_color(p.border).font_family(crate::ui::sans_family(cx)).flex().flex_col().bg(p.bg_sidebar).text_color(p.fg).text_size(u(13.)).gap(u(10.))
            .child(self.panel_tabs(cx))
            .key_context("Assistant").track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &CloseAssistant, _, cx| { this.walk.as_mut().unwrap().history_index = None; cx.notify(); }))
            .child(div().px(u(12.)).flex().items_center().gap(u(6.))
                .child(button("‹ Walkthrough", false, cx).id("history-back").on_click(cx.listener(|this, _, _, cx| {
                    this.walk.as_mut().unwrap().history_index = None; cx.notify();
                })).test_support())
                .child(format!("History · {} / {}", index + 1, walk.history.len()))
                .children([(-1, "↑", "history-prev"), (1, "↓", "history-next")].into_iter().filter_map(|(delta, label, id)| {
                    let i = index.checked_add_signed(delta).filter(|i| *i < walk.history.len())?;
                    Some(button(label, false, cx).id(id).on_click(cx.listener(move |this, _, _, cx| {
                        this.walk.as_mut().unwrap().history_index = Some(i); cx.notify();
                    })).test_support())
                })))
            .child(div().px(u(12.)).font_weight(FontWeight::SEMIBOLD).child(format!("{title} · read only")))
            .child(div().px(u(12.)).id(SharedString::from(format!("history-{}", t.id))).flex_1().min_h(px(0.)).overflow_y_scroll()
                .when_some(t.plan.as_ref(), |d, plan| d.child(crate::markdown::markdown("history-plan", &plan.goal, false, opts))
                    .child(plan.blocks.iter().enumerate().map(|(i,b)| format!("{}. {}", i + 1, b.title)).collect::<Vec<_>>().join("\n")))
                .children(t.messages.iter().enumerate().skip(1).map(|(i,m)| div().py(u(8.)).border_t_1().border_color(p.border)
                    .child(div().text_color(p.fg_muted).child(m.role.clone()))
                    .child(crate::markdown::markdown(SharedString::from(format!("history-{i}")), &m.text, false, opts))
                    .children(m.comments.iter().map(|c| div().p(u(6.)).bg(p.bg_elevated).child(c.label.clone().unwrap_or_default()).child(c.body.clone().unwrap_or_default()))))))
            .into_any_element())
    }

    fn start_walk(&mut self, cx: &mut Context<Self>) {
        let walk = self.walk.as_mut().unwrap();
        walk.start = true;
        if !walk.loading && self.pending.is_none() && self.planner().is_none() {
            self.begin_review("Plan this walkthrough.", cx);
        }
    }

    fn walk_defaults(&self, key: &str, cx: &App) -> (Provider, Option<String>, Option<String>) {
        let (provider, model, effort) = settings::get(cx, key).unwrap_or_else(|| (self.provider, self.model.clone(), self.effort.clone()));
        (provider, (!model.is_empty()).then_some(model), (!effort.is_empty()).then_some(effort))
    }

    fn begin_review(&mut self, question: &str, cx: &mut Context<Self>) {
        let key = if self.in_block() { "walkthrough.block" } else { "walkthrough.planner" };
        let choice = if self.active.is_some() {
            let (provider, model, effort) = self.choice();
            (provider, (!model.is_empty()).then_some(model), (!effort.is_empty()).then_some(effort))
        } else { self.walk_defaults(key, cx) };
        self.ask(question.into(), Vec::new(), choice, Turn::Question, cx);
    }

    pub(super) fn in_block(&self) -> bool {
        matches!(self.walk.as_ref().map(|w| &w.role), Some(WalkthroughRole::Block { .. }))
    }

    fn leave_block(&mut self) {
        if let Some(pending) = self.pending.take() {
            let block = self.walk_agent().expect("started walkthrough agent").to_owned();
            self.walk.as_mut().unwrap().background.insert(block, pending);
        }
    }

    pub(super) fn walk_overview(&mut self, cx: &mut Context<Self>) {
        self.leave_block();
        let Some(planner) = self.planner() else { return };
        let id = planner.id.clone();
        settings::set(cx, &format!("walkthrough.{id}.block"), None::<usize>);
        self.walk.as_mut().unwrap().role = WalkthroughRole::Planner;
        self.walk.as_mut().unwrap().block_id = None;
        self.pending = self.walk.as_mut().unwrap().background.remove(&id);
        cx.emit(AssistantPanelEvent::ScopeBlock(None));
        self.show_thread(Some(id), cx);
        self.wake_agents(cx);
    }

    pub(crate) fn latest_findings(&self) -> Vec<(&String, &wispy_core::assistant::Finding)> {
        let mut findings: Vec<_> = self.threads.iter().flat_map(|t| t.findings.iter().map(move |f| (&t.id, f))).collect();
        findings.sort_by_key(|(_, f)| std::cmp::Reverse(f.at));
        let mut seen = HashSet::new();
        findings.retain(|(_, f)| seen.insert(&f.id));
        findings
    }

    fn new_finding(&self, thread: &Thread, cx: &App) -> bool {
        self.walk.as_ref().unwrap().reviewed.contains(&thread.id) && !thread.findings.is_empty()
            && thread.findings.len() > settings::get::<usize>(cx, &format!("walkthrough.{}.seen", thread.id)).unwrap_or_default()
    }

    fn visible_blocks(&self, plan: &WalkthroughPlan, cx: &App) -> Vec<usize> {
        let walk = self.walk.as_ref().unwrap();
        let ids = &self.planner().unwrap().block_ids;
        let query = walk.query.trim().to_lowercase();
        let mut attention = HashSet::new();
        if walk.filter == Filter::Attention {
            let session = self.session.upgrade();
            let suggestions: HashSet<_> = session.iter().flat_map(|s| &s.read(cx).drafts)
                .filter(|d| d.draft.status == DraftStatus::Suggested || d.draft.change.is_some()).map(|d| &d.draft.id).collect();
            let unresolved = |c: &CommentOutcome| c.draft.as_ref().is_some_and(|id| suggestions.contains(id));
            for (id, turn) in &walk.background {
                if !turn.requests.is_empty() || turn.comments.iter().any(unresolved) { attention.insert(id); }
            }
            for t in &self.threads {
                if self.new_finding(t, cx) || t.pending_mail > 0 || t.messages.last().is_some_and(|m| m.error)
                    || t.messages.iter().flat_map(|m| &m.comments).any(unresolved) {
                    attention.insert(&t.id);
                }
            }
        }
        (0..plan.blocks.len()).filter(|&i| {
            let block = &plan.blocks[i];
            if !query.is_empty() && !block.title.to_lowercase().contains(&query)
                && !block.files.iter().any(|l| l.path().to_lowercase().contains(&query)) { return false; }
            let id = &ids[i];
            match walk.filter {
                Filter::All => true,
                Filter::Remaining => !walk.reviewed.contains(id) && !walk.skipped.contains(id),
                Filter::Attention => walk.changed.contains(id) || walk.checking.contains(id) || attention.contains(id),
            }
        }).collect()
    }

    fn reset_selection(&mut self, cx: &mut Context<Self>) {
        let first = self.planner().and_then(|t| t.plan.as_ref()).and_then(|p| self.visible_blocks(p, cx).first().copied());
        let walk = self.walk.as_mut().unwrap();
        walk.selected = first.unwrap_or(0);
        walk.scroll.scroll_to_item(0, gpui_kit::ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(super) fn move_block(&mut self, delta: isize, open: bool, cx: &mut Context<Self>) {
        let Some(plan) = self.planner().and_then(|p| p.plan.as_ref()) else { return };
        // Block-to-block shortcuts always follow plan order, not the overview search.
        if self.in_block() {
            let index = self.walk.as_ref().unwrap().selected.saturating_add_signed(delta).min(plan.blocks.len() - 1);
            return self.walk_block(index, true, cx);
        }
        let visible = self.visible_blocks(plan, cx);
        if visible.is_empty() { return; }
        let walk = self.walk.as_mut().unwrap();
        let current = visible.iter().position(|&i| i == walk.selected).unwrap_or(0);
        let row = current.saturating_add_signed(delta).min(visible.len() - 1);
        let index = visible[row];
        if open {
            self.walk_block(index, true, cx);
        } else {
            walk.selected = index;
            walk.scroll.scroll_to_item(row, gpui_kit::ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    pub(crate) fn walk_block(&mut self, index: usize, start: bool, cx: &mut Context<Self>) {
        let walk = self.walk.as_ref().unwrap();
        if walk.loading { return; }
        let Some(planner) = self.planner() else { return };
        let Some(plan) = &planner.plan else { return };
        let Some(block) = plan.blocks.get(index) else { return };
        let role = WalkthroughRole::Block { plan: plan.clone(), index };
        let block_id = planner.block_ids[index].clone();
        if walk.block_id.as_ref() == Some(&block_id) { return; }
        let id = self.block_thread(index).map(|t| t.id.clone());
        if !start && id.is_none() { return; }
        cx.emit(AssistantPanelEvent::ScopeBlock(Some(scope(block))));
        let key = format!("walkthrough.{}", planner.id);
        let location = settings::get::<usize>(cx, &format!("walkthrough.{block_id}.location")).unwrap_or(0);
        self.leave_block();
        let walk = self.walk.as_mut().unwrap();
        if start { settings::set(cx, &format!("{key}.block"), &block_id); }
        if walk.opened.insert(block_id.clone()) { settings::set(cx, &format!("{key}.opened"), &walk.opened); }
        walk.queue.retain(|i| *i != index);
        walk.selected = index;
        walk.block_id = Some(block_id.clone());
        walk.location = location;
        walk.role = role;
        self.pending = walk.background.remove(&block_id);
        self.show_thread(id, cx);
        self.step_location(0, cx);
        if self.active.is_none() && self.pending.is_none() { self.begin_review("Review this block.", cx); }
        if start { self.prepare_ahead(index + 1, cx); }
    }

    // A completed analysis can replace or shorten the stop list. Only an explicit
    // navigation action emits a jump; rendering just reads the current stops.
    fn stops<'a>(&'a self, block: &'a WalkthroughBlock) -> (&'a [WalkthroughLocation], usize) {
        let walk = self.walk.as_ref().unwrap();
        let locations = self.threads.iter().find(|t| Some(&t.id) == walk.block_id.as_ref() && !t.locations.is_empty())
            .map_or(&block.files, |t| &t.locations);
        (locations, walk.location.min(locations.len() - 1))
    }

    pub(super) fn step_location(&mut self, delta: isize, cx: &mut Context<Self>) {
        let WalkthroughRole::Block { plan, index } = &self.walk.as_ref().unwrap().role else { return };
        let (locations, current) = self.stops(&plan.blocks[*index]);
        let Some(next) = current.checked_add_signed(delta) else { return };
        let Some(location) = locations.get(next) else { return };
        cx.emit(AssistantPanelEvent::WalkLocation(location.clone()));
        self.walk.as_mut().unwrap().location = next;
        if delta != 0 {
            let id = self.walk_agent().unwrap();
            settings::set(cx, &format!("walkthrough.{id}.location"), next);
        }
        cx.notify();
    }

    pub(super) fn finish_block(&mut self, skip: bool, advance: bool, cx: &mut Context<Self>) {
        if self.pending.is_some() { return; }
        let Some((id, ids)) = self.planner().map(|p| (p.id.clone(), p.block_ids.clone())) else { return };
        let walk = self.walk.as_mut().unwrap();
        let WalkthroughRole::Block { index, plan } = &walk.role else { return };
        let Some(block) = ids.get(*index).filter(|b| Some(*b) == walk.block_id.as_ref()) else { return };
        walk.reviewed.remove(block);
        walk.skipped.remove(block);
        walk.changed.remove(block);
        walk.checking.remove(block);
        settings::set(cx, &format!("walkthrough.{block}.decision"), &walk.head);
        settings::set(cx, &format!("walkthrough.{id}.checking"), &walk.checking);
        settings::set(cx, &format!("walkthrough.{id}.changed"), &walk.changed);
        if skip { walk.skipped.insert(block.clone()); } else { walk.reviewed.insert(block.clone()); }
        let seen = self.threads.iter().find(|t| t.id == *block).map_or(0, |t| t.findings.len());
        settings::set(cx, &format!("walkthrough.{block}.seen"), seen);
        settings::set(cx, &format!("walkthrough.{id}.reviewed"), &walk.reviewed);
        settings::set(cx, &format!("walkthrough.{id}.skipped"), &walk.skipped);
        if !skip && settings::get(cx, MARK_VIEWED).unwrap_or(false) {
            let mut covered: HashSet<_> = plan.blocks[*index].files.iter().map(|l| l.path().to_owned()).collect();
            for (other, id) in plan.blocks.iter().zip(&ids) {
                if !walk.reviewed.contains(id) {
                    for location in &other.files { covered.remove(location.path()); }
                }
            }
            cx.emit(AssistantPanelEvent::ViewedFiles(covered));
        }
        cx.notify();
        let next = (1..ids.len()).map(|n| (index + n) % ids.len()).find(|i| {
            !walk.reviewed.contains(&ids[*i]) && !walk.skipped.contains(&ids[*i])
        });
        self.save_progress(cx);
        if !advance { return; }
        match next {
            Some(i) => self.walk_block(i, true, cx),
            _ => self.walk_overview(cx),
        }
    }

    pub(super) fn walk_header(&self, cx: &Context<Self>) -> AnyElement {
        let walk = self.walk.as_ref().unwrap();
        let header = div().flex().flex_auto().min_w(px(0.)).items_center().gap(u(6.));
        let header = match &walk.role {
            WalkthroughRole::Planner => header.child(div().font_weight(FontWeight::SEMIBOLD).child("Walkthrough"))
                .child(div().min_w(px(0.)).text_ellipsis().child(self.view_label.clone())),
            WalkthroughRole::Block { index, plan } => header
                .child(button("‹ All blocks", false, cx).id("walkthrough-overview")
                    .on_click(cx.listener(|this, _, _, cx| this.walk_overview(cx))).test_support())
                .child(format!("Block {} of {}", index + 1, plan.blocks.len())),
        };
        let overview = !self.in_block() && walk.activity.is_none() && !walk.confirm_regenerate;
        let prepare = !walk.paused && self.pending.is_none() && !walk.loading && walk.queue.is_empty()
            && self.planner().is_some_and(|t| (0..t.block_ids.len()).any(|i| self.unstarted(i)));
        let actions = div().flex().flex_none().items_center().gap(u(2.))
            .when(self.planner().is_some(), |d| {
                let (icon, label) = if walk.paused { ("play", "Resume agents") } else { ("pause", "Pause agents") };
                d.child(icon_button("walkthrough-pause", icon, label, cx).when(walk.paused, |d| d.bg(palette(cx).selection))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))).test_support())
            })
            .when(prepare && !walk.confirm_regenerate, |d| d.child(icon_button("walkthrough-prepare", "fast-forward", "Prepare all", cx)
                .on_click(cx.listener(|this, _, _, cx| this.prepare_all(cx))).test_support()))
            .when(overview && self.threads.iter().any(|t| !t.agent_messages.is_empty()), |d| d.child(icon_button("walkthrough-activity", "activity", "Activity", cx)
                .on_click(cx.listener(|this, _, _, cx| { this.walk.as_mut().unwrap().activity = Some(0); cx.notify(); })).test_support()))
            .when(overview && !walk.history.is_empty(), |d| d.child(icon_button("walkthrough-history", "clock", "History", cx)
                .on_click(cx.listener(|this, _, window, cx| {
                    let walk = this.walk.as_mut().unwrap();
                    walk.history_index = walk.history.len().checked_sub(1);
                    window.focus(&this.focus, cx); cx.notify();
                })).test_support()))
            .when(overview && self.planner().is_some(), |d| {
                // Keep Prepare all under the pointer when the first background turn finishes.
                let busy = self.pending.is_some() || !walk.background.is_empty() || walk.loading;
                d.child(icon_button("walkthrough-regenerate", "refresh-cw", "Regenerate walkthrough", cx)
                    .when(busy, |d| d.opacity(0.4).cursor_default())
                    .when(!busy, |d| d.on_click(cx.listener(|this, _, _, cx| {
                        this.walk.as_mut().unwrap().confirm_regenerate = true;
                        cx.notify();
                    }))).test_support())
            });
        div().flex().flex_wrap().items_center().justify_end().gap(u(6.)).w_full()
            .child(header)
            .child(div().flex().items_center().gap(u(6.))
                .when(!walk.preparing.is_empty(), |d| {
                    let n = walk.preparing.len() + walk.queue.len();
                    d.child(div().text_size(u(12.)).text_color(palette(cx).fg_muted).child(if n == 1 { "Preparing 1 block…".into() } else { format!("Preparing {n} blocks…") }))
                })
                .child(actions))
            .into_any_element()
    }

    pub(super) fn walk_controls(&self, opts: &RenderOptions, cx: &Context<Self>) -> AnyElement {
        let walk = self.walk.as_ref().unwrap();
        let p = palette(cx).clone();
        let request = self.planner().and_then(|planner| planner.block_ids.iter().position(|id| {
            walk.background.get(id).is_some_and(|turn| !turn.requests.is_empty())
        }));
        let section = div().w_full().flex().flex_col().p(u(12.)).gap(u(8.)).border_b_1().border_color(p.border)
            .when(self.planner().is_some_and(|t| walk.background.get(&t.id).is_some_and(|p| !p.requests.is_empty())), |d| {
                d.child(button("Planner requests repository access ›", false, cx).id("planner-access")
                    .on_click(cx.listener(|this, _, _, cx| this.walk_overview(cx))))
            })
            .when(self.pending.is_none() && self.threads.iter().any(|t| Some(&t.id) == self.active.as_ref() && t.pending_mail > 0), |d| {
                d.child(div().text_color(p.fg_muted).child("Updates queued · Send a message to continue"))
            })
            .when_some(request, |d, i| d.child(button(format!("Block {} requests repository access ›", i + 1), false, cx)
                .id("walkthrough-access").text_color(p.accent)
                .on_click(cx.listener(move |this, _, _, cx| this.walk_block(i, true, cx))).test_support()));
        if let WalkthroughRole::Block { plan, index } = &walk.role {
            let block = &plan.blocks[*index];
            let (locations, current) = self.stops(block);
            let location = &locations[current];
            let name = location.path().rsplit('/').next().unwrap();
            let label = match location {
                WalkthroughLocation::File(_) => name.to_string(),
                WalkthroughLocation::Lines { side, start_line, end_line, .. } => {
                    let version = if *side == Side::Left { "base" } else { "head" };
                    let end = if start_line == end_line { String::new() } else { format!("–{end_line}") };
                    format!("{name}:{start_line}{end} · {version}")
                }
            };
            return section.child(div().font_weight(FontWeight::SEMIBOLD).child(preview(&block.title)))
                .when_some(self.block_thread(*index).filter(|t| self.new_finding(t, cx)), |d, t| {
                    let key = format!("walkthrough.{}.seen", t.id);
                    let seen = t.findings.len();
                    d.child(button("New finding since review · Acknowledge", false, cx).id("ack-finding")
                        .on_click(cx.listener(move |_, _, _, cx| { settings::set(cx, &key, seen); cx.notify(); })).test_support())
                })
                .child(div().id("block-description").max_h(u(160.)).overflow_y_scroll()
                    .when_some(self.block_thread(*index).and_then(assessment_label), |d, text| d.child(div().text_size(u(12.)).text_color(p.accent).child(text)))
                    .child(crate::markdown::markdown("block-scope", &block.description, false, opts)))
                .child(div().flex().items_center().gap(u(6.)).text_size(u(12.))
                    .child(div().text_color(p.fg_muted).child(format!("{} / {}", current + 1, locations.len())))
                    .child(div().id("walkthrough-location").flex_1().min_w(px(0.)).text_ellipsis().cursor_pointer().text_color(p.accent)
                        .child(label).on_click(cx.listener(|this, _, _, cx| this.step_location(0, cx))).test_support())
                    .children([("location-previous", "↑", -1), ("location-next", "↓", 1)].into_iter().map(|(id, arrow, delta)| {
                        let enabled = current.checked_add_signed(delta).is_some_and(|i| i < locations.len());
                        button(arrow, false, cx).id(id).when(!enabled, |d| d.opacity(0.4).cursor_default())
                            .when(enabled, |d| d.on_click(cx.listener(move |this, _, _, cx| this.step_location(delta, cx)))).test_support()
                    })))
                .when(!self.planner().is_some_and(|t| t.block_ids.get(*index) == walk.block_id.as_ref()), |d| d.child("Block replaced · See all blocks for the updated plan"))
                .when(self.pending.is_none() && self.planner().is_some_and(|t| t.block_ids.get(*index) == walk.block_id.as_ref()), |d| d.child(div().flex().flex_wrap().gap(u(6.))
                    .child(button("Reviewed & next", true, cx).id("walkthrough-reviewed").on_click(cx.listener(|this, _, _, cx| this.finish_block(false, true, cx))).test_support())
                    .child(button(if self.active.as_ref().is_some_and(|id| walk.reviewed.contains(id)) { "✓ Reviewed" } else { "Mark reviewed" }, false, cx).id("walkthrough-stay").on_click(cx.listener(|this, _, _, cx| this.finish_block(false, false, cx))).test_support())
                    .child(button("Skip", false, cx).id("walkthrough-skip").on_click(cx.listener(|this, _, _, cx| this.finish_block(true, true, cx))).test_support())))
                .child({
                    let mark = settings::get(cx, MARK_VIEWED).unwrap_or(false);
                    button(if mark { "✓ Mark covered files as viewed" } else { "Mark covered files as viewed" }, mark, cx).id("mark-covered")
                        .on_click(cx.listener(move |_, _, _, cx| { settings::set(cx, MARK_VIEWED, !mark); cx.notify(); })).test_support()
                })
                .into_any_element();
        }
        if let (Some(seq), Some(planner)) = (walk.activity, self.planner()) {
            let mut messages: Vec<_> = self.threads.iter().flat_map(|t| &t.agent_messages).collect();
            messages.sort_by_key(|m| m.seq);
            messages.dedup_by_key(|m| m.seq);
            if let Some(index) = messages.iter().position(|m| m.seq == seq).or_else(|| messages.len().checked_sub(1)) {
                let message = messages[index];
                let peer = |id: &str, key: &'static str| {
                    if let Some(i) = planner.block_ids.iter().position(|b| b == id) {
                        return button(format!("Block {}", i + 1), false, cx).id(key).on_click(cx.listener(move |this, _, _, cx| {
                            this.walk.as_mut().unwrap().activity = None;
                            this.walk_block(i, true, cx);
                        })).test_support().into_any_element();
                    }
                    let label = if id == planner.id { "Planner" } else if id.starts_with("revision:") { "New commits" }
                        else if id.starts_with("loaded:") { "Reload" }
                        else if id.starts_with("github:") { "GitHub" } else { "Assistant" };
                    div().child(label).into_any_element()
                };
                return section.child(div().flex().items_center().gap(u(6.))
                    .child(button("‹ All blocks", false, cx).id("activity-back").on_click(cx.listener(|this, _, _, cx| {
                        this.walk.as_mut().unwrap().activity = None; cx.notify();
                    })).test_support()).child(format!("Activity · {} of {}", index + 1, messages.len())))
                    .child(div().flex().items_center().gap(u(6.)).child(peer(&message.sender, "activity-from")).child("→").child(peer(&message.recipient, "activity-to")))
                    .child(div().id("activity-text").max_h(u(180.)).overflow_y_scroll().child(message.text.clone()))
                    .child(div().flex().gap(u(6.)).children([("Earlier", index.checked_sub(1)), ("Later", Some(index + 1))].into_iter().filter_map(|(label, i)| {
                        let seq = messages.get(i?)?.seq;
                        Some(button(label, false, cx).id(label).on_click(cx.listener(move |this, _, _, cx| {
                            this.walk.as_mut().unwrap().activity = Some(seq); cx.notify();
                        })).test_support())
                    }))).into_any_element();
            }
        }
        let section = section.when(walk.confirm_regenerate && self.pending.is_none() && walk.background.is_empty() && !walk.loading, |d| {
            d.child("Archive discussions and suggestions? Drafts stay.")
                .child(div().flex().gap(u(6.))
                    .child(button("Regenerate", true, cx).id("regenerate-confirm").on_click(cx.listener(|this, _, _, cx| this.regenerate(cx))).test_support())
                    .child(button("Cancel", false, cx).id("regenerate-cancel").on_click(cx.listener(|this, _, _, cx| { this.walk.as_mut().unwrap().confirm_regenerate = false; cx.notify(); })).test_support()))
        });
        let Some(plan) = self.planner().and_then(|t| t.plan.as_ref()) else {
            return if walk.loading || self.pending.is_some() {
                section.child(if walk.loading { "Loading walkthrough…" } else { "Planning review blocks…" })
            } else {
                section.child(button(if walk.start { "Retry planning" } else { "Start walkthrough" }, true, cx).id("walkthrough-start")
                    .on_click(cx.listener(|this, _, _, cx| this.begin_review("Plan this walkthrough.", cx))).test_support())
            }.into_any_element();
        };
        let count = plan.blocks.len();
        let visible = self.visible_blocks(plan, cx);
        let rows = visible.len();
        let selected = if visible.contains(&walk.selected) { walk.selected } else { visible.first().copied().unwrap_or(0) };
        let list = gpui_kit::uniform_list("walkthrough-list", rows, cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
            let Some(plan) = this.planner().and_then(|t| t.plan.as_ref()) else { return Vec::new() };
            range.map(|row| this.block_row(plan, visible[row], selected, cx)).collect()
        })).track_scroll(&walk.scroll).w_full().h(u((rows.min(5) * 62) as f32));
        let ids = &self.planner().unwrap().block_ids;
        let reviewed = ids.iter().filter(|id| walk.reviewed.contains(*id)).count();
        let skipped = ids.iter().filter(|id| walk.skipped.contains(*id)).count();
        let findings = self.latest_findings();
        section.child(div().id("walkthrough-goal").max_h(u(200.)).overflow_y_scroll()
            .child(crate::markdown::markdown("plan-goal", &plan.goal, false, opts)))
            .child(div().text_size(u(12.)).text_color(p.fg_muted).child(format!("{reviewed} / {count} reviewed · {skipped} skipped · {} excluded", plan.excluded.len())))
            .when(!plan.excluded.is_empty(), |d| d.child(gpui_kit::uniform_list("excluded-files", plan.excluded.len(), cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let Some(plan) = this.planner().and_then(|t| t.plan.as_ref()) else { return Vec::new() };
                range.filter_map(|i| {
                    let path = plan.excluded.get(i)?.clone();
                    let reason = plan.exclusion_reasons.get(&path).cloned().unwrap_or_else(|| "See planner discussion".into());
                    Some(div().id(("excluded", i)).h(u(44.)).flex().flex_col().cursor_pointer().text_size(u(12.))
                        .child(div().text_color(palette(cx).accent).text_ellipsis().child(path.clone()))
                        .child(div().text_ellipsis().child(reason))
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(AssistantPanelEvent::WalkLocation(WalkthroughLocation::File(path.clone())))))
                        .test_support().into_any_element())
                }).collect()
            })).w_full().h(u((44 * plan.excluded.len().min(2)) as f32))))
            .when(reviewed + skipped == count && walk.checking.is_empty() && self.planner().unwrap().reload_scope.is_none(), |d| {
                let session = self.session.upgrade();
                let drafts = session.iter().flat_map(|s| &s.read(cx).drafts);
                let pending = drafts.clone().filter(|d| d.draft.status == DraftStatus::Suggested || d.draft.change.is_some()).count();
                let total = drafts.filter(|d| d.draft.is_pending()).count();
                d.child(div().id("review-complete").text_color(p.accent).child(format!("Review complete · {total} drafts · {pending} proposals")).test_support())
            })
            .when(!findings.is_empty(), |d| {
                let n = findings.len();
                let d = d.child(button(format!("Findings ({n})"), walk.finding_index.is_some(), cx).id("findings")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let walk = this.walk.as_mut().unwrap();
                        walk.finding_index = walk.finding_index.is_none().then_some(0);
                        cx.notify();
                    })).test_support());
                let Some(i) = walk.finding_index else { return d };
                let (agent, f) = findings[i % n];
                d.child(div().id("finding-details").max_h(u(110.)).overflow_y_scroll()
                    .child(format!("{} · {}", f.title, f.status)).child(crate::markdown::markdown("finding", &f.evidence, false, opts)))
                    .child(div().flex().gap(u(6.))
                        .when_some(ids.iter().position(|id| id == agent), |d, block| d.child(button(format!("Block {}", block + 1), false, cx).id("finding-block")
                            .on_click(cx.listener(move |this, _, _, cx| this.walk_block(block, true, cx))).test_support()))
                        .when(n > 1, |d| d.child(button(format!("Next · {} of {n}", i % n + 1), false, cx).id("next-finding")
                            .on_click(cx.listener(move |this, _, _, cx| { this.walk.as_mut().unwrap().finding_index = Some((i + 1) % n); cx.notify(); })))))
            })
            .child(div().id("walkthrough-search").test_support()
                .capture_action(cx.listener(|this, _: &input::MoveDown, _, cx| {
                    cx.stop_propagation();
                    this.move_block(1, false, cx);
                }))
                .capture_action(cx.listener(|this, _: &input::MoveUp, _, cx| {
                    cx.stop_propagation();
                    this.move_block(-1, false, cx);
                }))
                .capture_action(cx.listener(|this, _: &input::Enter, window, cx| {
                    cx.stop_propagation();
                    this.move_block(0, true, cx);
                    if this.in_block() { window.focus(&this.focus, cx); }
                }))
                .child(BlockSearch(cx.entity())))
            .child(div().flex().flex_wrap().gap(u(6.)).children([
                (Filter::All, "All", "walkthrough-all"),
                (Filter::Remaining, "Remaining", "walkthrough-remaining"),
                (Filter::Attention, "Needs attention", "walkthrough-attention"),
            ].into_iter().map(|(filter, label, id)| button(label, walk.filter == filter, cx).id(id)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.walk.as_mut().unwrap().filter = filter;
                    this.reset_selection(cx);
                    window.focus(&this.focus, cx);
                })).test_support())))
            .when(rows > 0, |d| d.child(list))
            .when(rows == 0, |d| d.child(div().id("walkthrough-empty").text_color(p.fg_muted).child("No matching blocks.").test_support()))
            .when_some(self.planner().and_then(|t| t.plan_change.as_ref()), |d, change| {
                d.child(div().text_color(p.accent).child(format!("Proposed change · {} blocks", change.plan.blocks.len())))
                    .child(crate::markdown::markdown("plan-change-reason", &change.reason, false, opts))
                    .when(self.pending.is_none() && !self.planner_busy(), |d| d.child(div().flex().gap(u(6.))
                        .child(button("Apply", true, cx).id("apply-plan").on_click(cx.listener(|this, _, _, cx| this.decide_change(true, cx))).test_support())
                        .child(button("Dismiss", false, cx).id("dismiss-plan").on_click(cx.listener(|this, _, _, cx| this.decide_change(false, cx))).test_support())))
            })
            .into_any_element()
    }

    fn block_row(&self, plan: &WalkthroughPlan, i: usize, selected: usize, cx: &Context<Self>) -> AnyElement {
        let p = palette(cx).clone();
        let walk = self.walk.as_ref().unwrap();
        let block = &plan.blocks[i];
        let id = &self.planner().unwrap().block_ids[i];
        let thread = self.block_thread(i);
        let (mark, state) = if walk.changed.contains(id) { ("↻", "Review again") }
            else if walk.checking.contains(id) { ("…", "Check pending") }
            else if walk.reviewed.contains(id) { ("✓", "Reviewed") }
            else if walk.skipped.contains(id) { ("–", "Skipped") }
            else if walk.opened.contains(id) { ("◐", "In progress") }
            else if thread.is_some() { ("●", "Ready") }
            else { ("○", "Not started") };
        let status = if let Some(turn) = walk.background.get(id) {
            if !turn.requests.is_empty() { "Needs access" } else if walk.preparing.contains(&i) { "Preparing…" } else { "Running…" }
        } else if thread.is_some_and(|t| t.messages.last().is_some_and(|m| m.error)) { "Error" }
        else if thread.is_some_and(|t| self.new_finding(t, cx)) { "New finding since review" } else { state };
        let files = block.files.iter().map(WalkthroughLocation::path).collect::<HashSet<_>>().len();
        let unit = if files == 1 { "file" } else { "files" };
        div().id(SharedString::from(format!("walkthrough-block-{i}"))).w_full().h(u(62.)).px(u(8.)).flex().flex_col().justify_center().gap(u(4.))
            .border_t_1().border_color(p.border)
            .when(i == selected, |d| d.bg(p.selection))
            .when(!walk.loading, |d| d.cursor_pointer().hover(|d| d.bg(p.bg_elevated)).on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.focus, cx);
                this.walk_block(i, true, cx);
            })))
            .child(div().flex().items_center().gap(u(6.))
                .child(div().text_color(p.accent).child(mark))
                .child(div().flex_1().min_w(px(0.)).text_ellipsis().font_weight(FontWeight::SEMIBOLD).child(format!("{}. {}", i + 1, preview(&block.title))))
                .child(div().flex_shrink_0().text_size(u(11.)).text_color(p.fg_muted).child(format!("{status} · {files} {unit}"))))
            .child(div().text_size(u(12.)).text_color(p.fg_muted).text_ellipsis().child(thread.and_then(assessment_label).unwrap_or_else(|| preview(&block.description))))
            .test_support().into_any_element()
    }
}
