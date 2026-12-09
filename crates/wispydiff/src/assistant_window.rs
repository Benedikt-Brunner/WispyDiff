//! The assistant in a window of its own ("pop out" in its sidebar). It shows the assistant panel of
//! the stack in view in the main window, following it to another range, stack or repo; "dock"
//! puts it back into the diff's sidebar. Where it's shown is remembered; closing the window hides
//! it until `a` opens it again. It closes with the main window.

use gpui_kit::component::{Root, TitleBar};
use gpui_kit::prelude::*;
use gpui_kit::{div, px, size, AnyWindowHandle, App, Bounds, Context, Entity, Render, Subscription, WeakEntity, Window, WindowBounds, WindowOptions};

use crate::diff::assistant::AssistantPanel;
use crate::session::Session;
use crate::ui::{palette, u};

pub struct AssistantWindow {
    session: WeakEntity<Session>,
    panel: Option<Entity<AssistantPanel>>,
    _subscriptions: Vec<Subscription>,
}

/// Opens the assistant's window (or brings it to the front), its question box focused.
pub fn show(session: Entity<Session>, cx: &mut App) {
    if let Some(handle) = session.read(cx).assistant.window {
        let shown = handle.update(cx, |_, window, cx| {
            if let Some(panel) = session.read(cx).assistant.current() {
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
    let bounds = Bounds::centered(None, size(px(520.), px(860.)), cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(320.), px(360.))),
            app_id: Some("wispydiff".into()),
            ..TitleBar::window_options()
        },
        |window, cx| {
            window.set_window_title("WispyDiff Assistant");
            let view = cx.new(|cx| AssistantWindow::new(weak, window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        },
    );
    if let Ok(handle) = opened {
        let handle: AnyWindowHandle = handle.into();
        session.update(cx, |s, _| s.assistant.window = Some(handle));
    }
}

/// Closes the assistant's window, if it's open.
pub fn close(session: &Entity<Session>, cx: &mut App) {
    if let Some(handle) = session.update(cx, |s, _| s.assistant.window.take()) {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

impl AssistantWindow {
    fn new(session: WeakEntity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(session) = session.upgrade() {
            // The stack in view changes in the session (a new viewer attaches its repo's panel).
            subscriptions.push(cx.observe_in(&session, window, |this, _, window, cx| this.sync(window, cx)));
        }
        subscriptions.push(cx.on_release(|this: &mut Self, cx| {
            if let Some(session) = this.session.upgrade() {
                session.update(cx, |s, _| s.assistant.window = None);
            }
        }));
        let mut this = AssistantWindow { session, panel: None, _subscriptions: subscriptions };
        this.sync(window, cx);
        if let Some(panel) = &this.panel {
            panel.update(cx, |p, cx| p.focus_question(window, cx));
        }
        this
    }

    /// Shows the panel of the stack in view.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.upgrade() else { return };
        let panel = session.read(cx).assistant.current();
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
        let title = match (&self.panel, repo) {
            (Some(panel), Some(repo)) => format!("Assistant · {repo} {}", panel.read(cx).view_label()),
            _ => "Assistant".to_string(),
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.bg_sidebar)
            .text_color(p.fg)
            .font_family(crate::ui::sans_family(cx))
            .child(TitleBar::new().child(div().flex().items_center().px(u(8.)).text_size(u(12.)).text_color(p.fg_muted).child(title)))
            .child(match &self.panel {
                Some(panel) => div().flex_1().min_h(px(0.)).flex().flex_col().child(panel.clone()).into_any_element(),
                None => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(u(13.))
                    .text_color(p.fg_muted)
                    .child("Open a PR to ask about it.")
                    .into_any_element(),
            })
            .children(Root::render_notification_layer(window, cx))
    }
}
