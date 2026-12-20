//! The plugin list: what's installed, what each asks for, and the switch
//! that grants it.
use super::*;
use crate::plugins::{Found, Grant, Grants, Panel, PanelEvent, PanelItem, PanelPiece, Request};

#[derive(Default)]
pub(super) struct PluginsView {
    pub(super) open: bool,
    found: Vec<Found>,
    grants: Grants,
    /// Commands the running plugins offer, for the palette.
    pub(super) commands: Vec<crate::plugins::PluginCommand>,
    /// Panels they offer.
    pub(super) panels: Vec<crate::plugins::PanelEntry>,
    /// The panel on screen, in place of the list.
    panel: Option<OpenPanel>,
    /// The registry, when browsing it instead of what's installed.
    browse: Option<Browse>,
    /// The plugin whose Remove was clicked once.
    remove_armed: Option<String>,
}

struct Browse {
    location: String,
    entries: Result<Option<Vec<crate::registry::Entry>>, String>,
    /// Plugins being downloaded.
    busy: std::collections::HashSet<String>,
}

struct OpenPanel {
    plugin: String,
    /// None until the plugin answers.
    view: Option<Panel>,
    /// Text fields by id: the input, and the text the plugin last gave it.
    fields: std::collections::HashMap<String, (Entity<TextInput>, String, Subscription)>,
}

impl Wasabi {
    /// Show a plugin's panel in the sidebar.
    pub(super) fn open_plugin_panel(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.plugins.panels.get(ix) else {
            return;
        };
        let plugin = entry.plugin.clone();
        self.plugins.panel = Some(OpenPanel {
            plugin: plugin.clone(),
            view: None,
            fields: Default::default(),
        });
        self.plugins.open = true;
        self.focus_window = true;
        crate::plugins::request(Request::Panel {
            plugin,
            chat: self.selected.clone(),
            event: None,
        });
        cx.notify();
    }

    /// What the plugin wants on screen now.
    pub(super) fn show_plugin_panel(
        &mut self,
        plugin: String,
        panel: Option<Panel>,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.plugins.panel.as_mut().filter(|p| p.plugin == plugin) else {
            return;
        };
        let Some(panel) = panel else {
            self.plugins.panel = None;
            self.close_plugins(cx);
            return;
        };
        // Keep each field's input; replace its text only when the plugin
        // changed it.
        let mut fields = std::mem::take(&mut open.fields);
        let mut kept = std::collections::HashMap::new();
        for item in &panel.items {
            let PanelItem::Field {
                id,
                placeholder,
                value,
            } = item
            else {
                continue;
            };
            let entry = match fields.remove(id) {
                Some((input, last, sub)) => {
                    if &last != value {
                        input.update(cx, |i, cx| i.replace(value, cx));
                    }
                    (input, value.clone(), sub)
                }
                None => {
                    let input = cx.new(|cx| {
                        let mut i = TextInput::new(placeholder.clone(), input_colors(), cx);
                        i.replace(value, cx);
                        i
                    });
                    let (plugin, id) = (plugin.clone(), id.clone());
                    let sub =
                        cx.subscribe(&input, move |this: &mut Self, _, Submitted(text), _| {
                            crate::plugins::request(Request::Panel {
                                plugin: plugin.clone(),
                                chat: this.selected.clone(),
                                event: Some(PanelEvent::Submit(id.clone(), text.clone())),
                            });
                        });
                    (input, value.clone(), sub)
                }
            };
            kept.insert(id.clone(), entry);
        }
        if let Some(open) = self.plugins.panel.as_mut() {
            open.fields = kept;
            open.view = Some(panel);
        }
        cx.notify();
    }

    fn panel_click(&self, plugin: &str, id: &str) {
        crate::plugins::request(Request::Panel {
            plugin: plugin.to_owned(),
            chat: self.selected.clone(),
            event: Some(PanelEvent::Click(id.to_owned())),
        });
    }

