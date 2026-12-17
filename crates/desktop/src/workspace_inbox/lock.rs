//! One visible lock action for the exact native mount that issued it.

use std::rc::Rc;

use gpui::{Context, Div, EntityId, Role, Stateful, Window, WindowId, div, prelude::*, rgb};
use wasabi_application::desktop::{DesktopAccess, DesktopSnapshot};

use super::{WorkspaceView, saved_account};
use crate::Palette;

pub(super) struct MountedLock {
    owner: Rc<()>,
    navigator: EntityId,
    window: WindowId,
}

impl WorkspaceView {
    pub(crate) fn mounted_lock_control(
        &self,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let lock = self.capture_mounted_lock(window, cx)?;
        let focus = self.saved_inbox.as_ref()?.lock_focus.as_ref()?;
        Some(
            div()
                .id("lock-saved-workspace")
                .track_focus(focus)
                .tab_stop(true)
                .role(Role::Button)
                .aria_label("Lock workspace")
                .cursor_pointer()
                .px_2()
                .py_1()
                .border_1()
                .rounded_md()
                .border_color(rgb(palette.border))
                .focus_visible(|style| style.border_color(rgb(palette.accent)))
                .child("Lock")
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.activate_mounted_lock(&lock, window, cx);
                })),
        )
    }

    pub(super) fn capture_mounted_lock(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<MountedLock> {
        let inbox = self.saved_inbox.as_ref()?;
        let lease = inbox.port.owner.as_ref()?;
        if !inbox.current(self.snapshot.access, window, cx) {
            return None;
        }
        Some(MountedLock {
            owner: Rc::clone(&lease.identity),
            navigator: inbox.navigator.entity_id(),
            window: inbox.window,
        })
    }

    pub(super) fn activate_mounted_lock(
        &mut self,
        lock: &MountedLock,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(current) = self.capture_mounted_lock(window, cx) else {
            return false;
        };
        if current.window != lock.window
            || current.navigator != lock.navigator
            || !Rc::ptr_eq(&current.owner, &lock.owner)
        {
            return false;
        }
        self.lock_mounted_owner(&lock.owner, cx)
    }

    pub(super) fn lock_mounted_owner(&mut self, owner: &Rc<()>, cx: &mut Context<Self>) -> bool {
        let Some(account) = saved_account(self.snapshot.access) else {
            return false;
        };
        let Some(lease) = self
            .saved_inbox
            .as_ref()
            .and_then(|inbox| inbox.port.owner.as_ref())
            .filter(|lease| Rc::ptr_eq(&lease.identity, owner))
        else {
            return false;
        };
        let stop = lease.stop.clone();

        // Lock is not conversation navigation. Drop the unsaved editor and
        // any departure review; never save a draft or wait on user input here.
        self.retire_saved_inbox(cx);
        self.retire_saved_thread(cx);
        self.snapshot = DesktopSnapshot {
            revision: self
                .snapshot
                .revision
                .checked_successor()
                .unwrap_or(self.snapshot.revision),
            access: DesktopAccess::VaultLocked {
                account: Some(account),
            },
        };
        cx.notify();
        stop.request_stop();
        true
    }
}
