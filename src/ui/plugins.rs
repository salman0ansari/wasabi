//! The plugin list: what's installed, what each asks for, and the switch
//! that grants it.
use super::rt::{header, list_row, round_button};
use super::*;
use crate::plugins::{Found, Grant, Grants, Panel, PanelEvent, PanelItem, PanelPiece, Request};
use rune::TextStyle;

#[derive(Default)]
pub(super) struct PluginsView {
    pub(super) open: bool,
    found: Vec<Found>,
    grants: Grants,
    /// Commands the running plugins offer, for the palette.
    pub(super) commands: Vec<crate::plugins::PluginCommand>,
    /// Panels they offer.
    pub(super) panels: Vec<crate::plugins::PanelEntry>,
    /// What they add to the + menu.
    pub(super) compose: Vec<crate::plugins::ComposeEntry>,
    /// The panel on screen, in place of the list.
    panel: Option<OpenPanel>,
    /// The registry, when browsing it instead of what's installed.
    browse: Option<Browse>,
    // Keep downloads visible after leaving and reopening the registry.
    installing: std::collections::HashMap<String, String>,
    /// The plugin whose Remove was clicked once.
    remove_armed: Option<String>,
}

struct Browse {
    location: String,
    entries: Result<Option<Vec<crate::registry::Entry>>, String>,
}

struct OpenPanel {
    plugin: String,
    /// None until the plugin answers.
    view: Option<Panel>,
    /// Text fields, each in the slot that gives it its element key.
    fields: Vec<Option<PanelField>>,
}

struct PanelField {
    /// The plugin's name for it.
    id: String,
    input: TextField,
    /// The text the plugin last gave it.
    last: String,
}

type FieldGetter = fn(&mut Wasabi) -> Option<&mut TextField>;

fn panel_field<const N: usize>(s: &mut Wasabi) -> Option<&mut TextField> {
    let open = s.plugins.panel.as_mut()?;
    Some(&mut open.fields.get_mut(N)?.as_mut()?.input)
}

/// Element keys are fixed names, so a panel's fields share these.
macro_rules! slots {
    ($($n:literal)*) => {
        const SLOTS: &[(&str, FieldGetter)] =
            &[$((concat!("plugin-", $n), panel_field::<$n> as FieldGetter)),*];
    };
}
slots!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31);

impl PluginsView {
    /// The text fields of the panel on screen.
    pub(super) fn fields(&mut self) -> Vec<&mut TextField> {
        self.panel
            .iter_mut()
            .flat_map(|p| p.fields.iter_mut().flatten())
            .map(|f| &mut f.input)
            .collect()
    }
}

/// Text that wraps, in the text colour.
fn line(t: impl Into<String>, style: TextStyle) -> El {
    text(t.into())
        .font(style)
        .color(color(theme::text()))
        .wrap()
}

/// Small print, in the muted colour.
fn fine(t: impl Into<String>) -> El {
    line(t, SMALL).color(color(theme::muted()))
}

/// A word that does something when pressed.
fn link(key: impl Into<String>, label: &'static str, font: TextStyle) -> El {
    el().key(key.into())
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .press_scale(0.96)
        .child(text(label).font(font).color(color(theme::accent())))
}

impl Wasabi {
    /// Show a plugin's panel in the sidebar.
    pub(super) fn open_plugin_panel(&mut self, ix: usize, tx: &mut Tx) {
        let Some(entry) = self.plugins.panels.get(ix) else {
            return;
        };
        let plugin = entry.plugin.clone();
        self.plugins.panel = Some(OpenPanel {
            plugin: plugin.clone(),
            view: None,
            fields: Vec::new(),
        });
        self.plugins.open = true;
        tx.blur();
        crate::plugins::request(Request::Panel {
            plugin,
            chat: self.selected.clone(),
            event: None,
        });
    }

