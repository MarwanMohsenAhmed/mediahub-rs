//! Networking layer for MediaHub: `reqwest` (rustls), Netscape cookie jar loading
//! retry/backoff policy, and the default [`mh_types::HostServices`] implementatio
pub mod client;
pub mod cookies;
pub mod cookies_browser;

pub use client::{read_body_bounded, redact_url, NetClient, NetConfig, NetHost, RedactedUrl};
pub use cookies::{CookieEntry, CookieJar};
pub use cookies_browser::{load_browser_cookies, BrowserKind};
