#[path = "support/visual.rs"]
mod visual;
use gpui::{
    Context, FocusHandle, KeyBinding, Modifiers, TestAppContext, VisualTestContext, Window,
    actions, div, prelude::*, px, rgb, size,
};
use image::{Rgba, RgbaImage};
use wasabi_testkit::{Chat, ChatPort, Event, MockServer, Session};

actions!(wasabi_lab, [SendDraft]);

// Test-only integration seam. Replace the view with the production composer
// when it exists. The harness binds a real GPUI window and sends to a fake peer.
struct ComposeProbe {
    server: MockServer,
    sender: Session,
    receiver: Session,
    focus: FocusHandle,
    draft: String,
    composing: bool,
    next_id: u64,
}
impl ComposeProbe {
    fn send(&mut self, cx: &mut Context<Self>) {
        if !self.composing
            && !self.draft.is_empty()
            && self
                .server
                .send(
                    self.sender,
                    Chat::Direct(2),
                    self.next_id,
                    self.draft.as_str().into(),
                )
                .is_ok()
        {
            self.next_id += 1;
            self.draft.clear();
            cx.notify();
        }
    }
}
impl Render for ComposeProbe {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("compose")
            .size_full()
            .flex()
            .items_end()
            .justify_end()
            .p(px(12.))
            .track_focus(&self.focus)
            .key_context("ComposeProbe")
            .on_action(cx.listener(|view, _: &SendDraft, _, cx| view.send(cx)))
            .child(
                div()
                    .id("send")
                    .debug_selector(|| "send".into())
                    .size(px(44.))
                    .bg(rgb(0x008069))
                    .on_click(cx.listener(|view, _, _, cx| view.send(cx))),
            )
    }
}
#[gpui::test]
async fn send_by_keyboard_and_pointer(cx: &mut TestAppContext) {
    let window = cx
        .update(|app| {
            app.bind_keys([KeyBinding::new("enter", SendDraft, Some("ComposeProbe"))]);
            app.open_window(Default::default(), |window, app| {
                let mut server = MockServer::default();
                let sender = server.link(1);
                let receiver = server.link(2);
                let focus = app.focus_handle();
                focus.focus(window, app);
                app.new(|_| ComposeProbe {
                    server,
                    sender,
                    receiver,
                    focus,
                    draft: "नमस्ते 👋".into(),
                    composing: true,
                    next_id: 1,
                })
            })
        })
        .await
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let root = window.root(&mut cx).unwrap();
    cx.simulate_keystrokes("enter");
    root.update(&mut cx, |v, _| {
        assert_eq!(v.server.count(), 0);
        v.composing = false;
        v.server.set_offline(1, true);
    });
    cx.simulate_keystrokes("enter");
    root.update(&mut cx, |v, _| {
        assert_eq!(v.draft, "नमस्ते 👋");
        v.server.set_offline(1, false);
    });
    cx.simulate_keystrokes("enter");
    root.update(&mut cx, |v, _| {
        assert!(v.draft.is_empty());
        let events = v.server.sync(v.receiver, 0).unwrap();
        assert!(matches!(events.as_slice(),[Event::Message(_,body)] if *body=="नमस्ते 👋".into()));
        v.draft = "second".into();
    });
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds("send")
        .expect("send target must be visible");
    cx.simulate_click(bounds.center(), Modifiers::default());
    root.read_with(&cx, |v, _| {
        assert!(v.draft.is_empty());
        assert_eq!(v.server.sync(v.receiver, 0).unwrap().len(), 2);
    });
    for width in [400., 1024., 1366.] {
        cx.simulate_resize(size(px(width), px(720.)));
        cx.run_until_parked();
        let bounds = cx.debug_bounds("send").expect("send target after resize");
        assert_eq!(bounds.size, size(px(44.), px(44.)));
        assert_eq!(bounds.right(), px(width - 12.));
        assert_eq!(bounds.bottom(), px(708.));
    }
}

#[test]
fn pixel_diff_rejects_missing_changed_or_resized_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let golden = dir.path().join("reference.png");
    let diff = dir.path().join("diff.png");
    let mut sample = RgbaImage::new(6, 4);
    assert!(visual::compare(&golden, &sample, &diff).is_err());
    sample.save(&golden).unwrap();
    visual::compare(&golden, &sample, &diff).unwrap();
    assert!(!diff.exists());
    assert!(visual::compare(&golden, &RgbaImage::new(2, 1), &diff).is_err());
    sample.put_pixel(1, 2, Rgba([1, 2, 3, 255]));
    assert!(
        visual::compare(&golden, &sample, &diff)
            .unwrap_err()
            .contains("1 changed pixels")
    );
    let mask = image::open(&diff).unwrap().to_rgba8();
    assert_eq!(mask.pixels().filter(|p| p[3] > 0).count(), 1);
}
