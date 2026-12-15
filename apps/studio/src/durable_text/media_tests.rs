//! Exercise the production Studio frame using the same dropped-file event and
//! actual widgets as eframe. All files below are disposable synthetic fixtures.
use super::*;
use crate::shell::{Studio, ThemeChoice};
use egui::{
    DroppedFile, Event, FullOutput, PointerButton, Pos2, RawInput, Rect, Shape, TextureId, Vec2,
};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    sync::Arc,
    time::{Duration, Instant},
};
use wasabi_backend::{Delivery, Store};

const CAPTION: &str = "Trail guide preview";

fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 160, 90);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let pixels: Vec<_> = (0..90)
        .flat_map(|y| {
            (0..160).flat_map(move |x| {
                if y > 50 - x / 5 {
                    [54, 119, 69, 255]
                } else {
                    [213, 230, 190, 255]
                }
            })
        })
        .collect();
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    bytes
}

struct Window {
    app: Studio,
    ctx: Context,
    size: Vec2,
    time: f64,
    textures: std::collections::HashSet<TextureId>,
    image_sizes: std::collections::HashMap<TextureId, [usize; 2]>,
    expanded_uploads: usize,
}

impl Window {
    fn new(profile: &Path, size: [f32; 2], dark: bool) -> Self {
        let mut window = Self {
            app: Studio::open_durable(profile).unwrap(),
            ctx: Context::default(),
            size: vec2(size[0], size[1]),
            time: 0.,
            textures: Default::default(),
            image_sizes: Default::default(),
            expanded_uploads: 0,
        };
        window.app.model.dark = dark;
        window.app.set_theme(if dark {
            ThemeChoice::Dark
        } else {
            ThemeChoice::Light
        });
        window.frame(vec![], vec![]);
        assert_eq!(window.ctx.style().visuals.dark_mode, dark);
        window
    }

    fn frame(&mut self, events: Vec<Event>, dropped_files: Vec<DroppedFile>) -> FullOutput {
        self.frame_with_close(events, dropped_files, false)
    }
    fn frame_with_close(
        &mut self,
        events: Vec<Event>,
        dropped_files: Vec<DroppedFile>,
        close_requested: bool,
    ) -> FullOutput {
        self.time += 1. / 60.;
        let modifiers = events
            .iter()
            .find_map(|event| match event {
                Event::Key { modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or_default();
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            events,
            dropped_files,
            modifiers,
            ..Default::default()
        };
        if close_requested {
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .events
                .push(egui::ViewportEvent::Close);
        }
        let output = self.ctx.run(input, |ctx| self.app.show(ctx));
        for (id, delta) in &output.textures_delta.set {
            if let egui::ImageData::Color(raster) = &delta.image {
                if [[160, 90], [320, 160], [1280, 640]].contains(&raster.size) {
                    self.image_sizes.insert(*id, raster.size);
                }
                if raster.size == [1280, 640] {
                    assert_eq!(raster.pixels[0].to_array(), [204, 92, 48, 255]);
                    assert_eq!(
                        raster.pixels[1279 + 639 * 1280].to_array(),
                        [26, 86, 66, 255]
                    );
                    self.expanded_uploads += 1;
                }
            }
            if delta.image.size() == [160, 90] {
                assert!(matches!(&delta.image, egui::ImageData::Color(image)
                    if image.pixels[0].to_array() == [213, 230, 190, 255]
                    && image.pixels[159 + 89 * 160].to_array() == [54, 119, 69, 255]));
                self.textures.insert(*id);
            }
        }
        for id in &output.textures_delta.free {
            self.textures.remove(id);
            self.image_sizes.remove(id);
        }
        output
    }

    fn drop_paths(&mut self, paths: &[&Path]) {
        self.frame(
            vec![],
            paths
                .iter()
                .map(|path| DroppedFile {
                    path: Some(path.to_path_buf()),
                    ..Default::default()
                })
                .collect(),
        );
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(
                vec![Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers,
                }],
                vec![],
            );
        }
    }

    fn click(&mut self, pos: Pos2) {
        self.frame(vec![Event::PointerMoved(pos)], vec![]);
        for pressed in [true, false] {
            self.frame(
                vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
                vec![],
            );
        }
        self.frame(vec![], vec![]);
    }

