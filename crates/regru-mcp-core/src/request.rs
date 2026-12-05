//! Сборка вызова REG.RU из аргументов MCP-инструмента.

use std::path::PathBuf;

use regru_api::encode_path_segment;
use regru_api::spec::{AccessLevel, Api, HttpMethod, OperationDef, ParamKind, ParamLocation};
use rmcp::model::JsonObject;
use serde_json::{Map, Value, json};

use crate::error::ToolError;
use crate::files::FilePolicy;
use crate::presence::format_presence_reason;

pub const SAVE_TO_ARG: &str = "save_to";
pub const CONFIRM_ARG: &str = "confirm";

const SAVE_TO_DESCRIPTION: &str = "Optional path of a new local file to save the JSON response \
    to instead of returning it (absolute, or relative to the server's working directory). The \
    directory must exist and be inside the directories allowed by the server; existing files \
    are never overwritten. The `jq` filter, if given, is applied first.";

pub fn add_save_to_argument(schema: &mut JsonObject) {
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        properties.insert(
            SAVE_TO_ARG.to_owned(),
            json!({"type": "string", "description": SAVE_TO_DESCRIPTION}),
        );
    }
}

pub fn take_save_to(
    args: &mut JsonObject,
    files: &FilePolicy,
) -> Result<Option<PathBuf>, ToolError> {
    match args.remove(SAVE_TO_ARG) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(path)) => files
            .check_write(&path)
            .map(Some)
            .map_err(|err| ToolError::new(format!("argument `{SAVE_TO_ARG}`: {err}"))),
        Some(_) => Err(ToolError::new(format!(
            "argument `{SAVE_TO_ARG}` must be a string with a file path"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Prepared {
    CloudVps {
        method: HttpMethod,
        path: String,
        query: Vec<(String, String)>,
        body: Option<Value>,
        access: AccessLevel,
    },
    RegRu2 {
        path: String,
        params: Map<String, Value>,
        access: AccessLevel,
        requires_presence: bool,
        presence_reason: Option<String>,
    },
}

impl Prepared {
    pub fn access(&self) -> AccessLevel {
        match self {
            Self::CloudVps { access, .. } | Self::RegRu2 { access, .. } => *access,
        }
    }
}

pub fn build_call(op: &'static OperationDef, args: &JsonObject) -> Result<Prepared, ToolError> {
    for key in args.keys() {
        let known = op.param(key).is_some() || (op.confirm && key == CONFIRM_ARG);
        if !known {
            let mut allowed: Vec<&str> = op.params.iter().map(|param| param.name).collect();
            if op.confirm {
                allowed.push(CONFIRM_ARG);
            }
            allowed.extend(["jq", SAVE_TO_ARG]);
            return Err(ToolError::new(format!(
                "unknown argument `{key}` for `{}`; allowed arguments: {}",
                op.tool_name,
                allowed
                    .iter()
                    .map(|name| format!("`{name}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    }

    if op.confirm {
        check_confirm(op.tool_name, args)?;
    }

    let mut path = op.path.to_owned();
    let mut query = Vec::new();
    let mut body_map = Map::new();

    for param in op.params {
        let raw_value = match args.get(param.name) {
            None | Some(Value::Null) => {
                if let Some(default_json) = param.default_json {
                    serde_json::from_str::<Value>(default_json).ok()
                } else if param.required {
                    return Err(ToolError::new(format!(
                        "missing required argument `{}` for `{}`",
                        param.name, op.tool_name
                    )));
                } else {
                    None
                }
            }
            Some(value) => Some(value.clone()),
        };

        let Some(value) = raw_value else {
            continue;
        };

        let coerced = coerce_param(param.name, param.kind, value, op.tool_name)?;
        match param.location {
            ParamLocation::Path => {
                let text = scalar_to_string(&coerced);
                if text.trim().is_empty() {
                    return Err(ToolError::new(format!(
                        "argument `{}` for `{}` must not be empty",
                        param.name, op.tool_name
                    )));
                }
                path = path.replace(&format!("{{{}}}", param.name), &encode_path_segment(&text));
            }
            ParamLocation::Query => {
                let text = scalar_to_string(&coerced);
                if !text.is_empty() {
                    query.push((param.name.to_owned(), text));
                }
            }
            ParamLocation::Body => {
                body_map.insert(param.name.to_owned(), coerced);
            }
        }
    }

    let payload_map = if let Some(template_raw) = op.body_template {
        let template: Value = serde_json::from_str(template_raw)
            .map_err(|err| ToolError::new(format!("invalid body template: {err}")))?;
        match apply_template(&template, &body_map) {
            Some(Value::Object(map)) => map,
            Some(other) => {
                let mut m = Map::new();
                m.insert("value".to_owned(), other);
                m
            }
            None => Map::new(),
        }
    } else {
        body_map
    };

    match op.api {
        Api::CloudVps => {
            if op.func == "cloudvps.create_ip"
                && !payload_map.contains_key("ipv4_count")
                && !payload_map.contains_key("ipv6_count")
            {
                return Err(ToolError::new(
                    "at least one of `ipv4_count` or `ipv6_count` is required for `cloudvps_create_ip`",
                ));
            }
            let body = if payload_map.is_empty() {
                None
            } else {
                Some(Value::Object(payload_map))
            };
            Ok(Prepared::CloudVps {
                method: op.method,
                path,
                query,
                body,
                access: op.access,
            })
        }
        Api::RegRu2 => {
            let requires_presence = op.requires_presence();
            let presence_reason = requires_presence
                .then(|| format_presence_reason(op.path.trim_start_matches('/'), &payload_map));
            Ok(Prepared::RegRu2 {
                path,
                params: payload_map,
                access: op.access,
                requires_presence,
                presence_reason,
            })
        }
    }
}

pub fn check_confirm(tool_name: &str, args: &JsonObject) -> Result<(), ToolError> {
    match args.get(CONFIRM_ARG) {
        Some(Value::Bool(true)) => Ok(()),
        _ => Err(ToolError::new(format!(
            "`{tool_name}` is a destructive operation; ask the user to confirm and pass \
             `confirm: true`"
        ))),
    }
}

fn coerce_param(
    name: &str,
    kind: ParamKind,
    value: Value,
    tool_name: &str,
) -> Result<Value, ToolError> {
    match kind {
        ParamKind::String => match value {
            Value::String(s) => Ok(Value::String(s)),
            Value::Number(n) => Ok(Value::String(n.to_string())),
            Value::Bool(b) => Ok(Value::String(b.to_string())),
            _ => Err(ToolError::new(format!(
                "argument `{name}` for `{tool_name}` must be a string"
            ))),
        },
        ParamKind::Integer => match value {
            Value::Number(n) if n.is_i64() || n.is_u64() => Ok(Value::Number(n)),
            Value::String(s) => s
                .trim()
                .parse::<i64>()
                .map(|n| Value::Number(n.into()))
                .map_err(|_| {
                    ToolError::new(format!(
                        "argument `{name}` for `{tool_name}` must be an integer"
                    ))
                }),
            _ => Err(ToolError::new(format!(
                "argument `{name}` for `{tool_name}` must be an integer"
            ))),
        },
        ParamKind::Boolean => match value {
            Value::Bool(b) => Ok(Value::Bool(b)),
            Value::String(s) if s == "true" => Ok(Value::Bool(true)),
            Value::String(s) if s == "false" => Ok(Value::Bool(false)),
            _ => Err(ToolError::new(format!(
                "argument `{name}` for `{tool_name}` must be a boolean"
            ))),
        },
        ParamKind::StringArray => match value {
            Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::String(s) => out.push(Value::String(s)),
                        Value::Number(n) => out.push(Value::String(n.to_string())),
                        _ => {
                            return Err(ToolError::new(format!(
                                "argument `{name}` for `{tool_name}` must be an array of strings"
                            )));
                        }
                    }
                }
                Ok(Value::Array(out))
            }
            _ => Err(ToolError::new(format!(
                "argument `{name}` for `{tool_name}` must be an array of strings"
            ))),
        },
        ParamKind::IntegerArray => match value {
            Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(coerce_param(name, ParamKind::Integer, item, tool_name)?);
                }
                Ok(Value::Array(out))
            }
            _ => Err(ToolError::new(format!(
                "argument `{name}` for `{tool_name}` must be an array of integers"
            ))),
        },
        ParamKind::StringOrInteger => match value {
            Value::String(_) => Ok(value),
            Value::Number(n) if n.is_i64() || n.is_u64() => Ok(Value::Number(n)),
            _ => Err(ToolError::new(format!(
                "argument `{name}` for `{tool_name}` must be a string or integer"
            ))),
        },
        ParamKind::Object => match value {
            Value::Object(_) => Ok(value),
            _ => Err(ToolError::new(format!(
                "argument `{name}` for `{tool_name}` must be an object"
            ))),
        },
        ParamKind::ObjectArray => match value {
            Value::Array(items) if items.iter().all(Value::is_object) => Ok(Value::Array(items)),
            _ => Err(ToolError::new(format!(
                "argument `{name}` for `{tool_name}` must be an array of objects"
            ))),
        },
    }
}

fn scalar_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

fn apply_template(template: &Value, body: &Map<String, Value>) -> Option<Value> {
    match template {
        Value::String(leaf) => body.get(leaf).cloned(),
        Value::Null => Some(Value::Null),
        Value::Bool(_) | Value::Number(_) => Some(template.clone()),
        Value::Array(items) => {
            let resolved: Vec<Value> = items
                .iter()
                .filter_map(|item| apply_template(item, body))
                .collect();
            if resolved.is_empty() && !items.is_empty() {
                None
            } else {
                Some(Value::Array(resolved))
            }
        }
        Value::Object(map) => {
            if map.len() == 1
                && let Some(const_val) = map.get("const")
            {
                return Some(const_val.clone());
            }
            let mut out = Map::new();
            for (k, v) in map {
                if let Some(resolved) = apply_template(v, body) {
                    out.insert(k.clone(), resolved);
                }
            }
            if out.is_empty() && !map.is_empty() {
                None
            } else {
                Some(Value::Object(out))
            }
        }
    }
}
