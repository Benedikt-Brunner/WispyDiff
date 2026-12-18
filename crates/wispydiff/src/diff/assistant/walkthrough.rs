//! A range's walkthrough uses the same streaming chat, model picker and review tools as Assistant.
use super::*;
use wispy_core::assistant::{WalkthroughBlock, WalkthroughLocation, WalkthroughPlan, WalkthroughRole};
use wispy_core::github::Side;

pub(super) struct Walk {
    pub(super) role: WalkthroughRole,
    head: String,
    loading: bool,
    start: bool,
    selected: usize,
    block_id: Option<String>,
    location: usize,
    scroll: gpui_kit::UniformListScrollHandle,
    reviewed: HashSet<String>,
    skipped: HashSet<String>,
    opened: HashSet<String>,
    paused: bool,
    attempted: HashMap<String, i64>,
    preparing: HashSet<usize>,
    pub(super) background: HashMap<String, Pending>,
    queue: std::collections::VecDeque<usize>,
}

const PLACEMENT: &str = "walkthrough.placement";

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
        if self.s(cx).walkthrough.window.is_some() || self.assistant.as_ref().is_some_and(|a| a.read(cx).walk.is_some()) {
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
                    block_id: None,
                    location: 0,
                    scroll: gpui_kit::UniformListScrollHandle::new(),
                    reviewed: HashSet::new(),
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
                    window.focus(&this.focus_handle_diff(), cx);
                    if matches!(event, AssistantPanelEvent::Detach) {
                        settings::set_pref(cx, PLACEMENT, "window");
                        crate::assistant_window::show_walkthrough(this.session.clone(), cx);
                    } else {
                        this.scope_block(None, cx);
                    }
                }
                AssistantPanelEvent::Dock => {
                    settings::set_pref(cx, PLACEMENT, "sidebar");
                    crate::assistant_window::close_walkthrough(&this.session, cx);
                    panel.update(cx, |p, cx| p.rehome(window, false, cx));
                    this.assistant = Some(panel.clone());
                }
                AssistantPanelEvent::OpenRef(r) => this.open_ref(r.clone(), window, cx),
                AssistantPanelEvent::OpenComment(id) => this.open_comment(id, cx),
                AssistantPanelEvent::ScopeBlock(block) => this.scope_block(block.clone(), cx),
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
            self.panel = None;
            self.assistant = Some(panel);
        } else if start {
            crate::assistant_window::show_walkthrough(self.session.clone(), cx);
        }
        cx.notify();
    }
}

impl AssistantPanel {
    pub(super) fn planner(&self) -> Option<&Thread> {
        self.threads.iter().find(|t| t.walkthrough == Some(WalkthroughRole::Planner))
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
        if self.planner().is_none_or(|p| p.block_ids == thread.block_ids) { return; }
        let walk = self.walk.as_mut().unwrap();
        walk.queue.clear();
        walk.selected = walk.selected.min(plan.blocks.len() - 1);
        if let Some(id) = &walk.block_id {
            let slot = thread.block_ids.iter().position(|b| b == id);
            settings::set(cx, &format!("walkthrough.{}.block", thread.id), slot);
            if let Some(index) = slot {
                walk.selected = index;
                walk.role = WalkthroughRole::Block { plan: plan.clone(), index };
            }
        }
    }

    pub(super) fn wake_agents(&mut self, cx: &mut Context<Self>) {
        let Some(walk) = &self.walk else { return };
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
            let choice = (self.provider, (!self.model.is_empty()).then(|| self.model.clone()), (!self.effort.is_empty()).then(|| self.effort.clone()));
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
        threads.retain(|t| t.prs == self.view_prs && t.walkthrough_head.as_ref() == Some(&walk.head));
        self.threads = threads;
        let start = walk.start;
        if let Some(planner) = self.planner() {
            let key = format!("walkthrough.{}", planner.id);
            let id = planner.id.clone();
            let walk = self.walk.as_mut().unwrap();
            walk.reviewed = settings::get(cx, &format!("{key}.reviewed")).unwrap_or_default();
            walk.skipped = settings::get(cx, &format!("{key}.skipped")).unwrap_or_default();
            walk.opened = settings::get(cx, &format!("{key}.opened")).unwrap_or_default();
            walk.paused = settings::get(cx, &format!("{key}.paused")).unwrap_or_default();
            // Restoring a saved conversation must never itself start a paid turn.
            if !walk.paused {
                walk.attempted = self.threads.iter().map(|t| (t.id.clone(), t.pending_mail)).collect();
            }
            self.show_thread(Some(id), cx);
            if let Some(index) = settings::get(cx, &format!("{key}.block")) {
                self.walk_block(index, false, cx);
            }
        } else if start {
            self.start_walk(cx);
        }
    }

