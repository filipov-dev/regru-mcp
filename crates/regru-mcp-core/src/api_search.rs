//! Инструмент `api_search`: поиск по всем операциям REG.RU (CloudVPS и REG.API v2).

use std::sync::Arc;

use regru_api::spec::{OperationDef, find, operations};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

use crate::dynamic_toolsets::ENABLE_TOOLSET_TOOL;
use crate::error::ToolError;
use crate::registry::{SETTINGS_PLACE, ToolRegistry, access_hint, access_name, settings_change};
use crate::toolsets::available_toolsets;

pub const API_SEARCH_TOOL: &str = "api_search";
pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_LIMIT: usize = 100;
const ARGUMENTS: &[&str] = &["query", "tool_name", "toolset", "limit"];
const EXACT_BONUS: u32 = 100;
const MIN_STEM_CHARS: usize = 4;

const RUSSIAN_ENDINGS: &[&str] = &[
    "иями", "ями", "ами", "его", "ого", "ему", "ому", "ыми", "ими", "иях", "ах", "ях", "ов", "ев",
    "ей", "ой", "ий", "ый", "ая", "яя", "ое", "ее", "ые", "ие", "ую", "юю", "ом", "ем", "ам", "ям",
    "а", "я", "о", "е", "ы", "и", "у", "ю", "ь", "й",
];

const RU_EN: &[(&str, &[&str])] = &[
    ("сервер", &["reglet", "cloudvps", "server"]),
    ("впс", &["reglet", "cloudvps"]),
    ("перезагруз", &["reboot", "action"]),
    ("тариф", &["plan", "plans"]),
    ("план", &["plan", "plans"]),
    ("образ", &["image", "images"]),
    ("снэпшот", &["snapshot", "snapshots"]),
    ("снимок", &["snapshot", "snapshots"]),
    ("бэкап", &["backup", "restore"]),
    ("ключ", &["key", "keys", "ssh"]),
    ("сеть", &["vpc", "vpcs", "network"]),
    ("приватн", &["vpc", "vpcs"]),
    ("баланс", &["balance"]),
    ("цен", &["price", "prices"]),
    ("прайс", &["prices"]),
    ("домен", &["domain", "domains"]),
    ("днс", &["dns", "zone", "ptr", "nss"]),
    ("зон", &["zone"]),
    (
        "запис",
        &[
            "record", "alias", "aaaa", "cname", "mx", "txt", "srv", "caa",
        ],
    ),
    ("услуг", &["service"]),
    ("счет", &["bill"]),
    ("биллинг", &["bill", "billing", "balance"]),
    ("автопродлен", &["autorenew"]),
    ("продлен", &["autorenew", "renew"]),
    ("статист", &["statistics"]),
    ("адрес", &["ip", "ips"]),
    ("обратн", &["ptr"]),
];

pub fn api_search_tool() -> Tool {
    let schema = match json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "Words to search in operation names, summaries, descriptions, paths and toolsets (English or Russian)."
            },
            "tool_name": {
                "type": "string",
                "description": "Exact tool name to inspect its full input schema. Mutually exclusive with `query`."
            },
            "toolset": {
                "type": "string",
                "description": "Limit search to one toolset slug."
            },
            "limit": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_LIMIT,
                "description": format!("Maximum results (default {DEFAULT_LIMIT}, max {MAX_LIMIT}).")
            }
        },
        "additionalProperties": false
    }) {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    };
    let description = "Search all REG.RU API operations (CloudVPS and REG.API v2), including \
        operations whose tools are disabled or above the current access level. Pass `tool_name` \
        to get the full input schema.\n\nAccess: read-only (does not call the API).";
    let mut tool = Tool::new(API_SEARCH_TOOL, description, Arc::new(schema));
    tool.title = Some("Search REG.RU API operations".to_owned());
    tool.annotations = Some(
        ToolAnnotations::with_title("Search REG.RU API operations")
            .read_only(true)
            .open_world(false),
    );
    tool
}

pub fn search(args: &JsonObject, registry: &ToolRegistry) -> Result<String, ToolError> {
    if let Some(key) = args.keys().find(|key| !ARGUMENTS.contains(&key.as_str())) {
        return Err(ToolError::new(format!(
            "unknown argument `{key}`; allowed arguments: `query`, `tool_name`, `toolset`, `limit`"
        )));
    }
    let query = optional_string(args, "query")?.unwrap_or_default();
    let tool_name = optional_string(args, "tool_name")?;
    let toolset = optional_string(args, "toolset")?.filter(|s| !s.is_empty());
    let limit = parse_limit(args.get("limit"))?;

    if let Some(name) = tool_name.filter(|name| !name.is_empty()) {
        if !query.is_empty() {
            return Err(ToolError::new(
                "pass either `query` or `tool_name`, not both",
            ));
        }
        let op = find(name).ok_or_else(|| ToolError::new(format!("unknown operation `{name}`")))?;
        return Ok(render_detail(op, registry));
    }

    if let Some(slug) = toolset
        && !available_toolsets().iter().any(|t| t.slug == slug)
    {
        return Err(ToolError::new(format!("unknown toolset `{slug}`")));
    }

    let words = split_words(query);
    let mut scored: Vec<(usize, u32, &'static OperationDef)> = operations()
        .iter()
        .filter(|op| toolset.is_none_or(|slug| op.toolset == slug))
        .filter_map(|op| {
            if words.is_empty() {
                return Some((1, 1, op));
            }
            let (matched, total) = score_operation(op, query, &words);
            (matched > 0).then_some((matched, total, op))
        })
        .collect();

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.tool_name.len().cmp(&b.2.tool_name.len()))
            .then_with(|| a.2.tool_name.cmp(b.2.tool_name))
    });

    let total_matches = scored.len();
    let items: Vec<Value> = scored
        .into_iter()
        .take(limit)
        .map(|(_, _, op)| render_summary(op, registry))
        .collect();

    Ok(json!({
        "total": total_matches,
        "showing": items.len(),
        "operations": items
    })
    .to_string())
}

