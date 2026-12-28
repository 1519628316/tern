//! Read-only rendered Markdown and editable Source share one document.

use std::fs;

use stencil_harness::{Session, Viewport};
use tern::view::Tern;

#[test]
fn rendered_editing_changes_live_without_locking_source() {
	stencil_platform::set_app_identity(<Tern as stencil_window::App>::identity());
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("notes.md");
	fs::write(&path, "First\n\n- [ ] Task\n").unwrap();
	let mut session = Session::<Tern>::new(Vec::new()).expect("headless Tern");
	session
		.open(
			"markdown-editing",
			dir.path().join("shots"),
			Viewport { width: 1280.0, height: 800.0, scale: 1.0 },
			false,
			"",
		)
		.unwrap();
	let mut run = |line: &str| {
		session
			.control(line)
			.0
			.unwrap_or_else(|e| panic!("{line}: {e}"));
	};
	let toggle = [
		"prefs files",
		r#"prefs search "Edit rendered Markdown""#,
		"wait 300",
		r#"click "[aria-label='Edit rendered Markdown']""#,
		"wait 100",
		"prefs close",
		"wait 100",
	];
	run("ready");
	run(&format!("file open {:?} tab", path.to_string_lossy()));
	run("file wait");
	run("file goto 1:99");
	run(r#"type "A""#);
	for line in toggle {
		run(line);
	}
	for line in [
		"file goto 1:99",
		r#"type "blocked""#,
		r#"clipboard text "pasted""#,
		"key Meta+v",
		r#"click ".mde .task .cb""#,
		"file mode source",
		"file goto 1:99",
		r#"type "B""#,
		"file mode rendered",
		"file goto 1:99",
		r#"type "blocked""#,
	] {
		run(line);
	}
	for line in toggle {
		run(line);
	}
	for line in ["file goto 1:99", r#"type "C""#, "file save", "file wait saved"] {
		run(line);
	}
	assert_eq!(fs::read_to_string(path).unwrap(), "FirstABC\n\n- [ ] Task\n");
}
