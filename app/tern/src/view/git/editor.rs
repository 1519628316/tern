//! A git block's whole file: the diff surface's File mode on
//! `stencil-editor`.
//!
//! File mode shows the revision's text in one read-only [`FileView`] (its
//! block id is the git block's, its toolbar hidden: the surface's header is
//! its chrome), a painted code view over a rope the worker decoded from the
//! blob. Its changes show against the scope's old side through the code
//! view's own git machinery ([`FileBases`] as `code::git::Bases`): tinted
//! lines, word marks, the deleted lines inline, the gutter lane and the
//! hover bar (Stage on worktree files), and its rail in place of the
//! surface's minimap. Find is the code view's (⌘F); the header's change
//! navigation and ⌥↑ / ⌥↓ step through its hunks, rolling into the adjacent
//! file at either end.
//!
//! Editing is Tern's: Edit (the header's button, `E`, the file menu, the
//! palette; [`start`]) opens the worktree file in a file block, beside the
//! git block, at the line the whole file shows.
//!
//! Policies ([`EditorPolicy`], [`CodePolicy`](stencil_code::CodePolicy)) and
//! actions ([`EditorAction`], [`CodeAction`]) are wired directly onto the
//! mounted [`FileHandle`] root.

use std::{
	cell::RefCell,
	path::{Path, PathBuf},
	rc::Rc,
	sync::Arc,
	time::SystemTime,
};

use serde_json::{Value, json};
use stencil_code::{
	CodeAction, Document, FileMeta, Kind, MenuContext, Mode,
	git::{self as code_git, Bases},
};
use stencil_editor::{
	ContextCommand, EditorAction, EditorPolicy, EditorSource, FileAction, FileHandle, FileView,
	Position, Prefs, Status, context_command,
};
use stencil_git::{
	blame::BlameFile,
	model::{Change, FileBases, FileDoc, Rev, Scope, is_outside_sparse_cone, short},
	notes::Level,
	ops::Op,
	repo::OpenMode,
};
use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_textbuf::encoding;
use stencil_ui::{Document as UiDocument, Key, KeyPress};
use tern_icons::Icon;

use super::{Origin, dialog, diff};
use crate::view::{
	Tern,
	file::{FileRef, Open, Where},
};

/// Row height per px of font: the diff rows' (`body.rs`: `font * 5 / 3`).
const LINE_HEIGHT: f32 = 5.0 / 3.0;
/// Maximum file size (bytes) read and hashed synchronously on the UI thread
/// when checking for external on-disk modifications; larger files rely on
/// `(mtime, len)` metadata instead so the UI thread never hitches.
const MAX_UI_HASH_BYTES: u64 = 2 * 1024 * 1024;

/// On-disk fingerprint of a local worktree file being edited inline, used to
/// detect external modifications or deletion on save or focus.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DiskStamp {
	mtime:   Option<SystemTime>,
	len:     u64,
	hash:    Option<u64>,
	deleted: bool,
}

/// A git block's file view and the document it shows (read-only by default,
/// writable while inline editing is active).
#[derive(Default)]
pub struct Editors {
	/// The view, mounted into the diff surface on first use.
	view:           Option<FileHandle>,
	/// It shows the whole file (File mode, text content).
	shows:          bool,
	/// The document shared with [`FileHandle`].
	source:         Rc<RefCell<Option<Document>>>,
	/// The [`FileDoc`] the shown document was made from.
	file:           Option<Rc<FileDoc>>,
	/// The [`BlameFile`] currently pushed into `view` (while blame is on).
	blame:          Option<Arc<BlameFile>>,
	/// The read-only hint was shown for this file.
	told:           Option<String>,
	/// What the minimap and the column header last showed.
	marks:          Option<Marks>,
	/// Inline editing is active on the shown local worktree file.
	editing:        bool,
	/// Repo-relative path queued to enter inline edit mode once its `FileDoc`
	/// finishes loading.
	want_edit:      Option<String>,
	/// `Document::version` at the last load or save.
	saved_version:  u64,
	/// On-disk fingerprint captured when inline editing started or saved.
	disk_stamp:     Option<DiskStamp>,
	/// External-change fingerprint already prompted about.
	prompted_disk:  Option<DiskStamp>,
	/// Last observed dirty flag, so the header updates immediately on edit.
	was_dirty:      bool,
	/// Last observed window focus state, for external-modification checks.
	window_focused: bool,
}

impl Editors {
	/// The shown document.
	fn doc(&self) -> Option<std::cell::Ref<'_, Document>> {
		if !self.shows {
			return None;
		}
		std::cell::Ref::filter_map(self.source.borrow(), Option::as_ref).ok()
	}

	/// Fits the shown file view to the frame's layout ([`FileView::fit`]):
	/// its toolbar gives way to the room the frame leaves it. The stage's
	/// post-layout pass calls it for every git block.
	pub fn fit(&mut self, ui: &mut UiDocument) {
		if !self.shows {
			return;
		}
		if let Some(view) = self.view {
			view.with(ui, |ui, v, doc| v.fit(ui, doc.as_deref()));
		}
	}
}

/// What the column header and the change position last showed.
#[derive(Clone, Debug, PartialEq)]
struct Marks {
	/// Lines.
	lines:   usize,
	/// Lines as people count them (a final line break ends the last line).
	label:   usize,
	/// Changes (hunks).
	changes: usize,
	/// Changes at or above the caret (the header's `3` of `3/7`).
	at:      usize,
	/// The caret's line (Edit opens the file there).
	line:    usize,
}

/// Git block `id`'s file views.
fn editors(app: &Tern, id: u64) -> Option<&Editors> {
	super::view(app, id).map(|v| &v.editor)
}

/// The document and git block `id`'s file views, borrowed at once.
fn split(app: &mut Tern, id: u64) -> Option<(&mut UiDocument, &mut Editors)> {
	let Tern { ui, stage, .. } = app;
	Some((
		ui,
		&mut stage
			.registered_mut::<crate::view::git::GitView>(id)?
			.editor,
	))
}

// ----------------------------------------------------------------- showing

