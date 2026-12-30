//! Copy the chosen chat image directly or from the viewer after stepping.

use std::time::{Duration, Instant};

use serde_json::json;
use stencil_harness::{Session, Viewport};
use tern::view::Tern;

fn expect_image(session: &mut Session<Tern>, index: usize, size: [u32; 2]) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		session.control("wait 16").0.unwrap();
		let system = session.control("system").0.unwrap().unwrap();
		let writes = system["log"].as_array().unwrap();
		if let Some(data) = writes.iter().filter(|v| v["op"] == "clipboard").nth(index) {
			assert_eq!(data["image"], json!(size));
			assert!(data["text"].is_null() && data["html"].is_null());
			return;
		}
		assert!(Instant::now() < deadline, "Copy Image did not reach the clipboard");
	}
}

#[test]
fn copy_image_uses_the_pressed_picture_or_the_one_visible_in_the_viewer() {
	let dir = tempfile::tempdir().unwrap();
	let here = crate::checkout::crate_dir().display().to_string();
	let play = format!(r#"surface-play "{here}/goldens/fixtures/omp-images-gallery.jsonl" until 4"#);
	let mut session = Session::<Tern>::new(vec![String::from("--dir"), here]).unwrap();
	let size = Viewport { width: 1280.0, height: 900.0, scale: 1.0 };
	session
		.open("image-menu", dir.path().to_owned(), size, false, "")
		.unwrap();
	for step in ["ready", "palette \"Fold work\"", "key Enter", &play, "wait 300"] {
		session.control(step).0.unwrap();
	}

	// The first picture advertises a 1170×2532 display size but its PNG
	// is 390×844. The other picture must copy its own bytes, not the first's.
	let context = if cfg!(target_os = "macos") {
		"ctrl"
	} else {
		"right"
	};
	for (index, button, expected) in [(0, context, [390, 844]), (1, "right", [400, 119])] {
		let selector = format!(".sf-zoom[data-id='rd.img{index}']");
		session
			.control(&format!("expect-node {selector:?}"))
			.0
			.unwrap();
		session
			.control(&format!("click {selector:?} {button}"))
			.0
			.unwrap();
		session.control("wait 300").0.unwrap();
		let ui = &session.app().ui;
		assert!(ui.query_all(".tn-lb").unwrap().is_empty(), "{button} opened the viewer");
		let label = tern::i18n::t("core.menus.copy_image");
		let copy = ui
			.query_all(".pop .mi")
			.unwrap()
			.into_iter()
			.find(|&n| ui.text_content(n) == label)
			.expect("Copy Image in the context menu");
		let at = ui.rect_now(copy).raw().center();
		session
			.control(&format!("click {} {}", at.x, at.y))
			.0
			.unwrap();
		expect_image(&mut session, index, expected);
		session.control("wait 300").0.unwrap();
	}

	session.control("click \"[data-id='rd.img0']\"").0.unwrap();
	session.control("media wait").0.unwrap();
	session.control("click .tn-lb-copy").0.unwrap();
	expect_image(&mut session, 2, [390, 844]);
	session.control("click .tn-lb-nav.next").0.unwrap();
	session.control("media wait").0.unwrap();
	session.control("click .tn-lb-copy").0.unwrap();
	expect_image(&mut session, 3, [400, 119]);
}
