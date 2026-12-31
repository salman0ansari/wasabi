//! wasabi's window without a screen: how every page looks at several sizes
//! and in both themes. All people and messages are made up, and nothing
//! connects.
//!
//! After a change that is meant to be seen, write the pages anew with
//! `UPDATE_LOOKS=1 cargo test look_tests` and read the difference.
use std::fmt::Write as _;

use chrono::TimeZone as _;
use rune::{Env, PaintCommand, Runtime};

use super::prefs::Sub;
use super::*;
use crate::model::Status;
use crate::store::{ME, NewMessage, NewQuote};

const MIA: &str = "111@s.whatsapp.net";
const LEE: &str = "222@s.whatsapp.net";
const CLUB: &str = "123-456@g.us";

/// Wherever this runs, it shows the same time of day.
fn at(day: u32, hour: u32, minute: u32) -> i64 {
    let there = chrono::Local.with_ymd_and_hms(2024, 3, day, hour, minute, 0);
    there.earliest().unwrap().timestamp()
}

fn says(chat: &str, from: &str, id: &str, ts: i64, body: &str) -> NewMessage {
    NewMessage {
        chat_jid: chat.into(),
        sender_jid: from.into(),
        msg_id: id.into(),
        from_me: from == ME,
        ts,
        kind: Kind::Text,
        body: Some(body.into()),
        status: Status::Read,
        count_unread: true,
        raw: None,
        quote: None,
        forwarded: false,
    }
}

fn fill(store: &mut Store) {
    store
        .write(|w| {
            w.set_contact(MIA, Some("Mia Example"), None)?;
            w.set_contact(LEE, Some("Lee Sample"), None)?;
            w.upsert_chat(CLUB, Some("Walking club"), None, Some(true), None)?;
            for (id, from, ts, body) in [
                ("a1", MIA, at(4, 9, 30), "Are you coming on Saturday?"),
                (
                    "a2",
                    ME,
                    at(4, 9, 41),
                    "I am! I’ll bring the map, the big flask and something to eat for everyone, \
                     so nobody else has to carry it all the way up.",
                ),
                ("a3", MIA, at(5, 8, 2), "Perfect"),
                ("a5", ME, at(5, 8, 9), "See https://example.com/route"),
                ("a6", MIA, at(5, 8, 10), "Never mind"),
            ] {
                w.insert_message(&says(MIA, from, id, ts, body))?;
            }
            w.insert_message(&NewMessage {
                quote: Some(NewQuote {
                    msg_id: "a1".into(),
                    sender: Some(MIA.into()),
                    preview: "Are you coming on Saturday?".into(),
                    chat: None,
                }),
                ..says(MIA, ME, "a4", at(5, 8, 5), "What time?")
            })?;
            for (id, kind, body, minute) in [
                ("k1", Kind::Call, "Missed voice call", 20),
                ("k2", Kind::Call, "Video call · 12:04", 40),
                ("k3", Kind::Document, "Route.pdf", 45),
                ("k4", Kind::Voice, "", 50),
                ("k5", Kind::Image, "The view", 55),
            ] {
                w.insert_message(&NewMessage {
                    kind,
                    raw: None,
                    ..says(MIA, MIA, id, at(5, 8, minute), body)
                })?;
            }
            w.react(MIA, "a2", MIA, false, "👍", 1)?;
            w.edit(MIA, MIA, false, "a3", "Perfect!", 2)?;
            w.revoke(MIA, MIA, false, "a6")?;
            w.read_upto(MIA, at(6, 0, 0), at(6, 0, 0))?;
            w.insert_message(&says(CLUB, LEE, "c1", at(5, 7, 0), "Rain or shine?"))?;
            w.insert_message(&says(CLUB, MIA, "c2", at(5, 7, 1), "Both"))?;
            w.insert_message(&says(LEE, LEE, "l1", at(3, 12, 0), "Thanks for the help"))?;
            w.set_draft(LEE, "You’re wel")?;
            w.set_starred(MIA, "a2", true)
        })
        .unwrap();
}

struct Window {
    rt: Runtime<Wasabi>,
    _dir: tempfile::TempDir,
    _commands: tokio::sync::mpsc::UnboundedReceiver<Command>,
}

