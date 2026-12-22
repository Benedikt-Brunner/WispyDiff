//! Assistant and Walkthrough can each pop out into their own window. Each follows the main
//! window to another range, stack or repo; "dock" puts it back into the diff's sidebar.
//! Each closes with the main window and opens where it was last: size,
//! maximized or full screen, and (where the platform lets an app place its windows, not on
//! Wayland) position and display.

use gpui_kit::component::{Root, TitleBar};
use gpui_kit::prelude::*;
use gpui_kit::{div, point, px, size, AnyWindowHandle, App, Bounds, Context, DisplayId, Entity, Render, Subscription, WeakEntity, Window, WindowBounds, WindowOptions};
use serde::{Deserialize, Serialize};

use crate::diff::assistant::{AssistantPanel, Panels};
use crate::session::Session;
use crate::ui::{palette, u};

pub struct AssistantWindow {
    kind: Kind,
    session: WeakEntity<Session>,
    panel: Option<Entity<AssistantPanel>>,
    /// Where the window is, kept as it moves (remembered when it closes).
    placement: Placement,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Copy)]
enum Kind {
    Assistant,
    Walkthrough,
}

impl Kind {
    fn panels(self, session: &Session) -> &Panels {
        match self {
            Self::Assistant => &session.assistant,
            Self::Walkthrough => &session.walkthrough,
        }
    }

    fn panels_mut(self, session: &mut Session) -> &mut Panels {
        match self {
            Self::Assistant => &mut session.assistant,
            Self::Walkthrough => &mut session.walkthrough,
        }
    }

    fn placement_key(self) -> &'static str {
        match self {
            Self::Assistant => "assistant.windowPlacement",
            Self::Walkthrough => "walkthrough.windowPlacement",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Assistant => "Assistant",
            Self::Walkthrough => "Walkthrough",
        }
    }
}

/// Where the window was: its bounds (when maximized or full screen, the ones it returns to), its
/// state, and its display.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    /// "windowed", "maximized" or "fullscreen".
    pub state: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// The display's stable id.
    pub display: Option<String>,
}

impl Placement {
    fn of(window: &Window, cx: &App) -> Self {
        let (state, bounds) = match window.window_bounds() {
            WindowBounds::Windowed(b) => ("windowed", b),
            WindowBounds::Maximized(b) => ("maximized", b),
            WindowBounds::Fullscreen(b) => ("fullscreen", b),
        };
        Placement {
            state: state.into(),
            x: bounds.origin.x.into(),
            y: bounds.origin.y.into(),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
            display: window.display(cx).and_then(|d| d.uuid().ok()).map(|u| u.to_string()),
        }
    }

    /// How to open the window there; on another display than it was on, when that one's gone,
    /// centred at its size.
    fn restore(&self, cx: &App) -> (WindowBounds, Option<DisplayId>) {
        let display = self.display.as_ref().and_then(|id| cx.displays().into_iter().find(|d| d.uuid().ok().is_some_and(|u| u.to_string() == *id)));
        let size = size(px(self.width.max(320.)), px(self.height.max(360.)));
        let bounds = match (&display, &self.display) {
            (None, Some(_)) => Bounds::centered(None, size, cx),
            _ => Bounds::new(point(px(self.x), px(self.y)), size),
        };
        let bounds = match self.state.as_str() {
            "maximized" => WindowBounds::Maximized(bounds),
            "fullscreen" => WindowBounds::Fullscreen(bounds),
            _ => WindowBounds::Windowed(bounds),
        };
        (bounds, display.map(|d| d.id()))
    }
}

/// Opens the assistant's window (or brings it to the front), its question box focused.
pub fn show(session: Entity<Session>, cx: &mut App) {
    show_window(Kind::Assistant, session, cx);
}

pub fn show_walkthrough(session: Entity<Session>, cx: &mut App) {
    show_window(Kind::Walkthrough, session, cx);
}

