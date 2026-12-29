//! The proxy web pages load through ([`BrowserProxy`]), as the settings
//! spell it.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use stencil_encoding::percent;
use stencil_webview::WebProxy;
use url::{Host, Url};

/// An HTTP proxy's address
/// ([`Settings::browser_proxy`](super::Settings::browser_proxy)).
///
/// Reads `http://user:password@host:port`; the scheme, the credentials
/// (percent-encoded where they hold `@`, `:` or `/`) and the port (80) may
/// be left out. Writes the address it read, scheme and port always there.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BrowserProxy(WebProxy);

/// Why a text is no [`BrowserProxy`]: it is no `http` address, or one with
/// more than a proxy's (a path, a query, a password without a user).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not an HTTP proxy address (http://user:password@host:port)")]
pub struct NotProxy;

impl BrowserProxy {
	/// It as pages take it: of no realm, so they keep the stores they have.
	pub const fn web(&self) -> &WebProxy {
		&self.0
	}
}

impl FromStr for BrowserProxy {
	type Err = NotProxy;

	fn from_str(text: &str) -> Result<Self, NotProxy> {
		let text = text.trim();
		let url = if text.contains("://") {
			Url::parse(text)
		} else {
			Url::parse(&format!("http://{text}"))
		}
		.map_err(|_| NotProxy)?;
		let more = url.path() != "/" || url.query().is_some() || url.fragment().is_some();
		let nameless = url.username().is_empty() && url.password().is_some();
		if url.scheme() != "http" || more || nameless {
			return Err(NotProxy);
		}
		let host = match url.host().ok_or(NotProxy)? {
			Host::Domain(name) => name.to_owned(),
			Host::Ipv4(ip) => ip.to_string(),
			Host::Ipv6(ip) => ip.to_string(),
		};
		// NUL ends the strings the engines take.
		let decode = |text: &str| {
			percent::decode_str_strict(text)
				.filter(|text| !text.contains('\0'))
				.map(|text| text.into_owned())
				.ok_or(NotProxy)
		};
		Ok(Self(WebProxy {
			realm: None,
			host,
			port: url.port_or_known_default().ok_or(NotProxy)?,
			user: decode(url.username())?,
			password: decode(url.password().unwrap_or_default())?,
		}))
	}
}

impl TryFrom<String> for BrowserProxy {
	type Error = NotProxy;

	fn try_from(text: String) -> Result<Self, NotProxy> {
		text.parse()
	}
}

impl From<BrowserProxy> for String {
	fn from(proxy: BrowserProxy) -> Self {
		proxy.0.url()
	}
}

impl fmt::Display for BrowserProxy {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0.url())
	}
}

impl fmt::Debug for BrowserProxy {
	/// Without its credentials.
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.0.fmt(f)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::settings::Settings;

	fn read(text: &str) -> Option<String> {
		text
			.parse::<BrowserProxy>()
			.ok()
			.map(|proxy| proxy.to_string())
	}

	#[test]
	fn addresses_read_with_or_without_scheme_port_and_credentials() {
		for (typed, address) in [
			("http://127.0.0.1:7890", "http://127.0.0.1:7890"),
			(" 127.0.0.1:7890/ ", "http://127.0.0.1:7890"),
			("localhost:7890", "http://localhost:7890"),
			("HTTP://Proxy.Corp", "http://proxy.corp:80"),
			("http://[::1]:8080", "http://[::1]:8080"),
			("http://me@proxy.lan:3128", "http://me:@proxy.lan:3128"),
			("http://me:p%40ss@proxy.lan:3128", "http://me:p%40ss@proxy.lan:3128"),
		] {
			assert_eq!(read(typed).as_deref(), Some(address), "{typed}");
			assert_eq!(read(address).as_deref(), Some(address), "{address} reads back");
		}
		let proxy = "http://me:p%40ss@[::1]:3128"
			.parse::<BrowserProxy>()
			.expect("a proxy");
		let web = proxy.web();
		assert_eq!((web.host.as_str(), web.password.as_str()), ("::1", "p@ss"));
		assert!(!format!("{proxy:?}").contains("p@ss"), "logs leave the password out");
	}

	#[test]
	fn other_addresses_are_refused() {
		for typed in [
			"",
			"http://",
			"https://proxy.lan:443",
			"socks5://127.0.0.1:1080",
			"http://proxy.lan:99999",
			"http://proxy.lan/proxy.pac",
			"http://proxy.lan:80?x",
			"http://:secret@proxy.lan:80",
			"http://a%00b:c@proxy.lan:80",
			"two words",
		] {
			assert_eq!(read(typed), None, "{typed}");
		}
	}

	#[test]
	fn an_unreadable_saved_proxy_leaves_the_other_settings() {
		let load = |proxy: &str| -> Settings {
			Settings::parse(format!(r#"{{"browser_proxy":"{proxy}","font_size":15}}"#).as_bytes())
		};
		let settings = load("http://127.0.0.1:7890");
		assert_eq!(
			settings.browser_proxy.map(String::from).as_deref(),
			Some("http://127.0.0.1:7890")
		);
		let settings = load("socks5://127.0.0.1:1080");
		assert_eq!((settings.browser_proxy, settings.font_size), (None, 15));
	}
}
