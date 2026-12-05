//! Барьер физического подтверждения владельца вне агента (`Presence`).
//!
//! Любая не-read-only операция контура `regru2` (`api.reg.ru/api/regru2`, включая
//! вызовы через `api_request`) обязана получить подтверждение владельца до отправки
//! HTTP-запроса. На macOS используется системное окно Touch ID / пароля пользователя
//! (`mcp_kit::approval::LocalAuthPresence`), на платформах/режимах без `Presence`
//! действует *fail-closed* ([`UnavailablePresence`]).

use std::sync::Mutex;

use serde_json::{Map, Value};

/// Предельная длина строки причины для системного диалога Touch ID.
pub const MAX_REASON_LEN: usize = 160;

/// Ошибка подтверждения владельцем.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresenceError {
    /// Владелец отменил подтверждение или истекло время ожидания.
    Denied(String),
    /// В текущей среде нет механизма подтверждения вне агента (*fail-closed*).
    Unavailable(String),
}

impl std::fmt::Display for PresenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied(msg) => write!(f, "owner confirmation denied: {msg}"),
            Self::Unavailable(msg) => write!(f, "external owner confirmation unavailable: {msg}"),
        }
    }
}

impl std::error::Error for PresenceError {}

/// Подтверждение, что за компьютером владелец.
pub trait Presence: Send + Sync {
    /// Показывает запрос подтверждения с причиной `reason` и ждёт ответа владельца.
    fn confirm(&self, reason: &str) -> Result<(), PresenceError>;
}

/// *Fail-closed* реализация для сред без интерактивного подтверждения (Linux/Windows/headless).
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailablePresence;

impl Presence for UnavailablePresence {
    fn confirm(&self, _reason: &str) -> Result<(), PresenceError> {
        Err(PresenceError::Unavailable(
            "Touch ID / device owner confirmation is unavailable in this environment; \
             REG.API v2 write and destructive operations are blocked"
                .to_owned(),
        ))
    }
}

/// Заглушка для тестов: запоминает переданные `reason` и возвращает заданный исход.
#[derive(Debug)]
pub struct FakePresence {
    outcome: Result<(), PresenceError>,
    reasons: Mutex<Vec<String>>,
}

impl FakePresence {
    pub fn allow() -> Self {
        Self {
            outcome: Ok(()),
            reasons: Mutex::new(Vec::new()),
        }
    }

    pub fn deny(msg: impl Into<String>) -> Self {
        Self {
            outcome: Err(PresenceError::Denied(msg.into())),
            reasons: Mutex::new(Vec::new()),
        }
    }

    pub fn unavailable(msg: impl Into<String>) -> Self {
        Self {
            outcome: Err(PresenceError::Unavailable(msg.into())),
            reasons: Mutex::new(Vec::new()),
        }
    }

