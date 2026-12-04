//! Динамические наборы инструментов (`list_toolsets`, `enable_toolset`, `disable_toolset`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use regru_api::spec::{AccessLevel, operations};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

use crate::error::ToolError;
use crate::registry::{ToolKind, ToolRegistry, access_hint};
use crate::toolsets::{available_toolsets, normalize_toolsets};

pub const LIST_TOOLSETS_TOOL: &str = "list_toolsets";
pub const ENABLE_TOOLSET_TOOL: &str = "enable_toolset";
pub const DISABLE_TOOLSET_TOOL: &str = "disable_toolset";
const EXAMPLES: usize = 4;

fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    }
}

fn toolset_schema(verb: &str) -> JsonObject {
    object(json!({
        "type": "object",
        "properties": {
            "toolset": {
                "type": "string",
                "description": format!(
                    "Toolset to {verb} (slug from `{LIST_TOOLSETS_TOOL}`). Multiple toolsets can be comma-separated."
                )
            }
        },
        "required": ["toolset"],
        "additionalProperties": false
    }))
}

fn annotated(name: &'static str, title: &str, description: String, schema: JsonObject) -> Tool {
    let mut tool = Tool::new(name, description, Arc::new(schema));
    tool.title = Some(title.to_owned());
    tool.annotations = Some(
        ToolAnnotations::with_title(title)
            .read_only(true)
            .open_world(false),
    );
    tool
}

pub fn list_toolsets_tool() -> Tool {
    annotated(
        LIST_TOOLSETS_TOOL,
        "List toolsets",
        format!(
            "List the REG.RU API toolsets of this server. Enable a toolset with `{ENABLE_TOOLSET_TOOL}` before using its tools.\n\nAccess: read-only."
        ),
        object(json!({"type": "object", "properties": {}, "additionalProperties": false})),
    )
}

pub fn enable_toolset_tool() -> Tool {
    annotated(
        ENABLE_TOOLSET_TOOL,
        "Enable a toolset",
        "Load the tools of a toolset and notify the client that the tool list changed.\n\nAccess: read-only.".to_owned(),
        toolset_schema("enable"),
    )
}

pub fn disable_toolset_tool() -> Tool {
    annotated(
        DISABLE_TOOLSET_TOOL,
        "Disable a toolset",
        "Unload the tools of a toolset.\n\nAccess: read-only.".to_owned(),
        toolset_schema("disable"),
    )
}

fn tools_by_toolset(registry: &ToolRegistry) -> BTreeMap<&'static str, Vec<&'static str>> {
    let mut map: BTreeMap<&'static str, Vec<&'static str>> = BTreeMap::new();
    for op in operations() {
        if registry.max_access().allows(op.access) {
            map.entry(op.toolset).or_default().push(op.tool_name);
        }
    }
    map
}

pub fn list(args: &JsonObject, registry: &ToolRegistry) -> Result<String, ToolError> {
    if let Some(key) = args.keys().next() {
        return Err(ToolError::new(format!(
            "unknown argument `{key}`; `{LIST_TOOLSETS_TOOL}` takes no arguments"
        )));
    }
    let available = tools_by_toolset(registry);
    let mut hidden_total = 0;
    let toolsets: Vec<Value> = available_toolsets()
        .into_iter()
        .map(|toolset| {
            let names = available.get(toolset.slug).cloned().unwrap_or_default();
            let mut entry = Map::new();
            entry.insert("toolset".into(), json!(toolset.slug));
            entry.insert("description".into(), json!(toolset.description));
            entry.insert("tools".into(), json!(names.len()));
            entry.insert(
                "examples".into(),
                json!(names.iter().take(EXAMPLES).collect::<Vec<_>>()),
            );
            let hidden = operations()
                .iter()
                .filter(|op| op.toolset == toolset.slug && !registry.max_access().allows(op.access))
                .count();
            if hidden > 0 {
                hidden_total += hidden;
                entry.insert("above_access_level".into(), json!(hidden));
            }
            entry.insert(
                "enabled".into(),
                json!(registry.toolset_enabled(toolset.slug)),
            );
            Value::Object(entry)
        })
        .collect();
    let mut out = Map::new();
    out.insert("toolsets".into(), Value::Array(toolsets));
    let mut note = format!(
        "Enable a toolset with `{ENABLE_TOOLSET_TOOL}` to load its tools. `api_search` and `api_request` are always available."
    );
    if hidden_total > 0 {
        let level = match registry.max_access() {
            AccessLevel::Read => AccessLevel::Write,
            _ => AccessLevel::Destructive,
        };
        note.push_str(&format!(
            " `above_access_level` counts operations above the server's access level; ask the user to {}.",
            access_hint(level)
        ));
    }
    out.insert("note".into(), json!(note));
    Ok(Value::Object(out).to_string())
}