/// Shows `file` (File mode) in block `id`, mounting the view on first use.
pub fn show_file(app: &mut Tern, id: u64, file: &Rc<FileDoc>) {
	let _span = tracing::trace_span!("git_file_show", id, bytes = file.size).entered();
	let Some(parent) = diff::view_node(app, id) else {
		return;
	};
	let waker = waker(app);
	let prefs = prefs(app);
	{
		let Some((ui, editor)) = split(app, id) else {
			return;
		};
		let source = Rc::clone(&editor.source) as EditorSource;
		let view = *editor.view.get_or_insert_with(|| {
			let handle = FileHandle::mount(ui, parent, Kind::Code, Mode::Text, false, source);
			let root = handle.root();
			let policy_waker = waker.clone();
			ui.provide(root, EditorPolicy {
				waker: Some(Rc::new(move |_, _| policy_waker.clone())),
				..Default::default()
			});
			// Tern's actions, sequences and rebound chords, plus ⌥↑ / ⌥↓, which
			// step the whole file through its changes.
			let mut policy = crate::view::keys::code_policy();
			let base = policy.keeps.take();
			policy.keeps = Some(Rc::new(move |doc, node, press| {
				let KeyPress { key, mods, .. } = press;
				(mods.alt && !mods.primary && !mods.secondary && matches!(key, Key::Up | Key::Down))
					|| base.as_ref().is_some_and(|f| f(doc, node, press))
			}));
			ui.provide(root, policy);
			ui.on_action::<EditorAction>(root, move |doc, action| match action {
				EditorAction::File(FileAction::ToggleWrap) => {
					crate::view::defer(doc, move |app| crate::view::diff::toggle_wrap(app));
					true
				},
				EditorAction::Menu { x, y, at } => {
					let (x, y, at) = (*x, *y, at.clone());
					crate::view::defer(doc, move |app| menu(app, id, x, y, at));
					true
				},
				EditorAction::SelectionChanged | EditorAction::SelectionSynced => {
					crate::view::defer(doc, move |app| marks(app, id));
					true
				},
				EditorAction::RequestPaste => {
					crate::view::defer(doc, move |app| {
						if is_editing(app, id) {
							focus(app, id);
							app.input.paste = Some(crate::view::Paste::Text);
						}
					});
					true
				},
				_ => false,
			});
			ui.on_action::<CodeAction>(root, move |doc, action| match action {
				CodeAction::FontSize(px) => {
					let px = *px;
					crate::view::defer(doc, move |app| diff::set_font_size(app, id, px));
					true
				},
				CodeAction::ToggleWrap => {
					crate::view::defer(doc, move |app| crate::view::diff::toggle_wrap(app));
					true
				},
				CodeAction::Menu { x, y, at } => {
					let (x, y, at) = (*x, *y, at.clone());
					crate::view::defer(doc, move |app| menu(app, id, x, y, at));
					true
				},
				CodeAction::SelectionChanged | CodeAction::SelectionSynced => {
					crate::view::defer(doc, move |app| marks(app, id));
					true
				},
				CodeAction::Stage(hunk) => {
					let hunk = hunk.clone();
					crate::view::defer(doc, move |app| stage(app, id, hunk));
					true
				},
				CodeAction::Refused => {
					crate::view::defer(doc, move |app| refused(app, id));
					true
				},
				CodeAction::OpenCommit(sha) => {
					let sha = sha.clone();
					crate::view::defer(doc, move |app| open_commit(app, id, &sha));
					true
				},
				_ => false,
			});
			handle
		});
		ui.remove_class(view.root(), "kd-off");
	}
	let Some(editor) = editors(app, id) else {
		return;
	};
	let fresh = editor.file.as_ref().is_none_or(|f| !Rc::ptr_eq(f, file));
	let same_path = editor.file.as_ref().is_some_and(|f| f.path == file.path);
	let dirty_same = editor.shows && editor.editing && same_path && is_dirty(app, id);
	if fresh && dirty_same {
		// Never clobber an unsaved inline buffer on a background git reload.
		check_external_change(app, id, false);
		status(app, id);
		marks(app, id);
		return;
	}
	let want_edit_now =
		editor.want_edit.as_deref() == Some(file.path.as_str()) && file.rev == Rev::Worktree;
	let mut rebase = false;
	if fresh {
		let editing = (want_edit_now || (editor.editing && same_path)) && file.rev == Rev::Worktree;
		let mut meta =
			FileMeta::new(file.path.clone(), Kind::Code, file.size, file.stored, file.lossy);
		meta.read_only = (!editing).then(|| read_only_reason(&file.rev));
		if let Some(indent) = encoding::Indent::detect(&file.text) {
			meta.indent = indent;
		}
		// A reload of the same file keeps its place.
		let keep = if same_path && editor.shows {
			position(app, id)
		} else {
			None
		};
		let stamp = editing
			.then(|| {
				local_path(app, id, &file.path)
					.and_then(|p| disk_stamp_seeded(&p, &file.text, &file.stored, file.lossy))
			})
			.flatten();
		let doc = Document::new(file.text.clone(), meta, &waker);
		let version = doc.version;
		if let Some((_, editor)) = split(app, id) {
			*editor.source.borrow_mut() = Some(doc);
			editor.file = Some(Rc::clone(file));
			editor.editing = editing;
			if want_edit_now {
				editor.want_edit = None;
			}
			editor.saved_version = version;
			editor.disk_stamp = stamp;
			editor.prompted_disk = None;
			editor.was_dirty = false;
		}
		switch(app, id, keep);
		if want_edit_now {
			diff::sync_head(app, id);
			focus(app, id);
		}
		rebase = true;
	} else if !editor.shows {
		let keep = position(app, id);
		switch(app, id, keep);
		if want_edit_now {
			enable_editing_now(app, id, &file.path);
		}
		rebase = true;
	} else if want_edit_now {
		enable_editing_now(app, id, &file.path);
	}
	if rebase {
		let stage = file.rev == Rev::Worktree && tracked(app, id, &file.path);
		let Some((ui, editor)) = split(app, id) else {
			return;
		};
		if let Some(view) = editor.view {
			view.with(ui, |ui, v, doc| {
				v.set_git_bases(ui, doc.as_deref(), Some(bases_of(&file.bases, stage)))
			});
		}
	}
	{
		let Some((ui, editor)) = split(app, id) else {
			return;
		};
		let editing = editor.editing;
		if let Some(view) = editor.view {
			let file_path = file.path.clone();
			view.with(ui, |ui, v, doc| {
				v.set_prefs(ui, doc.as_deref(), prefs);
				v.show(ui, doc.as_deref());
				// The diff rows' rhythm, so Diff ⇄ File keeps its lines.
				if let Some(code) = v.code() {
					let code_root = code.root();
					code.with_view(ui, |ui, code| code.set_line_height(ui, LINE_HEIGHT));
					let name = if editing {
						file_path.clone()
					} else {
						tr!("git.editor.value_read_only", value = stencil_i18n::Arg::display(&file_path))
					};
					if ui
						.attr(code_root, "aria-label")
						.and_then(|v| v.text())
						.as_deref()
						!= Some(name.as_str())
					{
						ui.set_attr(code_root, "aria-label", name);
					}
				}
			});
		}
	}
	status(app, id);
	sync_blame(app, id, file);
	marks(app, id);
}