    fn wait(&mut self, label: &str) -> Pos2 {
        let until = Instant::now() + Duration::from_secs(4);
        loop {
            let output = self.frame(vec![], vec![]);
            if let Some(pos) = locate(&output, label) {
                return pos;
            }
            assert!(
                Instant::now() < until,
                "visible label did not appear: {label}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn click_label(&mut self, label: &str) {
        let pos = self.wait(label);
        self.click(pos);
    }

    fn has(&mut self, label: &str) -> bool {
        locate(&self.frame(vec![], vec![]), label).is_some()
    }
}

fn locate(output: &FullOutput, label: &str) -> Option<Pos2> {
    fn find(shape: &Shape, clip: Rect, label: &str) -> Option<Pos2> {
        match shape {
            Shape::Text(t) if t.galley.text().contains(label) => {
                let bounds = clip.intersect(Rect::from_min_size(t.pos, t.galley.size()));
                (bounds.height() > 9. && bounds.width() > 14.).then(|| bounds.center())
            }
            Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, clip, label)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|shape| find(&shape.shape, shape.clip_rect, label))
}

#[test]
fn dropped_png_preview_gates_queue_and_reopens_bytes_through_the_real_studio_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trail.PNG");
    let png = png();
    fs::write(&path, &png).unwrap();
    for (size, dark) in [
        ([1280., 800.], false),
        ([1440., 900.], true),
        ([1920., 1080.], false),
        ([1440., 900.], false),
        ([1280., 800.], true),
        ([1920., 1080.], true),
    ] {
        let profile = dir.path().join(format!("profile-{}-{dark}", size[0]));
        let mut window = Window::new(&profile, size, dark);
        let one = window.app.model.active;
        let two = window.app.model.chats[1].id;
        window.click_label("Write a message");
        window.frame(vec![Event::Text("Leave this draft alone".into())], vec![]);
        assert_eq!(window.app.model.selected().draft, "Leave this draft alone");
        assert!(!profile.join(CACHE).exists());
        window.wait("Draft saved locally");

        window.drop_paths(&[&path]);
        window.wait("Caption (required)");
        assert_eq!(window.textures.len(), 1);
        window.click_label("Queue PNG locally");
        assert!(
            window.has("Caption (required)"),
            "empty caption must not queue"
        );
        {
            let db = Store::open(&profile).unwrap();
            assert!(db.page(one as i64, None, 10).unwrap().is_empty());
        }
        window.click_label("Add a caption for this local image");
        window.frame(vec![Event::Text("Discard this caption".into())], vec![]);
        assert!(window.has("Discard this caption"));
        window.key(Key::Tab, Modifiers::CTRL);
        window.key(Key::K, Modifiers::COMMAND);
        window.key(Key::F, Modifiers::COMMAND);
        assert_eq!(window.app.model.active, one);
        window.click_label("Cancel");
        assert!(!window.has("PNG attachment"));
        assert!(window.textures.is_empty());
        assert_eq!(window.app.model.selected().draft, "Leave this draft alone");
        assert!(
            Store::open(&profile)
                .unwrap()
                .page(one as i64, None, 10)
                .unwrap()
                .is_empty()
        );

        window.drop_paths(&[&path]);
        window.wait("Caption (required)");
        window.click_label("Add a caption for this local image");
        window.frame(vec![Event::Text(format!("  {CAPTION}  "))], vec![]);
        window.wait(CAPTION);
        window.click_label("Queue PNG locally");
        window.wait("View PNG preview");
        assert_eq!(window.app.model.selected().draft, "Leave this draft alone");
        {
            let mut db = Store::open(&profile).unwrap();
            let rows = db.page(one as i64, None, 10).unwrap();
            assert_eq!(rows.len(), 1);
            let row = &rows[0];
            assert_eq!(row.body, CAPTION);
            assert_eq!(row.delivery, Delivery::Queued);
            assert!(row.image.is_some());
            assert_eq!(
                db.read_image(one as i64, row.id).unwrap().as_deref(),
                Some(png.as_slice())
            );
            assert!(db.read_image(two as i64, row.id).unwrap().is_none());
            assert!(db.page(two as i64, None, 10).unwrap().is_empty());
            assert!(db.claim_next(i64::MAX - 100_000, 50).unwrap().is_none());
        }

        drop(window);
        let mut reopened = Window::new(&profile, size, dark);
        assert_eq!(
            reopened.app.model.selected().draft,
            "Leave this draft alone"
        );
        reopened.click_label("View PNG preview");
        reopened.wait("Queued PNG");
        reopened.wait("Close");
        assert_eq!(reopened.textures.len(), 1);
        reopened.key(Key::Escape, Modifiers::NONE);
        assert!(!reopened.has("Queued PNG"));
        assert!(reopened.textures.is_empty());

        let file = fs::read_dir(profile.join(CACHE))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(fs::read_dir(profile.join(CACHE)).unwrap().count(), 1);
        // Reopen a structurally valid private cache whose bytes are corrupted.
        // Text metadata remains usable; the image is never rendered from it.
        drop(reopened);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&file, b"corrupted image").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        let mut corrupted = Window::new(&profile, size, dark);
        corrupted.wait(CAPTION);
        corrupted.click_label("View PNG preview");
        corrupted.wait(UNAVAILABLE);
        assert!(corrupted.textures.is_empty());
    }
}

