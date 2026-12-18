//! The group info panel beside a group's messages: what the group says
//! about itself and who is in it. Read-only.
use super::*;
use crate::store::{GroupInfo, MemberReceipt};

#[derive(Default)]
pub(super) struct InfoPanel {
    open: bool,
    /// The group shown, and what is known about it.
    info: Option<(String, Rc<GroupInfo>)>,
    /// Showing who has our message in this row, instead of the group.
    receipts: Option<(i64, Rc<Vec<MemberReceipt>>)>,
}

impl InfoPanel {
    pub(super) fn close_receipts(&mut self) {
        if self.receipts.take().is_some() {
            self.open = false;
        }
    }
}

impl Wasabi {
    /// Show or hide the panel for the open group.
    pub(super) fn toggle_info(&mut self, cx: &mut Context<Self>) {
        self.info.open = !self.info.open;
        self.info.receipts = None;
        self.load_info(cx);
        cx.notify();
    }

    /// Show who has our message in this row.
    pub(super) fn show_receipts(&mut self, row: i64, cx: &mut Context<Self>) {
        self.info.open = true;
        self.info.receipts = Some((row, Rc::default()));
        self.load_info(cx);
        cx.notify();
    }

    /// Re-read the open group's info, if the panel is showing.
    pub(super) fn load_info(&mut self, cx: &mut Context<Self>) {
        if let Some((row, _)) = self.info.receipts {
            let paths = self.paths.clone();
            cx.spawn(async move |this, cx| {
                let receipts = cx
                    .background_executor()
                    .spawn(async move { read(&paths, |s| s.receipts(row)) })
                    .await;
                this.update(cx, |this, cx| match receipts {
                    Ok(receipts) if this.info.receipts.as_ref().is_some_and(|(r, _)| *r == row) => {
                        this.info.receipts = Some((row, Rc::new(receipts)));
                        cx.notify();
                    }
                    Ok(_) => {}
                    Err(e) => log::warn!("could not read receipts: {e:#}"),
                })
                .ok();
            })
            .detach();
        }
        let Some(chat) = self.selected.clone().filter(|c| c.ends_with("@g.us")) else {
            self.info.info = None;
            return;
        };
        if !self.info.open {
            return;
        }
        let paths = self.paths.clone();
        cx.spawn(async move |this, cx| {
            let wanted = chat.clone();
            let info = cx
                .background_executor()
                .spawn(async move { read(&paths, |s| s.group_info(&wanted)) })
                .await;
            this.update(cx, |this, cx| {
                if this.selected.as_deref() != Some(chat.as_str()) {
                    return;
                }
                match info {
                    Ok(info) => this.info.info = info.map(|i| (chat, Rc::new(i))),
                    Err(e) => log::warn!("could not read group info: {e:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The panel, when it's open on a group.
    pub(super) fn info_panel(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let chat = self.selected.as_deref().filter(|c| c.ends_with("@g.us"))?;
        if !self.info.open {
            return None;
        }
        let info = self
            .info
            .info
            .as_ref()
            .filter(|(jid, _)| jid == chat)
            .map(|(_, info)| info.clone());
        let heading = |text: String| {
            div()
                .px_4()
                .pt_4()
                .pb_1()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(theme::accent()))
                .child(text)
        };
        let when = |ts: i64| {
            chrono::DateTime::from_timestamp(ts, 0)
                .map(|d| {
                    d.with_timezone(&chrono::Local)
                        .format("%-d %b, %H:%M")
                        .to_string()
                })
                .unwrap_or_default()
        };
        let body: gpui::AnyElement = match (&self.info.receipts, info) {
            (Some((_, receipts)), _) => {
                let line = |r: &MemberReceipt, ts: i64| {
                    div()
                        .px_4()
                        .py_1p5()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(avatar(&r.name))
                        .child(div().flex_1().min_w_0().truncate().child(r.name.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::muted()))
                                .child(when(ts)),
                        )
                };
                let read: Vec<_> = receipts
                    .iter()
                    .filter_map(|r| r.read.map(|ts| line(r, ts)))
                    .collect();
                let delivered: Vec<_> = receipts
                    .iter()
                    .filter(|r| r.read.is_none())
                    .filter_map(|r| r.delivered.map(|ts| line(r, ts)))
                    .collect();
                let nothing = read.is_empty() && delivered.is_empty();
                div()
                    .when(!read.is_empty(), |d| {
                        d.child(heading("Read by".into())).children(read)
                    })
                    .when(!delivered.is_empty(), |d| {
                        d.child(heading("Delivered to".into())).children(delivered)
                    })
                    .when(nothing, |d| {
                        d.child(
                            div()
                                .p_4()
                                .text_color(rgb(theme::muted()))
                                .child("No receipts yet. Phones that read it will show here."),
                        )
                    })
                    .into_any_element()
            }
            (None, None) => div()
                .p_4()
                .text_color(rgb(theme::muted()))
                .child("Loading group info…")
                .into_any_element(),
            (None, Some(info)) => {
                let created = info.created.map(|t| {
                    let date = chrono::DateTime::from_timestamp(t, 0)
                        .map(|d| {
                            d.with_timezone(&chrono::Local)
                                .format("%-d %B %Y")
                                .to_string()
                        })
                        .unwrap_or_default();
                    match &info.creator {
                        Some(who) => format!("Created by {who}, {date}"),
                        None => format!("Created {date}"),
                    }
                });
                let members: Vec<_> = info
                    .members
                    .iter()
                    .map(|m| {
                        div()
                            .px_4()
                            .py_1p5()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(avatar(&m.name))
                            .child(div().flex_1().min_w_0().truncate().child(m.name.clone()))
                            .when(m.admin, |d| {
                                d.child(
                                    div()
                                        .px_1p5()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(theme::border()))
                                        .text_xs()
                                        .text_color(rgb(theme::accent()))
                                        .child("Admin"),
                                )
                            })
                    })
                    .collect();
                div()
                    .when_some(info.description.clone(), |d, text| {
                        d.child(heading("Description".into()))
                            .child(div().px_4().text_sm().child(super::rich_text(-1, &text)))
                    })
                    .when_some(created, |d, text| {
                        d.child(
                            div()
                                .px_4()
                                .pt_3()
                                .text_xs()
                                .text_color(rgb(theme::muted()))
                                .child(text),
                        )
                    })
                    .child(heading(format!("{} members", info.members.len())))
                    .children(members)
                    .into_any_element()
            }
        };
        Some(
            div()
                .id("group-info")
                .w(px(300.))
                .h_full()
                .flex_none()
                .border_l_1()
                .border_color(rgb(theme::border()))
                .bg(rgb(theme::panel()))
                .overflow_y_scroll()
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex()
                        .justify_between()
                        .border_b_1()
                        .border_color(rgb(theme::border()))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(if self.info.receipts.is_some() {
                            "Message info"
                        } else {
                            "Group info"
                        })
                        .child(
                            div()
                                .id("close-info")
                                .cursor_pointer()
                                .text_color(rgb(theme::muted()))
                                .hover(|s| s.text_color(rgb(theme::text())))
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_info(cx)))
                                .child("✕"),
                        ),
                )
                .child(body)
                .into_any_element(),
        )
    }
}