fn render_summary(op: &'static OperationDef, registry: &ToolRegistry) -> Value {
    let registered = registry.get(op.tool_name).is_some();
    let mut obj = Map::new();
    obj.insert("tool".into(), json!(op.tool_name));
    obj.insert("api".into(), json!(op.api.as_str()));
    obj.insert("method".into(), json!(op.method.as_str()));
    obj.insert("path".into(), json!(op.path));
    obj.insert("toolset".into(), json!(op.toolset));
    obj.insert("access".into(), json!(access_name(op.access)));
    obj.insert("requires_presence".into(), json!(op.requires_presence()));
    obj.insert("registered".into(), json!(registered));
    obj.insert("summary".into(), json!(op.summary));
    if !registered {
        obj.insert("enable_with".into(), json!(enable_hint(op, registry)));
    }
    Value::Object(obj)
}

fn render_detail(op: &'static OperationDef, registry: &ToolRegistry) -> String {
    let mut summary = match render_summary(op, registry) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    summary.insert("description".into(), json!(op.description));
    if let Ok(schema) = serde_json::from_str::<Value>(op.input_schema) {
        summary.insert("input_schema".into(), schema);
    }
    Value::Object(summary).to_string()
}

fn enable_hint(op: &'static OperationDef, registry: &ToolRegistry) -> String {
    if !registry.max_access().allows(op.access) {
        format!(
            "ask the user to {} ({})",
            access_hint(op.access),
            settings_change()
        )
    } else if !registry.toolset_enabled(op.toolset) {
        if registry.is_dynamic() {
            format!(
                "call `{ENABLE_TOOLSET_TOOL}` with toolset: \"{}\" (or call directly with `api_request`)",
                op.toolset
            )
        } else {
            format!(
                "ask the user to enable toolset `{}` {SETTINGS_PLACE}",
                op.toolset
            )
        }
    } else {
        "available".to_owned()
    }
}

fn score_operation(op: &OperationDef, raw_query: &str, words: &[String]) -> (usize, u32) {
    let mut matched = 0usize;
    let mut total = 0u32;
    let q_lower = raw_query.trim().to_ascii_lowercase();
    if !q_lower.is_empty() && (op.tool_name == q_lower || op.func.eq_ignore_ascii_case(&q_lower)) {
        total += EXACT_BONUS;
    }

    let tool_l = op.tool_name.to_ascii_lowercase();
    let func_l = op.func.to_ascii_lowercase();
    let path_l = op.path.to_ascii_lowercase();
    let ts_l = op.toolset.to_ascii_lowercase();
    let sum_l = op.summary.to_ascii_lowercase();
    let desc_l = op.description.to_ascii_lowercase();

    for word in words {
        let mut best = 0u32;
        for v in variants(word) {
            let s = if tool_l.contains(&v) {
                10
            } else if func_l.contains(&v) || path_l.contains(&v) {
                8
            } else if ts_l.contains(&v) {
                6
            } else if sum_l.contains(&v) {
                5
            } else if desc_l.contains(&v) {
                3
            } else {
                0
            };
            if s > best {
                best = s;
            }
        }
        if best > 0 {
            matched += 1;
            total += best;
        }
    }
    (matched, total)
}

fn split_words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase().replace('ё', "е"))
        .collect()
}

fn variants(word: &str) -> Vec<String> {
    let mut out = vec![word.to_owned()];
    if word.ends_with('s') && word.len() > 3 {
        out.push(word.trim_end_matches('s').to_owned());
    }
    let stem = russian_stem(word);
    if stem != word {
        out.push(stem.clone());
    }
    for (prefix, translations) in RU_EN {
        if stem.starts_with(prefix) || word.starts_with(prefix) {
            for t in *translations {
                out.push((*t).to_owned());
            }
        }
    }
    out
}

fn russian_stem(word: &str) -> String {
    if word.chars().count() < MIN_STEM_CHARS {
        return word.to_owned();
    }
    for ending in RUSSIAN_ENDINGS {
        if let Some(stem) = word.strip_suffix(ending)
            && stem.chars().count() >= MIN_STEM_CHARS
        {
            return stem.to_owned();
        }
    }
    word.to_owned()
}

fn optional_string<'a>(args: &'a JsonObject, name: &str) -> Result<Option<&'a str>, ToolError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim())),
        Some(_) => Err(ToolError::new(format!(
            "argument `{name}` must be a string"
        ))),
    }
}

fn parse_limit(value: Option<&Value>) -> Result<usize, ToolError> {
    match value {
        None | Some(Value::Null) => Ok(DEFAULT_LIMIT),
        Some(Value::Number(n)) => {
            let Some(v) = n.as_u64() else {
                return Err(ToolError::new(
                    "argument `limit` must be a positive integer",
                ));
            };
            if v == 0 || v > MAX_LIMIT as u64 {
                return Err(ToolError::new(format!(
                    "argument `limit` must be between 1 and {MAX_LIMIT}"
                )));
            }
            Ok(v as usize)
        }
        Some(_) => Err(ToolError::new("argument `limit` must be an integer")),
    }
}