#[test]
fn only_explicit_regular_drop_paths_are_opened_and_validation_does_not_write_the_outbox() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let real = dir.path().join("real.png");
    let fake = dir.path().join("corrupt.png");
    let link = dir.path().join("link.png");
    let fifo = dir.path().join("fifo.png");
    let big = dir.path().join("oversize.png");
    let empty = dir.path().join("empty.png");
    let via_directory = dir.path().join("via-link");
    fs::write(&real, png()).unwrap();
    fs::write(&fake, b"not a PNG").unwrap();
    symlink(&real, &link).unwrap();
    symlink(dir.path(), &via_directory).unwrap();
    rustix::fs::mkfifoat(CWD, &fifo, Mode::RUSR | Mode::WUSR).unwrap();
    File::create(&empty).unwrap();
    File::create(&big)
        .unwrap()
        .set_len(MAX_ATTACHMENT_BYTES + 1)
        .unwrap();

    let mut window = Window::new(&profile, [1280., 800.], false);
    window.frame(
        vec![],
        vec![DroppedFile {
            name: "inline.png".to_owned(),
            bytes: Some(Arc::from(png().into_boxed_slice())),
            ..Default::default()
        }],
    );
    window.wait("Drop one local PNG file at a time.");
    window.click_label("Close");
    window.drop_paths(&[&real, &fake]);
    window.wait("Drop one local PNG file at a time.");
    window.click_label("Close");
    for (path, reason) in [
        (&link, "Couldn't open the dropped PNG"),
        (
            &via_directory.join("real.png"),
            "Couldn't open the dropped PNG",
        ),
        (&fifo, "Couldn't open the dropped PNG"),
        (&big, "must be nonempty and at most 16 MiB"),
        (&empty, "must be nonempty and at most 16 MiB"),
        (
            &PathBuf::from("https://example.invalid/forbidden.png"),
            "URLs, pasted data",
        ),
        (&fake, "Couldn't use that PNG"),
    ] {
        window.drop_paths(&[path]);
        window.wait(reason);
        assert!(window.textures.is_empty());
        window.click_label("Close");
    }
    assert!(
        Store::open(&profile)
            .unwrap()
            .page(window.app.model.active as i64, None, 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn unsafe_cache_root_blocks_media_but_preserves_verified_text_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let cache = profile.join(CACHE);
    let input = dir.path().join("safe.png");
    fs::write(&input, png()).unwrap();
    let (app, _) = DurableText::open(&profile).unwrap();
    app.close().unwrap();
    let foreign = dir.path().join("foreign");
    fs::create_dir(&foreign).unwrap();
    fs::set_permissions(&foreign, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(foreign.join("sentinel"), b"never use this").unwrap();
    symlink(&foreign, &cache).unwrap();
    let owner = fs::metadata(&profile).unwrap().uid();
    assert!(!safe_cache_root(&cache, owner));

    let mut reopened = Window::new(&profile, [1280., 800.], false);
    reopened.wait("Local PNG preview unavailable");
    reopened.drop_paths(&[&input]);
    assert!(!reopened.has("PNG attachment"));
    assert_eq!(fs::read_dir(&foreign).unwrap().count(), 1);
    reopened.click_label("Write a message");
    reopened.frame(vec![Event::Text("Text still queues".into())], vec![]);
    reopened.key(Key::Enter, Modifiers::NONE);
    reopened.wait("Queued locally");
    let row = Store::open(&profile)
        .unwrap()
        .page(reopened.app.model.active as i64, None, 1)
        .unwrap()
        .remove(0);
    assert_eq!(row.body, "Text still queues");
    assert!(row.image.is_none());
    drop(reopened);

    fs::remove_file(&cache).unwrap();
    fs::create_dir(&cache).unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o750)).unwrap();
    assert!(!safe_cache_root(&cache, owner));
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
    // Unrelated cache children are inert; never enumerate or interpret them.
    symlink(&foreign, cache.join("never-open-this")).unwrap();
    assert!(safe_cache_root(&cache, owner));
    let mut reopened = Window::new(&profile, [1280., 800.], false);
    reopened.wait("Drop a PNG into an open chat");
    reopened.wait("Text still queues");
    drop(reopened);

    let bad_profile = dir.path().join("unmarked");
    fs::create_dir(&bad_profile).unwrap();
    fs::set_permissions(&bad_profile, fs::Permissions::from_mode(0o700)).unwrap();
    symlink(&foreign, bad_profile.join(CACHE)).unwrap();
    assert!(DurableText::open(&bad_profile).is_err());
    assert_eq!(fs::read_dir(&bad_profile).unwrap().count(), 1);
    fs::create_dir(profile.join("unrelated")).unwrap();
    assert!(DurableText::open(&profile).is_err());
}

