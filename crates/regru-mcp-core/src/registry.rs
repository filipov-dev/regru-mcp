//! Реестр MCP-инструментов сервера `regru-mcp`.

use std::collections::HashMap;
use std::sync::Arc;

use regru_api::spec::{AccessLevel, Api, OperationDef, find, operations};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::Value;

use crate::ServerOptions;
use crate::api_request::{API_REQUEST_TOOL, api_request_tool};
use crate::api_search::{API_SEARCH_TOOL, api_search_tool};
use crate::dynamic_toolsets::{
    ENABLE_TOOLSET_TOOL, disable_toolset_tool, enable_toolset_tool, list_toolsets_tool,
};
use crate::jq::{JQ_ARG, add_jq_argument};
use crate::request::{SAVE_TO_ARG, add_save_to_argument};
use crate::toolsets::{effective_toolsets, normalize_toolsets};

pub const SETTINGS_PLACE: &str = "for the server's profile (`regru-mcp ui`)";

#[derive(Debug, Clone, Copy)]
pub enum ToolKind {
    Operation(&'static OperationDef),
    ApiRequest,
    ApiSearch,
    ListToolsets,
    EnableToolset,
    DisableToolset,
}

#[derive(Debug, Clone)]
pub struct RegisteredTool {
    pub tool: Tool,
    pub kind: ToolKind,
    pub access: AccessLevel,
}

#[derive(Debug, Clone)]
pub struct ToolRegistry {
    tools: Vec<RegisteredTool>,
    index: HashMap<String, usize>,
    toolsets: Vec<String>,
    max_access: AccessLevel,
    dynamic: bool,
}

impl ToolRegistry {
    pub fn new(options: &ServerOptions) -> Result<Self, String> {
        let selected = match &options.toolsets {
            Some(names) => Some(normalize_toolsets(names)?),
            None => None,
        };
        let toolsets = if options.dynamic_toolsets {
            selected.unwrap_or_default()
        } else {
            effective_toolsets(selected.as_deref())
        };
        Self {
            tools: Vec::new(),
            index: HashMap::new(),
            toolsets,
            max_access: options.max_access,
            dynamic: options.dynamic_toolsets,
        }
        .populate()
    }

    pub fn with_toolsets(&self, toolsets: &[String]) -> Result<Self, String> {
        let toolsets = normalize_toolsets(toolsets)?;
        Self {
            tools: Vec::new(),
            index: HashMap::new(),
            toolsets: if self.dynamic {
                toolsets
            } else {
                effective_toolsets(Some(&toolsets))
            },
            max_access: self.max_access,
            dynamic: self.dynamic,
        }
        .populate()
    }

    fn populate(self) -> Result<Self, String> {
        let mut registry = self;
        let max_access = registry.max_access;
        for op in operations() {
            if registry.operation_enabled(op) {
                let tool = operation_tool(op)?;
                registry.push(RegisteredTool {
                    tool,
                    kind: ToolKind::Operation(op),
                    access: op.access,
                });
            }
        }
        for name in [API_REQUEST_TOOL, API_SEARCH_TOOL] {
            if find(name).is_some() {
                return Err(format!(
                    "operation `{name}` clashes with the built-in tool of the same name"
                ));
            }
        }
        registry.push(RegisteredTool {
            tool: api_request_tool(max_access),
            kind: ToolKind::ApiRequest,
            access: max_access,
        });
        registry.push(RegisteredTool {
            tool: api_search_tool(),
            kind: ToolKind::ApiSearch,
            access: AccessLevel::Read,
        });
        if registry.dynamic {
            for (tool, kind) in [
                (list_toolsets_tool(), ToolKind::ListToolsets),
                (enable_toolset_tool(), ToolKind::EnableToolset),
                (disable_toolset_tool(), ToolKind::DisableToolset),
            ] {
                registry.push(RegisteredTool {
                    tool,
                    kind,
                    access: AccessLevel::Read,
                });
            }
        }
        Ok(registry)
    }

    fn operation_enabled(&self, op: &OperationDef) -> bool {
        self.max_access.allows(op.access) && self.toolset_enabled(op.toolset)
    }

    pub fn toolset_enabled(&self, slug: &str) -> bool {
        self.toolsets.iter().any(|name| name == slug)
    }

    pub fn enabled_toolsets(&self) -> &[String] {
        &self.toolsets
    }

    pub fn max_access(&self) -> AccessLevel {
        self.max_access
    }

    pub fn is_dynamic(&self) -> bool {
        self.dynamic
    }

