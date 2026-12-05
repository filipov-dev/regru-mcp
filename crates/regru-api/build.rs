//! Генератор таблицы операций из снимка спецификации REG.RU (`spec/catalog.json` и `spec/overlay.json`).
//!
//! Ошибки снимка ловятся здесь, на этапе сборки, до запуска сервера.

use std::{env, fs, path::PathBuf};

const CATALOG_PATH: &str = "spec/catalog.json";
const OVERLAY_PATH: &str = "spec/overlay.json";

/// Имена встроенных инструментов сервера: операция не может их занять.
const RESERVED_TOOLS: &[&str] = &[
    "api_request",
    "api_search",
    "list_toolsets",
    "enable_toolset",
    "disable_toolset",
];

/// Служебные аргументы, добавляемые ядром: параметр операции не может их занять.
const RESERVED_ARGS: &[&str] = &["confirm", "jq", "save_to"];

fn main() {
    println!("cargo:rerun-if-changed={CATALOG_PATH}");
    println!("cargo:rerun-if-changed={OVERLAY_PATH}");
    println!("cargo:rerun-if-changed=build.rs");

    let catalog_raw = read(CATALOG_PATH);
    let overlay_raw = read(OVERLAY_PATH);

    let catalog = parse(&catalog_raw, CATALOG_PATH);
    let overlay = parse(&overlay_raw, OVERLAY_PATH);

    validate_catalog(&catalog);
    validate_overlay(&overlay, &catalog);

    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR не задан")).join("operations.rs");
    fs::write(&out, operations_rs(&catalog, &overlay))
        .expect("не удалось записать сгенерированные операции");
}

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("не удалось прочитать {path}: {error}"))
}

fn parse(raw: &str, path: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap_or_else(|error| panic!("{path}: некорректный JSON: {error}"))
}

fn as_array<'a>(
    value: &'a serde_json::Value,
    path: &str,
    field: &str,
) -> &'a Vec<serde_json::Value> {
    value
        .get(field)
        .and_then(|value| value.as_array())
        .unwrap_or_else(|| panic!("{path}: нет массива {field}"))
}

fn str_field<'a>(value: &'a serde_json::Value, path: &str, field: &str) -> &'a str {
    value
        .get(field)
        .and_then(|value| value.as_str())
        .unwrap_or_else(|| panic!("{path}: нет строкового поля {field}"))
}

