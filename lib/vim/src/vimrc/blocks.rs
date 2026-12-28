//! Track unsupported scopes, not their truth values. A missing or mismatched
//! terminator leaves the scope closed to imports for the rest of the file.

#[derive(Default)]
pub(super) struct Blocks<'a> {
	ends: Vec<&'static str>,
	// Heredoc and text-command bodies are opaque, even to block matching.
	text: Option<(&'a str, &'a str)>,
}

impl<'a> Blocks<'a> {
	pub(super) fn skip(&mut self, raw: &'a str, line: &'a str) -> bool {
		if let Some((end, indent)) = self.text {
			if raw == end || raw.strip_prefix(indent) == Some(end) {
				self.text = None;
			}
			return true;
		}
		if line.is_empty() || line.starts_with('"') {
			return false;
		}

		// A separator can hide an opener. Never import a fragment, or let
		// something like `echo "x|endif"` close an enclosing block.
		let nested = !self.ends.is_empty();
		let standalone = !line.starts_with('\\') && !line.contains('|');
		for part in line.trim_start_matches('\\').split('|') {
			let (cmd, args) = command(part);
			if let Some((end, trim)) = heredoc(cmd, args) {
				let indent = if trim {
					&raw[..raw.len() - raw.trim_start().len()]
				} else {
					""
				};
				self.text = Some((end, indent));
				return true;
			}
			let end = match cmd {
				"if" => "endif",
				"else" | "elseif" | "el" | "elsei" if self.ends.last() != Some(&"endif") => "endif",
				"for" => "endfor",
				"wh" | "whi" | "whil" | "while" => "endwhile",
				"try" => "endtry",
				"catch" | "finally" if self.ends.last() != Some(&"endtry") => "endtry",
				"fu" | "fun" | "func" | "funct" | "functi" | "functio" | "function" => "endfunction",
				"def" => "enddef",
				"class" => "endclass",
				"interface" => "endinterface",
				"enum" => "endenum",
				"aug" | "augr" | "augro" | "augrou" | "augroup" => {
					if args
						.split_ascii_whitespace()
						.next()
						.is_some_and(|s| s.eq_ignore_ascii_case("END"))
					{
						if standalone && self.ends.last() == Some(&"augroup") {
							self.ends.pop();
						}
						continue;
					}
					"augroup"
				},
				"vim9script" | "finish" | "loadkeymap" if !nested => "EOF",
				"" | "au" | "autocmd" | "command" | "let" | "var" | "const" | "final"
					if part.trim_end().ends_with('{') =>
				{
					"}"
				},
				_ => {
					if (standalone || (cmd == "}" && line.starts_with('\\')))
						&& (args.is_empty() || args.starts_with('"'))
						&& let Some(end) = self.ends.last()
						&& closes(cmd, end)
					{
						self.ends.pop();
					}
					continue;
				},
			};
			self.ends.push(end);
		}
		nested || !self.ends.is_empty()
	}
}

fn closes(cmd: &str, end: &str) -> bool {
	let min = match end {
		"endif" => 2,
		"endfunction" | "endwhile" | "endtry" => 4,
		"endfor" => 5,
		"EOF" => return false,
		_ => end.len(),
	};
	cmd.len() >= min && end.starts_with(cmd)
}

// Only for recognizing boundaries. Importing still requires the exact,
// unmodified directive. `if(...)` and `function!` need no separating space.
fn command(mut line: &str) -> (&str, &str) {
	loop {
		line = line.trim_start_matches([' ', '\t', ':']);
		let suffix = line.strip_prefix("vim9").unwrap_or(line);
		let rest = suffix.trim_start_matches(|c: char| c.is_ascii_alphabetic() || c == '}');
		let cmd = &line[..line.len() - rest.len()];
		let args = rest.trim_start_matches('!').trim_start();
		match cmd {
			"sil" | "sile" | "silen" | "silent" | "noautocmd" | "keepjumps" | "sandbox"
			| "verbose" | "debug" | "legacy" | "vim9cmd" | "export" | "abstract" | "static" => line = args,
			_ => return (cmd, args),
		}
	}
}

fn heredoc<'a>(cmd: &str, args: &'a str) -> Option<(&'a str, bool)> {
	if args.is_empty() && matches!(cmd, "a" | "append" | "i" | "insert" | "c" | "change") {
		return Some((".", false));
	}
	let markers = match cmd {
		"let" | "var" | "const" | "final" => args.split_once("=<<")?.1,
		"py" | "python" => args
			.strip_prefix('3')
			.unwrap_or(args)
			.trim_start()
			.strip_prefix("<<")?,
		"lua" | "pyx" | "pythonx" | "perl" | "ruby" | "tcl" | "mzscheme" => {
			args.strip_prefix("<<")?
		},
		_ => return None,
	};
	let mut trim = false;
	for word in markers.split_ascii_whitespace() {
		match word {
			"trim" => trim = true,
			"eval" => {},
			end => return Some((end, trim)),
		}
	}
	Some((".", trim))
}
