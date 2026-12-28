//! Real-console regression for small-buffer Windows terminal reads.
#![cfg(windows)]

use std::{
	io,
	process::Command,
	time::{Duration, Instant},
};

use tern_sdk::term::{Terminal, Tty};
use windows_sys::{
	Win32::{
		Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE},
		Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
		System::Console::{
			AllocConsole, FreeConsole, GetStdHandle, INPUT_RECORD, KEY_EVENT, STD_INPUT_HANDLE,
			STD_OUTPUT_HANDLE, SetStdHandle, WriteConsoleInputW,
		},
	},
	core::{PCWSTR, w},
};

const TEST_NAME: &str = "windows_console_reads_small_buffers";

struct Console {
	input:   HANDLE,
	output:  HANDLE,
	old_in:  HANDLE,
	old_out: HANDLE,
}

fn open_device(name: PCWSTR) -> Option<HANDLE> {
	// SAFETY: `name` is a static NUL-terminated wide string; null security and
	// template arguments are accepted for a console device.
	let handle = unsafe {
		CreateFileW(
			name,
			GENERIC_READ | GENERIC_WRITE,
			FILE_SHARE_READ | FILE_SHARE_WRITE,
			std::ptr::null(),
			OPEN_EXISTING,
			0,
			std::ptr::null_mut(),
		)
	};
	(!handle.is_null() && handle != INVALID_HANDLE_VALUE).then_some(handle)
}

impl Console {
	fn open() -> io::Result<Self> {
		let (input, output) = if let (Some(input), Some(output)) =
			(open_device(w!("CONIN$")), open_device(w!("CONOUT$")))
		{
			(input, output)
		} else {
			// SAFETY: detaching an inherited console, then creating one
			// for this isolated child test process.
			unsafe {
				FreeConsole();
				if AllocConsole() == 0 {
					return Err(io::Error::last_os_error());
				}
			}
			let input =
				open_device(w!("CONIN$")).ok_or_else(|| io::Error::other("cannot open CONIN$"))?;
			let output =
				open_device(w!("CONOUT$")).ok_or_else(|| io::Error::other("cannot open CONOUT$"))?;
			(input, output)
		};
		// SAFETY: standard handle IDs have no pointer preconditions.
		let (old_in, old_out) =
			unsafe { (GetStdHandle(STD_INPUT_HANDLE), GetStdHandle(STD_OUTPUT_HANDLE)) };
		// SAFETY: the opened console handles remain alive until `Drop`.
		let set = unsafe {
			SetStdHandle(STD_INPUT_HANDLE, input) != 0 && SetStdHandle(STD_OUTPUT_HANDLE, output) != 0
		};
		if !set {
			let error = io::Error::last_os_error();
			// SAFETY: both handles are owned by this guard.
			unsafe {
				CloseHandle(input);
				CloseHandle(output);
			}
			return Err(error);
		}
		Ok(Self { input, output, old_in, old_out })
	}
}

impl Drop for Console {
	fn drop(&mut self) {
		// SAFETY: restore the handles that were present before `open`, then
		// close the console handles owned by this guard.
		unsafe {
			SetStdHandle(STD_INPUT_HANDLE, self.old_in);
			SetStdHandle(STD_OUTPUT_HANDLE, self.old_out);
			CloseHandle(self.input);
			CloseHandle(self.output);
		}
	}
}

fn queue_key(input: HANDLE, text: &str) -> io::Result<()> {
	let records: Vec<INPUT_RECORD> = text
		.encode_utf16()
		.map(|unit| {
			let mut record = INPUT_RECORD { EventType: KEY_EVENT as u16, ..Default::default() };
			// `EventType` selects the `KeyEvent` union member.
			record.Event.KeyEvent.bKeyDown = 1;
			record.Event.KeyEvent.wRepeatCount = 1;
			record.Event.KeyEvent.uChar.UnicodeChar = unit;
			record
		})
		.collect();
	let mut written = 0u32;
	// SAFETY: `input` is a live console input handle and `records` is valid
	// for the call.
	let ok = unsafe {
		WriteConsoleInputW(
			input,
			records.as_ptr(),
			u32::try_from(records.len()).unwrap_or(u32::MAX),
			&mut written,
		)
	};
	if ok == 0 {
		return Err(io::Error::last_os_error());
	}
	if written != u32::try_from(records.len()).unwrap_or(u32::MAX) {
		return Err(io::Error::other("console did not queue every key event"));
	}
	Ok(())
}

fn read_text(tty: &mut Tty, expected: &str) -> io::Result<Vec<u8>> {
	let expected = expected.as_bytes();
	let deadline = Instant::now() + Duration::from_secs(5);
	let mut got = Vec::new();
	while got.len() < expected.len() {
		if Instant::now() >= deadline {
			return Err(io::Error::new(
				io::ErrorKind::TimedOut,
				format!("read {got:?}, expected {expected:?}"),
			));
		}
		let mut byte = [0u8; 1];
		match tty.read(&mut byte, Some(Duration::from_millis(200)))? {
			Some(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "console closed")),
			Some(n) => got.extend_from_slice(&byte[..n]),
			None => {},
		}
	}
	Ok(got)
}

fn run_console_test() -> io::Result<()> {
	let console = Console::open()?;
	let mut tty = Tty::open()?;
	queue_key(console.input, "中")?;
	let empty = tty.read(&mut [], Some(Duration::from_millis(50)))?;
	if empty.is_some() {
		return Err(io::Error::other("empty buffer consumed console input"));
	}
	let got = read_text(&mut tty, "中")?;
	if got != "中".as_bytes() {
		return Err(io::Error::other(format!("中 read as {got:?}")));
	}
	queue_key(console.input, "😀")?;
	let got = read_text(&mut tty, "😀")?;
	if got != "😀".as_bytes() {
		return Err(io::Error::other(format!("😀 read as {got:?}")));
	}
	Ok(())
}

#[test]
fn windows_console_reads_small_buffers() {
	if std::env::var_os("TERN_CONSOLE_CHILD").is_some() {
		let result = std::env::var_os("TERN_CONSOLE_RESULT").expect("child result path");
		run_console_test().expect("real Windows console read");
		std::fs::write(result, b"ok").expect("write child result");
		return;
	}
	let result = std::env::temp_dir().join(format!("tern-console-{}.txt", std::process::id()));
	let _ = std::fs::remove_file(&result);
	let output = Command::new(std::env::current_exe().expect("current test executable"))
		.args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
		.env("TERN_CONSOLE_CHILD", "1")
		.env("TERN_CONSOLE_RESULT", &result)
		.output()
		.expect("spawn console child test");
	let reported = std::fs::read_to_string(&result).unwrap_or_default();
	let _ = std::fs::remove_file(&result);
	assert!(
		output.status.success() && reported.trim() == "ok",
		"console child failed: {}\nstdout: {}\nstderr: {}\nresult: {reported}",
		output.status,
		String::from_utf8_lossy(&output.stdout),
		String::from_utf8_lossy(&output.stderr),
	);
}
