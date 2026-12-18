//! Networking layer for MediaHub: `reqwest` (rustls), Netscape cookie jar loading
//! retry/backoff policy, and the default [`mh_types::HostServices`] implementatio
pub mod client;
pub mod cookies;

pub use client::{NetClient, NetConfig, NetHost};
pub use cookies::{CookieEntry, CookieJar};
