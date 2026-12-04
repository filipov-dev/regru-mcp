//! Транспортно-независимое ядро MCP-сервера REG.RU.

pub mod api_request;
pub mod api_search;
pub mod dynamic_toolsets;
pub mod error;
pub mod files;
pub mod jq;
pub mod presence;
pub mod redact;
pub mod registry;
pub mod request;
pub mod server;
pub mod toolsets;

pub use error::ToolError;
pub use files::{FilePolicy, FilePolicyError};
pub use jq::JqRunner;
pub use presence::{
    FakePresence, Presence, PresenceError, UnavailablePresence, format_presence_reason,
};
pub use registry::{RegisteredTool, ToolKind, ToolRegistry, access_name};
pub use regru_api;
pub use server::{RegRuServer, SERVER_NAME};
pub use toolsets::{
    ALL_TOOLSETS, Toolset, available_toolsets, effective_toolsets, normalize_toolsets,
};

use regru_api::AccessLevel;

#[derive(Debug, Clone)]
pub struct ServerOptions {
    pub max_access: AccessLevel,
    pub toolsets: Option<Vec<String>>,
    pub dynamic_toolsets: bool,
    pub jq: JqRunner,
    pub profile: Option<String>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            max_access: AccessLevel::Read,
            toolsets: None,
            dynamic_toolsets: false,
            jq: JqRunner::default(),
            profile: None,
        }
    }
}