impl Window {
    fn open(size: (f32, f32), dark: bool) -> Window {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: dir.path().into(),
            account: dir.path().into(),
            wa_db: dir.path().join("whatsapp.db"),
            app_db: dir.path().join("wasabi.db"),
        };
        fill(&mut Store::open(&paths.app_db).unwrap());
        // The person's own settings and colours stay out of it.
        let settings = Settings {
            follow_system: false,
            dark_mode: dark,
            reduce_motion: true,
            ..Settings::default()
        };
        theme::apply(if dark { theme::DARK } else { theme::LIGHT });
        let (commands, received) = tokio::sync::mpsc::unbounded_channel();
        let (opener, _) = futures::channel::mpsc::unbounded();
        let handle = Rc::new(std::cell::OnceCell::<rune::AppHandle<Wasabi>>::new());
        let slot = handle.clone();
        let spec = rune::AppSpec {
            fonts: crate::FONTS,
            // Only the one that comes with wasabi: the same everywhere.
            families: ("Inter Variable", "Inter Variable"),
            poll: Some(Wasabi::poll),
            ..rune::AppSpec::without_init("wasabi", size, |s: &Wasabi, cx| s.view(cx))
        };
        let app = rune::App::new_with(spec, move || {
            let app = slot.get().unwrap().clone();
            let chats = chats::load(&paths).unwrap();
            let mut this = Wasabi::empty(app, paths, commands, settings, opener);
            this.placement = frame::Placement::default();
            this.link = Link::Online;
            this.show_chats(chats);
            this
        });
        let _ = handle.set(app.handle());
        let mut window = Window {
            rt: app.headless_runtime(size, Env::new(dark, 1.)),
            _dir: dir,
            _commands: received,
        };
        window.settle();
        window
    }

    /// Let what is read in the background arrive, and everything come to rest.
    fn settle(&mut self) {
        let mut before = String::new();
        let mut same = 0;
        for _ in 0..200 {
            self.rt.frame(1. / 60.);
            self.rt.settle_all();
            let now = self.look();
            same = if now == before { same + 1 } else { 0 };
            before = now;
            if same == 8 {
                return;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        panic!("never comes to rest");
    }

    fn go(&mut self, to: impl FnOnce(&mut Wasabi, &mut Tx)) {
        self.rt.update(to);
        self.settle();
    }

    /// What is drawn, back to front, one thing a line.
    fn look(&mut self) -> String {
        let frame = self.rt.frame_snapshot(0.);
        let hex = |c: rune::Color| {
            let byte = |v: f32| {
                let v = if v <= 0.003_130_8 {
                    v * 12.92
                } else {
                    1.055 * v.powf(1. / 2.4) - 0.055
                };
                (v * 255.).round() as u8
            };
            let alpha = (c.a * 100.).round();
            format!(
                "#{:02x}{:02x}{:02x}/{alpha}",
                byte(c.r),
                byte(c.g),
                byte(c.b)
            )
        };
        let place = |r: [f32; 4]| format!("{:.0} {:.0} {:.0} {:.0}", r[0], r[1], r[2], r[3]);
        let mut out = String::new();
        for command in &frame.snapshot.commands {
            let line = match command {
                PaintCommand::Fill { shape, color, .. } if color.a > 0. => {
                    let radius = shape.radii[0];
                    format!("fill {} r{radius:.0} {}", place(shape.rect), hex(*color))
                }
                PaintCommand::Text(run) => format!(
                    "text {:.0} {:.0} {} {:?}",
                    run.baseline_origin[0],
                    run.baseline_origin[1],
                    hex(run.color),
                    &run.display[run.bytes.clone()],
                ),
                PaintCommand::Icon { rect, .. } => format!("icon {}", place(*rect)),
                PaintCommand::Image { rect, .. } => format!("image {}", place(*rect)),
                _ => continue,
            };
            writeln!(out, "{line}").unwrap();
        }
        out
    }
}

#[test]
fn double_click_replies_to_the_message_under_the_pointer() {
    let mut window = Window::open(USUAL, false);
    window.go(|s, tx| s.open_chat_at(MIA.into(), None, tx));
    let look = window.look();
    let line = look.lines().find(|line| line.contains("Perfect!")).unwrap();
    let mut coords = line
        .split_whitespace()
        .skip(1)
        .map(|s| s.parse::<f32>().unwrap());
    let x = coords.next().unwrap() + 6.;
    let y = coords.next().unwrap() - 5.;
    let rt = &mut window.rt;
    rt.pointer_move(x, y);
    for click in 1..=2 {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1. / 60.);
        if click == 1 {
            assert!(rt.state.replying_to.is_none());
        }
    }
    assert_eq!(rt.state.replying_to.as_ref().unwrap().msg_id, "a3");
}

/// Opens a page.
type Opens = fn(&mut Wasabi, &mut Tx);

