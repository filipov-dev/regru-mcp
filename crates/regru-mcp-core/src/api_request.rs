//! Инструмент `api_request`: вызов произвольного маршрута `cloudvps` или `regru2`
//! в пределах уровня доступа профиля и с соблюдением Touch ID-барьера для `regru2`.

use std::sync::Arc;

use regru_api::is_plain_path;
use regru_api::spec::{AccessLevel, Api, HttpMethod, find_route_with_method};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

use crate::error::ToolError;
use crate::jq::add_jq_argument;
use crate::presence::format_presence_reason;
use crate::registry::{access_hint, access_name, object};
use crate::request::{CONFIRM_ARG, Prepared, add_save_to_argument, check_confirm};

pub const API_REQUEST_TOOL: &str = "api_request";

const ARGUMENTS: &[&str] = &["api", "path", "method", "query", "params", CONFIRM_ARG];

/// Поля учётных данных, которые агент не вправе передавать: их добавляет клиент.
const RESERVED_PARAMS: &[&str] = &[
    "username",
    "password",
    "password_sha1",
    "token",
    "api_key",
    "authorization",
];

pub fn api_request_tool(max_access: AccessLevel) -> Tool {
    let mut schema = object(json!({
        "type": "object",
        "properties": {
            "api": {
                "type": "string",
                "enum": ["cloudvps", "regru2"],
                "description": "Which REG.RU API contour to call: `cloudvps` (api.cloudvps.reg.ru) or `regru2` (api.reg.ru/api/regru2)."
            },
            "path": {
                "type": "string",
                "description": "API path, e.g. `/v1/reglets` for `cloudvps` or `/zone/get_resource_records` for `regru2`."
            },
            "method": {
                "type": "string",
                "enum": ["GET", "POST", "PUT", "DELETE"],
                "description": "HTTP method for `cloudvps` (defaults to snapshot method or GET). `regru2` always uses POST."
            },
            "query": {
                "type": "object",
                "description": "Optional query parameters for `cloudvps`.",
                "additionalProperties": true
            },
            "params": {
                "type": "object",
                "description": "JSON request body (`cloudvps`) or `input_data` parameters (`regru2`). Credentials are added by the server.",
                "additionalProperties": true
            },
            "confirm": {
                "type": "boolean",
                "description": "Required (`true`) for destructive requests, including paths not present in the snapshot. Ask the user first."
            }
        },
        "required": ["api", "path"],
        "additionalProperties": false
    }));
    add_jq_argument(&mut schema);
    add_save_to_argument(&mut schema);

    let level = access_name(max_access);
    let description = format!(
        "Call any REG.RU API path (`cloudvps` or `regru2`) within this server's access level \
         ({level}). Prefer dedicated tools when available. Paths not in the snapshot count as \
         destructive and require `confirm: true`. Any write or destructive call to `regru2` \
         (`api.reg.ru`) additionally requires out-of-agent owner confirmation (Touch ID / macOS \
         password) before the request is sent.\n\nAccess: up to {level}."
    );
    let mut tool = Tool::new(API_REQUEST_TOOL, description, Arc::new(schema));
    tool.title = Some("REG.RU API request".to_owned());
    let annotations = ToolAnnotations::with_title("REG.RU API request").open_world(true);
    tool.annotations = Some(match max_access {
        AccessLevel::Read => annotations.read_only(true),
        AccessLevel::Write => annotations.read_only(false).destructive(false),
        AccessLevel::Destructive => annotations.read_only(false).destructive(true),
    });
    tool
}