/// Pushes or clears per-line git blame on block `id`'s shown file view.
fn sync_blame(app: &mut Tern, id: u64, file: &Rc<FileDoc>) {
	let want_blame = !crate::view::phone::on(app) && app.session.settings.git.diff_blame;
	let loaded = want_blame
		.then(|| {
			super::repo(app, id)
				.and_then(|r| r.open.as_ref())
				.filter(|o| o.request.path == file.path)
				.and_then(|o| o.blame.as_ref())
				.filter(|(rev, _)| *rev == file.rev)
				.map(|(_, blame)| Arc::clone(blame))
		})
		.flatten();
	let Some((ui, editor)) = split(app, id) else {
		return;
	};
	let Some(view) = editor.view.filter(|_| editor.shows) else {
		return;
	};
	match loaded {
		Some(blame) => {
			if editor
				.blame
				.as_ref()
				.is_some_and(|cur| Arc::ptr_eq(cur, &blame))
			{
				return;
			}
			let entries = crate::view::file::blame::to_code_entries(&blame);
			editor.blame = Some(blame);
			view.with_view(ui, |ui, v| v.set_blame(ui, entries));
		},
		None => {
			if editor.blame.take().is_some() {
				view.with_view(ui, |ui, v| v.set_blame(ui, Vec::new()));
			}
		},
	}
}

/// Jumps from a blame entry in block `id`'s file view to `sha` in the graph.
fn open_commit(app: &mut Tern, id: u64, sha: &str) {
	diff::jump_to_commit(app, id, sha);
}

/// Forgets what block `id`'s column header and minimap show (they were
/// rebuilt).
pub fn remark(app: &mut Tern, id: u64) {
	if let Some((_, editor)) = split(app, id) {
		editor.marks = None;
	}
}

/// Hides block `id`'s view (the surface shows no whole file) and drops the
/// read-only document.
pub fn hide(app: &mut Tern, id: u64) {
	let waiting_for_file = super::repo(app, id)
		.and_then(|r| r.open.as_ref())
		.is_some_and(|o| {
			o.mode == OpenMode::File
				&& o.file.is_none()
				&& o.error.is_none()
				&& editors(app, id)
					.is_some_and(|e| e.want_edit.as_deref() == Some(o.request.path.as_str()))
		});
	let Some((ui, editor)) = split(app, id) else {
		return;
	};
	if let Some(view) = editor.view {
		if editor.shows {
			view.with_view(ui, |ui, v| v.reset(ui));
		}
		ui.add_class(view.root(), "kd-off");
	}
	editor.shows = false;
	*editor.source.borrow_mut() = None;
	editor.file = None;
	editor.blame = None;
	editor.marks = None;
	editor.editing = false;
	if !waiting_for_file {
		editor.want_edit = None;
	}
	editor.saved_version = 0;
	editor.disk_stamp = None;
	editor.prompted_disk = None;
	editor.was_dirty = false;
}

/// Switches block `id`'s view to the read-only document (a fresh view: its
/// caches follow one document), put at `keep`.
fn switch(app: &mut Tern, id: u64, keep: Option<Position>) {
	let Some((ui, editor)) = split(app, id) else {
		return;
	};
	let Some(view) = editor.view else {
		return;
	};
	let was = editor.shows;
	editor.shows = true;
	editor.blame = None;
	editor.marks = None;
	view.with(ui, |ui, v, doc| {
		if was {
			v.reset(ui);
		}
		v.show(ui, doc.as_deref());
	});
	restore(app, id, keep);
}

/// Block `id`'s shown view's position.
fn position(app: &mut Tern, id: u64) -> Option<Position> {
	let (ui, editor) = split(app, id)?;
	let view = editor.view.filter(|_| editor.shows)?;
	view.with(ui, |ui, v, doc| v.position(ui, doc?)).flatten()
}

/// Puts block `id`'s shown view back at `position`.
fn restore(app: &mut Tern, id: u64, position: Option<Position>) {
	let Some(position) = position else {
		return;
	};
	let Some((ui, editor)) = split(app, id) else {
		return;
	};
	let Some(view) = editor.view.filter(|_| editor.shows) else {
		return;
	};
	view.with(ui, |ui, v, doc| v.restore(ui, doc.as_deref(), position));
}

/// Why a revision's text is read-only (the lock's title).
fn read_only_reason(rev: &Rev) -> String {
	match rev {
		Rev::Worktree => tr!("git.editor.read_only_here_edit_e_to").into_owned(),
		Rev::Index => tr!("git.editor.the_staged_version_is_read_only").into_owned(),
		Rev::Commit(commit) => tr!("git.editor.read_only_the_file_at_value", value = short(commit)),
	}
}

/// The code view's git bases for `bases` (`stage`: the hover bar stages).
fn bases_of(bases: &FileBases, stage: bool) -> Bases {
	Bases { index: bases.index.clone(), head: bases.head.clone(), stage }
}

/// Whether `path` of block `id`'s repository is tracked and unconflicted
/// (its changes can be staged hunk by hunk).
fn tracked(app: &Tern, id: u64, path: &str) -> bool {
	super::repo(app, id).is_some_and(|r| {
		r.snap
			.working
			.files
			.iter()
			.find(|f| f.path == path)
			.is_none_or(|f| {
				f.unstaged != Some(Change::Untracked)
					&& f.conflict.is_none()
					&& f.unstaged != Some(Change::Conflicted)
			})
	})
}

/// Match the diff's size, row height and wrap, with the editor's caret and
/// input method.
fn prefs(app: &Tern) -> Prefs {
	let settings = &app.session.settings;
	let cursor = &settings.cursor;
	let blame = !crate::view::phone::on(app) && settings.git.diff_blame;
	Prefs {
		font: diff::font(app),
		line_height: LINE_HEIGHT,
		wrap: crate::view::diff::wraps(app),
		line_numbers: true,
		sticky_scroll: settings.files.sticky_scroll,
		font_ligatures: settings.files.font_ligatures,
		blame_inline: blame,
		blame_gutter: blame,
		cursor: cursor.style(cursor.editors),
		ime: settings.editor_ime,
		vim_mode: false,
		..Prefs::default()
	}
}