    /// What the plugin wants on screen now.
    pub(super) fn show_plugin_panel(&mut self, plugin: String, panel: Option<Panel>, tx: &mut Tx) {
        let Some(open) = self.plugins.panel.as_mut().filter(|p| p.plugin == plugin) else {
            return;
        };
        let Some(panel) = panel else {
            self.plugins.panel = None;
            self.close_plugins(tx);
            return;
        };
        // Keep each field's input; replace its text only when the plugin
        // changed it.
        let wanted = |id: &str| {
            panel
                .items
                .iter()
                .any(|item| matches!(item, PanelItem::Field { id: i, .. } if i == id))
        };
        for slot in &mut open.fields {
            if slot.as_ref().is_some_and(|f| !wanted(&f.id)) {
                *slot = None;
            }
        }
        for item in &panel.items {
            let PanelItem::Field {
                id,
                placeholder,
                value,
            } = item
            else {
                continue;
            };
            if let Some(field) = open.fields.iter_mut().flatten().find(|f| &f.id == id) {
                if &field.last != value {
                    field.input.set(value);
                    field.last = value.clone();
                }
                continue;
            }
            let ix = match open.fields.iter().position(Option::is_none) {
                Some(ix) => ix,
                None if open.fields.len() < SLOTS.len() => {
                    open.fields.push(None);
                    open.fields.len() - 1
                }
                None => {
                    log::warn!("plugin {plugin}: too many text fields in its panel");
                    continue;
                }
            };
            let mut input = TextField::new(SLOTS[ix].0, placeholder.clone());
            input.set(value);
            open.fields[ix] = Some(PanelField {
                id: id.clone(),
                input,
                last: value.clone(),
            });
        }
        open.view = Some(panel);
    }

    /// Enter in one of a panel's fields.
    pub(super) fn plugin_field_submitted(&mut self, key: &'static str, text: String, _tx: &mut Tx) {
        let Some(open) = self.plugins.panel.as_mut() else {
            return;
        };
        let Some(field) = open
            .fields
            .iter_mut()
            .flatten()
            .find(|f| f.input.key == key)
        else {
            return;
        };
        field.input.set("");
        crate::plugins::request(Request::Panel {
            plugin: open.plugin.clone(),
            chat: self.selected.clone(),
            event: Some(PanelEvent::Submit(field.id.clone(), text)),
        });
    }

    fn panel_click(&self, plugin: &str, id: &str) {
        crate::plugins::request(Request::Panel {
            plugin: plugin.to_owned(),
            chat: self.selected.clone(),
            event: Some(PanelEvent::Click(id.to_owned())),
        });
    }

    fn panel_view(&self, open: &OpenPanel) -> El {
        let button = |plugin: &str, id: &str, label: &str, key: String| {
            let (plugin, id) = (plugin.to_owned(), id.to_owned());
            el().key(key)
                .role("button")
                .label(label.to_owned())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .max_w_full()
                .px(16.)
                .py(8.)
                .radius(999.)
                .border(1., color(theme::border()))
                .hover_fill(color(theme::raised()))
                .press_scale(0.96)
                .child(line(label, BODY))
                .on_press(move |this: &mut Wasabi| this.panel_click(&plugin, &id))
        };
        let muted = |t: &str| line(t, BODY).color(color(theme::muted()));
        let mut body = col().gap(8.).pt(12.);
        let heading = match &open.view {
            None => {
                body = body.child(super::rt::loading());
                "…".to_owned()
            }
            Some(panel) => {
                let mut shown = std::collections::HashSet::new();
                for (ix, item) in panel.items.iter().enumerate() {
                    let key = |id: &str| format!("panel-{}-{ix}-{id}", open.plugin);
                    body = body.child(match item {
                        PanelItem::Heading(t) => line(t.clone(), style(14., 600.)).pt(4.),
                        PanelItem::Text(t) => line(t.clone(), BODY),
                        PanelItem::Muted(t) => muted(t),
                        PanelItem::Divider => el().h(1.).fill(color(theme::border())),
                        PanelItem::Button { id, label } => {
                            row().child(button(&open.plugin, id, label, key(id)))
                        }
                        PanelItem::Field { id, .. } => match open
                            .fields
                            .iter()
                            .enumerate()
                            .find(|(_, f)| f.as_ref().is_some_and(|f| &f.id == id))
                        {
                            Some((slot, Some(f))) if shown.insert(slot) => col()
                                .px(16.)
                                .py(10.)
                                .radius(20.)
                                .fill(color(theme::raised()))
                                .child(f.input.view(SLOTS[slot].1)),
                            _ => el(),
                        },
                        PanelItem::Row(pieces) => row().flex_wrap().center_y().gap(8.).children(
                            pieces.iter().enumerate().map(|(p, piece)| match piece {
                                PanelPiece::Text(t) => line(t.clone(), BODY).max_w_full(),
                                PanelPiece::Muted(t) => muted(t).max_w_full(),
                                PanelPiece::Button { id, label } => {
                                    button(&open.plugin, id, label, key(&format!("{p}-{id}")))
                                }
                            }),
                        ),
                    });
                }
                panel.title.clone()
            }
        };
        col().grow(1.).min_h(0.).child(header(None, heading)).child(
            col()
                .key("plugin-panel")
                .grow(1.)
                .min_h(0.)
                .scroll(ScrollSpec::default())
                .px(20.)
                .pb(16.)
                .child(body),
        )
    }

