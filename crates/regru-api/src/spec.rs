//! Снимок спецификации API REG.RU (CloudVPS и REG.API v2).
//!
//! Оба контура описаны в `spec/catalog.json` и `spec/overlay.json`, валидируются в
//! `build.rs` и компилируются в статические таблицы [`operations`] и [`toolsets`].

/// Уровень доступа операции: `Read < Write < Destructive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccessLevel {
    Read,
    Write,
    Destructive,
}

impl AccessLevel {
    pub fn allows(self, required: Self) -> bool {
        required <= self
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Destructive => "destructive",
        }
    }
}

/// Контур API REG.RU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Api {
    /// CloudVPS REST API (`https://api.cloudvps.reg.ru`).
    CloudVps,
    /// REG.API v2 (`https://api.reg.ru/api/regru2`).
    RegRu2,
}

impl Api {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CloudVps => "cloudvps",
            Self::RegRu2 => "regru2",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "cloudvps" => Some(Self::CloudVps),
            "regru2" => Some(Self::RegRu2),
            _ => None,
        }
    }
}

/// HTTP-метод операции.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Delete,
}

impl HttpMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "GET" => Some(Self::Get),
            "POST" => Some(Self::Post),
            "PUT" => Some(Self::Put),
            "DELETE" => Some(Self::Delete),
            _ => None,
        }
    }
}

/// Где передаётся параметр операции.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamLocation {
    Query,
    Path,
    Body,
}

/// Тип параметра операции.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    String,
    Integer,
    Boolean,
    StringArray,
    IntegerArray,
    StringOrInteger,
    Object,
    ObjectArray,
}

/// Параметр операции.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamDef {
    pub name: &'static str,
    pub location: ParamLocation,
    pub kind: ParamKind,
    pub required: bool,
    pub default_json: Option<&'static str>,
    pub description: &'static str,
}

/// Набор инструментов из дополнения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolsetDef {
    pub slug: &'static str,
    pub description: &'static str,
    pub default: bool,
}

/// Операция снимка, превращённая в MCP-инструмент.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperationDef {
    pub tool_name: &'static str,
    pub func: &'static str,
    pub api: Api,
    pub method: HttpMethod,
    pub path: &'static str,
    pub params: &'static [ParamDef],
    pub body_template: Option<&'static str>,
    pub access: AccessLevel,
    pub toolset: &'static str,
    pub confirm: bool,
    pub summary: &'static str,
    pub description: &'static str,
    pub input_schema: &'static str,
}

impl OperationDef {
    pub fn param(&self, name: &str) -> Option<&'static ParamDef> {
        self.params.iter().find(|param| param.name == name)
    }

    /// Требуется ли подтверждение владельца вне агента (`Presence`) для выполнения этой операции.
    ///
    /// Любая не-read-only операция в контуре `regru2` (`api.reg.ru`) обязана получить
    /// физическое подтверждение владельца перед отправкой HTTP-запроса.
    pub fn requires_presence(&self) -> bool {
        self.api == Api::RegRu2 && self.access != AccessLevel::Read
    }
}

mod generated {
    use super::*;

    include!(concat!(env!("OUT_DIR"), "/operations.rs"));
}

pub fn base_url(api: Api) -> &'static str {
    generated::base_url(api)
}

pub fn toolsets() -> &'static [ToolsetDef] {
    generated::TOOLSETS
}

pub fn find_toolset(slug: &str) -> Option<&'static ToolsetDef> {
    toolsets().iter().find(|t| t.slug == slug)
}

pub fn operations() -> &'static [OperationDef] {
    generated::OPERATIONS
}

pub fn find(tool_name: &str) -> Option<&'static OperationDef> {
    operations().iter().find(|op| op.tool_name == tool_name)
}

/// Поиск операции по контуру и точному пути (без учёта регистра).
pub fn find_route(api: Api, path: &str) -> Option<&'static OperationDef> {
    operations()
        .iter()
        .find(|op| op.api == api && op.path.eq_ignore_ascii_case(path))
}

/// Поиск операции по контуру, HTTP-методу и пути-шаблону.
/// Если на одном маршруте зарегистрировано несколько операций (например, обычные и
/// разрушительные действия над сервером), выбирается операция с самым строгим уровнем доступа.
pub fn find_route_with_method(
    api: Api,
    method: HttpMethod,
    path: &str,
) -> Option<&'static OperationDef> {
    operations()
        .iter()
        .filter(|op| op.api == api && op.method == method && match_path_template(op.path, path))
        .max_by_key(|op| op.access)
}

/// Сверяет конкретный путь (`/v1/reglets/123`) с шаблоном (`/v1/reglets/{reglet_id}`).
fn match_path_template(template: &str, actual: &str) -> bool {
    let tpl_parts: Vec<&str> = template.split('/').collect();
    let act_parts: Vec<&str> = actual.split('/').collect();
    if tpl_parts.len() != act_parts.len() {
        return false;
    }
    tpl_parts.iter().zip(act_parts.iter()).all(|(tpl, act)| {
        if tpl.starts_with('{') && tpl.ends_with('}') {
            !act.is_empty()
        } else {
            tpl.eq_ignore_ascii_case(act)
        }
    })
}