fn is_snake_case(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('_')
        && !name.ends_with('_')
        && !name.contains("__")
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn validate_catalog(catalog: &serde_json::Value) {
    let apis = catalog
        .get("apis")
        .and_then(|value| value.as_object())
        .unwrap_or_else(|| panic!("{CATALOG_PATH}: нет объекта apis с базовыми адресами"));
    if apis.is_empty() {
        panic!("{CATALOG_PATH}: объект apis пуст");
    }
    for (key, base) in apis {
        if !matches!(key.as_str(), "cloudvps" | "regru2") {
            panic!(
                "{CATALOG_PATH}: apis.{key}: неизвестный контур API (ожидается cloudvps|regru2)"
            );
        }
        if !base.is_string() || base.as_str().unwrap().trim().is_empty() {
            panic!("{CATALOG_PATH}: apis.{key}: пустой или нестроковый адрес");
        }
    }

    let funcs = as_array(catalog, CATALOG_PATH, "funcs");
    let mut names = Vec::new();
    for func in funcs {
        let name = str_field(func, CATALOG_PATH, "name");
        if name.trim().is_empty() {
            panic!("{CATALOG_PATH}: функция без имени");
        }
        if names.contains(&name) {
            panic!("{CATALOG_PATH}: функция {name} встречается в каталоге дважды");
        }
        names.push(name);

        let api = str_field(func, CATALOG_PATH, "api");
        if !apis.contains_key(api) {
            panic!("{CATALOG_PATH}: функция {name}: api {api} не описан в apis");
        }

        let method = str_field(func, CATALOG_PATH, "method");
        if !matches!(method, "GET" | "POST" | "PUT" | "DELETE") {
            panic!("{CATALOG_PATH}: функция {name}: метод {method} вне GET|POST|PUT|DELETE");
        }
        if api == "regru2" && method != "POST" {
            panic!("{CATALOG_PATH}: функция {name}: regru2 обязан использовать только POST");
        }

        let path = str_field(func, CATALOG_PATH, "path");
        if !path.starts_with('/') {
            panic!("{CATALOG_PATH}: функция {name}: путь {path} не начинается с /");
        }
        let placeholders: Vec<&str> = path.split(['{', '}']).skip(1).step_by(2).collect();
        for placeholder in placeholders {
            if !func
                .get("params")
                .and_then(|params| params.as_array())
                .is_some_and(|params| {
                    params.iter().any(|param| {
                        param.get("name").and_then(|n| n.as_str()) == Some(placeholder)
                            && param.get("location").and_then(|l| l.as_str()) == Some("path")
                    })
                })
            {
                panic!(
                    "{CATALOG_PATH}: функция {name}: подстановка {{{placeholder}}} без параметра location=path"
                );
            }
        }

        let params = as_array(func, CATALOG_PATH, "params");
        for param in params {
            let param_name = str_field(param, CATALOG_PATH, "name");
            if RESERVED_ARGS.contains(&param_name) {
                panic!("{CATALOG_PATH}: параметр {name}.{param_name}: имя занято сервером");
            }
            let location = str_field(param, CATALOG_PATH, "location");
            if !matches!(location, "query" | "path" | "body") {
                panic!(
                    "{CATALOG_PATH}: параметр {name}.{param_name}: location {location} вне query|path|body"
                );
            }
            if !param
                .get("required")
                .is_some_and(|value| value.is_boolean())
            {
                panic!("{CATALOG_PATH}: параметр {name}.{param_name}: нет булева required");
            }
            if let Some(kind) = param.get("type")
                && !matches!(
                    kind.as_str(),
                    Some(
                        "string"
                            | "integer"
                            | "boolean"
                            | "string_array"
                            | "integer_array"
                            | "string_or_integer"
                            | "object"
                            | "object_array"
                    )
                )
            {
                panic!(
                    "{CATALOG_PATH}: параметр {name}.{param_name}: неподдерживаемый type {kind}"
                );
            }
            if let Some(enum_vals) = param.get("enum")
                && !enum_vals.is_array()
            {
                panic!("{CATALOG_PATH}: параметр {name}.{param_name}: enum должен быть массивом");
            }
        }

        if let Some(template) = func.get("body_template") {
            let body_params: Vec<&str> = params
                .iter()
                .filter(|param| param.get("location").and_then(|l| l.as_str()) == Some("body"))
                .filter_map(|param| param.get("name").and_then(|n| n.as_str()))
                .collect();
            validate_template(template, name, &body_params);
        }
    }
}

fn validate_template(template: &serde_json::Value, name: &str, body_params: &[&str]) {
    match template {
        serde_json::Value::String(leaf) => {
            if !body_params.contains(&leaf.as_str()) {
                panic!(
                    "{CATALOG_PATH}: функция {name}: лист шаблона тела `{leaf}` не является параметром location=body"
                );
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                validate_template(item, name, body_params);
            }
        }
        serde_json::Value::Object(map) => {
            if map.len() == 1 && map.contains_key("const") {
                return;
            }
            for value in map.values() {
                validate_template(value, name, body_params);
            }
        }
        _ => {}
    }
}

fn validate_overlay(overlay: &serde_json::Value, catalog: &serde_json::Value) {
    let toolsets = as_array(overlay, OVERLAY_PATH, "toolsets");
    let mut slugs = Vec::new();
    for toolset in toolsets {
        let slug = str_field(toolset, OVERLAY_PATH, "slug");
        if !is_snake_case(slug) {
            panic!("{OVERLAY_PATH}: slug набора `{slug}` должен быть в snake_case");
        }
        if slugs.contains(&slug) {
            panic!("{OVERLAY_PATH}: набор {slug} встречается дважды");
        }
        let desc = str_field(toolset, OVERLAY_PATH, "description");
        if desc.trim().is_empty() {
            panic!("{OVERLAY_PATH}: набор {slug}: пустое description");
        }
        if let Some(default) = toolset.get("default")
            && !default.is_boolean()
        {
            panic!("{OVERLAY_PATH}: набор {slug}: поле default должно быть булевым");
        }
        slugs.push(slug);
    }

    let func_names: Vec<&str> = as_array(catalog, CATALOG_PATH, "funcs")
        .iter()
        .map(|func| str_field(func, CATALOG_PATH, "name"))
        .collect();

    let operations = as_array(overlay, OVERLAY_PATH, "operations");
    let mut tools = Vec::new();
    let mut covered_funcs = Vec::new();
    for operation in operations {
        let func = str_field(operation, OVERLAY_PATH, "func");
        if !func_names.contains(&func) {
            panic!("{OVERLAY_PATH}: операция {func}: функции нет в каталоге");
        }
        covered_funcs.push(func);

        let tool = str_field(operation, OVERLAY_PATH, "tool");
        if !is_snake_case(tool) {
            panic!("{OVERLAY_PATH}: инструмент `{tool}` ({func}) должен быть в snake_case");
        }
        if RESERVED_TOOLS.contains(&tool) {
            panic!("{OVERLAY_PATH}: инструмент `{tool}` ({func}) занимает встроенное имя");
        }
        if tools.contains(&tool) {
            panic!("{OVERLAY_PATH}: инструмент `{tool}` встречается дважды");
        }
        tools.push(tool);

        let access = str_field(operation, OVERLAY_PATH, "access");
        if !matches!(access, "read" | "write" | "destructive" | "internal") {
            panic!(
                "{OVERLAY_PATH}: операция {func}: access {access} вне read|write|destructive|internal"
            );
        }

        let confirm = operation
            .get("confirm")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if access == "destructive" && !confirm {
            panic!(
                "{OVERLAY_PATH}: операция {func} ({tool}) имеет access=destructive и обязана иметь confirm=true"
            );
        }

        let toolset = operation
            .get("toolset")
            .unwrap_or_else(|| panic!("{OVERLAY_PATH}: операция {func}: нет поля toolset"));
        match toolset {
            serde_json::Value::Null if access == "internal" => {}
            serde_json::Value::String(slug) => {
                if !slugs.contains(&slug.as_str()) {
                    panic!("{OVERLAY_PATH}: операция {func}: набора {slug} нет в дополнении");
                }
            }
            _ => panic!("{OVERLAY_PATH}: операция {func}: некорректное поле toolset"),
        }

        let summary = str_field(operation, OVERLAY_PATH, "summary");
        if summary.trim().is_empty() {
            panic!("{OVERLAY_PATH}: операция {func}: пустое summary");
        }
    }

    for func in func_names {
        if !covered_funcs.contains(&func) {
            panic!(
                "{OVERLAY_PATH}: функция каталога `{func}` не описана ни одной операцией дополнения"
            );
        }
    }
}

fn input_schema(func: &serde_json::Value, confirm: bool) -> String {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for param in as_array(func, CATALOG_PATH, "params") {
        let name = str_field(param, CATALOG_PATH, "name");
        let description = str_field(param, CATALOG_PATH, "description");
        let mut schema = match param.get("type").and_then(|k| k.as_str()) {
            Some("integer") => serde_json::json!({"type": "integer", "description": description}),
            Some("boolean") => serde_json::json!({"type": "boolean", "description": description}),
            Some("string_array") => serde_json::json!({
                "type": "array",
                "items": {"type": "string"},
                "description": description
            }),
            Some("integer_array") => serde_json::json!({
                "type": "array",
                "items": {"type": "integer"},
                "description": description
            }),
            Some("string_or_integer") => serde_json::json!({
                "oneOf": [{"type": "string"}, {"type": "integer"}],
                "description": description
            }),
            Some("object") => serde_json::json!({
                "type": "object",
                "additionalProperties": true,
                "description": description
            }),
            Some("object_array") => serde_json::json!({
                "type": "array",
                "items": {"type": "object", "additionalProperties": true},
                "description": description
            }),
            _ => serde_json::json!({"type": "string", "description": description}),
        };
        if let Some(enum_vals) = param.get("enum") {
            schema
                .as_object_mut()
                .expect("object")
                .insert("enum".to_owned(), enum_vals.clone());
        }
        if let Some(default_val) = param.get("default") {
            schema
                .as_object_mut()
                .expect("object")
                .insert("default".to_owned(), default_val.clone());
        }
        properties.insert(name.to_owned(), schema);
        if param.get("required").and_then(|v| v.as_bool()) == Some(true) {
            required.push(serde_json::Value::String(name.to_owned()));
        }
    }
    if confirm {
        properties.insert(
            "confirm".to_owned(),
            serde_json::json!({
                "type": "boolean",
                "description": "Required (`true`) to execute this destructive operation. Ask the user before setting it."
            }),
        );
        required.push(serde_json::Value::String("confirm".to_owned()));
    }
    serde_json::json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
    .to_string()
}

fn operations_rs(catalog: &serde_json::Value, overlay: &serde_json::Value) -> String {
    let mut out = String::new();
    let apis = catalog["apis"].as_object().expect("apis");

    out.push_str("pub fn base_url(api: Api) -> &'static str {\n    match api {\n");
    for (name, url) in apis {
        let variant = match name.as_str() {
            "cloudvps" => "Api::CloudVps",
            "regru2" => "Api::RegRu2",
            other => panic!("unknown api {other}"),
        };
        out.push_str(&format!(
            "        {variant} => {:?},\n",
            url.as_str().unwrap()
        ));
    }
    out.push_str("    }\n}\n\n");

    let toolsets = as_array(overlay, OVERLAY_PATH, "toolsets");
    out.push_str("pub const TOOLSETS: &[ToolsetDef] = &[\n");
    for ts in toolsets {
        let slug = str_field(ts, OVERLAY_PATH, "slug");
        let desc = str_field(ts, OVERLAY_PATH, "description");
        let default = ts.get("default").and_then(|v| v.as_bool()).unwrap_or(true);
        out.push_str(&format!(
            "    ToolsetDef {{ slug: {slug:?}, description: {desc:?}, default: {default} }},\n"
        ));
    }
    out.push_str("];\n\n");

    let funcs = as_array(catalog, CATALOG_PATH, "funcs");
    let mut ops: Vec<(&str, &serde_json::Value, &serde_json::Value)> = Vec::new();
    for op in as_array(overlay, OVERLAY_PATH, "operations") {
        let access = str_field(op, OVERLAY_PATH, "access");
        if access == "internal" {
            continue;
        }
        let func_name = str_field(op, OVERLAY_PATH, "func");
        let func = funcs
            .iter()
            .find(|f| str_field(f, CATALOG_PATH, "name") == func_name)
            .expect("validated");
        let tool = str_field(op, OVERLAY_PATH, "tool");
        ops.push((tool, op, func));
    }
    ops.sort_by(|a, b| a.0.cmp(b.0));

    out.push_str("pub const OPERATIONS: &[OperationDef] = &[\n");
    for (tool, op, func) in ops {
        let func_name = str_field(op, OVERLAY_PATH, "func");
        let api_var = match str_field(func, CATALOG_PATH, "api") {
            "cloudvps" => "Api::CloudVps",
            "regru2" => "Api::RegRu2",
            other => panic!("unknown api {other}"),
        };
        let method_var = match str_field(func, CATALOG_PATH, "method") {
            "GET" => "HttpMethod::Get",
            "POST" => "HttpMethod::Post",
            "PUT" => "HttpMethod::Put",
            "DELETE" => "HttpMethod::Delete",
            other => panic!("unknown method {other}"),
        };
        let path = str_field(func, CATALOG_PATH, "path");
        let access_var = match str_field(op, OVERLAY_PATH, "access") {
            "read" => "AccessLevel::Read",
            "write" => "AccessLevel::Write",
            "destructive" => "AccessLevel::Destructive",
            other => panic!("unexpected access {other}"),
        };
        let toolset = str_field(op, OVERLAY_PATH, "toolset");
        let confirm = op.get("confirm").and_then(|v| v.as_bool()).unwrap_or(false);
        let summary = str_field(op, OVERLAY_PATH, "summary");
        let desc = func
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or(summary);
        let body_template = func.get("body_template").map(|t| t.to_string());
        let schema = input_schema(func, confirm);

        out.push_str("    OperationDef {\n");
        out.push_str(&format!("        tool_name: {tool:?},\n"));
        out.push_str(&format!("        func: {func_name:?},\n"));
        out.push_str(&format!("        api: {api_var},\n"));
        out.push_str(&format!("        method: {method_var},\n"));
        out.push_str(&format!("        path: {path:?},\n"));
        out.push_str("        params: &[\n");
        for param in as_array(func, CATALOG_PATH, "params") {
            let pname = str_field(param, CATALOG_PATH, "name");
            let ploc = match str_field(param, CATALOG_PATH, "location") {
                "query" => "ParamLocation::Query",
                "path" => "ParamLocation::Path",
                "body" => "ParamLocation::Body",
                other => panic!("unknown location {other}"),
            };
            let pkind = match param.get("type").and_then(|v| v.as_str()) {
                Some("integer") => "ParamKind::Integer",
                Some("boolean") => "ParamKind::Boolean",
                Some("string_array") => "ParamKind::StringArray",
                Some("integer_array") => "ParamKind::IntegerArray",
                Some("string_or_integer") => "ParamKind::StringOrInteger",
                Some("object") => "ParamKind::Object",
                Some("object_array") => "ParamKind::ObjectArray",
                _ => "ParamKind::String",
            };
            let preq = param
                .get("required")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let pdef = param.get("default").map(|v| v.to_string());
            let pdesc = str_field(param, CATALOG_PATH, "description");
            out.push_str("            ParamDef {\n");
            out.push_str(&format!("                name: {pname:?},\n"));
            out.push_str(&format!("                location: {ploc},\n"));
            out.push_str(&format!("                kind: {pkind},\n"));
            out.push_str(&format!("                required: {preq},\n"));
            match pdef {
                Some(d) => out.push_str(&format!("                default_json: Some({d:?}),\n")),
                None => out.push_str("                default_json: None,\n"),
            }
            out.push_str(&format!("                description: {pdesc:?},\n"));
            out.push_str("            },\n");
        }
        out.push_str("        ],\n");
        match body_template {
            Some(tpl) => out.push_str(&format!("        body_template: Some({tpl:?}),\n")),
            None => out.push_str("        body_template: None,\n"),
        }
        out.push_str(&format!("        access: {access_var},\n"));
        out.push_str(&format!("        toolset: {toolset:?},\n"));
        out.push_str(&format!("        confirm: {confirm},\n"));
        out.push_str(&format!("        summary: {summary:?},\n"));
        out.push_str(&format!("        description: {desc:?},\n"));
        out.push_str(&format!("        input_schema: {schema:?},\n"));
        out.push_str("    },\n");
    }
    out.push_str("];\n");
    out
}