    /// Show what the registry offers, fetched in the background.
    fn browse_plugins(&mut self, _tx: &mut Tx) {
        let location = crate::registry::location();
        self.plugins.browse = Some(Browse {
            location: location.clone(),
            entries: Ok(None),
        });
        self.work(
            move || crate::registry::fetch(&location),
            |this, fetched, _| {
                if let Some(b) = this.plugins.browse.as_mut() {
                    b.entries = fetched.map(Some).map_err(|e| format!("{e:#}"));
                }
            },
        )
        .detach();
    }

    fn install_plugin(&mut self, entry: crate::registry::Entry, _tx: &mut Tx) {
        let Some(b) = self.plugins.browse.as_mut() else {
            return;
        };
        if self.plugins.installing.contains_key(&entry.id) {
            return;
        }
        let location = b.location.clone();
        let id = entry.id.clone();
        let name = entry.name.clone();
        self.plugins
            .installing
            .insert(id.clone(), "Connecting…".into());
        let app = self.app.clone();
        self.work(
            move || {
                crate::registry::install(&location, &entry, |status| {
                    let key = entry.id.clone();
                    app.update(move |this, _| {
                        if let Some(message) = this.plugins.installing.get_mut(&key) {
                            *message = status;
                        }
                    });
                })
            },
            move |this, done, _| {
                this.plugins.installing.remove(&id);
                if let Err(e) = done {
                    this.problem = Some(format!("Couldn't install {name}: {e:#}").into());
                }
                this.plugins.found = crate::plugins::discover(&crate::plugins::plugins_dir());
                crate::plugins::request(Request::Reload);
            },
        )
        .detach();
    }

    /// Delete a plugin, on the second click.
    fn remove_plugin(&mut self, id: &str, _tx: &mut Tx) {
        if self.plugins.remove_armed.as_deref() != Some(id) {
            self.plugins.remove_armed = Some(id.to_owned());
            return;
        }
        self.plugins.remove_armed = None;
        match crate::registry::remove(id) {
            Ok(()) => crate::plugins::request(Request::Forget(id.to_owned())),
            Err(e) => self.problem = Some(format!("Couldn't remove the plugin: {e:#}").into()),
        }
        self.plugins.grants.0.remove(id);
        self.save_plugin_grants();
        self.plugins.found = crate::plugins::discover(&crate::plugins::plugins_dir());
    }