#[test]
fn earlier_keeps_latest_and_prepended_png_types_in_the_scoped_window() {
    use wasabi_backend::{SendText, image_message::SendImage};

    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    let (app, model) = DurableText::open(&profile).unwrap();
    let chat = model.active;
    app.close().unwrap();
    let mut store = Store::open(&profile).unwrap();
    let bytes = png();
    let object = store
        .stage_image(bytes.as_slice(), MAX_ATTACHMENT_BYTES)
        .unwrap();
    let queue_png = |store: &mut Store, key: &str, caption: &str, now_ms: i64| {
        store
            .enqueue_image(SendImage {
                conversation: chat as i64,
                request_key: key,
                caption,
                reply_to: None,
                now_ms,
                image: object.id,
            })
            .unwrap() as u64
    };
    let older = queue_png(&mut store, "earlier-png", "Earlier panorama", 1);
    for i in 2..=120 {
        store
            .enqueue_text(SendText {
                conversation: chat as i64,
                request_key: &format!("fixture-{i}"),
                text: "Padding the latest reading page",
                reply_to: None,
                now_ms: i,
            })
            .unwrap();
    }
    let newest = queue_png(&mut store, "latest-png", "Latest panorama", 121);
    let (mut session, mut model) = DurableText::open(&profile).unwrap();
    assert!(session.is_image(newest));
    assert!(!session.is_image(older));
    session.load_earlier(model.selected());
    let until = Instant::now() + Duration::from_secs(4);
    while session.poll_history_view(&mut model) {
        assert!(Instant::now() < until, "earlier page did not finish");
        thread::sleep(Duration::from_millis(4));
    }
    let (window, anchor) = session.context_chat(chat).unwrap();
    assert_eq!(anchor, None);
    assert_eq!(window.messages.first().unwrap().id, older);
    assert_eq!(window.messages.last().unwrap().id, newest);
    assert!(session.is_image(older));
    assert!(session.is_image(newest));
    assert!(!session.is_image(older + 1));
}