pub fn build(args: &JsonObject, max_access: AccessLevel) -> Result<Prepared, ToolError> {
    if let Some(key) = args.keys().find(|key| !ARGUMENTS.contains(&key.as_str())) {
        return Err(ToolError::new(format!(
            "unknown argument `{key}`; allowed arguments: `api`, `path`, `method`, `query`, `params`, `confirm`, `jq`, `save_to`"
        )));
    }

    let api_name = required_str(args, "api")?;
    let api = Api::parse(api_name).ok_or_else(|| {
        ToolError::new(format!(
            "unknown api `{api_name}`; use `cloudvps` or `regru2`"
        ))
    })?;

    let path = required_str(args, "path")?;
    if !is_plain_path(path) {
        return Err(ToolError::new(
            "argument `path` must be a plain absolute path such as `/v1/reglets` or \
             `/zone/get_resource_records`, without percent-encoding, `.`, `..`, query string or fragment",
        ));
    }

    let method = match api {
        Api::RegRu2 => {
            if let Some(raw_method) = optional_str(args, "method")?
                && !raw_method.eq_ignore_ascii_case("POST")
            {
                return Err(ToolError::new(
                    "`regru2` always uses `POST` (credentials must stay in the POST body)",
                ));
            }
            HttpMethod::Post
        }
        Api::CloudVps => match optional_str(args, "method")? {
            Some(raw) => HttpMethod::parse(&raw.to_ascii_uppercase()).ok_or_else(|| {
                ToolError::new(format!(
                    "unsupported HTTP method `{raw}`; use GET, POST, PUT or DELETE"
                ))
            })?,
            None => HttpMethod::Get,
        },
    };

    let route = find_route_with_method(api, method, path);
    let level = route.map_or(AccessLevel::Destructive, |op| op.access);
    if !max_access.allows(level) {
        let what = match route {
            Some(op) => format!(
                "it is the `{}` operation ({} access)",
                op.tool_name,
                access_name(level)
            ),
            None => "the path is not in the snapshot, so it counts as destructive".to_owned(),
        };
        return Err(ToolError::new(format!(
            "this request is not allowed: {what}, and the server runs with {} access. Ask the \
             user to {} if this is intended",
            access_name(max_access),
            access_hint(level)
        )));
    }

    let confirm_needed = route.is_none_or(|op| op.confirm);
    if confirm_needed {
        check_confirm(API_REQUEST_TOOL, args)?;
    }

    let params = match args.get("params") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => {
            for k in map.keys() {
                if RESERVED_PARAMS
                    .iter()
                    .any(|reserved| k.eq_ignore_ascii_case(reserved))
                {
                    return Err(ToolError::new(format!(
                        "parameter `{k}` in `params` is reserved for server credentials"
                    )));
                }
            }
            map.clone()
        }
        Some(_) => return Err(ToolError::new("argument `params` must be an object")),
    };

    match api {
        Api::CloudVps => {
            let mut query_pairs = Vec::new();
            if let Some(q) = args.get("query") {
                match q {
                    Value::Null => {}
                    Value::Object(map) => {
                        for (k, v) in map {
                            let s = match v {
                                Value::Null => continue,
                                Value::String(s) => s.clone(),
                                Value::Number(n) => n.to_string(),
                                Value::Bool(b) => b.to_string(),
                                other => other.to_string(),
                            };
                            if !s.is_empty() {
                                query_pairs.push((k.clone(), s));
                            }
                        }
                    }
                    _ => return Err(ToolError::new("argument `query` must be an object")),
                }
            }
            let body = if params.is_empty() {
                None
            } else {
                Some(Value::Object(params))
            };
            Ok(Prepared::CloudVps {
                method,
                path: path.to_owned(),
                query: query_pairs,
                body,
                access: level,
            })
        }
        Api::RegRu2 => {
            if args.get("query").is_some_and(|v| !v.is_null()) {
                return Err(ToolError::new(
                    "`query` is not allowed for `regru2`; pass parameters in `params`",
                ));
            }
            let requires_presence = level != AccessLevel::Read;
            let presence_reason = requires_presence
                .then(|| format_presence_reason(path.trim_start_matches('/'), &params));
            Ok(Prepared::RegRu2 {
                path: path.to_owned(),
                params,
                access: level,
                requires_presence,
                presence_reason,
            })
        }
    }
}

fn required_str<'a>(args: &'a JsonObject, name: &str) -> Result<&'a str, ToolError> {
    match args.get(name) {
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.trim()),
        Some(Value::String(_)) | None | Some(Value::Null) => Err(ToolError::new(format!(
            "missing required argument `{name}` for `{API_REQUEST_TOOL}`"
        ))),
        Some(_) => Err(ToolError::new(format!(
            "argument `{name}` must be a string"
        ))),
    }
}

fn optional_str<'a>(args: &'a JsonObject, name: &str) -> Result<Option<&'a str>, ToolError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(Some(text.trim())),
        Some(Value::String(_)) => Ok(None),
        Some(_) => Err(ToolError::new(format!(
            "argument `{name}` must be a string"
        ))),
    }
}
