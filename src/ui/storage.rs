//! The storage manager: what each chat's downloads take, the largest files,
//! and removing some of them. Messages always stay.
use std::borrow::Cow;
use std::collections::BTreeSet;

use super::options::size_label;
use super::prefs::{Load, two_lines};
use super::rt::{list_row, loading, pill_button};
use super::sidebar::NAME;
use super::updates::heading;
use super::*;
use crate::store::{ChatUsage, StoredFile};
use crate::wa::account::Request;

/// Files listed at once, the largest.
const MOST: usize = 1000;
const ROW: f32 = 64.;

/// Which files a list has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Of {
    Everything,
    /// One chat's: its jid and name.
    Chat(String, String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sort {
    #[default]
    All,
    Photos,
    Videos,
    Audio,
    Documents,
}

impl Sort {
    const EACH: [(Sort, &'static str); 5] = [
        (Sort::All, "All"),
        (Sort::Photos, "Photos"),
        (Sort::Videos, "Videos"),
        (Sort::Audio, "Audio"),
        (Sort::Documents, "Documents"),
    ];

    fn has(self, kind: Kind) -> bool {
        match self {
            Sort::All => true,
            Sort::Photos => matches!(kind, Kind::Image | Kind::Sticker),
            Sort::Videos => kind == Kind::Video,
            Sort::Audio => matches!(kind, Kind::Audio | Kind::Voice),
            Sort::Documents => kind == Kind::Document,
        }
    }
}

#[derive(Default)]
pub(super) struct Manager {
    chats: Load<Vec<ChatUsage>>,
    open: Option<Files>,
}

/// A list of files, and which of them are picked.
struct Files {
    of: Of,
    sort: Sort,
    all: Vec<StoredFile>,
    /// Those of the chosen sort, as places in `all`.
    shown: Vec<usize>,
    picked: BTreeSet<i64>,
    loaded: bool,
    /// Asked whether to remove the picked ones.
    sure: bool,
    removing: bool,
    failed: Option<String>,
}

impl Files {
    fn new(of: Of) -> Self {
        Self {
            of,
            sort: Sort::All,
            all: Vec::new(),
            shown: Vec::new(),
            picked: BTreeSet::new(),
            loaded: false,
            sure: false,
            removing: false,
            failed: None,
        }
    }

    fn set(&mut self, files: Vec<StoredFile>) {
        // What is gone can't stay picked.
        self.picked = files
            .iter()
            .map(|f| f.row)
            .filter(|row| self.picked.contains(row))
            .collect();
        self.all = files;
        self.loaded = true;
        self.sort_by(self.sort);
    }

    fn sort_by(&mut self, sort: Sort) {
        self.sort = sort;
        self.shown = (0..self.all.len())
            .filter(|&i| sort.has(self.all[i].kind))
            .collect();
        // Nothing out of sight may be removed.
        self.picked = self
            .shown
            .iter()
            .map(|&i| self.all[i].row)
            .filter(|row| self.picked.contains(row))
            .collect();
        self.sure = false;
    }

    fn at(&self, i: usize) -> Option<&StoredFile> {
        self.all.get(*self.shown.get(i)?)
    }

    fn toggle(&mut self, row: i64) {
        if !self.picked.remove(&row) {
            self.picked.insert(row);
        }
        self.sure = false;
    }

    fn all_picked(&self) -> bool {
        !self.shown.is_empty() && self.picked.len() == self.shown.len()
    }

    fn toggle_all(&mut self) {
        self.picked = if self.all_picked() {
            BTreeSet::new()
        } else {
            self.shown.iter().map(|&i| self.all[i].row).collect()
        };
        self.sure = false;
    }

    fn picked_bytes(&self) -> u64 {
        self.all
            .iter()
            .filter(|f| self.picked.contains(&f.row))
            .map(|f| f.bytes)
            .sum()
    }
}

fn files_label(count: u64) -> String {
    match count {
        1 => "1 file".into(),
        n => format!("{n} files"),
    }
}

/// How a chat is called here; Status posts have no name of their own.
fn chat_label<'a>(jid: &str, name: &'a str) -> &'a str {
    if jid == "status@broadcast" {
        "Status updates"
    } else {
        name
    }
}

