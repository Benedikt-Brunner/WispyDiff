//! Context follows the reader. Only an explicit jump moves the diff.
use super::*;
use crate::diff::{layout::{Item, Mode}, selection::Side as Column};
use wispy_core::{assistant::ReadingNote, github::Side};

#[derive(Default)]
pub(super) struct Reading {
    // A note can be relevant in several files. Keep the matching anchor too.
    current: Option<(usize, usize)>,
    expanded: bool,
    pin: Pin,
}

#[derive(Default)]
enum Pin {
    #[default]
    Follow,
    Jumping,
    At(usize),
}

impl DiffViewer {
    fn reading_panel(&self, cx: &App) -> Option<Entity<AssistantPanel>> {
        let panels = &self.s(cx).walkthrough;
        let panel = panels.current()?;
        if self.assistant.as_ref() != Some(&panel) && panels.window.is_none() { return None; }
        let p = panel.read(cx);
        (p.stack_id == self.stack_id && p.notes().is_some_and(|notes| !notes.is_empty())).then_some(panel)
    }

    // List bounds are valid after layout, including after a jump that unfolded code.
    pub(in crate::diff) fn follow_reading(&self, cx: &mut Context<Self>) {
        let Some(panel) = self.reading_panel(cx) else { return };
        let viewer = cx.entity();
        cx.defer(move |cx| panel.update(cx, |p, cx| {
            let Some(notes) = p.notes() else { return };
            let diff = viewer.read(cx);
            let top = diff.list.logical_scroll_top().item_ix;
            let reading = &p.walk.as_ref().unwrap().reading;
            if diff.file_view.is_none() {
                match reading.pin {
                    Pin::Jumping => {
                        if diff.pending_jump.is_none() && diff.pending_jump_now.is_none() {
                            p.walk.as_mut().unwrap().reading.pin = Pin::At(top);
                        }
                        return;
                    }
                    Pin::At(item) if item == top => return,
                    _ => {}
                }
            }
            let current = diff.visible_note(notes, top);
            let reading = &mut p.walk.as_mut().unwrap().reading;
            reading.pin = Pin::Follow;
            if reading.current != current {
                reading.current = current;
                cx.notify();
            }
        }));
    }

    fn visible_note(&self, notes: &[ReadingNote], top: usize) -> Option<(usize, usize)> {
        if self.file_view.is_some() { return None; }
        let viewport = self.list.viewport_bounds();
        let focus = viewport.top() + viewport.size.height / 3.;
        let mut best = None;
        for item in top..self.built.items.len() {
            let Some(bounds) = self.list.bounds_for_item(item) else { break };
            if bounds.top() >= viewport.bottom() { break; }
            let Item::Row(row) = self.built.items[item] else { continue };
            let Some(segment) = self.built.segment_at(row) else { continue };
            let Some(hit) = self.note_at(notes, segment.file, row - segment.start, Column::Unified) else { continue };
            let distance = (bounds.center().y - focus).abs();
            if best.is_none_or(|(d, _)| distance < d) { best = Some((distance, hit)); }
        }
        best.map(|(_, hit)| hit)
    }

    pub(in crate::diff) fn read_at_click(&self, file: usize, offset: u32, column: Column, cx: &mut App) {
        let Some(panel) = self.reading_panel(cx) else { return };
        panel.update(cx, |p, cx| {
            let current = self.note_at(p.notes().unwrap(), file, offset, column);
            let reading = &mut p.walk.as_mut().unwrap().reading;
            reading.current = current;
            reading.pin = Pin::At(self.list.logical_scroll_top().item_ix);
            reading.expanded = false;
            cx.notify();
        });
    }