#[test]
fn group_modal_owns_input_and_an_ignored_drop_is_not_processed_after_close() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("modal-profile");
    let path = root.path().join("sample.png");
    fs::write(&path, png()).unwrap();
    let mut window = Window::new(&profile, [1280., 800.], true);
    let active = window.app.model.active;
    window.click_label("Write a message");
    window.frame(vec![Event::Text("Keep this draft".to_owned())], vec![]);
    window.click_label("Local groups");
    window.wait("No saved fixture groups yet.");
    window.drop_paths(&[&path]);
    window.key(Key::K, Modifiers::CTRL | Modifiers::COMMAND);
    window.wait("No saved fixture groups yet.");
    assert!(!window.has("PNG attachment"));
    assert_eq!(window.app.model.active, active);
    assert_eq!(window.app.model.selected().draft, "Keep this draft");

    window.key(Key::Escape, Modifiers::NONE);
    assert!(!window.has("No saved fixture groups yet."));
    assert!(!window.has("PNG attachment"));
    window.drop_paths(&[&path]);
    window.wait("PNG attachment");
    window.wait("Queue PNG locally");
    window.click_label("Cancel");
    assert_eq!(window.app.model.selected().draft, "Keep this draft");
    assert!(
        Store::open(&profile)
            .unwrap()
            .page(active as i64, None, 1)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn close_never_silently_discards_a_pending_png_caption_or_a_saved_text_draft() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("close-profile");
    let path = root.path().join("fixture.png");
    fs::write(&path, png()).unwrap();
    let mut window = Window::new(&profile, [1280., 800.], false);
    let active = window.app.model.active as i64;
    window.click_label("Write a message");
    window.frame(vec![Event::Text("Keep the text draft".into())], vec![]);
    window.wait("Draft saved locally");
    window.drop_paths(&[&path]);
    window.wait("Caption (required)");
    window.click_label("Add a caption for this local image");
    window.frame(vec![Event::Text("Separate unsent caption".into())], vec![]);
    let close = window.frame_with_close(vec![], vec![], true);
    let blocked = |output: &FullOutput| {
        output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .iter()
            .any(|cmd| matches!(cmd, egui::ViewportCommand::CancelClose))
    };
    assert!(blocked(&close));
    window.wait("The PNG caption is not saved. Queue or cancel it");
    assert!(window.has("Separate unsent caption"));
    window.click_label("Cancel");
    assert!(!blocked(&window.frame_with_close(vec![], vec![], true)));
    drop(window);
    let db = Store::open(&profile).unwrap();
    assert!(db.page(active, None, 1).unwrap().is_empty());
    assert_eq!(db.draft(active).unwrap().text, "Keep the text draft");
}

fn gallery_fixture(profile: &Path) -> (u64, u64, Store) {
    let (session, model) = DurableText::open(profile).unwrap();
    let one = model.active;
    let two = model.chats[1].id;
    session.close().unwrap();
    (one, two, Store::open(profile).unwrap())
}

fn gallery_image(store: &mut Store, chat: u64, request: &str) -> i64 {
    let bytes = png();
    let image = store
        .stage_image(bytes.as_slice(), MAX_ATTACHMENT_BYTES)
        .unwrap();
    store
        .enqueue_image(wasabi_backend::image_message::SendImage {
            conversation: chat as i64,
            request_key: request,
            caption: "Private gallery test caption",
            reply_to: None,
            now_ms: 10,
            image: image.id,
        })
        .unwrap()
}

fn gallery_wait_texture(window: &mut Window) {
    let until = Instant::now() + Duration::from_secs(4);
    loop {
        window.frame(vec![], vec![]);
        if window.textures.len() == 1 {
            return;
        }
        assert!(Instant::now() < until, "verified texture did not appear");
        thread::sleep(Duration::from_millis(5));
    }
}

fn gallery_menu(window: &mut Window) {
    let inset = if window.size.x >= 740. { 40. } else { 28. };
    window.click(egui::pos2(window.size.x - inset, 34.));
    window.click_label(gallery::ACTION);
}