/// The window's waker for the views' background work.
fn waker(app: &Tern) -> stencil_thread::Wake {
	stencil_thread::Wake::Later(app.session.repos.waker().clone())
}

/// Pushes the shown file's status (read-only/editable, dirty, size) to block
/// `id`'s view.
fn status(app: &mut Tern, id: u64) {
	let now = app.ui.now;
	let dirty = is_dirty(app, id);
	let Some((ui, editor)) = split(app, id) else {
		return;
	};
	let (Some(view), Some(file)) = (editor.view.filter(|_| editor.shows), editor.file.as_ref())
	else {
		return;
	};
	let status = Status {
		path: file.path.clone(),
		load: stencil_editor::Load::Ready,
		read_only: (!editor.editing).then(|| read_only_reason(&file.rev)),
		dirty,
		size: Some(file.size),
		..Status::default()
	};
	view.with_view(ui, |ui, v| v.status(ui, &status, now));
}

// ------------------------------------------------------------------- ticks

/// Advances block `id`'s shown view (carets, highlighting, git diffs);
/// keeps the column header's counts and the minimap in step. True while
/// frames are needed.
pub fn tick(app: &mut Tern, id: u64, now: f64) -> bool {
	let _span = tracing::trace_span!("git_file_tick", id).entered();
	let window = app.session.window_focused;
	let (more, gained_focus, editing) = {
		let Some((ui, editor)) = split(app, id) else {
			return false;
		};
		let gained = window && !editor.window_focused;
		editor.window_focused = window;
		let editing = editor.shows && editor.editing;
		let Some(view) = editor.view.filter(|_| editor.shows) else {
			return false;
		};
		(view.tick(ui, now, window), gained, editing)
	};
	if editing {
		let dirty = is_dirty(app, id);
		let dirty_flipped = editors(app, id).is_some_and(|e| e.was_dirty != dirty);
		if dirty_flipped {
			if let Some((_, editor)) = split(app, id) {
				editor.was_dirty = dirty;
			}
			status(app, id);
			diff::sync_head(app, id);
		}
		if gained_focus {
			check_external_change(app, id, false);
		}
	}
	marks(app, id);
	more
}

/// Recomputes block `id`'s column header counts and the caret's change
/// position; tells them only when something changed.
fn marks(app: &mut Tern, id: u64) {
	let Some(now) = ({
		let Some((ui, editor)) = split(app, id) else {
			return;
		};
		let Some(view) = editor.view.filter(|_| editor.shows) else {
			return;
		};
		view
			.with(ui, |ui, v, doc| {
				let doc = doc?;
				let code = v.code()?;
				code.with_view(ui, |_, code| {
					let lines = doc.text.len_lines();
					let label =
						lines - usize::from(lines > 1 && doc.text.line_range(lines - 1).is_empty());
					let hunks = code.hunks();
					let line = doc.text.byte_to_line(code.selections().primary().head);
					let at = code_git::find(hunks, line).map_or_else(
						|| hunks.iter().take_while(|h| h.new.start <= line).count(),
						|i| i + 1,
					);
					Marks { lines, label, changes: hunks.len(), at, line }
				})
			})
			.flatten()
	}) else {
		return;
	};
	let Some(editor) = editors(app, id) else {
		return;
	};
	if editor.marks.as_ref() == Some(&now) {
		return;
	}
	let counts_changed = editor
		.marks
		.as_ref()
		.is_none_or(|m| m.lines != now.lines || m.changes != now.changes);
	let before = change_position(app, id);
	if let Some((_, editor)) = split(app, id) {
		editor.marks = Some(now);
	}
	if counts_changed {
		diff::file_counts(app, id);
	}
	if change_position(app, id) != before {
		diff::sync_head(app, id);
	}
}

/// Block `id`'s shown file's line count and change count (the column
/// header).
pub fn counts(app: &Tern, id: u64) -> Option<(usize, usize)> {
	editors(app, id)?
		.marks
		.as_ref()
		.map(|m| (m.label, m.changes))
}

/// Where the caret is among block `id`'s shown file's changes: `(changes
/// at or above it, changes)` (the header's `3/7`); `None` without a shown
/// file.
pub fn change_position(app: &Tern, id: u64) -> Option<(usize, usize)> {
	let m = editors(app, id)?.marks.as_ref()?;
	Some((m.at, m.changes))
}

/// Whether block `id`'s view shows a text (File mode, text content).
pub fn shown(app: &Tern, id: u64) -> bool {
	editors(app, id).is_some_and(|e| e.shows)
}

/// Moves block `id`'s caret to the next (`delta > 0`) or previous change
/// and centers it; false at either end (the caller rolls into the adjacent
/// file).
pub fn step_change(app: &mut Tern, id: u64, delta: isize) -> bool {
	let moved = {
		let Some((ui, editor)) = split(app, id) else {
			return false;
		};
		let Some(view) = editor.view.filter(|_| editor.shows) else {
			return false;
		};
		view
			.with(ui, |ui, v, doc| {
				let Some(doc) = doc else {
					return false;
				};
				let Some(code) = v.code() else {
					return false;
				};
				code
					.with_view(ui, |ui, code| {
						let hunks = code.hunks();
						let line = doc.text.byte_to_line(code.selections().primary().head);
						let cur = code_git::find(hunks, line);
						let target = if delta > 0 {
							match cur {
								Some(i) => Some(i + 1),
								None => hunks.iter().position(|h| h.new.start > line),
							}
						} else {
							match cur {
								Some(i) => i.checked_sub(1),
								None => hunks.iter().rposition(|h| h.new.start <= line),
							}
						};
						target.is_some_and(|k| code.goto_change(ui, doc, k))
					})
					.unwrap_or(false)
			})
			.unwrap_or(false)
	};
	if moved {
		remark(app, id);
		marks(app, id);
	}
	moved
}

/// Opens block `id`'s code view's find bar (⌘F over the whole file).
pub fn open_find(app: &mut Tern, id: u64) -> bool {
	let Some((ui, editor)) = split(app, id) else {
		return false;
	};
	let Some(view) = editor.view.filter(|_| editor.shows) else {
		return false;
	};
	view
		.with(ui, |ui, v, doc| {
			let Some(doc) = doc else {
				return false;
			};
			let Some(code) = v.code() else {
				return false;
			};
			code
				.with_view(ui, |ui, code| {
					code.open_find(ui, doc, stencil_code::find::Mode::Find, false);
					true
				})
				.unwrap_or(false)
		})
		.unwrap_or(false)
}

