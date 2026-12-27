//! A finger moving sideways between omp's questions, however slanted its
//! way, leaves the chat around them where it was.

use stencil_harness::{Session, Viewport};
use tern::view::Tern;

use crate::checkout;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

/// The top of the one shown `selector` (px).
fn top(session: &mut Session<Tern>, selector: &str) -> f32 {
	let ui = &session.app().ui;
	let node = ui.query_all(selector).expect("selector")[0];
	ui.rect_now(node).raw().y
}

/// A phone showing `fixture` played up to `until`.
fn boot(dir: &tempfile::TempDir, fixture: &str, until: &str) -> Session<Tern> {
	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 844.0, scale: 1.0 };
	session
		.open("ask-swipe-phone", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	let path = checkout::crate_dir().join("goldens/fixtures").join(fixture);
	let play = format!("surface-play {:?} until {until}", path.display().to_string());
	for line in ["phone", "ready", &play, "wait 900"] {
		run(&mut session, line);
	}
	session
}

/// The inline card and the docked ask: a won swipe that drifts 30px down
/// moves neither them nor the chat, as the finger goes nor once it lifts
/// (a flick's coast).
#[test]
fn a_slanted_swipe_between_questions_leaves_the_chat_where_it_was() {
	for (fixture, until, ask, still, from) in [
		(
			"omp-ask.jsonl",
			"s:1#184",
			"[data-role='omp.ask.card']",
			"[data-role='omp.ask.card']",
			420.0,
		),
		(
			"omp-panel-ask-multi.jsonl",
			"2",
			"[data-role='omp.editor.ask']",
			".sf-region:not(.sf-dock) [data-id]",
			640.0,
		),
	] {
		let dir = tempfile::tempdir().expect("shots");
		let mut session = boot(&dir, fixture, until);
		let before = top(&mut session, still);
		run(&mut session, &format!("touch down 1 330 {from}"));
		run(&mut session, &format!("touch move 1 220 {} steps 8", from + 30.0));
		let ui = &session.app().ui;
		let node = ui.query_all(ask).expect("selector")[0];
		assert!(ui.has_class(node, "ph-ask-drag"), "{ask}: the swipe is under way");
		let during = top(&mut session, still);
		run(&mut session, &format!("touch up 1 220 {}", from + 30.0));
		for wait in [16, 200, 900] {
			run(&mut session, &format!("wait {wait}"));
			let after = top(&mut session, still);
			assert!((after - before).abs() < 0.5, "{ask}: moved from {before} to {after}");
		}
		assert!((during - before).abs() < 0.5, "{ask}: moved from {before} to {during}");
	}
}

/// Whether the one shown `selector` is what a finger at `x`, halfway down
/// it, touches.
fn shows(session: &mut Session<Tern>, selector: &str, x: f32) -> bool {
	let ui = &session.app().ui;
	let node = ui.query_all(selector).expect("selector")[0];
	let y = ui.rect_now(node).raw().center().y;
	ui.hit_test(x, y)
		.is_some_and(|hit| ui.inclusive_ancestors(hit).any(|n| n == node))
}

/// The box of the one shown `selector` (px).
fn face(session: &mut Session<Tern>, selector: &str) -> stencil_math::Rect {
	let ui = &session.app().ui;
	let node = ui.query_all(selector).expect("selector")[0];
	ui.rect_now(node).raw()
}

/// The question slides under the inline card's edge, as the docked ask's
/// does under its sheet's: nothing of it shows in the gutter beside it, as
/// the finger goes nor as it springs back.
#[test]
fn a_swiped_question_never_leaves_the_inline_card() {
	const OPEN: &str = "[data-role='omp.ask.open']";
	let dir = tempfile::tempdir().expect("shots");
	let mut session = boot(&dir, "omp-ask.jsonl", "s:1#184");
	run(&mut session, "touch down 1 330 420");
	run(&mut session, "touch move 1 220 420 steps 8");
	let edge = face(&mut session, "[data-role='omp.ask.card']").x;
	for (when, line) in [("mid-swipe", "wait 16"), ("springing back", "touch up 1 220 420")] {
		run(&mut session, line);
		run(&mut session, "wait 16");
		let x = face(&mut session, OPEN).x;
		assert!(x < edge - 10.0, "{when}: the question at {x} passes the card's edge at {edge}");
		assert!(shows(&mut session, OPEN, edge + 4.0), "{when}: it shows inside the card");
		assert!(!shows(&mut session, OPEN, edge - 4.0), "{when}: it shows in the gutter");
	}
}

/// The card deck's top card passes over the ask card's edge into the gutter
/// as a finger drags it.
#[test]
fn a_dragged_deck_card_passes_over_the_ask_cards_edge() {
	const TOP: &str = "[data-role='omp.swipe.card']";
	let dir = tempfile::tempdir().expect("shots");
	let mut session = boot(&dir, "omp-ask-swipe.jsonl", "s:1#48");
	let ask = face(&mut session, "[data-role='omp.ask.card']");
	let from = face(&mut session, TOP).center();
	run(&mut session, &format!("touch down 1 {} {}", from.x, from.y));
	run(&mut session, &format!("touch move 1 {} {} steps 8", from.x + 130.0, from.y));
	let (edge, card) = (ask.x + ask.w, face(&mut session, TOP));
	assert!(card.x + card.w > edge + 10.0, "the card at {card:?} passes the edge at {edge}");
	assert!(shows(&mut session, TOP, edge - 4.0), "it shows inside the ask card");
	assert!(shows(&mut session, TOP, edge + 4.0), "it is cut at the ask card's edge");
}
