//! Extensions for the native harness.
//!
//! - [`boxed`]: how a hook or an MCP server process starts: a cleared
//!   environment plus an allowlist, its own process group, the workspace
//!   as its folder, killed with whatever owns it.
//! - [`client`]: a JSON-RPC 2.0 client over a child's stdin and stdout
//!   (one JSON object per line): `initialize`, `tools/list`, `tools/call`.
//! - [`remote`]: the same over Streamable HTTP (and the older HTTP+SSE
//!   transport), for a server defined with `url`.
//! - [`hub`]: the configured servers as a [`govrun_tools::ToolSource`],
//!   started on first use, their tools offered as `mcp__<server>__<tool>`
//!   and every call gated as tool `mcp`.
//!
//! Only [`remote`] opens a network connection, and only to the one host a
//! server's `url` names.

pub mod boxed;
pub mod client;
pub mod hub;
mod local;
pub mod remote;

pub use boxed::{BoxSpec, Boxed, RunResult, run_once, run_until};
pub use client::{Client, RemoteTool, Rpc};
pub use hub::{Hub, ServerEntry, ServerStatus, TOOL_PREFIX, tool_name};
pub use remote::Remote;