impl Wasabi {
    /// The files open in the storage manager: the page's title.
    pub(super) fn files_title(&self) -> Option<String> {
        Some(match &self.manager.open.as_ref()?.of {
            Of::Everything => "Largest files".into(),
            Of::Chat(jid, name) => chat_label(jid, name).to_owned(),
        })
    }

    /// Back to the list of chats. False when it is what shows.
    pub(super) fn close_files(&mut self) -> bool {
        self.manager.open.take().is_some()
    }

    pub(super) fn load_usage(&mut self) {
        if !matches!(self.manager.chats, Load::Ready(_)) {
            self.manager.chats = Load::Loading;
        }
        let paths = self.paths.clone();
        self.work(
            move || read_aside(&paths, |s| s.usage_by_chat()).map_err(|e| e.to_string()),
            |this, chats, _tx| {
                this.manager.chats = match chats {
                    Ok(chats) => Load::Ready(chats),
                    Err(e) => Load::Failed(e),
                };
            },
        )
        .detach();
    }

    fn open_files(&mut self, of: Of, tx: &mut Tx) {
        self.manager.open = Some(Files::new(of));
        self.load_files();
        tx.blur();
    }

    fn load_files(&self) {
        let Some(files) = &self.manager.open else {
            return;
        };
        let of = files.of.clone();
        let paths = self.paths.clone();
        let chat = match &of {
            Of::Everything => None,
            Of::Chat(jid, _) => Some(jid.clone()),
        };
        self.work(
            move || read_aside(&paths, |s| s.largest_files(chat.as_deref(), MOST)),
            move |this, read, _tx| {
                let Some(files) = this.manager.open.as_mut().filter(|f| f.of == of) else {
                    return;
                };
                match read {
                    Ok(read) => files.set(read),
                    Err(e) => {
                        files.loaded = true;
                        files.failed = Some(format!("Couldn't load. {e}"));
                    }
                }
            },
        )
        .detach();
    }

    fn remove_picked(&mut self) {
        let Some(files) = self.manager.open.as_mut().filter(|f| !f.removing) else {
            return;
        };
        files.sure = false;
        files.removing = true;
        files.failed = None;
        let of = files.of.clone();
        let rows = files.picked.iter().copied().collect();
        self.ask_account(
            move |reply| Request::DropFiles(rows, reply),
            move |this, answer, _tx| {
                if let Some(files) = this.manager.open.as_mut().filter(|f| f.of == of) {
                    files.removing = false;
                    files.failed = answer.err();
                }
                this.load_files();
                this.load_storage();
            },
        );
    }

