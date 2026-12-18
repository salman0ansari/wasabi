//! The plugin list: what's installed, what each asks for, and the switch
//! that grants it.
use super::*;
use crate::plugins::{Found, Grant, Grants, Request};

#[derive(Default)]
pub(super) struct PluginsView {
    pub(super) open: bool,
    found: Vec<Found>,
    grants: Grants,
    /// Commands the running plugins offer, for the palette.
    pub(super) commands: Vec<crate::plugins::PluginCommand>,
}

impl Wasabi {
    pub(super) fn open_plugins(&mut self, cx: &mut Context<Self>) {
        self.plugins.found = crate::plugins::discover(&crate::plugins::plugins_dir());
        self.plugins.grants = Grants::load();
        self.plugins.open = true;
        self.focus_window = true;
        cx.notify();
    }

    /// Show what's installed now, if the list is open.
    pub(super) fn refresh_plugins(&mut self, cx: &mut Context<Self>) {
        if self.plugins.open {
            self.plugins.found = crate::plugins::discover(&crate::plugins::plugins_dir());
            self.plugins.grants = Grants::load();
            cx.notify();
        }
    }

    pub(super) fn close_plugins(&mut self, cx: &mut Context<Self>) {
        self.plugins.open = false;
        self.focus_composer = true;
        cx.notify();
    }

    /// Turn a plugin on, granting what it asks for, or off.
    fn toggle_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(found) = self.plugins.found.iter().find(|f| f.manifest.id == id) else {
            return;
        };
        let grant = self.plugins.grants.0.entry(id.to_owned()).or_default();
        if grant.enabled {
            grant.enabled = false;
        } else {
            *grant = Grant {
                enabled: true,
                permissions: found.manifest.permissions.clone(),
                chats: std::mem::take(&mut grant.chats),
            };
        }
        if let Err(e) = self.plugins.grants.save() {
            self.problem = Some(format!("Couldn't save plugin settings: {e}").into());
        }
        crate::plugins::request(Request::Reload);
        cx.notify();
    }

    /// Run a plugin's palette command, with the open chat.
    pub(super) fn run_plugin_command(&mut self, ix: usize) {
        if let Some(c) = self.plugins.commands.get(ix) {
            crate::plugins::request(Request::Run {
                plugin: c.plugin.clone(),
                id: c.id.clone(),
                chat: self.selected.clone(),
            });
        }
    }

    pub(super) fn plugins_view(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.plugins.open {
            return None;
        }
        let rows: Vec<_> = self
            .plugins
            .found
            .iter()
            .map(|f| {
                let m = &f.manifest;
                let on = self.plugins.grants.0.get(&m.id).is_some_and(|g| g.enabled);
                let id = m.id.clone();
                div()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(theme::border()))
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(m.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::muted()))
                                            .child(m.version.clone()),
                                    ),
                            )
                            .when(!m.description.is_empty(), |d| {
                                d.child(div().text_sm().child(m.description.clone()))
                            })
                            .children(m.permissions.iter().map(|p| {
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::muted()))
                                    .child(format!("• {}", p.describe()))
                            })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("plugin-{id}")))
                            .flex_none()
                            .px_3()
                            .py_1()
                            .h(px(28.))
                            .rounded_lg()
                            .cursor_pointer()
                            .text_sm()
                            .when(on, |d| {
                                d.bg(rgb(theme::accent())).text_color(rgb(theme::bg()))
                            })
                            .when(!on, |d| {
                                d.border_1()
                                    .border_color(rgb(theme::border()))
                                    .hover(|s| s.bg(rgb(theme::raised())))
                            })
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.toggle_plugin(&id, cx)),
                            )
                            .child(if on { "On" } else { "Off" }),
                    )
            })
            .collect();
        let empty = rows.is_empty();
        Some(
            div()
                .id("plugins-overlay")
                .absolute()
                .inset_0()
                .bg(rgba(0x00000099))
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(|this, _, _, cx| this.close_plugins(cx)))
                .child(
                    div()
                        .id("plugins")
                        .w(px(520.))
                        .max_h(px(560.))
                        .overflow_y_scroll()
                        .p_4()
                        .rounded_lg()
                        .bg(rgb(theme::panel()))
                        .border_1()
                        .border_color(rgb(theme::border()))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("Plugins"),
                        )
                        .child(
                            div()
                                .pt_1()
                                .text_xs()
                                .text_color(rgb(theme::muted()))
                                .child(format!(
                                    "Turning a plugin on gives it what it lists. Plugins live in {}.",
                                    crate::plugins::plugins_dir().display()
                                )),
                        )
                        .children(rows)
                        .when(empty, |d| {
                            d.child(
                                div()
                                    .pt_4()
                                    .text_color(rgb(theme::muted()))
                                    .child("No plugins installed."),
                            )
                        }),
                )
                .into_any_element(),
        )
    }
}