/// Block `id`'s code view's find bar while it is open.
pub fn find_bar(app: &Tern, id: u64) -> Option<stencil_ui::NodeId> {
	let editor = &super::view(app, id)?.editor;
	let view = editor.view.filter(|_| editor.shows)?;
	view.view(&app.ui)?.find_bar(&app.ui)
}

/// Searches block `id`'s shown file for `query` (scenarios).
pub fn search(app: &mut Tern, id: u64, query: &str) -> bool {
	let Some((ui, editor)) = split(app, id) else {
		return false;
	};
	let Some(view) = editor.view.filter(|_| editor.shows) else {
		return false;
	};
	view
		.with(ui, |ui, v, doc| {
			let Some(doc) = doc else {
				return false;
			};
			let Some(code) = v.code() else {
				return false;
			};
			code
				.with_view(ui, |ui, code| {
					code.search(ui, doc, query, false, false);
					true
				})
				.unwrap_or(false)
		})
		.unwrap_or(false)
}

/// Gives block `id`'s shown view keyboard focus and checks for external
/// on-disk modifications when editing inline.
pub fn focus(app: &mut Tern, id: u64) {
	if is_editing(app, id) {
		check_external_change(app, id, false);
	}
	let Some((ui, editor)) = split(app, id) else {
		return;
	};
	if let Some(view) = editor.view.filter(|_| editor.shows) {
		view.with_view(ui, |ui, v| v.focus(ui));
	}
}

// -------------------------------------------------------------------- edit

/// Whether `path` of `origin`'s repository can be edited: a worktree file
/// inside the sparse-checkout cone that is not deleted there and has text to
/// edit.
pub fn can_edit(app: &Tern, origin: &Origin, path: &str) -> bool {
	app.session.repos.get(&origin.root).is_some_and(|r| {
		r.snap.working.files.iter().find(|f| f.path == path).is_none_or(|f| f.unstaged != Some(Change::Deleted))
			// Files outside the sparse-checkout cone are read-only.
			&& !r
				.prefs
				.as_ref()
				.and_then(|p| p.sparse.as_deref())
				.is_some_and(|list| is_outside_sparse_cone(list, path))
			// A binary or image change shown as a diff has nothing to edit as text.
			&& r.open
				.as_ref()
				.filter(|o| o.request.path == path)
				.and_then(|o| o.doc.as_deref())
				.is_none_or(|d| !d.binary && d.assets.is_none() && d.submodule.is_none())
			// Another host's disk is not here to ask: its working tree
			// said the file is there.
			&& (!crate::session::hosts::on_this_machine(r.host)
				|| r.root.join(path).symlink_metadata().is_ok_and(|m| m.is_file()))
	})
}

/// Whether block `id` is currently editing a worktree file inline.
pub fn is_editing(app: &Tern, id: u64) -> bool {
	editors(app, id).is_some_and(|e| e.shows && e.editing)
}

/// Whether block `id` is currently editing inline or waiting to enter inline
/// edit mode for its open file.
pub fn is_editing_or_pending(app: &Tern, id: u64) -> bool {
	let path = super::repo(app, id)
		.and_then(|r| r.open.as_ref())
		.map(|o| o.request.path.as_str());
	editors(app, id).is_some_and(|e| {
		(e.shows && e.editing) || (e.want_edit.is_some() && e.want_edit.as_deref() == path)
	})
}

/// Whether block `id` has a pending inline-edit request waiting for its file
/// to load.
pub fn has_pending_edit(app: &Tern, id: u64) -> bool {
	editors(app, id).is_some_and(|e| e.want_edit.is_some())
}

/// Whether block `id`'s inline-edited file has unsaved changes.
pub fn is_dirty(app: &Tern, id: u64) -> bool {
	let Some(e) = editors(app, id) else {
		return false;
	};
	e.shows && e.editing && e.doc().is_some_and(|d| d.version != e.saved_version)
}

/// Any git block on `root` across all tabs that currently holds unsaved inline
/// edits (preferring the focused block), with its repository-relative file
/// path.
pub fn dirty_block_for(app: &Tern, root: &stencil_git::repos::Place) -> Option<(u64, String)> {
	let focused = app.session.focus_id();
	let mut found = None;
	for id in super::mounted(app) {
		if super::root(app, id).as_ref() != Some(root) || !is_dirty(app, id) {
			continue;
		}
		let Some(path) = editors(app, id)
			.and_then(|e| e.file.as_ref())
			.map(|f| f.path.clone())
		else {
			continue;
		};
		if Some(id) == focused {
			return Some((id, path));
		}
		if found.is_none() {
			found = Some((id, path));
		}
	}
	found
}

/// Asks Save / Don't Save / Cancel before closing `target` loses unsaved
/// inline edits in any git block it covers. Returns `true` while asking.
pub fn guard_close(app: &mut Tern, target: crate::view::guard::Target) -> bool {
	let Some((block, root, path)) = crate::view::guard::blocks(app, target)
		.into_iter()
		.find_map(|id| {
			if !is_dirty(app, id) {
				return None;
			}
			let root = super::root(app, id)?;
			let path = editors(app, id)?.file.as_ref()?.path.clone();
			Some((id, root, path))
		})
	else {
		return false;
	};
	let origin = Origin { root, block: Some(block) };
	dialog::open(app, &origin, dialog::Form::UnsavedChanges {
		block,
		path,
		after: dialog::AfterUnsaved::CloseTarget(target),
	});
	true
}

/// The focused git block if it is currently in inline edit mode (and focus
/// is not in the Files pane, preferences, or a dialog).
pub fn focused_editing_block(app: &Tern) -> Option<u64> {
	let pane = app.session.focused()?;
	pane.git()?;
	if crate::view::files::has_focus(app)
		|| crate::view::prefs::has_focus(app)
		|| dialog::is_open(app)
	{
		return None;
	}
	is_editing(app, pane.id).then_some(pane.id)
}

/// Whether DOM keyboard focus is inside the inline editor node of the focused
/// git block (not on a git toolbar or diff header button).
pub fn editor_focused(app: &Tern) -> bool {
	let Some(id) = focused_editing_block(app) else {
		return false;
	};
	let Some(root) = editors(app, id).and_then(|e| e.view).map(FileHandle::root) else {
		return false;
	};
	app.ui.focused_within(root).is_some()
}