    fn note_at(&self, notes: &[ReadingNote], file: usize, offset: u32, column: Column) -> Option<(usize, usize)> {
        let path = &self.view.summary.files[file].path;
        let (head, base) = match self.built.segments[file].mode {
            Mode::Unified => self.unified_lines(file, offset),
            Mode::Split if offset > 0 => self.split.get(&file).and_then(|rows| rows.get(offset as usize - 1))
                .map_or((None, None), |row| (row.n, row.o)),
            _ => (None, None),
        };
        // Where ranges overlap, the narrowest one is more specific than a file note.
        let mut best = None;
        for (i, note) in notes.iter().enumerate() {
            for (j, location) in note.locations.iter().enumerate() {
                if location.path() != path { continue; }
                let width = match location {
                    WalkthroughLocation::File(_) => u32::MAX,
                    WalkthroughLocation::Lines { side, start_line, end_line, .. } => {
                        let line = match side {
                            Side::Left if column != Column::New => base,
                            Side::Right if column != Column::Old => head,
                            _ => None,
                        };
                        if !line.is_some_and(|n| (*start_line..=*end_line).contains(&n)) { continue; }
                        end_line - start_line
                    }
                };
                if best.is_none_or(|(w, _)| width < w) { best = Some((width, (i, j))); }
            }
        }
        best.map(|(_, hit)| hit)
    }
}

impl AssistantPanel {
    fn notes(&self) -> Option<&[ReadingNote]> {
        let id = self.walk.as_ref()?.block_id.as_ref()?;
        self.threads.iter().find(|t| &t.id == id)?.reading_notes.as_deref()
    }

    pub(in crate::diff::assistant) fn refresh_notes(&mut self, thread: &Thread, cx: &mut Context<Self>) {
        if self.in_block() && self.active.as_ref() == Some(&thread.id) && self.notes() != thread.reading_notes.as_deref() {
            self.walk.as_mut().unwrap().reading = Reading::default();
            cx.emit(AssistantPanelEvent::ThreadsChanged);
        }
    }

    pub(super) fn remember_note(&self, cx: &App) {
        let walk = self.walk.as_ref().unwrap();
        if let (Some(id), Some((i, j)), Some(notes)) = (&walk.block_id, walk.reading.current, self.notes()) {
            settings::set(cx, &format!("walkthrough.{id}.anchor"), &notes[i].locations[j]);
        }
    }

    pub(super) fn resume_reading(&mut self, cx: &mut Context<Self>) {
        let walk = self.walk.as_ref().unwrap();
        let WalkthroughRole::Block { plan, index } = &walk.role else { return };
        let id = walk.block_id.as_ref().unwrap();
        if let Some(notes) = self.notes().filter(|notes| !notes.is_empty()) {
            let saved = settings::get::<WalkthroughLocation>(cx, &format!("walkthrough.{id}.anchor"));
            let at = notes.iter().enumerate().find_map(|(i, note)| {
                note.locations.iter().position(|loc| Some(loc) == saved.as_ref()).map(|j| (i, j))
            });
            return self.jump_note(walk.reading.current.or(at).unwrap_or_default(), cx);
        }
        // Older discussions can still resume without turning the assignment into a checklist.
        let last = settings::get::<usize>(cx, &format!("walkthrough.{id}.location")).unwrap_or(0);
        let legacy = self.block_thread(*index).and_then(|t| t.locations.get(last));
        let files = &plan.blocks[*index].files;
        let location = legacy.or_else(|| files.get(last)).unwrap_or(&files[0]);
        cx.emit(AssistantPanelEvent::WalkLocation(location.clone()));
    }

    fn jump_note(&mut self, (i, j): (usize, usize), cx: &mut Context<Self>) {
        let Some(location) = self.notes().and_then(|notes| notes.get(i)?.locations.get(j)) else { return };
        cx.emit(AssistantPanelEvent::WalkLocation(location.clone()));
        self.walk.as_mut().unwrap().reading = Reading { current: Some((i, j)), expanded: false, pin: Pin::Jumping };
        self.remember_note(cx);
        cx.notify();
    }