fn parse_toolsets(args: &JsonObject) -> Result<Vec<String>, ToolError> {
    if let Some(key) = args.keys().find(|key| key.as_str() != "toolset") {
        return Err(ToolError::new(format!(
            "unknown argument `{key}`; the only argument is `toolset`"
        )));
    }
    let raw = match args.get("toolset") {
        Some(Value::String(text)) => text,
        None | Some(Value::Null) => {
            return Err(ToolError::new(format!(
                "missing required argument `toolset`; see `{LIST_TOOLSETS_TOOL}` for the slugs"
            )));
        }
        Some(_) => return Err(ToolError::new("argument `toolset` must be a string")),
    };
    let names: Vec<&str> = raw.split(',').collect();
    let toolsets = normalize_toolsets(&names).map_err(ToolError::new)?;
    if toolsets.is_empty() {
        return Err(ToolError::new(format!(
            "argument `toolset` is empty; see `{LIST_TOOLSETS_TOOL}` for the slugs"
        )));
    }
    Ok(toolsets)
}

fn toolset_tools(registry: &ToolRegistry) -> BTreeSet<String> {
    registry
        .iter()
        .filter(|tool| matches!(tool.kind, ToolKind::Operation(_)))
        .map(|tool| tool.tool.name.to_string())
        .collect()
}

#[derive(Debug)]
pub struct Toggle {
    pub registry: Option<ToolRegistry>,
    pub text: String,
}

pub fn toggle(
    current: &ToolRegistry,
    args: &JsonObject,
    enable: bool,
) -> Result<Toggle, ToolError> {
    let requested = parse_toolsets(args)?;
    let mut enabled: Vec<String> = current.enabled_toolsets().to_vec();
    let mut changed_sets = Vec::new();
    let mut unchanged_sets = Vec::new();
    for slug in requested {
        let present = enabled.contains(&slug);
        if present == enable {
            unchanged_sets.push(slug);
        } else {
            if enable {
                enabled.push(slug.clone());
            } else {
                enabled.retain(|name| name != &slug);
            }
            changed_sets.push(slug);
        }
    }

    let next = if changed_sets.is_empty() {
        None
    } else {
        Some(current.with_toolsets(&enabled).map_err(ToolError::new)?)
    };
    let before = toolset_tools(current);
    let after = next
        .as_ref()
        .map(toolset_tools)
        .unwrap_or_else(|| before.clone());
    let (diff_key, diff): (&str, Vec<&String>) = if enable {
        ("added_tools", after.difference(&before).collect())
    } else {
        ("removed_tools", before.difference(&after).collect())
    };

    let mut out = Map::new();
    let (changed_key, unchanged_key) = if enable {
        ("enabled", "already_enabled")
    } else {
        ("disabled", "not_enabled")
    };
    out.insert(changed_key.into(), json!(changed_sets));
    if !unchanged_sets.is_empty() {
        out.insert(unchanged_key.into(), json!(unchanged_sets));
    }
    out.insert(diff_key.into(), json!(diff));
    out.insert("enabled_toolsets".into(), json!(enabled));
    Ok(Toggle {
        registry: next,
        text: Value::Object(out).to_string(),
    })
}
