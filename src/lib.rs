//! tailbus: direct messages between AI agents, queued until they're read.
//! A bus on each machine carries messages between its agents, and between
//! machines on a tailnet. `main` names the
//! program and its networks through `config::App`, then runs `cli::main`.

mod alert;
mod ask;
mod attach;
mod auth;
mod bus;
mod call;
pub mod cli;
pub mod config;
mod daemon;
mod door;
mod format;
mod headless;
mod hook;
mod keepout;
mod launch;
mod local;
mod mcp;
mod native;
mod net;
pub mod network;
mod permission;
mod proto;
mod refresh;
mod setup;
mod store;
mod team;
mod usage;
mod util;
mod wrap;