    fn adjacent_note(&self, delta: isize) -> Option<usize> {
        let count = self.notes()?.len();
        let i = match self.walk.as_ref()?.reading.current {
            Some((i, _)) => i.checked_add_signed(delta)?,
            None if delta > 0 => 0,
            None => count.checked_sub(1)?,
        };
        (i < count).then_some(i)
    }

    pub(in crate::diff::assistant) fn step_location(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(i) = self.adjacent_note(delta) { self.jump_note((i, 0), cx); }
    }

    pub(super) fn context_notes(&self, opts: &RenderOptions, cx: &Context<Self>) -> Option<AnyElement> {
        let walk = self.walk.as_ref()?;
        let Some(notes) = self.notes() else {
            return (self.pending.is_none() && self.active.is_some() && !walk.paused).then(|| {
                link_button("Get context notes", cx).id("get-notes").on_click(cx.listener(|this, _, _, cx| {
                    this.begin_review("Use set_locations to group related changes by caller or design constraint. Cite evidence for why each matters. Skip code narration and leave drafts unchanged.", cx);
                })).test_support().into_any_element()
            });
        };
        if notes.is_empty() { return None; }
        let p = palette(cx).clone();
        let Reading { current, expanded, .. } = walk.reading;
        let label = if expanded { "▾ Suggested order".into() } else { format!("▸ Context ({})", notes.len()) };
        let header = div().flex().items_center().gap(u(6.))
            .child(link_button(label, cx).id("note-list").flex_1().on_click(cx.listener(move |this, _, _, cx| {
                this.walk.as_mut().unwrap().reading.expanded = !expanded;
                cx.notify();
            })).test_support())
            .when(!expanded && notes.len() > 1, |d| d.children([("location-previous", "↑", -1), ("location-next", "↓", 1)].into_iter().map(|(id, arrow, delta)| {
                let enabled = self.adjacent_note(delta).is_some();
                button(arrow, false, cx).id(id).when(!enabled, |d| d.opacity(0.4).cursor_default())
                    .when(enabled, |d| d.on_click(cx.listener(move |this, _, _, cx| this.step_location(delta, cx)))).test_support()
            })));
        let mut card = div().flex().flex_col().gap(u(4.)).rounded(u(6.)).p(u(8.)).bg(p.selection.opacity(0.3)).child(header);
        if expanded {
            card = card.children(notes.iter().enumerate().map(|(i, note)| {
                link_button(format!("{}. {}", i + 1, note.title), cx).id(("note-jump", i)).text_ellipsis()
                    .when(current.is_some_and(|(at, _)| at == i), |d| d.font_weight(FontWeight::SEMIBOLD))
                    .on_click(cx.listener(move |this, _, _, cx| this.jump_note((i, 0), cx))).test_support()
            }));
        } else if let Some((i, at)) = current {
            let note = &notes[i];
            card = card.child(div().id(("reading-note", i)).max_h(u(144.)).overflow_y_scroll()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(note.title.clone()))
                .child(crate::markdown::markdown(("note-context", i), &note.context, false, opts))
                .child(div().flex().flex_wrap().gap(u(6.)).children(note.locations.iter().enumerate().map(|(j, loc)| {
                    let name = loc.path().rsplit('/').next().unwrap();
                    let label = match loc {
                        WalkthroughLocation::File(_) => name.to_owned(),
                        WalkthroughLocation::Lines { side, start_line, end_line, .. } => {
                            let end = if start_line == end_line { String::new() } else { format!("–{end_line}") };
                            let base = if *side == Side::Left { " (base)" } else { "" };
                            format!("{name}:{start_line}{end}{base}")
                        }
                    };
                    link_button(label, cx).id(("note-source", j)).text_ellipsis()
                        .when(at == j, |d| d.font_weight(FontWeight::SEMIBOLD))
                        .on_click(cx.listener(move |this, _, _, cx| this.jump_note((i, j), cx))).test_support()
                }))).test_support());
        }
        Some(card.into_any_element())
    }
}
