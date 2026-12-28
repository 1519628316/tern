//! What the window makes of the news connection attempts report.

use super::*;

#[test]
fn restoring_a_host_is_silent_but_an_explicit_connection_always_reports_failure() {
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true);
	let unreachable = || {
		ConnectError::Unreachable(remote::Unreachable {
			ways:    Vec::new(),
			timeout: Some(Duration::from_secs(10)),
			why:     String::from("timed out"),
		})
	};
	// Returns whether a failed attempt on `host` left a notice.
	let fail = |s: &mut Session, host: HostId, reason| {
		s.out.toasts.clear();
		let attempt = s.host(host).expect("the host").attempt;
		s.daemon
			.attempts
			.tx
			.send(Attempt::Finished { host, attempt, reason, result: Err(unreachable()) })
			.expect("sent");
		assert!(s.poll_attempts(), "the attempt landed");
		assert_eq!(
			s.host(host).expect("the host").link.state,
			HostState::Failed(unreachable().to_string())
		);
		!s.out.toasts.is_empty()
	};
	let host = s.stage_host("me@desk").expect("a host");
	assert!(!fail(&mut s, host, ConnectReason::Restore), "silent even with notices on");
	assert!(fail(&mut s, host, ConnectReason::SwitchWindow));

	s.set_host_quiet("me@desk", true);
	assert!(!fail(&mut s, host, ConnectReason::SwitchWindow));
	assert!(fail(&mut s, host, ConnectReason::Explicit));

	s.set_host_quiet("me@desk", false);
	s.settings.host_notices = false;
	assert!(!fail(&mut s, host, ConnectReason::SwitchWindow));
	assert!(fail(&mut s, host, ConnectReason::Explicit));
}

/// A given-up attempt's thread runs on: none of its news may reach the host
/// that took the slot since, nor the same host once it connects afresh.
#[test]
#[cfg(desktop)]
fn news_of_a_given_up_attempt_reaches_no_later_one() {
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/"), true);
	let news = |host, attempt| {
		let name = String::from("old");
		let unknown = || Err(ConnectError::UnknownHost { fingerprint: String::from("SHA256:old") });
		let failed = || Err(ConnectError::Protocol(String::from("old")));
		[
			Attempt::Finished { host, attempt, reason: ConnectReason::Explicit, result: unknown() },
			Attempt::Finished { host, attempt, reason: ConnectReason::Explicit, result: failed() },
			Attempt::Paired { host, attempt, result: failed(), name },
			Attempt::Resuming { host, by: Waker::Attempt(attempt) },
			Attempt::Gone { host, by: Waker::Attempt(attempt) },
		]
	};
	let first = s.stage_host("me@first").expect("a host");
	let (_, given_up) = s.begin_attempt(first).expect("an attempt");
	s.detach_host(first);
	let second = s.stage_host("me@second").expect("a host");
	assert_eq!(second, first, "the slot is taken again");
	let (_, retried) = s.begin_attempt(second).expect("an attempt");
	let (_, current) = s.begin_attempt(second).expect("another attempt");
	s.out.toasts.clear();
	for old in [given_up, retried] {
		for attempt in news(second, old) {
			s.daemon.attempts.tx.send(attempt).expect("sent");
			s.poll_attempts();
			let state = s.host(second).map(|h| h.link.state.clone());
			assert_eq!(state, Some(HostState::Connecting));
		}
	}
	assert!(s.out.toasts.is_empty(), "nothing is said about it");

	let [verify, ..] = news(second, current);
	s.daemon.attempts.tx.send(verify).expect("sent");
	s.poll_attempts();
	assert_eq!(
		s.host(second).expect("the host").link.state,
		HostState::Verify(String::from("SHA256:old")),
		"its own attempt still counts"
	);
}

/// A dropped link's lifecycle check may end after the host connected afresh
/// (to show another of its windows): it does not bring back what the old
/// link showed.
#[test]
#[cfg(desktop)]
fn a_lifecycle_check_overtaken_by_a_new_attempt_leaves_its_state() {
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/"), true);
	let id = s.stage_host("me@cloud").expect("a host");
	let host = s.host_mut(id).expect("the host");
	host.cloud_resume.in_flight = Some(host.attempt);
	host.link.state = host
		.cloud_resume
		.link_changed(LinkState::Reconnecting { attempt: 1, error: String::from("paused") });
	let hear = |s: &mut Session, news| {
		s.daemon.attempts.tx.send(news).expect("sent");
		s.poll_attempts();
		s.host(id).expect("the host").link.state.clone()
	};
	let by = Waker::Resume(host.attempt);
	assert_eq!(hear(&mut s, Attempt::Resuming { host: id, by }), HostState::Resuming);

	s.begin_attempt(id).expect("an attempt");
	assert_eq!(hear(&mut s, Attempt::Resuming { host: id, by }), HostState::Connecting);
	let ended = Attempt::Gone { host: id, by };
	assert_eq!(hear(&mut s, ended), HostState::Connecting);
	let resume = &s.host(id).expect("the host").cloud_resume;
	assert!(resume.in_flight.is_none(), "the next check may start");
}

/// A pairing refused before any key was challenged blames the code;
/// one refused after it (the code was taken, the login failed) or a
/// computer that never answered says what happened instead.
#[test]
fn a_pairing_failure_blames_the_code_only_when_the_host_took_no_key() {
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true);
	let denied = |stage| {
		ConnectError::Denied(Box::new(remote::Denial {
			user: Some(String::from("you")),
			keys: Vec::new(),
			tailscale: false,
			stage,
			reason: String::from("permission denied"),
		}))
	};
	let cases = [
		("you@one.example", denied(remote::DenialStage::Hello), "Your computer refused this code"),
		(
			"you@two.example",
			denied(remote::DenialStage::Session { user: Some(String::from("you")), why: None }),
			"Could not connect to ",
		),
		(
			"you@three.example",
			ConnectError::Unreachable(remote::Unreachable {
				ways:    Vec::new(),
				timeout: Some(Duration::from_secs(10)),
				why:     String::from("timed out"),
			}),
			"Could not connect to ",
		),
	];
	for (address, error, says) in cases {
		let host = s.stage_host(address).expect("a host");
		let name = String::from("studio");
		let attempt = s.host(host).expect("the host").attempt;
		s.daemon
			.attempts
			.tx
			.send(Attempt::Paired { host, attempt, result: Err(error), name })
			.expect("sent");
		s.out.toasts.clear();
		assert!(s.poll_attempts(), "{address}: the attempt landed");
		let toast = s.out.toasts.last().expect("a toast");
		assert!(toast.text.starts_with(says), "{address}: {:?}", toast.text);
		assert!(
			matches!(s.host(host).expect("the host").link.state, HostState::Failed(_)),
			"{address}"
		);
	}
}
