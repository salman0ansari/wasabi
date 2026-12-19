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
                domains: found.manifest.network.clone(),
            };
        }
        self.save_plugin_grants();
        cx.notify();
    }

    /// Add a chat to the ones this plugin may use, or take it out again.
    pub(super) fn toggle_plugin_chat(&mut self, plugin: &str, jid: &str) {
        let grant = self.plugins.grants.0.entry(plugin.to_owned()).or_default();
        if let Some(ix) = grant.chats.iter().position(|c| c == jid) {
            grant.chats.remove(ix);
        } else {
            grant.chats.push(jid.to_owned());
        }
        self.save_plugin_grants();
    }

    /// Let this plugin use every chat again.
    fn allow_all_chats(&mut self, plugin: &str, cx: &mut Context<Self>) {
        if let Some(grant) = self.plugins.grants.0.get_mut(plugin) {
            grant.chats.clear();
        }
        self.save_plugin_grants();
        cx.notify();
    }

    fn save_plugin_grants(&mut self) {
        if let Err(e) = self.plugins.grants.save() {
            self.problem = Some(format!("Couldn't save plugin settings: {e}").into());
        }
        crate::plugins::request(Request::Reload);
    }

    /// Whether the plugin whose chats are being picked may use this one.
    pub(super) fn plugin_scope_has(&self, jid: &str) -> bool {
        let Some(PickerMode::PluginScope(plugin)) = &self.picker.mode else {
            return false;
        };
        self.plugins
            .grants
            .0
            .get(plugin)
            .is_some_and(|g| g.chats.iter().any(|c| c == jid))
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
                let grant = self.plugins.grants.0.get(&m.id);
                let on = grant.is_some_and(|g| g.enabled);
                let id = m.id.clone();
                // Which chats it may use matters only for what reads or
                // sends messages.
                let scoped = on
                    && m.permissions.iter().any(|p| {
                        matches!(
                            p,
                            crate::plugins::Permission::Messages | crate::plugins::Permission::Send
                        )
                    });
                let picked = grant.map_or(0, |g| g.chats.len());
                let scope = scoped.then(|| {
                    let (pick, all) = (id.clone(), id.clone());
                    div()
                        .pt_1()
                        .flex()
                        .gap_3()
                        .text_xs()
                        .child(match picked {
                            0 => "Chats: all".to_owned(),
                            1 => "Chats: 1 chosen".to_owned(),
                            n => format!("Chats: {n} chosen"),
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("plugin-chats-{id}")))
                                .cursor_pointer()
                                .text_color(rgb(theme::accent()))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_picker(
                                        PickerMode::PluginScope(pick.clone()),
                                        window,
                                        cx,
                                    )
                                }))
                                .child("Choose chats"),
                        )
                        .when(picked > 0, |d| {
                            d.child(
                                div()
                                    .id(SharedString::from(format!("plugin-all-{id}")))
                                    .cursor_pointer()
                                    .text_color(rgb(theme::accent()))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.allow_all_chats(&all, cx)
                                    }))
                                    .child("Allow all chats"),
                            )
                        })
                });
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
                                div().text_xs().text_color(rgb(theme::muted())).child(
                                    if *p == crate::plugins::Permission::Network {
                                        format!("• {} {}", p.describe(), m.network.join(", "))
                                    } else {
                                        format!("• {}", p.describe())
                                    },
                                )
                            }))
                            .children(scope),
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
                .id("plugins")
                .flex_1()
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
                })
                .into_any_element(),
        )
    }
}