fn show_window(kind: Kind, session: Entity<Session>, cx: &mut App) {
    if let Some(handle) = kind.panels(session.read(cx)).window {
        let shown = handle.update(cx, |_, window, cx| {
            if let Some(panel) = kind.panels(session.read(cx)).current() {
                panel.update(cx, |p, cx| {
                    p.rehome(window, true, cx);
                    p.focus_question(window, cx);
                });
            }
            window.activate_window();
        });
        if shown.is_ok() {
            return;
        }
    }
    let weak = session.downgrade();
    let (bounds, display_id) = match crate::settings::get::<Placement>(cx, kind.placement_key()) {
        Some(placement) => placement.restore(cx),
        None => (WindowBounds::Windowed(Bounds::centered(None, size(px(520.), px(860.)), cx)), None),
    };
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(bounds),
            display_id,
            window_min_size: Some(size(px(320.), px(360.))),
            app_id: Some("wispydiff".into()),
            ..TitleBar::window_options()
        },
        |window, cx| {
            window.set_window_title(&format!("WispyDiff {}", kind.title()));
            let view = cx.new(|cx| AssistantWindow::new(kind, weak, window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        },
    );
    if let Ok(handle) = opened {
        let handle: AnyWindowHandle = handle.into();
        session.update(cx, |s, _| kind.panels_mut(s).window = Some(handle));
    }
}

/// Closes the assistant's window, if it's open.
pub fn close(session: &Entity<Session>, cx: &mut App) {
    close_window(Kind::Assistant, session, cx);
}

pub fn close_walkthrough(session: &Entity<Session>, cx: &mut App) {
    close_window(Kind::Walkthrough, session, cx);
}

fn close_window(kind: Kind, session: &Entity<Session>, cx: &mut App) {
    if let Some(handle) = session.update(cx, |s, _| kind.panels_mut(s).window.take()) {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

impl AssistantWindow {
    fn new(kind: Kind, session: WeakEntity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(session) = session.upgrade() {
            // The stack in view changes in the session (a new viewer attaches its repo's panel).
            subscriptions.push(cx.observe_in(&session, window, |this, _, window, cx| this.sync(window, cx)));
        }
        subscriptions.push(cx.observe_window_bounds(window, |this, window, cx| this.placement = Placement::of(window, cx)));
        subscriptions.push(cx.on_release(|this: &mut Self, cx| {
            if crate::settings::available(cx) {
                crate::settings::set(cx, this.kind.placement_key(), this.placement.clone());
            }
            if let Some(session) = this.session.upgrade() {
                let closed = session.update(cx, |s, _| this.kind.panels_mut(s).window.take().is_some());
                // Docking already cleared the window handle and keeps the selected scope.
                if closed && matches!(this.kind, Kind::Walkthrough) {
                    if let Some(panel) = &this.panel {
                        panel.update(cx, |_, cx| cx.emit(crate::diff::assistant::AssistantPanelEvent::ScopeBlock(None)));
                    }
                }
            }
        }));
        let placement = Placement::of(window, cx);
        let mut this = AssistantWindow { kind, session, panel: None, placement, _subscriptions: subscriptions };
        this.sync(window, cx);
        if let Some(panel) = &this.panel {
            panel.update(cx, |p, cx| p.focus_question(window, cx));
        }
        this
    }

    /// Shows the panel of the stack in view.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.upgrade() else { return };
        let panel = self.kind.panels(session.read(cx)).current();
        if panel == self.panel {
            return;
        }
        if let Some(panel) = &panel {
            panel.update(cx, |p, cx| p.rehome(window, true, cx));
        }
        self.panel = panel;
        cx.notify();
    }

    /// The panel shown (tests).
    pub fn panel(&self) -> Option<&Entity<AssistantPanel>> {
        self.panel.as_ref()
    }
}

impl Render for AssistantWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx).clone();
        let repo = self.session.upgrade().and_then(|s| s.read(cx).repo());
        let name = self.kind.title();
        let title = match (&self.panel, repo) {
            (Some(panel), Some(repo)) => format!("{name} · {repo} {}", panel.read(cx).view_label()),
            _ => name.to_string(),
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.bg_sidebar)
            .text_color(p.fg)
            .font_family(crate::ui::sans_family(cx))
            .child(crate::ui::title_bar(div().flex().items_center().px(u(8.)).text_size(u(12.)).text_color(p.fg_muted).child(title)))
            .child(match &self.panel {
                Some(panel) => div().flex_1().min_h(px(0.)).flex().flex_col().child(panel.clone()).into_any_element(),
                None => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(u(13.))
                    .text_color(p.fg_muted)
                    .child(match self.kind {
                        Kind::Assistant => "Open a PR to ask about it.",
                        Kind::Walkthrough => "Open a PR to start a walkthrough.",
                    })
                    .into_any_element(),
            })
            .children(Root::render_notification_layer(window, cx))
    }
}