#[test]
fn saved_pngs_menu_opens_scoped_list_and_keyboard_preview_returns_focus() {
    let dir = tempfile::tempdir().unwrap();
    for (size, dark) in [
        ([1280., 800.], false),
        ([1440., 900.], true),
        ([1920., 1080.], true),
    ] {
        let profile = dir.path().join(format!("{}-{dark}", size[0]));
        let (one, two, mut store) = gallery_fixture(&profile);
        let oldest = gallery_image(&mut store, one, "earlier-png");
        let newest = gallery_image(&mut store, one, "later-png");
        let foreign = gallery_image(&mut store, two, "other-png");
        let draft = store.draft(one as i64).unwrap();
        let saved = store
            .save_draft(draft.version, "Private draft kept intact", Some(newest))
            .unwrap();
        drop(store);

        let mut window = Window::new(&profile, size, dark);
        window.wait("Private draft kept intact");
        assert!(!window.has(gallery::ACTION));
        gallery_menu(&mut window);
        window.wait(&format!("Open PNG #{newest}"));
        window.wait(&format!("Open PNG #{oldest}"));
        assert!(window.textures.is_empty(), "listing does not decode files");
        assert!(!window.has(&format!("Open PNG #{foreign}")));
        assert_eq!(window.app.model.active, one);
        let first_focus = window.ctx.memory(|memory| memory.focused()).unwrap();
        window.key(Key::Tab, Modifiers::NONE);
        let chosen_focus = window.ctx.memory(|memory| memory.focused()).unwrap();
        assert_ne!(chosen_focus, first_focus);
        window.key(Key::Enter, Modifiers::NONE);
        window.wait("Saved PNG preview");
        window.wait(&format!("Message #{oldest}"));
        window.wait("Back to saved PNGs");
        gallery_wait_texture(&mut window);
        window.key(Key::Escape, Modifiers::NONE);
        window.wait(&format!("Open PNG #{oldest}"));
        assert_eq!(
            window.ctx.memory(|memory| memory.focused()),
            Some(chosen_focus)
        );
        assert!(window.textures.is_empty());
        window.key(Key::Tab, Modifiers::CTRL);
        window.key(Key::K, Modifiers::COMMAND);
        window.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(!crate::command_palette::is_open(&window.ctx));
        assert_eq!(window.app.model.active, one);
        window.click_label("Close saved PNGs");
        assert!(!window.has(&format!("Open PNG #{oldest}")));
        window.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(crate::command_palette::is_open(&window.ctx));
        window.key(Key::Escape, Modifiers::NONE);
        assert_eq!(
            window.app.model.selected().draft,
            "Private draft kept intact"
        );
        drop(window);

        let db = Store::open(&profile).unwrap();
        assert_eq!(db.draft(one as i64).unwrap(), saved);
        assert_eq!(db.page(one as i64, None, 32).unwrap().len(), 2);
        assert_eq!(db.page(two as i64, None, 32).unwrap().len(), 1);
        drop(db);
        let mut reopened = Window::new(&profile, size, dark);
        gallery_menu(&mut reopened);
        let visible = reopened.wait(&format!("Open PNG #{newest}"));
        reopened.click(visible);
        reopened.wait("Back to saved PNGs");
        gallery_wait_texture(&mut reopened);
    }
}

#[test]
fn gallery_sparse_navigation_and_chat_scope_survive_without_invented_tiles() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("sparse");
    let (one, two, mut store) = gallery_fixture(&profile);
    let target = gallery_image(&mut store, one, "target");
    for i in 0..129 {
        store
            .enqueue_text(wasabi_backend::SendText {
                conversation: one as i64,
                request_key: &format!("gap-{i}"),
                text: "Synthetic message with no image",
                reply_to: None,
                now_ms: 11,
            })
            .unwrap();
    }
    drop(store);
    let mut window = Window::new(&profile, [390., 650.], false);
    let first_name = window.app.model.selected().name.clone();
    window.click_label(&first_name);
    window.wait("Write a message");
    gallery_menu(&mut window);
    window.wait("No saved PNGs in this part of the chat.");
    assert!(window.textures.is_empty());
    window.click_label("Load older");
    window.wait(&format!("Open PNG #{target}"));
    window.wait("End of saved PNGs.");
    assert!(!window.has("Load older"));
    window.click_label("Back to newest");
    window.wait("No saved PNGs in this part of the chat.");
    window.app.model.select(two);
    assert!(!window.has(gallery::ACTION));
    gallery_menu(&mut window);
    window.wait("No saved PNGs in this chat.");
    assert!(!window.has("Load older"));
    assert!(window.textures.is_empty());
}

#[test]
fn gallery_reports_read_error_and_cached_bytes_failure_separately() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("broken");
    let (one, _, mut store) = gallery_fixture(&profile);
    let target = gallery_image(&mut store, one, "target");
    let reference = store.image_reference(one as i64, target).unwrap().unwrap();
    drop(store);
    let conn = rusqlite::Connection::open(profile.join("wasabi-backend.sqlite3")).unwrap();
    conn.execute_batch("PRAGMA ignore_check_constraints=ON")
        .unwrap();
    let repair = |digest: &str| {
        conn.execute("DELETE FROM message_images WHERE message_id=?1", [target])
            .unwrap();
        conn.execute(
            "INSERT INTO message_images (message_id,digest,kind,byte_size) VALUES (?1,?2,'image/png',?3)",
            rusqlite::params![target, digest, reference.byte_size as i64],
        ).unwrap();
    };
    let mut window = Window::new(&profile, [1280., 800.], false);
    repair(&"z".repeat(64));
    gallery_menu(&mut window);
    window.wait("Couldn't read saved PNGs.");
    assert!(!window.has("No saved PNGs in this chat."));
    assert!(window.textures.is_empty());
    repair(&reference.id.to_string());
    window.click_label("Retry");
    window.wait(&format!("Open PNG #{target}"));
    fs::remove_file(profile.join(CACHE).join(reference.id.to_string())).unwrap();
    window.click_label(&format!("Open PNG #{target}"));
    window.wait(UNAVAILABLE);
    assert!(window.textures.is_empty());
    window.click_label("Back to saved PNGs");
    window.wait(&format!("Open PNG #{target}"));
}

