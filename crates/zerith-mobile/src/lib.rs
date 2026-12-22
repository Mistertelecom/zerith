//! Zerith Mobile backend (PC side).
//!
//! `zerith mobile serve` starts:
//! - a loopback-only HTTP API (`127.0.0.1:8787` by default) implementing every
//!   `/v1/*` route of `docs/mobile-protocol.md` ([`api`], [`server`]);
//! - the real Zerith runtime for turns — Store/SQLite, providers/accounts/OAuth
//!   from the desktop wiring, tools, MCP, skills, plugins, policy, guards,
//!   approvals, questions, steering and cancellation ([`engine`], [`hub`]);
//! - an outbound gateway connector: long-poll `/agent/poll`, concurrent
//!   command execution, `/agent/respond`, and ordered event publication to
//!   `/agent/events` ([`gateway`]).
//!
//! The crate is a library so the HTTP/SSE surface and the connector can be
//! integration-tested against a scripted executor and a fake gateway, without
//! ever calling a real model.

pub mod api;
pub mod config;
pub mod engine;
pub mod extensions;
pub mod gateway;
pub mod http;
pub mod hub;
pub mod library;
pub mod pairing;
pub mod server;
pub mod types;
pub mod util;
pub mod voice;
pub mod wire;

pub use config::{MobileConfig, DEFAULT_BIND};
pub use engine::{ExecOutcome, RuntimeExecutor, TurnExecutor, TurnIo, TurnJob};
pub use hub::{MobileHub, TurnObserver};
pub use server::MobileServer;