    pub fn reasons(&self) -> Vec<String> {
        self.reasons
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Presence for FakePresence {
    fn confirm(&self, reason: &str) -> Result<(), PresenceError> {
        self.reasons
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(reason.to_owned());
        self.outcome.clone()
    }
}

/// Ключи параметров, которые ставятся в начало описания диалога Touch ID,
/// чтобы домен, тип записи, адрес или сумма не обрезались при усечении строки.
const PRIORITY_KEYS: &[&str] = &[
    "amount",
    "currency",
    "dname",
    "domain",
    "domain_name",
    "domains",
    "bill_id",
    "bills",
    "service_id",
    "servtype",
    "period",
    "pay_type",
    "subdomain",
    "record_type",
    "ipaddr",
    "canonical_name",
    "mail_server",
    "target",
    "text",
    "content",
    "value",
    "nss",
    "ns0",
    "ns1",
    "flag_value",
];

/// Собирает компактную безопасную строку причины для системного диалога Touch ID.
///
/// Формат читается после «regru-mcp is trying to …»:
/// `execute <op_label>: <приоритетные параметры>`.
pub fn format_presence_reason(op_label: &str, params: &Map<String, Value>) -> String {
    let op = sanitize_fragment(op_label);
    let mut parts: Vec<String> = Vec::new();
    let mut used: Vec<&str> = Vec::new();

    for key in PRIORITY_KEYS {
        if let Some(value) = params.get(*key)
            && let Some(formatted) = format_param_entry(key, value)
        {
            parts.push(formatted);
            used.push(key);
        }
    }

    for (key, value) in params {
        if used.contains(&key.as_str()) {
            continue;
        }
        if let Some(formatted) = format_param_entry(key, value) {
            parts.push(formatted);
        }
    }

    let raw = if parts.is_empty() {
        format!("execute REG.API v2 {op}")
    } else {
        format!("execute REG.API v2 {op}: {}", parts.join(", "))
    };
    truncate_reason(&raw, MAX_REASON_LEN)
}

fn format_param_entry(key: &str, value: &Value) -> Option<String> {
    let key_clean = sanitize_fragment(key);
    let rendered = match value {
        Value::Null => return None,
        Value::String(text) => sanitize_fragment(text),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(num) => num.to_string(),
        Value::Array(items) => {
            if key == "domains" {
                let names: Vec<String> = items
                    .iter()
                    .filter_map(|item| {
                        item.get("dname")
                            .and_then(Value::as_str)
                            .or_else(|| item.as_str())
                            .map(sanitize_fragment)
                    })
                    .collect();
                if !names.is_empty() {
                    names.join("|")
                } else {
                    format!("[{} items]", items.len())
                }
            } else {
                let preview: Vec<String> = items
                    .iter()
                    .take(3)
                    .map(|item| match item {
                        Value::String(s) => sanitize_fragment(s),
                        other => sanitize_fragment(&other.to_string()),
                    })
                    .collect();
                if items.len() > 3 {
                    format!("[{}, +{}]", preview.join("|"), items.len() - 3)
                } else {
                    format!("[{}]", preview.join("|"))
                }
            }
        }
        Value::Object(map) => {
            let preview: Vec<String> = map
                .iter()
                .take(4)
                .map(|(k, v)| match v {
                    Value::String(s) => {
                        format!("{}={}", sanitize_fragment(k), sanitize_fragment(s))
                    }
                    other => format!(
                        "{}={}",
                        sanitize_fragment(k),
                        sanitize_fragment(&other.to_string())
                    ),
                })
                .collect();
            if map.len() > 4 {
                format!("{{{}, +{} more}}", preview.join(" "), map.len() - 4)
            } else {
                format!("{{{}}}", preview.join(" "))
            }
        }
    };
    if rendered.is_empty() {
        return None;
    }
    Some(format!("{key_clean}={rendered}"))
}

/// Убирает управляющие символы (переносы строк, табы), чтобы диалог оставался однострочным.
fn sanitize_fragment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = false;
    for ch in input.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim_end().to_owned()
}

fn truncate_reason(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(3);
    let mut out: String = text.chars().take(keep).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reason_prioritizes_domain_and_sanitizes_control_chars() {
        let mut params = Map::new();
        params.insert("z_extra".into(), json!("ignored-or-late"));
        params.insert("ipaddr".into(), json!("192.0.2.10"));
        params.insert("subdomain".into(), json!("www\n\tinjected"));
        params.insert("domains".into(), json!([{"dname": "example.com"}]));
        let reason = format_presence_reason("zone/add_alias", &params);
        assert!(reason.starts_with("execute REG.API v2 zone/add_alias: domains=example.com"));
        assert!(reason.contains("subdomain=www injected"));
        assert!(!reason.contains('\n'));
        assert!(reason.chars().count() <= MAX_REASON_LEN);
    }

    #[test]
    fn long_reason_truncates_cleanly() {
        let mut params = Map::new();
        params.insert("dname".into(), json!("example.com"));
        params.insert("text".into(), json!("a".repeat(300)));
        let reason = format_presence_reason("zone/add_txt", &params);
        assert_eq!(reason.chars().count(), MAX_REASON_LEN);
        assert!(reason.ends_with("..."));
        assert!(reason.contains("dname=example.com"));
    }

    #[test]
    fn unavailable_presence_is_fail_closed() {
        let p = UnavailablePresence;
        let err = p.confirm("execute REG.API v2 zone/clear").unwrap_err();
        assert!(matches!(err, PresenceError::Unavailable(_)));
    }
}