/// Starts inline editing for block `id`'s open worktree file directly inside
/// the diff surface's File mode (falling back to a separate file block on
/// remote hosts).
pub fn start_inline(app: &mut Tern, id: u64) {
	let Some(origin) = Origin::block(app, id) else {
		return;
	};
	let Some((req, mode)) = super::repo(app, id)
		.and_then(|r| r.open.as_ref())
		.map(|o| (o.request.clone(), o.mode))
	else {
		return;
	};
	let path = req.path.clone();
	if !can_edit(app, &origin, &path) {
		return;
	}
	if crate::view::phone::on(app) || local_path(app, id, &path).is_none() {
		start(app, &origin, &path);
		return;
	}
	let loaded_same = editors(app, id).is_some_and(|e| {
		e.shows
			&& e
				.file
				.as_ref()
				.is_some_and(|f| f.path == path && f.rev == Rev::Worktree)
	});
	if loaded_same && mode == OpenMode::File && req.scope == Scope::Unstaged {
		enable_editing_now(app, id, &path);
		app.render();
		return;
	}
	if let Some((_, editor)) = split(app, id) {
		editor.want_edit = Some(path);
	}
	super::with_repo(app, id, |repo, _| {
		if req.scope == Scope::Unstaged {
			repo.set_mode(OpenMode::File);
		} else {
			let mut unstaged = req;
			unstaged.scope = Scope::Unstaged;
			repo.open_file(unstaged, OpenMode::File);
		}
	});
	app.render();
}

/// Switches an already-loaded worktree document in block `id` into writable
/// inline edit mode.
fn enable_editing_now(app: &mut Tern, id: u64, path: &str) {
	let stamp = local_path(app, id, path).and_then(|p| {
		editors(app, id)
			.and_then(|e| e.file.as_ref())
			.map_or_else(|| disk_stamp(&p), |f| disk_stamp_seeded(&p, &f.text, &f.stored, f.lossy))
	});
	if let Some((_, editor)) = split(app, id) {
		if let Some(doc) = editor.source.borrow_mut().as_mut() {
			doc.meta.read_only = None;
			editor.saved_version = doc.version;
		}
		editor.editing = true;
		editor.want_edit = None;
		editor.disk_stamp = stamp;
		editor.prompted_disk = None;
		editor.was_dirty = false;
	}
	status(app, id);
	diff::sync_head(app, id);
	focus(app, id);
}

/// Saves block `id`'s inline-edited file to disk and refreshes git status.
///
/// Preserves the original encoding and BOM and invalidates the decoded file
/// cache. Unless `force` is true, checks for external on-disk modifications
/// first and prompts `Reload from Disk` vs `Overwrite` on conflict.
///
/// Returns `true` when the file was saved cleanly.
pub fn save(app: &mut Tern, id: u64, force: bool) -> bool {
	if !is_editing(app, id) {
		return false;
	}
	let Some(path) = editors(app, id)
		.and_then(|e| e.file.as_ref())
		.map(|f| f.path.clone())
	else {
		return false;
	};
	let Some(abs) = local_path(app, id, &path) else {
		return false;
	};
	if !force && check_external_change(app, id, true) {
		return false;
	}
	#[cfg(desktop)]
	{
		let saved = editors(app, id).and_then(|e| e.doc()).map(|doc| {
			let mut hasher = stencil_hash::StableHasher::new();
			let res = crate::files::disk::save(
				&abs,
				encoding::encode(&doc.text, &doc.meta.stored).inspect(|chunk| {
					hasher.update(chunk);
				}),
			);
			(res, doc.version, hasher.digest())
		});
		let Some((result, version, hash)) = saved else {
			return false;
		};
		match result {
			Ok(_) => {
				let stamp = disk_stamp_stat(&abs, hash);
				if let Some((_, editor)) = split(app, id) {
					editor.saved_version = version;
					editor.disk_stamp = stamp;
					editor.prompted_disk = None;
					editor.was_dirty = false;
				}
				super::with_repo(app, id, |repo, _| {
					repo.invalidate_file_cache(&path);
					repo.reload();
				});
				status(app, id);
				diff::sync_head(app, id);
				app.render();
				true
			},
			Err(error) => {
				tracing::warn!(path = %abs.display(), error = %error, "cannot save inline edit");
				app.session.repos.notes.push(
					Level::Error,
					tr!("git.editor.could_not_save_file"),
					error.to_string(),
				);
				app.render();
				false
			},
		}
	}
	#[cfg(not(desktop))]
	{
		let _ = (&abs, &path);
		false
	}
}

/// Reloads block `id`'s inline-edited file from disk, discarding unsaved
/// in-memory changes.
pub fn reload_from_disk(app: &mut Tern, id: u64) {
	let Some(req) = super::repo(app, id)
		.and_then(|r| r.open.as_ref())
		.map(|o| o.request.clone())
	else {
		return;
	};
	let path = req.path.clone();
	if let Some((_, editor)) = split(app, id) {
		editor.want_edit = Some(path.clone());
		editor.editing = false;
		editor.saved_version = 0;
		editor.disk_stamp = None;
		editor.prompted_disk = None;
		editor.was_dirty = false;
		editor.file = None;
	}
	super::with_repo(app, id, |repo, _| {
		repo.invalidate_file_cache(&path);
		repo.open_file(req, OpenMode::File);
		repo.reload();
	});
	app.render();
}

/// Exits inline edit mode and drops unsaved edits in block `id`.
///
/// Used after the user chooses `Don't Save`: clears the edited document and
/// `editor.file` so returning to File mode reloads clean content instead of
/// showing or saving discarded edits.
pub fn discard_edits(app: &mut Tern, id: u64) {
	if let Some((ui, editor)) = split(app, id) {
		if let Some(view) = editor.view
			&& editor.shows
		{
			view.with_view(ui, |ui, v| v.reset(ui));
		}
		*editor.source.borrow_mut() = None;
		editor.file = None;
		editor.blame = None;
		editor.marks = None;
		editor.shows = false;
		editor.editing = false;
		editor.want_edit = None;
		editor.saved_version = 0;
		editor.disk_stamp = None;
		editor.prompted_disk = None;
		editor.was_dirty = false;
	}
	status(app, id);
	diff::sync_head(app, id);
}

/// Absolute local path for repository-relative `rel`, when the repository is
/// on this machine.
fn local_path(app: &Tern, id: u64, rel: &str) -> Option<PathBuf> {
	let repo = super::repo(app, id)?;
	crate::session::hosts::on_this_machine(repo.host).then(|| repo.root.join(rel))
}