    fn panel_view(&self, open: &OpenPanel, cx: &mut Context<Self>) -> gpui::AnyElement {
        let button = |plugin: &str, id: &str, label: &str, key: String, cx: &mut Context<Self>| {
            let (plugin, id) = (plugin.to_owned(), id.to_owned());
            div()
                .id(SharedString::from(key))
                .flex_none()
                .px_3()
                .py_1()
                .rounded_lg()
                .cursor_pointer()
                .text_sm()
                .border_1()
                .border_color(rgb(theme::border()))
                .hover(|s| s.bg(rgb(theme::raised())))
                .on_click(cx.listener(move |this, _, _, _| this.panel_click(&plugin, &id)))
                .child(label.to_owned())
        };
        let muted = |t: &str| {
            div()
                .text_sm()
                .text_color(rgb(theme::muted()))
                .child(t.to_owned())
        };
        let mut body = div().flex().flex_col().gap_2().pt_3();
        let title = match &open.view {
            None => {
                body = body.child(muted("Loading…"));
                "…".to_owned()
            }
            Some(panel) => {
                for (ix, item) in panel.items.iter().enumerate() {
                    let key = |id: &str| format!("panel-{}-{ix}-{id}", open.plugin);
                    body = body.child(match item {
                        PanelItem::Heading(t) => div()
                            .pt_1()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(t.clone())
                            .into_any_element(),
                        PanelItem::Text(t) => div().text_sm().child(t.clone()).into_any_element(),
                        PanelItem::Muted(t) => muted(t).into_any_element(),
                        PanelItem::Divider => {
                            div().h(px(1.)).bg(rgb(theme::border())).into_any_element()
                        }
                        PanelItem::Button { id, label } => div()
                            .flex()
                            .child(button(&open.plugin, id, label, key(id), cx))
                            .into_any_element(),
                        PanelItem::Field { id, .. } => match open.fields.get(id) {
                            Some((input, _, _)) => div()
                                .px_3()
                                .py_1p5()
                                .rounded_lg()
                                .bg(rgb(theme::raised()))
                                .child(input.clone())
                                .into_any_element(),
                            None => div().into_any_element(),
                        },
                        PanelItem::Row(pieces) => div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .children(pieces.iter().enumerate().map(|(p, piece)| {
                                match piece {
                                    PanelPiece::Text(t) => {
                                        div().text_sm().child(t.clone()).into_any_element()
                                    }
                                    PanelPiece::Muted(t) => muted(t).into_any_element(),
                                    PanelPiece::Button { id, label } => button(
                                        &open.plugin,
                                        id,
                                        label,
                                        key(&format!("{p}-{id}")),
                                        cx,
                                    )
                                    .into_any_element(),
                                }
                            }))
                            .into_any_element(),
                    });
                }
                panel.title.clone()
            }
        };
        div()
            .id("plugin-panel")
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(body)
            .into_any_element()
    }