fn large_fixture() -> Vec<u8> {
    let mut output = Vec::new();
    let mut writer = png::Encoder::new(&mut output, 1600, 800);
    writer.set_color(png::ColorType::Rgba);
    let mut writer = writer.write_header().unwrap();
    let colors = [
        [204, 92, 48, 255],
        [214, 188, 59, 255],
        [32, 104, 160, 255],
        [26, 86, 66, 255],
    ];
    let mut pixels = Vec::new();
    for y in 0..800 {
        for x in 0..1600 {
            pixels.extend_from_slice(&colors[usize::from(y >= 400) * 2 + usize::from(x >= 800)]);
        }
    }
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    output
}

fn put_large(store: &mut Store, chat: u64, fixture: &[u8]) -> (i64, String) {
    let reference = store.stage_image(fixture, MAX_ATTACHMENT_BYTES).unwrap();
    let message = store
        .enqueue_image(wasabi_backend::image_message::SendImage {
            conversation: chat as i64,
            request_key: "large-verified-fixture",
            caption: "Synthetic image for expanded preview",
            reply_to: None,
            now_ms: 20,
            image: reference.id,
        })
        .unwrap();
    (message, reference.id.to_string())
}

const OPEN_EXPANDED: &str = "Open expanded preview";

fn choose_expansion_without_polling_result(window: &mut Window) {
    window.wait(OPEN_EXPANDED);
    window.frame(
        vec![Event::Key {
            key: Key::Enter,
            physical_key: Some(Key::Enter),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
        vec![],
    );
}

fn paint_bounds(window: &mut Window, size: [usize; 2]) -> Rect {
    let output = window.frame(vec![], vec![]);
    let id = window
        .image_sizes
        .iter()
        .find_map(|(id, dims)| (*dims == size).then_some(*id))
        .unwrap();
    window
        .ctx
        .tessellate(output.shapes, output.pixels_per_point)
        .into_iter()
        .filter_map(|item| {
            let egui::epaint::Primitive::Mesh(mesh) = item.primitive else {
                return None;
            };
            (mesh.texture_id == id).then(|| {
                mesh.vertices
                    .iter()
                    .fold(Rect::NOTHING, |mut rect, vertex| {
                        rect.extend_with(vertex.pos);
                        rect
                    })
            })
        })
        .reduce(|a, b| a.union(b))
        .unwrap()
}

#[test]
fn explicit_expanded_png_uses_real_pixels_and_fits_all_desktop_sizes_and_themes() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = large_fixture();
    for (size, dark) in [
        ([1280., 800.], false),
        ([1280., 800.], true),
        ([1440., 900.], false),
        ([1440., 900.], true),
        ([1920., 1080.], false),
        ([1920., 1080.], true),
    ] {
        eprintln!(
            "Testing expanded viewer at {}×{}, dark={dark}",
            size[0], size[1]
        );
        let profile = dir.path().join(format!("expanded-{}-{dark}", size[0]));
        let (chat, other, mut db) = gallery_fixture(&profile);
        let (message, _) = put_large(&mut db, chat, &fixture);
        drop(db);
        let mut window = Window::new(&profile, size, dark);

        assert!(!window.has(OPEN_EXPANDED));
        gallery_menu(&mut window);
        window.wait(&format!("Open PNG #{message}"));
        assert_eq!(window.expanded_uploads, 0);
        assert!(window.image_sizes.is_empty(), "gallery reads only metadata");
        // The gallery focuses its first stable row. Use the real focused
        // action, independent of transient first-pass modal positioning.
        window.key(Key::Enter, Modifiers::NONE);
        window.wait(OPEN_EXPANDED);
        assert_eq!(window.expanded_uploads, 0);
        assert!(window.image_sizes.values().any(|size| *size == [320, 160]));
        let small_focus = window.ctx.memory(|memory| memory.focused()).unwrap();
        window.key(Key::Enter, Modifiers::NONE);
        window.wait("1280 × 640 px");
        assert_eq!(window.expanded_uploads, 1);
        // Epaint adds a half-point anti-alias fringe at the edges.
        let drawn = paint_bounds(&mut window, [1280, 640]).shrink(0.5);
        assert!(drawn.left() >= 0. && drawn.top() >= 0.);
        assert!(drawn.right() <= size[0] && drawn.bottom() <= size[1]);
        assert!(
            (drawn.width() / drawn.height() - 2.).abs() < 0.001,
            "{drawn:?}"
        );
        assert!(drawn.width() > 320. && drawn.width() <= 1280.);
        assert!(drawn.height() <= 640.);
        window.key(Key::Tab, Modifiers::CTRL);
        assert_eq!(window.app.model.active, chat);
        window.key(Key::Escape, Modifiers::NONE);
        window.wait(OPEN_EXPANDED);
        assert_eq!(
            window.ctx.memory(|memory| memory.focused()),
            Some(small_focus)
        );
        assert!(!window.image_sizes.values().any(|size| *size == [1280, 640]));
        window.key(Key::Escape, Modifiers::NONE);
        window.wait(&format!("Open PNG #{message}"));
        assert!(
            window.image_sizes.is_empty(),
            "returning to a list releases preview pixels"
        );
        drop(window);
        let db = Store::open(&profile).unwrap();
        assert_eq!(db.page(chat as i64, None, 32).unwrap().len(), 1);
        assert!(db.page(other as i64, None, 32).unwrap().is_empty());
    }
}

#[test]
fn canceled_and_superseded_expanded_reads_never_upload_or_show_a_late_raster() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("cancel-expansion");
    let (chat, other, mut db) = gallery_fixture(&profile);
    put_large(&mut db, chat, &large_fixture());
    drop(db);
    let mut window = Window::new(&profile, [1440., 900.], true);

    window.click_label("View PNG preview");
    choose_expansion_without_polling_result(&mut window);
    window.key(Key::Escape, Modifiers::NONE);
    window.wait(OPEN_EXPANDED);
    assert_eq!(window.expanded_uploads, 0);
    assert!(!window.has("Expanded PNG preview"));
    window.click_label("Close");
    drop(window);

    let mut window = Window::new(&profile, [1440., 900.], true);
    window.click_label("View PNG preview");
    choose_expansion_without_polling_result(&mut window);
    window.app.model.select(other);
    for _ in 0..8 {
        window.frame(vec![], vec![]);
        thread::sleep(Duration::from_millis(8));
    }
    assert_eq!(window.app.model.active, other);
    assert_eq!(window.expanded_uploads, 0);
    assert!(!window.has("Expanded PNG preview"));
    assert!(!window.has(OPEN_EXPANDED));
    assert!(window.image_sizes.is_empty());
}

#[test]
fn expanded_failure_keeps_the_verified_thumbnail_and_reports_what_happened() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("corrupt-expansion");
    let (chat, _, mut db) = gallery_fixture(&profile);
    let fixture = large_fixture();
    let (_, digest) = put_large(&mut db, chat, &fixture);
    drop(db);
    let mut window = Window::new(&profile, [1280., 800.], false);
    window.click_label("View PNG preview");
    window.wait(OPEN_EXPANDED);
    let thumbnail = window
        .image_sizes
        .iter()
        .find_map(|(id, size)| (*size == [320, 160]).then_some(*id))
        .unwrap();
    let object = profile.join(CACHE).join(digest);
    let mut tampered = fixture;
    tampered[43] ^= 1;
    fs::set_permissions(&object, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&object, tampered).unwrap();
    fs::set_permissions(&object, fs::Permissions::from_mode(0o400)).unwrap();

    window.click_label(OPEN_EXPANDED);
    window.wait("Showing the previously verified preview.");
    assert_eq!(window.image_sizes.get(&thumbnail), Some(&[320, 160]));
    assert_eq!(window.expanded_uploads, 0);
    assert!(!window.has("Expanded PNG preview"));
    assert!(window.has(OPEN_EXPANDED));
}