    fn browse_view(&self, b: &Browse) -> El {
        let body: Vec<El> = match &b.entries {
            Ok(None) => vec![super::rt::loading()],
            Err(e) => vec![fine(format!("Couldn't load the registry: {e}"))],
            Ok(Some(entries)) if entries.is_empty() => vec![fine("No plugins listed yet.")],
            Ok(Some(entries)) => entries
                .iter()
                .map(|e| {
                    let installed = self
                        .plugins
                        .found
                        .iter()
                        .find(|f| f.manifest.id == e.id)
                        .map(|f| f.manifest.version.clone());
                    let progress = self.plugins.installing.get(&e.id);
                    let busy = progress.is_some();
                    let label = match (&installed, busy) {
                        (_, true) => "Installing…",
                        (Some(v), _) if *v == e.version => "Installed",
                        (Some(_), _) => "Update",
                        (None, _) => "Install",
                    };
                    let can = !busy && label != "Installed";
                    let entry = e.clone();
                    let about = col()
                        .grow(1.)
                        .min_w(0.)
                        .gap(4.)
                        .child(
                            row()
                                .gap(8.)
                                .child(line(e.name.clone(), style(16., 400.)).shrink().min_w(0.))
                                .child(fine(e.version.clone())),
                        )
                        .when(!e.author.is_empty(), |d| {
                            d.child(fine(format!("by {}", e.author)))
                        })
                        .when(!e.description.is_empty(), |d| {
                            d.child(line(e.description.clone(), BODY))
                        })
                        .when_some(progress, |d, status| {
                            d.child(
                                fine(status.clone())
                                    .role("progressbar")
                                    .label(status.clone()),
                            )
                        })
                        .children(e.permissions.iter().map(|p| {
                            fine(if *p == crate::plugins::Permission::Network {
                                format!("• {} {}", p.describe(), e.network.join(", "))
                            } else {
                                format!("• {}", p.describe())
                            })
                        }));
                    let install = row()
                        .key(format!("install-{}", e.id))
                        .px(16.)
                        .h(32.)
                        .self_start()
                        .center()
                        .radius(999.)
                        .when(can, |d| {
                            d.role("button")
                                .label(label)
                                .focusable(true)
                                .cursor(Cursor::Pointer)
                                .fill(color(theme::accent()))
                                .press_scale(0.96)
                                .hover_brightness(1.08)
                                .on_press(move |this: &mut Wasabi, tx: &mut Tx| {
                                    this.install_plugin(entry.clone(), tx)
                                })
                        })
                        .when(!can, |d| d.border(1., color(theme::border())))
                        .child(text(label).font(BODY).color(color(if can {
                            theme::bg()
                        } else {
                            theme::muted()
                        })));
                    col()
                        .child(row().py(12.).gap(12.).child(about).child(install))
                        .child(el().h(1.).fill(color(theme::border())))
                })
                .collect(),
        };
        let back = round_button("registry-back", "Installed", Icon::ArrowLeft)
            .on_press(|this: &mut Wasabi| this.plugins.browse = None);
        col()
            .grow(1.)
            .min_h(0.)
            .child(header(Some(back), "Browse plugins"))
            .child(
                col()
                    .key("plugin-registry")
                    .grow(1.)
                    .min_h(0.)
                    .scroll(ScrollSpec::default())
                    .px(20.)
                    .pb(16.)
                    .child(fine(
                        "Plugins install switched off; turning one on grants what it lists.",
                    ))
                    .children(body),
            )
    }

    pub(super) fn open_plugins(&mut self, tx: &mut Tx) {
        self.plugins.panel = None;
        self.plugins.browse = None;
        self.plugins.remove_armed = None;
        self.plugins.found = crate::plugins::discover(&crate::plugins::plugins_dir());
        self.plugins.grants = Grants::load();
        self.plugins.open = true;
        tx.blur();
    }

    /// Show what's installed now, if the list is open.
    pub(super) fn refresh_plugins(&mut self) {
        if self.plugins.open {
            self.plugins.found = crate::plugins::discover(&crate::plugins::plugins_dir());
            self.plugins.grants = Grants::load();
        }
    }

    pub(super) fn close_plugins(&mut self, tx: &mut Tx) {
        self.plugins.open = false;
        self.plugins.panel = None;
        self.focus_main(tx);
    }

