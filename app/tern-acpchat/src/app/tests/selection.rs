//! Antigravity can answer both load and resume with Neon (High) regardless
//! of the chat's last model and thinking level. Exercise distinct clients
//! sharing only Tern's state directory.

use super::*;
use crate::Start;

fn neon(level: &str) -> Value {
	let mut reply = agy_session();
	reply["configOptions"][1]["currentValue"] = json!(level);
	reply
}

fn chat_in(state: &Path, load: bool) -> Chat {
	let mut chat = Chat::with(json!({
		"protocolVersion": 1,
		"agentCapabilities": {"loadSession": load, "sessionCapabilities": {"resume": {}}}
	}));
	chat.app.launch.state_dir = state.to_owned();
	chat.app.transcript.session.config =
		serde_json::from_value(neon("high")["configOptions"].take()).expect("Neon options");
	chat
}

fn reopen(chat: &mut Chat, id: &str, reply: Value) {
	chat.app.session.id = None;
	chat.app.launch.start = Start::Resume(id.to_owned());
	chat.app.open_start();
	chat.reply(|p| matches!(p, Pending::Load(_) | Pending::Resume(_)), Ok(reply));
}

fn setting(p: &Pending) -> bool {
	matches!(p, Pending::SetConfig { .. })
}

fn cycle(chat: &mut Chat) {
	chat
		.app
		.input(&mut chat.ui, tern_sdk::Input::Key(chord("shift+tab")));
}

#[test]
fn neon_extra_survives_restarts_before_the_first_prompt_and_can_be_changed_back() {
	let state = tempfile::tempdir().unwrap();
	let mut original = chat_in(state.path(), true);
	cycle(&mut original);
	assert_eq!(original.wire(1)[0]["params"]["value"], "xhigh");
	original.reply(setting, Ok(neon("xhigh")));
	drop(original);

	for load in [true, false] {
		let mut chat = chat_in(state.path(), load);
		chat.app.launch.prompt = Some("next".into());
		reopen(&mut chat, "s1", neon("high"));
		let method = if load {
			"session/load"
		} else {
			"session/resume"
		};
		assert_eq!(chat.sent(2), [method, "session/set_config_option"]);
		let params = &chat.wire(2)[1]["params"];
		assert_eq!(params["sessionId"], "s1");
		assert_eq!(params["configId"], "thought_level");
		assert_eq!(params["value"], "xhigh");
		assert_eq!(texts(&chat.app.prompts.queue), ["next"]);
		chat.reply(setting, Ok(neon("xhigh")));
		assert_eq!(chat.app.active_effort().unwrap().name, "Extra");
		assert_eq!(chat.prompted(1), ["next"]);
		chat.answer(Some("next"), Ok(json!({"stopReason": "end_turn"})));
		if !load {
			cycle(&mut chat);
			assert_eq!(chat.wire(4)[3]["params"]["value"], "high");
			chat.reply(setting, Ok(neon("high")));
		}
	}
	let mut chat = chat_in(state.path(), true);
	reopen(&mut chat, "s1", neon("high"));
	assert!(!chat.app.settling());
	assert_eq!(chat.app.active_effort().unwrap().name, "High");
}

#[test]
fn a_neon_pick_belongs_only_to_the_confirming_chat_and_yields_to_launch_flags() {
	let state = tempfile::tempdir().unwrap();
	let mut original = chat_in(state.path(), true);
	cycle(&mut original);
	original.reply(setting, Ok(neon("xhigh")));
	cycle(&mut original);
	original.reply(setting, Err(RpcError::new(-32603, "refused")));
	assert_eq!(original.app.active_effort().unwrap().name, "Extra");
	for (session, effort, custom) in
		[("s2", None, false), ("s1", Some("high"), false), ("s1", None, true)]
	{
		let mut chat = chat_in(state.path(), true);
		if custom {
			chat.app.launch.agent.source = Source::Custom;
		}
		chat.app.launch.effort = effort.map(str::to_owned);
		reopen(&mut chat, session, neon("high"));
		assert!(!chat.app.settling());
		assert_eq!(chat.app.active_effort().unwrap().name, "High");
	}
	let mut chat = chat_in(state.path(), true);
	reopen(&mut chat, "s1", neon("high"));
	assert_eq!(chat.wire(2)[1]["params"]["value"], "xhigh");
	// A successful response can still report a different actual value.
	chat.reply(setting, Ok(neon("high")));
	let mut again = chat_in(state.path(), true);
	reopen(&mut again, "s1", neon("high"));
	assert!(!again.app.settling());
}