    /// Under the total on the Storage page.
    pub(super) fn largest_link(&self) -> Option<El> {
        self.manager.chat(0)?;
        Some(
            col().px(10.).child(
                list_row()
                    .key("largest-files")
                    .py(12.)
                    .label("Largest files")
                    .hover_fill(color(theme::raised()))
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| s.open_files(Of::Everything, tx))
                    .child(two_lines(
                        "Largest files",
                        "Find and remove what takes most",
                    ))
                    .child(icon(Icon::ChevronRight, 20.)),
            ),
        )
    }

    /// What each chat takes, at the end of the page as it can be long.
    pub(super) fn usage_list(&self) -> El {
        let chats = match &self.manager.chats {
            Load::Ready(chats) if chats.is_empty() => return col(),
            Load::Ready(chats) => chats,
            Load::Failed(_) => return col(),
            _ => return loading(),
        };
        col().child(heading("By chat")).child(
            col()
                .px(10.)
                .key("usage-rows")
                .growth(GrowthSpec::default())
                .virtual_rows(
                    chats.len(),
                    ROW,
                    |s: &Wasabi, i| match s.manager.chat(i) {
                        Some(chat) => Cow::Owned(format!("usage-{}", chat.jid)),
                        None => Cow::Owned(format!("gone-{i}")),
                    },
                    |s: &Wasabi, i| match s.manager.chat(i) {
                        Some(chat) => s.usage_row(chat),
                        None => el().h(ROW),
                    },
                ),
        )
    }

    fn usage_row(&self, chat: &ChatUsage) -> El {
        let name = chat_label(&chat.jid, &chat.name).to_owned();
        let of = Of::Chat(chat.jid.clone(), chat.name.clone());
        let size = size_label(chat.bytes);
        let files = files_label(chat.files);
        list_row()
            .key(format!("usage-{}", chat.jid))
            .h(ROW)
            .label(format!("{name}, {size}, {files}"))
            .hover_fill(color(theme::raised()))
            .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.open_files(of.clone(), tx))
            .child(self.portrait(&chat.jid, &name, 40.))
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .child(text(name).font(NAME).color(color(theme::text())).truncate())
                    .child(text(files).font(SMALL).color(color(theme::muted()))),
            )
            .child(text(size).font(BODY).color(color(theme::muted())))
    }

    /// The files of one chat, or the largest of all, to pick from.
    pub(super) fn files_page(&self) -> El {
        let Some(files) = &self.manager.open else {
            return col();
        };
        if !files.loaded {
            return loading();
        }
        if files.all.is_empty() {
            let why = files.failed.clone();
            return col()
                .px(20.)
                .py(24.)
                .child(muted(why.unwrap_or_else(|| "No downloaded files".into())).wrap());
        }
        let chips = Sort::EACH
            .into_iter()
            .filter(|(sort, _)| files.all.iter().any(|f| sort.has(f.kind)))
            .map(|(sort, label)| chip(label, sort, files.sort == sort));
        let all = files.all_picked();
        col()
            .grow(1.)
            .min_h(0.)
            .child(
                row()
                    .key("file-sorts")
                    .px(20.)
                    .pb(8.)
                    .gap(8.)
                    .scroll_x()
                    .children(chips),
            )
            .child(
                col().px(10.).child(
                    list_row()
                        .key("pick-all")
                        .h(48.)
                        .role("checkbox")
                        .checked(all)
                        .label("Select all")
                        .hover_fill(color(theme::raised()))
                        .on_press(|s: &mut Wasabi| {
                            if let Some(files) = &mut s.manager.open {
                                files.toggle_all();
                            }
                        })
                        .child(tick_box(all))
                        .child(text("Select all").font(NAME).color(color(theme::text()))),
                ),
            )
            .child(
                col()
                    .key(format!("files-{:?}", files.sort))
                    .grow(1.)
                    .min_h(0.)
                    .scroll(ScrollSpec::default())
                    .child(
                        col()
                            .px(10.)
                            .key("file-rows")
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                files.shown.len(),
                                ROW,
                                |s: &Wasabi, i| match s.manager.file(i) {
                                    Some(file) => Cow::Owned(format!("file-{}", file.row)),
                                    None => Cow::Owned(format!("gone-{i}")),
                                },
                                |s: &Wasabi, i| match s.manager.file(i) {
                                    Some(file) => s.file_row(file),
                                    None => el().h(ROW),
                                },
                            ),
                    )
                    .when(files.all.len() == MOST, |d| {
                        d.child(
                            col()
                                .px(20.)
                                .py(12.)
                                .child(muted(format!("The {MOST} largest are shown.")).wrap()),
                        )
                    }),
            )
            .children(remove_bar(files))
    }

    fn file_row(&self, file: &StoredFile) -> El {
        let files = self.manager.open.as_ref();
        let picked = files.is_some_and(|f| f.picked.contains(&file.row));
        let everything = files.is_some_and(|f| f.of == Of::Everything);
        let row_id = file.row;
        let size = size_label(file.bytes);
        let about = if everything {
            let chat = chat_label(&file.chat_jid, &file.chat_name);
            format!("{chat} · {}", short_time(file.ts))
        } else {
            short_time(file.ts)
        };
        list_row()
            .key(format!("file-{row_id}"))
            .h(ROW)
            .role("checkbox")
            .checked(picked)
            .label(format!("{}, {size}, {about}", file.title))
            .hover_fill(color(theme::raised()))
            .on_press(move |s: &mut Wasabi| {
                if let Some(files) = &mut s.manager.open {
                    files.toggle(row_id);
                }
            })
            .child(tick_box(picked))
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .child(
                        text(file.title.clone())
                            .font(NAME)
                            .color(color(theme::text()))
                            .truncate(),
                    )
                    .child(
                        text(about)
                            .font(SMALL)
                            .color(color(theme::muted()))
                            .truncate(),
                    ),
            )
            .child(text(size).font(BODY).color(color(theme::muted())))
    }
}