    /// Show what the registry offers, fetched in the background.
    fn browse_plugins(&mut self, cx: &mut Context<Self>) {
        let location = crate::registry::location();
        self.plugins.browse = Some(Browse {
            location: location.clone(),
            entries: Ok(None),
            busy: Default::default(),
        });
        cx.spawn(async move |this, cx| {
            let fetched = cx
                .background_executor()
                .spawn(async move { crate::registry::fetch(&location) })
                .await;
            this.update(cx, |this, cx| {
                if let Some(b) = this.plugins.browse.as_mut() {
                    b.entries = fetched.map(Some).map_err(|e| format!("{e:#}"));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn install_plugin(&mut self, entry: crate::registry::Entry, cx: &mut Context<Self>) {
        let Some(b) = self.plugins.browse.as_mut() else {
            return;
        };
        if !b.busy.insert(entry.id.clone()) {
            return;
        }
        let location = b.location.clone();
        cx.spawn(async move |this, cx| {
            let id = entry.id.clone();
            let name = entry.name.clone();
            let done = cx
                .background_executor()
                .spawn(async move { crate::registry::install(&location, &entry) })
                .await;
            this.update(cx, |this, cx| {
                if let Some(b) = this.plugins.browse.as_mut() {
                    b.busy.remove(&id);
                }
                if let Err(e) = done {
                    this.problem = Some(format!("Couldn't install {name}: {e:#}").into());
                }
                this.plugins.found = crate::plugins::discover(&crate::plugins::plugins_dir());
                crate::plugins::request(Request::Reload);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Delete a plugin, on the second click.
    fn remove_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.plugins.remove_armed.as_deref() != Some(id) {
            self.plugins.remove_armed = Some(id.to_owned());
            cx.notify();
            return;
        }
        self.plugins.remove_armed = None;
        if let Err(e) = crate::registry::remove(id) {
            self.problem = Some(format!("Couldn't remove the plugin: {e:#}").into());
        }
        self.plugins.grants.0.remove(id);
        self.save_plugin_grants();
        self.plugins.found = crate::plugins::discover(&crate::plugins::plugins_dir());
        cx.notify();
    }

    fn browse_view(&self, b: &Browse, cx: &mut Context<Self>) -> gpui::AnyElement {
        let muted = |t: String| div().text_xs().text_color(rgb(theme::muted())).child(t);
        let body: Vec<gpui::AnyElement> = match &b.entries {
            Ok(None) => vec![muted("Loading…".into()).into_any_element()],
            Err(e) => vec![muted(format!("Couldn't load the registry: {e}")).into_any_element()],
            Ok(Some(entries)) if entries.is_empty() => {
                vec![muted("No plugins listed yet.".into()).into_any_element()]
            }
            Ok(Some(entries)) => entries
                .iter()
                .map(|e| {
                    let installed = self
                        .plugins
                        .found
                        .iter()
                        .find(|f| f.manifest.id == e.id)
                        .map(|f| f.manifest.version.clone());
                    let busy = b.busy.contains(&e.id);
                    let label = match (&installed, busy) {
                        (_, true) => "Installing…",
                        (Some(v), _) if *v == e.version => "Installed",
                        (Some(_), _) => "Update",
                        (None, _) => "Install",
                    };
                    let can = !busy && label != "Installed";
                    let entry = e.clone();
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
                                                .child(e.name.clone()),
                                        )
                                        .child(muted(e.version.clone())),
                                )
                                .when(!e.author.is_empty(), |d| {
                                    d.child(muted(format!("by {}", e.author)))
                                })
                                .when(!e.description.is_empty(), |d| {
                                    d.child(div().text_sm().child(e.description.clone()))
                                })
                                .children(e.permissions.iter().map(|p| {
                                    muted(if *p == crate::plugins::Permission::Network {
                                        format!("• {} {}", p.describe(), e.network.join(", "))
                                    } else {
                                        format!("• {}", p.describe())
                                    })
                                })),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("install-{}", e.id)))
                                .flex_none()
                                .px_3()
                                .py_1()
                                .h(px(28.))
                                .rounded_lg()
                                .text_sm()
                                .when(can, |d| {
                                    d.cursor_pointer()
                                        .bg(rgb(theme::accent()))
                                        .text_color(rgb(theme::bg()))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.install_plugin(entry.clone(), cx)
                                        }))
                                })
                                .when(!can, |d| {
                                    d.border_1()
                                        .border_color(rgb(theme::border()))
                                        .text_color(rgb(theme::muted()))
                                })
                                .child(label),
                        )
                        .into_any_element()
                })
                .collect(),
        };
        div()
            .id("plugin-registry")
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .justify_between()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Browse plugins"),
                    )
                    .child(
                        div()
                            .id("registry-back")
                            .cursor_pointer()
                            .text_sm()
                            .text_color(rgb(theme::accent()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.plugins.browse = None;
                                cx.notify();
                            }))
                            .child("Installed"),
                    ),
            )
            .child(div().pt_1().child(muted(
                "Plugins install switched off; turning one on grants what it lists.".into(),
            )))
            .children(body)
            .into_any_element()
    }

    pub(super) fn open_plugins(&mut self, cx: &mut Context<Self>) {
        self.plugins.panel = None;
        self.plugins.browse = None;
        self.plugins.remove_armed = None;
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
        self.plugins.panel = None;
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
        if let Some(open) = &self.plugins.panel {
            return Some(self.panel_view(open, cx));
        }
        if let Some(b) = &self.plugins.browse {
            return Some(self.browse_view(b, cx));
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
                            .children(scope)
                            .child({
                                let armed = self.plugins.remove_armed.as_deref() == Some(&*m.id);
                                let remove = m.id.clone();
                                div().pt_1().flex().child(
                                    div()
                                        .id(SharedString::from(format!("plugin-remove-{}", m.id)))
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(rgb(if armed {
                                            theme::danger()
                                        } else {
                                            theme::muted()
                                        }))
                                        .hover(|s| s.text_color(rgb(theme::danger())))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.remove_plugin(&remove, cx)
                                        }))
                                        .child(if armed {
                                            "Click again to remove"
                                        } else {
                                            "Remove"
                                        }),
                                )
                            }),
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
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("Plugins"),
                        )
                        .child(
                            div()
                                .id("plugins-browse")
                                .cursor_pointer()
                                .text_sm()
                                .text_color(rgb(theme::accent()))
                                .on_click(cx.listener(|this, _, _, cx| this.browse_plugins(cx)))
                                .child("Browse plugins"),
                        ),
                )
                .child(
                    div()
                        .pt_1()
                        .text_xs()
                        .text_color(rgb(theme::muted()))
                        .child(format!(
                            "Turning a plugin on gives it what it lists. Plugins live in {}.",
                            home_relative(&crate::plugins::plugins_dir())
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

/// A path with the home folder written as `~`, as people say it.
fn home_relative(path: &std::path::Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(|p| p.to_owned())) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}