/// Streams `encoding::encode(text, stored)` through XXH3-64 so the hash
/// matches `stencil_hash::stable_hash` of the on-disk bytes without reading
/// the file from disk or materializing a contiguous byte buffer.
fn hash_encoded(text: &stencil_textbuf::Rope, stored: &encoding::Meta) -> (u64, u64) {
	let mut hasher = stencil_hash::StableHasher::new();
	let mut len = 0u64;
	for chunk in encoding::encode(text, stored) {
		hasher.update(&chunk);
		len += chunk.len() as u64;
	}
	(len, hasher.digest())
}

/// Captures a [`DiskStamp`] by `stat`-ing `abs` and using an already-computed
/// content hash (zero disk read-back; omits the hash above
/// [`MAX_UI_HASH_BYTES`]).
#[cfg(desktop)]
fn disk_stamp_stat(abs: &Path, hash: u64) -> Option<DiskStamp> {
	let meta = std::fs::metadata(abs).ok()?;
	let len = meta.len();
	let hash = (len <= MAX_UI_HASH_BYTES).then_some(hash);
	Some(DiskStamp { mtime: meta.modified().ok(), len, hash, deleted: false })
}

/// Seeds a [`DiskStamp`] from an already-loaded `FileDoc`'s text/encoding
/// (only `stat`-ing `abs` for `mtime` and `len`), falling back to reading disk
/// bytes only when the decode was lossy and within [`MAX_UI_HASH_BYTES`].
fn disk_stamp_seeded(
	abs: &Path,
	text: &stencil_textbuf::Rope,
	stored: &encoding::Meta,
	lossy: bool,
) -> Option<DiskStamp> {
	let meta = std::fs::metadata(abs).ok()?;
	let mtime = meta.modified().ok();
	let len = meta.len();
	if len > MAX_UI_HASH_BYTES {
		return Some(DiskStamp { mtime, len, hash: None, deleted: false });
	}
	if lossy {
		return disk_stamp(abs);
	}
	let (encoded_len, hash) = hash_encoded(text, stored);
	Some(DiskStamp { mtime, len: encoded_len, hash: Some(hash), deleted: false })
}

/// Captures the on-disk `(mtime, len, content hash)` fingerprint of `abs`,
/// skipping the full-file read above [`MAX_UI_HASH_BYTES`].
fn disk_stamp(abs: &Path) -> Option<DiskStamp> {
	let meta = std::fs::metadata(abs).ok()?;
	let mtime = meta.modified().ok();
	let len = meta.len();
	if len > MAX_UI_HASH_BYTES {
		return Some(DiskStamp { mtime, len, hash: None, deleted: false });
	}
	let bytes = std::fs::read(abs).ok()?;
	Some(DiskStamp { mtime, len, hash: Some(stencil_hash::stable_hash(&bytes)), deleted: false })
}

enum DiskCheck {
	/// On-disk state still matches `baseline`.
	Unchanged,
	/// `mtime` drifted without changing length or content hash.
	MtimeOnly(Option<SystemTime>),
	/// File was modified or deleted externally.
	Changed(DiskStamp),
}

/// Checks whether `abs` was modified or deleted externally since `baseline`.
/// When `thorough` is false (focus ticks), skips reading bytes while `mtime`
/// and `len` still match. Files larger than [`MAX_UI_HASH_BYTES`] always rely
/// on `(mtime, len)` without reading the file on the UI thread.
fn disk_changed(abs: &Path, baseline: &DiskStamp, thorough: bool) -> DiskCheck {
	let meta = match std::fs::metadata(abs) {
		Ok(meta) => meta,
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
			return if baseline.deleted {
				DiskCheck::Unchanged
			} else {
				DiskCheck::Changed(DiskStamp {
					mtime:   None,
					len:     0,
					hash:    None,
					deleted: true,
				})
			};
		},
		Err(_) => return DiskCheck::Unchanged,
	};
	let mtime = meta.modified().ok();
	let len = meta.len();
	if !thorough
		&& !baseline.deleted
		&& mtime.is_some()
		&& mtime == baseline.mtime
		&& len == baseline.len
	{
		return DiskCheck::Unchanged;
	}
	if len > MAX_UI_HASH_BYTES {
		let current = DiskStamp { mtime, len, hash: None, deleted: false };
		return if baseline.deleted || len != baseline.len || mtime != baseline.mtime {
			DiskCheck::Changed(current)
		} else {
			DiskCheck::Unchanged
		};
	}
	let bytes = match std::fs::read(abs) {
		Ok(bytes) => bytes,
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
			return if baseline.deleted {
				DiskCheck::Unchanged
			} else {
				DiskCheck::Changed(DiskStamp {
					mtime:   None,
					len:     0,
					hash:    None,
					deleted: true,
				})
			};
		},
		Err(_) => return DiskCheck::Unchanged,
	};
	let hash = Some(stencil_hash::stable_hash(&bytes));
	let current = DiskStamp { mtime, len, hash, deleted: false };
	if baseline.deleted
		|| current.len != baseline.len
		|| baseline.hash.is_some_and(|h| Some(h) != current.hash)
		|| (baseline.hash.is_none() && mtime != baseline.mtime)
	{
		DiskCheck::Changed(current)
	} else if mtime != baseline.mtime {
		DiskCheck::MtimeOnly(mtime)
	} else {
		DiskCheck::Unchanged
	}
}

/// Checks whether block `id`'s inline-edited file changed on disk outside
/// Tern; when it did, opens the `Reload from Disk` / `Overwrite` alert and
/// returns `true`.
fn check_external_change(app: &mut Tern, id: u64, on_save: bool) -> bool {
	if !on_save && dialog::is_open(app) {
		return false;
	}
	let Some((path, baseline, prompted)) = editors(app, id)
		.filter(|e| e.shows && e.editing)
		.and_then(|e| {
			let path = e.file.as_ref()?.path.clone();
			let baseline = e.disk_stamp.clone()?;
			Some((path, baseline, e.prompted_disk.clone()))
		})
	else {
		return false;
	};
	let Some(abs) = local_path(app, id, &path) else {
		return false;
	};
	let current = match disk_changed(&abs, &baseline, on_save) {
		DiskCheck::Unchanged => return false,
		DiskCheck::MtimeOnly(mtime) => {
			if let Some((_, editor)) = split(app, id)
				&& let Some(stamp) = &mut editor.disk_stamp
			{
				stamp.mtime = mtime;
			}
			return false;
		},
		DiskCheck::Changed(current) => current,
	};
	if !on_save && prompted.as_ref() == Some(&current) {
		return false;
	}
	if let Some((_, editor)) = split(app, id) {
		editor.prompted_disk = Some(current);
	}
	if let Some(origin) = Origin::block(app, id) {
		dialog::open(app, &origin, dialog::Form::ExternalModified { block: id, path });
		app.render();
		return true;
	}
	false
}