    fn push(&mut self, tool: RegisteredTool) {
        self.index
            .insert(tool.tool.name.to_string(), self.tools.len());
        self.tools.push(tool);
    }

    pub fn iter(&self) -> impl Iterator<Item = &RegisteredTool> {
        self.tools.iter()
    }

    pub fn tools(&self) -> Vec<Tool> {
        self.tools.iter().map(|t| t.tool.clone()).collect()
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&RegisteredTool> {
        self.index.get(name).and_then(|&i| self.tools.get(i))
    }

    pub fn unavailable_reason(&self, name: &str) -> Option<String> {
        if self.get(name).is_some() {
            return None;
        }
        let op = find(name)?;
        if !self.max_access.allows(op.access) {
            return Some(format!(
                "tool `{name}` is disabled: it {} and the server runs with {} access. Ask the \
                 user to {} if this is intended",
                access_verb(op.access),
                access_name(self.max_access),
                access_hint(op.access),
            ));
        }
        if !self.toolset_enabled(op.toolset) {
            if self.dynamic {
                return Some(format!(
                    "tool `{name}` belongs to toolset `{slug}`, which is not enabled: call \
                     `{ENABLE_TOOLSET_TOOL}` with `toolset: \"{slug}\"` first, or call the same \
                     operation with `api_request` (api `{api}`, path `{path}`)",
                    slug = op.toolset,
                    api = op.api.as_str(),
                    path = op.path,
                ));
            }
            return Some(format!(
                "tool `{name}` belongs to toolset `{}`, which is not enabled (enabled: {}): call \
                 the same operation with `api_request` (api `{}`, path `{}`), or ask the user to \
                 enable the toolset {}",
                op.toolset,
                self.toolsets.join(", "),
                op.api.as_str(),
                op.path,
                settings_change(),
            ));
        }
        None
    }
}

pub fn operation_tool(op: &'static OperationDef) -> Result<Tool, String> {
    let mut schema: JsonObject = serde_json::from_str(op.input_schema)
        .map_err(|err| format!("{}: invalid input schema: {err}", op.tool_name))?;
    for reserved in [JQ_ARG, SAVE_TO_ARG] {
        if schema
            .get("properties")
            .and_then(|properties| properties.get(reserved))
            .is_some()
        {
            return Err(format!(
                "{}: parameter `{reserved}` clashes with the built-in argument",
                op.tool_name
            ));
        }
    }
    add_jq_argument(&mut schema);
    add_save_to_argument(&mut schema);

    let summary = op.summary.trim();
    let mut description = summary.to_owned();
    let details = op.description.trim();
    if !details.is_empty() && details != summary {
        if !description.is_empty() {
            description.push_str("\n\n");
        }
        description.push_str(details);
    }
    match op.api {
        Api::CloudVps => description.push_str("\n\nContour: CloudVPS (api.cloudvps.reg.ru)."),
        Api::RegRu2 => description.push_str(
            "\n\nContour: REG.API v2 (api.reg.ru). Credentials are added by the server; never pass them in arguments.",
        ),
    }
    description.push_str("\n\nAccess: ");
    description.push_str(match op.access {
        AccessLevel::Read => "read-only.",
        AccessLevel::Write => "write (creates or changes data).",
        AccessLevel::Destructive => "destructive (irreversible changes or deletion).",
    });
    if op.confirm {
        description.push_str(
            " Requires `confirm: true`: ask the user first; without it nothing is executed.",
        );
    }
    if op.requires_presence() {
        description.push_str(
            " Requires out-of-agent owner confirmation (Touch ID / macOS password) before sending.",
        );
    }

    let mut tool = Tool::new(op.tool_name, description, Arc::new(schema));
    tool.title = Some(op.tool_name.to_owned());
    let ann = ToolAnnotations::with_title(op.tool_name).open_world(true);
    tool.annotations = Some(match op.access {
        AccessLevel::Read => ann.read_only(true).destructive(false),
        AccessLevel::Write => ann.read_only(false).destructive(false),
        AccessLevel::Destructive => ann.read_only(false).destructive(true),
    });
    Ok(tool)
}

pub fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    }
}

pub fn access_name(level: AccessLevel) -> &'static str {
    level.as_str()
}

pub fn access_verb(level: AccessLevel) -> &'static str {
    match level {
        AccessLevel::Read => "reads data",
        AccessLevel::Write => "creates or changes data",
        AccessLevel::Destructive => "performs irreversible changes or deletion",
    }
}

pub fn access_hint(level: AccessLevel) -> String {
    format!("allow `{}` access", access_name(level))
}

pub fn settings_change() -> String {
    format!("in settings ({SETTINGS_PLACE})")
}