impl Manager {
    fn chat(&self, i: usize) -> Option<&ChatUsage> {
        match &self.chats {
            Load::Ready(chats) => chats.get(i),
            _ => None,
        }
    }

    fn file(&self, i: usize) -> Option<&StoredFile> {
        self.open.as_ref()?.at(i)
    }
}

fn chip(label: &'static str, sort: Sort, on: bool) -> El {
    el().key(label)
        .h(32.)
        .px(12.)
        .center()
        .radius(999.)
        .border(1., color(theme::border()))
        .when(on, |d| d.fill(color(theme::chosen())))
        .when(!on, |d| d.hover_fill(color(theme::raised())))
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut Wasabi| {
            if let Some(files) = &mut s.manager.open {
                files.sort_by(sort);
            }
        })
        .child(text(label).font(style(14., 600.)).color(color(if on {
            theme::on_chosen()
        } else {
            theme::muted()
        })))
}

fn tick_box(on: bool) -> El {
    el().size(20., 20.)
        .radius(6.)
        .center()
        .border(2., color(if on { theme::accent() } else { theme::muted() }))
        .when(on, |d| {
            d.fill(color(theme::accent()))
                .child(icon(Icon::Check, 14.).color(color(theme::panel())))
        })
}

/// Under the list, once something is picked.
fn remove_bar(files: &Files) -> Option<El> {
    let bar = || {
        col()
            .key("remove-bar")
            .px(20.)
            .py(12.)
            .gap(8.)
            .border_sides([1., 0., 0., 0.], color(theme::border()))
    };
    if files.removing {
        return Some(bar().child(loading()));
    }
    if let Some(why) = &files.failed {
        return Some(
            bar().child(
                text(why.clone())
                    .font(BODY)
                    .color(color(theme::danger()))
                    .wrap(),
            ),
        );
    }
    if files.picked.is_empty() {
        return None;
    }
    let what = format!(
        "{} · {}",
        files_label(files.picked.len() as u64),
        size_label(files.picked_bytes())
    );
    if !files.sure {
        return Some(
            bar().child(
                row()
                    .center_y()
                    .justify_between()
                    .gap(8.)
                    .child(text(what).font(BODY).color(color(theme::text())))
                    .child(pill_button("remove-files", "Remove", None).on_press(
                        |s: &mut Wasabi| {
                            if let Some(files) = &mut s.manager.open {
                                files.sure = true;
                            }
                        },
                    )),
            ),
        );
    }
    Some(
        bar()
            .child(
                muted(format!(
                    "Remove {what} from this computer? Your messages stay, but older files \
                     may no longer be there to download again."
                ))
                .wrap(),
            )
            .child(
                row()
                    .justify_end()
                    .gap(8.)
                    .child(pill_button("remove-cancel", "Cancel", None).on_press(
                        |s: &mut Wasabi| {
                            if let Some(files) = &mut s.manager.open {
                                files.sure = false;
                            }
                        },
                    ))
                    .child(
                        pill_button("remove-ok", "Remove", Some(theme::danger()))
                            .on_press(|s: &mut Wasabi| s.remove_picked()),
                    ),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(row: i64, kind: Kind, bytes: u64) -> StoredFile {
        StoredFile {
            row,
            ts: 0,
            chat_jid: String::new(),
            chat_name: String::new(),
            kind,
            title: String::new(),
            bytes,
        }
    }

    #[test]
    fn only_files_in_sight_can_be_picked() {
        let mut f = Files::new(Of::Everything);
        f.set(vec![
            file(1, Kind::Video, 50),
            file(2, Kind::Image, 20),
            file(3, Kind::Sticker, 5),
        ]);
        f.toggle_all();
        assert_eq!((f.picked.len(), f.picked_bytes()), (3, 75));
        f.sure = true;
        f.sort_by(Sort::Photos);
        assert_eq!((f.picked.len(), f.picked_bytes()), (2, 25));
        assert!(!f.sure, "what was agreed to has changed");
        assert!(f.all_picked());
        f.toggle(2);
        assert!(!f.all_picked());
        // Removed: what's left stays picked, what's gone doesn't.
        f.set(vec![file(1, Kind::Video, 50), file(3, Kind::Sticker, 5)]);
        assert_eq!(f.picked, BTreeSet::from([3]));
        f.toggle_all();
        assert!(f.picked.is_empty());
    }
}