/// Edit: opens worktree file `path` of `origin`'s repository in a file
/// block (beside, or the one already showing it), at the line the
/// block's whole file shows when it shows that file.
pub fn start(app: &mut Tern, origin: &Origin, path: &str) {
	if !can_edit(app, origin, path) {
		return;
	}
	let line = origin.block.and_then(|id| {
		let editor = editors(app, id)?;
		let marks = editor
			.marks
			.as_ref()
			.filter(|_| editor.shows && editor.file.as_ref().is_some_and(|f| f.path == path))?;
		u32::try_from(marks.line + 1).ok()
	});
	let path = stencil_files::proto::join(&origin.root.root, path.as_bytes());
	let file = FileRef { host: origin.root.host, path };
	let line = line.map(Into::into);
	crate::view::file::open(app, Open { file, line, col: None, how: Where::Default });
	app.render();
}

// --------------------------------------------------------------- scenarios

/// Whether block `id`'s shown file is fully presented: laid out, its
/// highlighting through and its git changes current (scenarios settle on
/// it).
pub fn settled(app: &Tern, id: u64) -> bool {
	let Some(e) = editors(app, id) else {
		return false;
	};
	let (Some(handle), Some(doc)) = (e.view, e.doc()) else {
		return false;
	};
	let Some(view) = handle.view(&app.ui) else {
		return false;
	};
	let lit = doc.highlighter().is_none_or(|h| {
		let (known, lines) = h.progress();
		known >= lines
	});
	lit && view.git_settled(&app.ui, &doc) && e.marks.is_some()
}

/// Whether block `id`'s file view has counted its find bar's matches, or
/// shows no find bar (scenarios settle on it after a find).
pub fn find_counted(app: &Tern, id: u64) -> bool {
	editors(app, id)
		.and_then(|e| e.view)
		.and_then(|h| h.view(&app.ui))
		.and_then(FileView::code)
		.and_then(|c| c.view(&app.ui))
		.is_none_or(stencil_code::CodeView::find_counted)
}

/// Block `id`'s file view's part of the `state` JSON.
pub fn state(app: &Tern, id: u64) -> Value {
	let Some(e) = editors(app, id) else {
		return Value::Null;
	};
	json!({
		"shows": if e.shows { "file" } else { "none" },
		"lines": e.marks.as_ref().map(|m| m.lines),
		"changes": e.marks.as_ref().map(|m| m.changes),
	})
}

// ------------------------------------------------------------------ actions

/// The context menu of block `id`'s whole file at viewport (`x`, `y`):
/// Cut and Paste when inline editing is enabled, Copy and Find selection over
/// a selection, and Select all.
fn menu(app: &mut Tern, id: u64, x: f32, y: f32, at: MenuContext) {
	let MenuContext::Text { selection, read_only, .. } = at else {
		return;
	};
	let Some(root) = editors(app, id).and_then(|e| e.view).map(FileHandle::root) else {
		return;
	};
	let editable = !read_only && is_editing(app, id);
	let run =
		move |what: ContextCommand| move |doc: &mut UiDocument| context_command(doc, root, what);
	let mut items = Vec::new();
	if selection {
		if editable {
			items.push(
				MenuItem::new(tr!("core.menus.cut"))
					.lead(Icon::Scissors)
					.sub(crate::view::menus::spelled("cmd+x"))
					.on_click(run(ContextCommand::Cut)),
			);
		}
		items.push(
			MenuItem::new(tr!("git.editor.copy"))
				.lead(Icon::Copy)
				.sub(crate::view::menus::spelled("cmd+c"))
				.on_click(run(ContextCommand::Copy)),
		);
	}
	if editable {
		items.push(
			MenuItem::new(tr!("core.menus.paste"))
				.lead(Icon::Clipboard)
				.sub(crate::view::menus::spelled("cmd+v"))
				.on_click(run(ContextCommand::Paste)),
		);
	}
	items.push(
		MenuItem::new(tr!("git.editor.select_all"))
			.lead(Icon::Selection)
			.sub(crate::view::menus::spelled("cmd+a"))
			.on_click(run(ContextCommand::SelectAll)),
	);
	if selection {
		items.push(MenuItem::separator());
		items.push(
			MenuItem::new(tr!("git.editor.find_selection"))
				.lead(Icon::Search)
				.sub(crate::view::menus::spelled("cmd+e"))
				.on_click(run(ContextCommand::FindSelection)),
		);
	}
	crate::view::menus::open_at(app, x, y, items);
}

/// The hover bar's Stage on block `id`'s worktree file: stages `hunk`.
fn stage(app: &mut Tern, id: u64, hunk: String) {
	let Some(path) = editors(app, id)
		.and_then(|e| e.file.as_ref().filter(|_| e.shows))
		.map(|f| f.path.clone())
	else {
		return;
	};
	if let Some(origin) = Origin::block(app, id) {
		super::run(app, &origin, Op::StageHunk { path, hunk });
		app.render();
	}
}

/// Typing into block `id`'s read-only file: flashes the lock and, once
/// per file, says how to edit it.
fn refused(app: &mut Tern, id: u64) {
	let Some((rev, path)) = editors(app, id)
		.and_then(|e| e.file.as_ref())
		.map(|f| (f.rev.clone(), f.path.clone()))
	else {
		return;
	};
	let Some((ui, editor)) = split(app, id) else {
		return;
	};
	if let Some(view) = editor.view {
		view.with_view(ui, |ui, v| v.flash_lock(ui));
	}
	if editor.told.as_deref() == Some(path.as_str()) {
		return;
	}
	editor.told = Some(path.clone());
	let worktree = rev == Rev::Worktree;
	let editable = Origin::block(app, id).is_some_and(|o| can_edit(app, &o, &path));
	let (text, sub) = if worktree && editable {
		(
			tr!("git.editor.read_only_view").into_owned(),
			tr!("git.editor.press_e_to_edit_the_file").into_owned(),
		)
	} else {
		(tr!("git.editor.this_version_is_read_only").into_owned(), read_only_reason(&rev))
	};
	app.session.repos.notes.push(Level::Info, text, sub);
	app.render();
}