    fn start_walk(&mut self, cx: &mut Context<Self>) {
        let walk = self.walk.as_mut().unwrap();
        walk.start = true;
        if !walk.loading && self.pending.is_none() && self.planner().is_none() {
            self.begin_review("Plan this walkthrough.", cx);
        }
    }

    fn begin_review(&mut self, question: &str, cx: &mut Context<Self>) {
        let (provider, model, effort) = self.choice();
        self.ask(question.into(), Vec::new(), (provider, (!model.is_empty()).then_some(model), (!effort.is_empty()).then_some(effort)), Turn::Question, cx);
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

    pub(super) fn move_block(&mut self, delta: isize, open: bool, cx: &mut Context<Self>) {
        let Some(count) = self.planner().and_then(|p| p.plan.as_ref()).map(|p| p.blocks.len()) else { return };
        let walk = self.walk.as_mut().unwrap();
        let index = walk.selected.saturating_add_signed(delta).min(count - 1);
        if open {
            self.walk_block(index, true, cx);
        } else {
            walk.selected = index;
            walk.scroll.scroll_to_item(index, gpui_kit::ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn walk_block(&mut self, index: usize, start: bool, cx: &mut Context<Self>) {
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
        let location = settings::get::<usize>(cx, &format!("walkthrough.{block_id}.location")).unwrap_or(0).min(block.files.len() - 1);
        self.leave_block();
        let walk = self.walk.as_mut().unwrap();
        if start { settings::set(cx, &format!("{key}.block"), index); }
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

    pub(super) fn step_location(&mut self, delta: isize, cx: &mut Context<Self>) {
        let walk = self.walk.as_mut().unwrap();
        let WalkthroughRole::Block { plan, index } = &walk.role else { return };
        let Some(next) = walk.location.checked_add_signed(delta) else { return };
        let Some(location) = plan.blocks[*index].files.get(next) else { return };
        walk.location = next;
        cx.emit(AssistantPanelEvent::WalkLocation(location.clone()));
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
        let WalkthroughRole::Block { index, .. } = &walk.role else { return };
        let Some(block) = ids.get(*index).filter(|b| Some(*b) == walk.block_id.as_ref()) else { return };
        walk.reviewed.remove(block);
        walk.skipped.remove(block);
        if skip { walk.skipped.insert(block.clone()); } else { walk.reviewed.insert(block.clone()); }
        settings::set(cx, &format!("walkthrough.{id}.reviewed"), &walk.reviewed);
        settings::set(cx, &format!("walkthrough.{id}.skipped"), &walk.skipped);
        cx.notify();
        if !advance { return; }
        let next = (1..ids.len()).map(|n| (index + n) % ids.len()).find(|i| {
            !walk.reviewed.contains(&ids[*i]) && !walk.skipped.contains(&ids[*i])
        });
        match next {
            Some(i) => self.walk_block(i, true, cx),
            _ => self.walk_overview(cx),
        }
    }

    pub(super) fn walk_header(&self, cx: &Context<Self>) -> AnyElement {
        let header = div().flex().flex_1().min_w(px(0.)).items_center().gap(u(8.));
        match &self.walk.as_ref().unwrap().role {
            WalkthroughRole::Planner => header.child(div().font_weight(FontWeight::SEMIBOLD).child("Walkthrough")).child(self.view_label.clone()),
            WalkthroughRole::Block { index, plan } => header
                .child(button("‹ All blocks", false, cx).id("walkthrough-overview")
                    .on_click(cx.listener(|this, _, _, cx| this.walk_overview(cx))).test_support())
                .child(format!("Block {} of {}", index + 1, plan.blocks.len())),
        }.when(self.planner().is_some(), |d| {
            let paused = self.walk.as_ref().unwrap().paused;
            d.child(button(if paused { "Resume agents" } else { "Pause agents" }, paused, cx)
                .id("walkthrough-pause").on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))).test_support())
        }).into_any_element()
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
            let location = &block.files[walk.location];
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
                .child(div().id("block-description").max_h(u(160.)).overflow_y_scroll()
                    .child(crate::markdown::markdown("block-scope", &block.description, false, opts)))
                .child(div().flex().items_center().gap(u(6.)).text_size(u(12.))
                    .child(div().text_color(p.fg_muted).child(format!("{} / {}", walk.location + 1, block.files.len())))
                    .child(div().id("walkthrough-location").flex_1().min_w(px(0.)).text_ellipsis().cursor_pointer().text_color(p.accent)
                        .child(label).on_click(cx.listener(|this, _, _, cx| this.step_location(0, cx))).test_support())
                    .children([("location-previous", "↑", -1), ("location-next", "↓", 1)].into_iter().map(|(id, arrow, delta)| {
                        let enabled = walk.location.checked_add_signed(delta).is_some_and(|i| i < block.files.len());
                        button(arrow, false, cx).id(id).when(!enabled, |d| d.opacity(0.4).cursor_default())
                            .when(enabled, |d| d.on_click(cx.listener(move |this, _, _, cx| this.step_location(delta, cx)))).test_support()
                    })))
                .when(!self.planner().is_some_and(|t| t.block_ids.get(*index) == walk.block_id.as_ref()), |d| d.child("Block replaced · See all blocks for the updated plan"))
                .when(self.pending.is_none() && self.planner().is_some_and(|t| t.block_ids.get(*index) == walk.block_id.as_ref()), |d| d.child(div().flex().flex_wrap().gap(u(6.))
                    .child(button("Reviewed & next", true, cx).id("walkthrough-reviewed").on_click(cx.listener(|this, _, _, cx| this.finish_block(false, true, cx))).test_support())
                    .child(button(if self.active.as_ref().is_some_and(|id| walk.reviewed.contains(id)) { "✓ Reviewed" } else { "Mark reviewed" }, false, cx).id("walkthrough-stay").on_click(cx.listener(|this, _, _, cx| this.finish_block(false, false, cx))).test_support())
                    .child(button("Skip", false, cx).id("walkthrough-skip").on_click(cx.listener(|this, _, _, cx| this.finish_block(true, true, cx))).test_support())))
                .into_any_element();
        }
        let Some(plan) = self.planner().and_then(|t| t.plan.as_ref()) else {
            return if walk.loading || self.pending.is_some() {
                section.child(if walk.loading { "Loading walkthrough…" } else { "Planning review blocks…" })
            } else {
                section.child(button(if walk.start { "Retry planning" } else { "Start walkthrough" }, true, cx).id("walkthrough-start")
                    .on_click(cx.listener(|this, _, _, cx| this.begin_review("Plan this walkthrough.", cx))).test_support())
            }.into_any_element();
        };
        let count = plan.blocks.len();
        let list = gpui_kit::uniform_list("walkthrough-list", count, cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
            let Some(plan) = this.planner().and_then(|t| t.plan.as_ref()) else { return Vec::new() };
            range.map(|i| this.block_row(plan, i, cx)).collect()
        })).track_scroll(&walk.scroll).w_full().h(u((count.min(5) * 62) as f32));
        let ids = &self.planner().unwrap().block_ids;
        let reviewed = ids.iter().filter(|id| walk.reviewed.contains(*id)).count();
        let skipped = ids.iter().filter(|id| walk.skipped.contains(*id)).count();
        section.child(div().id("walkthrough-goal").max_h(u(200.)).overflow_y_scroll()
            .child(crate::markdown::markdown("plan-goal", &plan.goal, false, opts)))
            .child(div().text_size(u(12.)).text_color(p.fg_muted).child(format!("{reviewed} / {count} reviewed · {skipped} skipped · {} excluded", plan.excluded.len())))
            .child(list)
            .when_some(self.planner().and_then(|t| t.plan_change.as_ref()), |d, change| {
                d.child(div().text_color(p.accent).child(format!("Proposed change · {} blocks", change.plan.blocks.len())))
                    .child(crate::markdown::markdown("plan-change-reason", &change.reason, false, opts))
                    .when(self.pending.is_none() && !self.planner_busy(), |d| d.child(div().flex().gap(u(6.))
                        .child(button("Apply", true, cx).id("apply-plan").on_click(cx.listener(|this, _, _, cx| this.decide_change(true, cx))).test_support())
                        .child(button("Dismiss", false, cx).id("dismiss-plan").on_click(cx.listener(|this, _, _, cx| this.decide_change(false, cx))).test_support())))
            })
            .when(!walk.preparing.is_empty(), |d| {
                let n = walk.preparing.len() + walk.queue.len();
                d.child(div().text_color(p.fg_muted).child(if n == 1 { "Preparing 1 block…".into() } else { format!("Preparing {n} blocks…") }))
            })
            .when(!walk.paused && self.pending.is_none() && !walk.loading && walk.queue.is_empty() && (0..count).any(|i| self.unstarted(i)), |d| {
                d.child(button("Prepare all", false, cx).id("walkthrough-prepare").on_click(cx.listener(|this, _, _, cx| this.prepare_all(cx))).test_support())
            }).into_any_element()
    }

    fn block_row(&self, plan: &WalkthroughPlan, i: usize, cx: &Context<Self>) -> AnyElement {
        let p = palette(cx).clone();
        let walk = self.walk.as_ref().unwrap();
        let block = &plan.blocks[i];
        let id = &self.planner().unwrap().block_ids[i];
        let thread = self.block_thread(i);
        let (mark, state) = if walk.reviewed.contains(id) { ("✓", "Reviewed") }
            else if walk.skipped.contains(id) { ("–", "Skipped") }
            else if walk.opened.contains(id) { ("◐", "In progress") }
            else if thread.is_some() { ("●", "Ready") }
            else { ("○", "Not started") };
        let status = if let Some(turn) = walk.background.get(id) {
            if !turn.requests.is_empty() { "Needs access" } else if walk.preparing.contains(&i) { "Preparing…" } else { "Running…" }
        } else if thread.is_some_and(|t| t.messages.last().is_some_and(|m| m.error)) { "Error" } else { state };
        let files = block.files.iter().map(WalkthroughLocation::path).collect::<HashSet<_>>().len();
        let unit = if files == 1 { "file" } else { "files" };
        div().id(SharedString::from(format!("walkthrough-block-{i}"))).w_full().h(u(62.)).px(u(8.)).flex().flex_col().justify_center().gap(u(4.))
            .border_t_1().border_color(p.border)
            .when(i == walk.selected, |d| d.bg(p.selection))
            .when(!walk.loading, |d| d.cursor_pointer().hover(|d| d.bg(p.bg_elevated)).on_click(cx.listener(move |this, _, _, cx| this.walk_block(i, true, cx))))
            .child(div().flex().items_center().gap(u(6.))
                .child(div().text_color(p.accent).child(mark))
                .child(div().flex_1().min_w(px(0.)).text_ellipsis().font_weight(FontWeight::SEMIBOLD).child(format!("{}. {}", i + 1, preview(&block.title))))
                .child(div().flex_shrink_0().text_size(u(11.)).text_color(p.fg_muted).child(format!("{status} · {files} {unit}"))))
            .child(div().text_size(u(12.)).text_color(p.fg_muted).text_ellipsis().child(preview(&block.description)))
            .test_support().into_any_element()
    }
}
