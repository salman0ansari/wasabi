use gpui::{AppContext, Focusable, KeyDownEvent, Keystroke, PlatformInput, TestAppContext};
use wasabi_application::desktop::DesktopSnapshot;

use super::*;
use crate::composer::{
    tests::mount_dirty_draft_for_departure, workspace_draft::DraftDepartureKind,
};

#[gpui::test]
fn back_keeps_a_dirty_composer_until_the_exact_discard_choice(cx: &mut TestAppContext) {
    let root = cx.add_window(|_, _| WorkspaceView::new(DesktopSnapshot::unlinked()));
    // Retain the actual synthetic owner's vault and writer for the whole test;
    // a dropped or manufactured authority would miss the guard.
    let fixture = root
        .update(cx, |view, window, cx| {
            mount_dirty_draft_for_departure(view, window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    root.update(cx, |view, window, cx| {
        let editor = &fixture.editor;
        let focus = editor.read(cx).focus_handle(cx);
        let committed = |cx: &gpui::App| editor.read(cx).committed_draft(fixture.scope);
        assert!(focus.is_focused(window));
        assert_eq!(committed(cx).unwrap().as_str(), "kept dirty");

        view.request_saved_back(window, cx);
        let first = view.draft_departure.as_ref().unwrap();
        assert!(matches!(first.target, ExitTarget::Back));
        assert_eq!(first.review.kind(), DraftDepartureKind::Unsaved);
        let (first_serial, first_review) = (first.serial, first.review.clone());
        assert!(view.saved_thread.is_some());
        assert!(view.saved_draft.is_some());
        assert!(!focus.is_focused(window));
        assert_eq!(committed(cx).unwrap().as_str(), "kept dirty");
        assert_eq!(fixture.save_posts.get(), 0);

        view.choose_draft_departure(
            first_serial,
            DraftDepartureChoice::KeepEditing,
            &first_review,
            window,
            cx,
        );
        assert!(view.draft_departure.is_none());
        assert!(focus.is_focused(window));
        assert_eq!(committed(cx).unwrap().as_str(), "kept dirty");

        view.request_saved_back(window, cx);
        let next = view.draft_departure.as_ref().unwrap();
        let (next_serial, next_review) = (next.serial, next.review.clone());
        assert_ne!(first_serial, next_serial);
        view.choose_draft_departure(
            first_serial,
            DraftDepartureChoice::DiscardLocalEdits,
            &first_review,
            window,
            cx,
        );
        assert_eq!(view.draft_departure.as_ref().unwrap().serial, next_serial);
        assert!(view.saved_thread.is_some());
        assert_eq!(committed(cx).unwrap().as_str(), "kept dirty");

        view.choose_draft_departure(
            next_serial,
            DraftDepartureChoice::DiscardLocalEdits,
            &next_review,
            window,
            cx,
        );
        assert!(view.draft_departure.is_none());
        assert!(view.saved_thread.is_none());
        assert!(view.saved_draft.is_none());
        assert_eq!(committed(cx), None);
        assert_eq!(fixture.save_posts.get(), 0);
    })
    .unwrap();
}

#[gpui::test]
fn back_does_not_blur_or_prompt_during_active_draft_composition(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;
    let root = cx.add_window(|_, _| WorkspaceView::new(DesktopSnapshot::unlinked()));
    let fixture = root
        .update(cx, |view, window, cx| {
            mount_dirty_draft_for_departure(view, window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    root.update(cx, |_, window, cx| {
        let focus = fixture.editor.read(cx).focus_handle(cx);
        fixture.editor.update(cx, |editor, cx| {
            editor.replace_and_mark_text_in_range(None, "仮", None, window, cx);
        });
        assert!(focus.is_focused(window));
    })
    .unwrap();
    cx.update_window(root.into(), |_, window, app| {
        window.draw(app).clear(app);
        let dispatch = window.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse("tab").unwrap(),
                is_held: false,
                prefer_character_input: false,
            }),
            app,
        );
        assert!(dispatch.propagate);
    })
    .unwrap();
    root.update(cx, |view, window, cx| {
        let focus = fixture.editor.read(cx).focus_handle(cx);
        assert!(focus.is_focused(window));
        let original = view
            .saved_draft
            .as_ref()
            .unwrap()
            .departure_review(cx)
            .unwrap();
        assert_eq!(original.kind(), DraftDepartureKind::Composing);
        view.request_saved_back(window, cx);
        assert!(view.draft_departure.is_none());
        assert!(view.finish_composing_notice);
        assert!(view.saved_thread.is_some());
        assert!(focus.is_focused(window));
        assert!(
            view.saved_draft
                .as_ref()
                .unwrap()
                .matches_departure_review(&original, cx)
        );
        assert_eq!(fixture.save_posts.get(), 0);
    })
    .unwrap();
}

#[gpui::test]
fn keyboard_stays_in_the_departure_review_and_enter_on_keep_does_not_write(
    cx: &mut TestAppContext,
) {
    let root = cx.add_window(|_, _| WorkspaceView::new(DesktopSnapshot::unlinked()));
    let fixture = root
        .update(cx, |view, window, cx| {
            window.activate_window();
            let fixture = mount_dirty_draft_for_departure(view, window, cx);
            view.request_saved_back(window, cx);
            assert!(!fixture.editor.read(cx).focus_handle(cx).is_focused(window));
            fixture
        })
        .unwrap();
    cx.run_until_parked();

    let is_focused = |cx: &mut TestAppContext, keep| {
        root.update(cx, |view, window, _| {
            let review = view.draft_departure.as_ref().unwrap();
            let handle = if keep {
                &review.keep_focus
            } else {
                &review.discard_focus
            };
            handle.is_focused(window)
        })
        .unwrap()
    };
    let press = |cx: &mut TestAppContext, key: &'static str, is_held| {
        use gpui::KeyUpEvent;
        cx.update_window(root.into(), |_, window, app| {
            window.draw(app).clear(app);
            let stroke = Keystroke::parse(key).unwrap();
            let result = window.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: stroke.clone(),
                    is_held,
                    prefer_character_input: false,
                }),
                app,
            );
            window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: stroke }), app);
            result.propagate
        })
        .unwrap()
    };

    assert!(is_focused(cx, true));
    assert!(!press(cx, "tab", true));
    assert!(is_focused(cx, true));
    assert!(!press(cx, "tab", false));
    assert!(is_focused(cx, false));
    assert!(!press(cx, "shift-tab", false));
    assert!(is_focused(cx, true));
    press(cx, "enter", false);
    root.update(cx, |view, window, cx| {
        assert!(view.draft_departure.is_none() && view.saved_thread.is_some());
        let editor = fixture.editor.read(cx);
        assert!(editor.focus_handle(cx).is_focused(window));
        assert_eq!(
            editor.committed_draft(fixture.scope).unwrap().as_str(),
            "kept dirty"
        );
        assert_eq!(fixture.save_posts.get(), 0);
    })
    .unwrap();
}
