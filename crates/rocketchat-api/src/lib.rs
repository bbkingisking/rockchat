//! A Rocket.Chat client library: REST and realtime protocol, independent of any UI.
//!
//! Async, built on reqwest, so it needs a tokio runtime. Modules other than
//! `client` hold plain types with no networking, usable with any transport.

pub mod attachment;
pub mod auth;
pub mod avatar;
pub mod client;
pub mod ddp;
pub mod directory;
pub mod error;
pub mod link;
pub mod markup;
pub mod message;
pub mod notification;
pub mod realtime;
pub mod room;
pub mod server;
mod timestamp;
pub mod tls;
pub mod user;

// The names most callers need, reachable as `rocketchat_api::Client` etc.
pub use client::{Client, Session};
pub use error::Error;
pub use realtime::{Events, Realtime};