    /// Turn a plugin on, granting what it asks for, or off.
    fn toggle_plugin(&mut self, id: &str, _tx: &mut Tx) {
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
    fn allow_all_chats(&mut self, plugin: &str, _tx: &mut Tx) {
        if let Some(grant) = self.plugins.grants.0.get_mut(plugin) {
            grant.chats.clear();
        }
        self.save_plugin_grants();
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

    pub(super) fn plugins_view(&self) -> Option<El> {
        if !self.plugins.open {
            return None;
        }
        if let Some(open) = &self.plugins.panel {
            return Some(self.panel_view(open));
        }
        if let Some(b) = &self.plugins.browse {
            return Some(self.browse_view(b));
        }
        let rows: Vec<El> = self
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
                    row()
                        .flex_wrap()
                        .pt(4.)
                        .gap(12.)
                        .child(line(
                            match picked {
                                0 => "Chats: all".to_owned(),
                                1 => "Chats: 1 chosen".to_owned(),
                                n => format!("Chats: {n} chosen"),
                            },
                            SMALL,
                        ))
                        .child(
                            link(format!("plugin-chats-{id}"), "Choose chats", SMALL).on_press(
                                move |this: &mut Wasabi, tx: &mut Tx| {
                                    this.open_picker(PickerMode::PluginScope(pick.clone()), tx)
                                },
                            ),
                        )
                        .when(picked > 0, |d| {
                            d.child(
                                link(format!("plugin-all-{id}"), "Allow all chats", SMALL)
                                    .on_press(move |this: &mut Wasabi, tx: &mut Tx| {
                                        this.allow_all_chats(&all, tx)
                                    }),
                            )
                        })
                });
                let armed = self.plugins.remove_armed.as_deref() == Some(&*m.id);
                let remove = m.id.clone();
                let label = if armed {
                    "Click again to remove"
                } else {
                    "Remove"
                };
                let remove = row().pt(4.).child(
                    row()
                        .key(format!("plugin-remove-{}", m.id))
                        .role("button")
                        .label(label)
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .press_scale(0.96)
                        .hover_group()
                        .child(
                            text(label)
                                .font(SMALL)
                                .color(color(if armed {
                                    theme::danger()
                                } else {
                                    theme::muted()
                                }))
                                .group_color(color(theme::danger())),
                        )
                        .on_press(move |this: &mut Wasabi, tx: &mut Tx| {
                            this.remove_plugin(&remove, tx)
                        }),
                );
                let about = col()
                    .grow(1.)
                    .min_w(0.)
                    .gap(4.)
                    .child(
                        row()
                            .gap(8.)
                            .child(line(m.name.clone(), style(16., 400.)).shrink().min_w(0.))
                            .child(fine(m.version.clone())),
                    )
                    .when(!m.description.is_empty(), |d| {
                        d.child(line(m.description.clone(), BODY))
                    })
                    .children(m.permissions.iter().map(|p| {
                        fine(if *p == crate::plugins::Permission::Network {
                            format!("• {} {}", p.describe(), m.network.join(", "))
                        } else {
                            format!("• {}", p.describe())
                        })
                    }))
                    .children(scope)
                    .child(remove);
                let switch = if on { "On" } else { "Off" };
                let switch = row()
                    .key(format!("plugin-{id}"))
                    .role("button")
                    .label(format!("{} {switch}", m.name))
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .px(16.)
                    .h(32.)
                    .self_start()
                    .center()
                    .radius(999.)
                    .press_scale(0.96)
                    .when(on, |d| {
                        d.fill(color(theme::accent())).hover_brightness(1.08)
                    })
                    .when(!on, |d| {
                        d.border(1., color(theme::border()))
                            .hover_fill(color(theme::raised()))
                    })
                    .child(text(switch).font(BODY).color(color(if on {
                        theme::bg()
                    } else {
                        theme::text()
                    })))
                    .on_press(move |this: &mut Wasabi, tx: &mut Tx| this.toggle_plugin(&id, tx));
                col()
                    .child(row().py(12.).gap(12.).child(about).child(switch))
                    .child(el().h(1.).fill(color(theme::border())))
            })
            .collect();
        let empty = rows.is_empty();
        let browse = list_row()
            .key("plugins-browse")
            .h(32.)
            .px(8.)
            .radius(999.)
            .label("Browse plugins")
            .hover_fill(color(theme::raised()))
            .child(
                text("Browse plugins")
                    .font(style(14., 600.))
                    .color(color(theme::accent())),
            )
            .on_press(|this: &mut Wasabi, tx: &mut Tx| this.browse_plugins(tx));
        // A long path has no spaces to break at.
        let note = fine(format!(
            "Turning a plugin on gives it what it lists. Plugins live in {}.",
            home_relative(&crate::plugins::plugins_dir())
        ))
        .wrap_anywhere();
        Some(
            col()
                .grow(1.)
                .min_h(0.)
                .child(header(None, "Plugins").child(browse))
                .child(
                    col()
                        .key("plugins")
                        .grow(1.)
                        .min_h(0.)
                        .scroll(ScrollSpec::default())
                        .px(20.)
                        .pb(16.)
                        .child(note)
                        .children(rows)
                        .when(empty, |d| {
                            d.child(
                                line("No plugins installed.", BODY)
                                    .color(color(theme::muted()))
                                    .pt(16.),
                            )
                        }),
                ),
        )
    }
}

/// A path with the home folder written as `~`, as people say it.
fn home_relative(path: &std::path::Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(|p| p.to_owned())) {
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}