#[test]
fn a_restored_model_offers_its_levels_only_after_it_is_selected() {
	let state = tempfile::tempdir().unwrap();
	let options = |model, level, levels: &[&str]| {
		json!({
			"configOptions": [agy_models(model), agy_levels(level, levels)]
		})
	};
	let neon = || options("gemini-4-neon", "high", &["high", "xhigh"]);
	let carbon = |level| options("gemini-4-carbon", level, &["low", "medium", "high"]);
	let mut chat = chat_in(state.path(), true);
	reopen(&mut chat, "s1", neon());
	chat.app.apply_model("Gemini Carbon", None);
	chat.reply(setting, Ok(carbon("low")));
	for (arg, want) in [(None, "low"), (Some("medium"), "medium")] {
		let mut next = chat_in(state.path(), true);
		next.app.launch.effort = arg.map(str::to_owned);
		reopen(&mut next, "s1", neon());
		assert_eq!(next.wire(2)[1]["params"]["value"], "gemini-4-carbon");
		next.reply(setting, Ok(carbon("high")));
		assert_eq!(next.wire(3)[2]["params"]["value"], want);
		next.reply(setting, Ok(carbon(want)));
		assert_eq!(next.app.active_model(), Some("Gemini Carbon"));
		assert_eq!(&*next.app.active_effort().unwrap().value.0, want);
	}
	let mut refused = chat_in(state.path(), true);
	refused.app.launch.prompt = Some("next".into());
	reopen(&mut refused, "s1", neon());
	assert_eq!(refused.app.active_model(), Some("Gemini Carbon"));
	refused.reply(setting, Err(RpcError::new(-32603, "refused")));
	assert_eq!(refused.app.active_model(), Some("Gemini Neon"));
	assert_eq!(refused.ring().unwrap().0, "high");
	assert_eq!(refused.prompted(1), ["next"]);

	let mut explicit = chat_in(state.path(), true);
	explicit.app.launch.model = Some("Gemini Neon".into());
	reopen(&mut explicit, "s1", neon());
	assert_eq!(explicit.app.active_model(), Some("Gemini Neon"));
	assert!(!explicit.app.settling());
}

#[test]
fn a_cancelled_restore_keeps_the_reported_level_and_releases_the_prompt() {
	let state = tempfile::tempdir().unwrap();
	let mut original = chat_in(state.path(), true);
	cycle(&mut original);
	original.reply(setting, Ok(json!({})));
	let mut chat = chat_in(state.path(), true);
	chat.app.launch.prompt = Some("go".into());
	reopen(&mut chat, "s1", neon("high"));
	assert_eq!(chat.app.active_effort().unwrap().name, "Extra");
	chat.reply(setting, Err(RpcError::new(RpcError::REQUEST_CANCELLED, "cancelled")));
	assert_eq!(chat.ring().unwrap().0, "high");
	assert_eq!(chat.prompted(1), ["go"]);
}

#[test]
fn a_late_confirmation_is_saved_only_for_its_own_chat() {
	let state = tempfile::tempdir().unwrap();
	let mut chat = chat_in(state.path(), true);
	cycle(&mut chat);
	chat.app.reopen(acp::SessionId::new("s2"));
	chat.reply(|p| matches!(p, Pending::Load(_)), Ok(neon("high")));
	chat.submit("second chat", Delivery::Interrupt);
	assert_eq!(chat.prompted(1), ["second chat"]);
	chat.reply(setting, Ok(neon("xhigh")));
	assert_eq!(chat.ring().unwrap().0, "high");

	let mut first = chat_in(state.path(), true);
	reopen(&mut first, "s1", neon("high"));
	assert_eq!(first.wire(2)[1]["params"]["value"], "xhigh");
	let mut second = chat_in(state.path(), true);
	reopen(&mut second, "s2", neon("high"));
	assert!(!second.app.settling());
}

#[test]
fn deleting_a_chat_forgets_its_level_even_if_a_pick_is_still_in_flight() {
	let state = tempfile::tempdir().unwrap();
	let mut chat = chat_in(state.path(), true);
	cycle(&mut chat);
	chat.reply(setting, Ok(neon("xhigh")));
	cycle(&mut chat);
	let late = chat.app.requests.ids(setting)[0];
	chat.app.reopen(acp::SessionId::new("s2"));
	chat.reply(|p| matches!(p, Pending::Load(_)), Ok(neon("high")));
	let id = acp::SessionId::new("s1");
	chat.app.request(
		acp::AGENT_METHOD_NAMES.session_delete,
		&acp::DeleteSessionRequest::new(id.clone()),
		Pending::Delete(id),
	);
	chat.reply(|p| matches!(p, Pending::Delete(_)), Ok(json!({})));
	chat
		.app
		.event(&mut chat.ui, Event::Answer { id: late, result: Ok(neon("xhigh")) });
	let mut reused = chat_in(state.path(), true);
	reopen(&mut reused, "s1", neon("high"));
	assert!(!reused.app.settling());
	assert_eq!(reused.ring().unwrap().0, "high");
}

#[test]
fn an_effort_answer_cannot_cross_a_session_switch() {
	let state = tempfile::tempdir().unwrap();
	let mut chat = chat_in(state.path(), true);
	cycle(&mut chat);
	chat.app.reopen(acp::SessionId::new("s2"));
	chat.reply(setting, Ok(neon("xhigh")));
	chat.reply(|p| matches!(p, Pending::Load(_)), Err(RpcError::new(-32603, "refused")));
	assert_eq!(chat.app.active_effort().unwrap().name, "Extra");
	cycle(&mut chat);
	let late = chat.app.requests.ids(setting)[0];
	chat.app.reopen(acp::SessionId::new("s2"));
	chat.reply(|p| matches!(p, Pending::Load(_)), Ok(neon("high")));
	chat
		.app
		.event(&mut chat.ui, Event::Answer { id: late, result: Ok(neon("xhigh")) });
	assert_eq!(chat.app.active_effort().unwrap().name, "High");
	assert!(!chat.app.settling());
	let mut again = chat_in(state.path(), true);
	reopen(&mut again, "s1", neon("high"));
	assert_eq!(again.wire(2)[1]["params"]["value"], "xhigh");
}
