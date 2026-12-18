//! Codex CLI integration over `codex app-server --stdio` (JSON-RPC 2.0).

pub mod client;
pub mod convert;
pub mod manager;

pub use client::{
    CODEX_AUTH_REQUIRED_MESSAGE, CODEX_INCOMPATIBLE_PROTOCOL_MESSAGE, CODEX_MISSING_BINARY_MESSAGE,
    CODEX_SESSION_PREFIX, CodexClient, CodexConfig, CodexExitHandler, CodexIncoming,
    CodexIncomingHandler, build_codex_app_server_args, resolve_codex_binary,
};
pub use manager::CodexManager;