const PAGES: &[(&str, Opens)] = &[
    ("chats", |_, _| {}),
    ("chat", |s, tx| s.open_chat_at(MIA.into(), None, tx)),
    ("group", |s, tx| s.open_chat_at(CLUB.into(), None, tx)),
    ("info", |s, tx| {
        s.open_chat_at(MIA.into(), None, tx);
        s.open_info(tx);
    }),
    ("calls", |s, tx| s.navigate(nav::Page::Calls, false, tx)),
    ("starred", |s, tx| s.navigate(nav::Page::Starred, false, tx)),
    ("updates", |s, tx| s.navigate(nav::Page::Updates, false, tx)),
    ("new-chat", |s, tx| {
        s.navigate(nav::Page::NewChat, false, tx)
    }),
    ("settings", |s, tx| {
        s.navigate(nav::Page::Settings, false, tx);
    }),
    ("settings-account", |s, tx| settings(s, Sub::Account, tx)),
    ("settings-privacy", |s, tx| settings(s, Sub::Privacy, tx)),
    ("settings-chats", |s, tx| settings(s, Sub::Chats, tx)),
    ("settings-notifications", |s, tx| {
        settings(s, Sub::Notifications, tx);
    }),
    ("settings-storage", |s, tx| settings(s, Sub::Storage, tx)),
    ("settings-shortcuts", |s, tx| {
        settings(s, Sub::Shortcuts, tx);
    }),
    ("search", |s, _| s.search.input.set("map")),
    ("palette", |s, tx| s.open_picker(PickerMode::Palette, tx)),
    ("join-call", |s, tx| {
        s.ask(prompt::Ask::JoinCall("token".into()), "", tx);
    }),
    ("call", |s, tx| {
        let mut rules = crate::calls::Calls::default();
        rules.start(MIA.into(), false, at(5, 9, 0));
        s.show_call(rules.current().cloned(), tx);
    }),
    ("link", |s, _| s.link = Link::Pairing { qr: None }),
];

fn settings(s: &mut Wasabi, sub: Sub, tx: &mut Tx) {
    s.navigate(nav::Page::Settings, false, tx);
    s.open_settings(sub, tx);
}

const SMALL: (f32, f32) = (760., 560.);
const USUAL: (f32, f32) = (1280., 800.);
const LARGE: (f32, f32) = (1920., 1080.);

/// Equal, but for a hair's breadth: arithmetic differs between processors.
fn alike(a: &str, b: &str) -> bool {
    let (mut a, mut b) = (a.split(' '), b.split(' '));
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(b)) => match (a.parse::<f32>(), b.parse::<f32>()) {
                (Ok(a), Ok(b)) if (a - b).abs() <= 1. => {}
                _ => return false,
            },
            _ => return false,
        }
    }
}

#[test]
fn every_page_looks_as_it_did() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui/looks");
    let update = std::env::var_os("UPDATE_LOOKS").is_some();
    let mut changed = String::new();
    for (name, size, dark) in [
        ("small", SMALL, false),
        ("usual", USUAL, false),
        ("dark", USUAL, true),
        ("large", LARGE, false),
    ] {
        for (page, open) in PAGES {
            let mut window = Window::open(size, dark);
            window.go(open);
            let look = window.look();
            let path = dir.join(format!("{page}-{name}.txt"));
            if update {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, look).unwrap();
                continue;
            }
            let before = std::fs::read_to_string(&path).unwrap_or_default();
            let (was, is): (Vec<_>, Vec<_>) = (before.lines().collect(), look.lines().collect());
            let first = (0..was.len().max(is.len())).find(|&i| match (was.get(i), is.get(i)) {
                (Some(a), Some(b)) => !alike(a, b),
                _ => true,
            });
            if let Some(i) = first {
                let (was, is) = (was.get(i), is.get(i));
                writeln!(
                    changed,
                    "{page} ({name}), line {}: {was:?} is {is:?}",
                    i + 1
                )
                .unwrap();
            }
        }
    }
    assert!(changed.is_empty(), "These look different:\n{changed}");
}

#[test]
fn only_live_appends_animate_and_reduce_motion_suppresses_them() {
    let mut window = Window::open(USUAL, false);
    window.go(|s, tx| {
        s.settings.reduce_motion = false;
        s.open_chat_at(MIA.into(), None, tx);
    });
    assert!(window.rt.state.arrival.is_none());
    let mut store = Store::open(&window.rt.state.paths.app_db).unwrap();
    for (id, minute, reduced) in [("live1", 1, false), ("live2", 2, true)] {
        window.go(|s, _| {
            s.settings.reduce_motion = reduced;
            s.arrival = None;
        });
        store
            .write(|w| {
                w.insert_message(&says(MIA, MIA, id, at(6, 12, minute), "Hello"))?;
                Ok(())
            })
            .unwrap();
        window.go(|s, _| s.refresh_thread());
        let state = &window.rt.state;
        let last = state.thread.as_ref().unwrap().messages.last().unwrap();
        assert_eq!(last.msg_id, id);
        assert_eq!(state.arrival.map(|a| a.0), (!reduced).then_some(last.row));
    }
}

#[test]
fn the_theme_picker_exposes_all_presets() {
    let mut window = Window::open(LARGE, false);
    window.go(|s, tx| settings(s, Sub::Chats, tx));
    window.rt.click("more-themes");
    window.settle();
    let look = window.look();
    for &(name, _) in theme::PRESETS {
        assert!(look.contains(name), "missing {name}");
    }
}
