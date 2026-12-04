//! Ошибки клиентов REG.RU (CloudVPS и REG.API v2).
//!
//! Тексты ошибок адресованы MCP-клиенту и не содержат учётных данных.

/// Предельный размер тела ответа в тексте [`RegRuError::Http`] — 8 КиБ.
pub const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;

/// Ошибка клиентов REG.RU.
#[derive(Debug, thiserror::Error)]
pub enum RegRuError {
    /// Сбой сети, соединения или HTTP-клиента.
    #[error("network error: {0}")]
    Network(String),

    /// API отклонил авторизацию (неверный Bearer-токен, логин или пароль).
    #[error("{contour} rejected authentication: {message}")]
    AuthRejected {
        contour: &'static str,
        message: String,
    },

    /// REG.API v2 отклонил запрос из-за ограничения по IP-адресу.
    #[error(
        "REG.API v2 denied access by IP address ({0}); add your current outbound IP to the \
         API IP whitelist in the REG.RU control panel"
    )]
    IpNotAllowed(String),

    /// В хранилище нет учётных данных для нужного контура профиля.
    #[error(
        "no {contour} credentials are stored for profile `{profile}`; store them with \
         `regru-mcp auth login --profile {profile}`"
    )]
    NoCredentials {
        profile: String,
        contour: &'static str,
    },

    /// Системное хранилище учётных данных недоступно или запись повреждена.
    #[error("credential store error: {0}")]
    Store(String),

    /// API вернул HTTP-статус вне 2xx; тело обрезается до [`MAX_ERROR_BODY_BYTES`].
    #[error("REG.RU returned HTTP {status}: {body}")]
    Http { status: u16, body: String },

    /// REG.API v2 вернул бизнес-ошибку в JSON (`"result": "error"` при HTTP 200).
    #[error("{}", format_api_error(.code.as_deref(), .message))]
    Api {
        code: Option<String>,
        message: String,
    },

    /// Тело ответа не разбирается как JSON.
    #[error("REG.RU response is not valid JSON: {0}")]
    Json(String),

    /// Тело ответа превышает допустимый предел.
    #[error(
        "the REG.RU response is larger than {limit} bytes and was not returned; narrow the \
         request or select less with the `jq` argument"
    )]
    TooLarge { limit: usize },

    /// Недопустимый путь API.
    #[error("invalid API path `{0}`")]
    InvalidPath(String),
}

fn format_api_error(code: Option<&str>, message: &str) -> String {
    match code {
        Some(code) if !code.is_empty() => format!("REG.API v2 error `{code}`: {message}"),
        _ => format!("REG.API v2 error: {message}"),
    }
}

/// Обрезает тело не-2xx ответа до [`MAX_ERROR_BODY_BYTES`] по границе UTF-8 символа.
pub(crate) fn truncated_body(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    if text.len() <= MAX_ERROR_BODY_BYTES {
        return text.into_owned();
    }
    let mut cut = MAX_ERROR_BODY_BYTES;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut text = text[..cut].to_owned();
    text.push_str(" (truncated)");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_body_is_truncated_on_char_boundary() {
        let body = "ё".repeat(5000);
        let text = truncated_body(body.as_bytes());
        assert!(text.len() <= MAX_ERROR_BODY_BYTES + " (truncated)".len());
        assert!(text.ends_with("(truncated)"));
        let cut = text.trim_end_matches(" (truncated)");
        assert!(cut.chars().all(|c| c == 'ё'));
    }

    #[test]
    fn short_body_stays_as_is() {
        assert_eq!(truncated_body(b"Bad gateway"), "Bad gateway");
        assert_eq!(truncated_body(&[0xFF, 0xFE]), "\u{FFFD}\u{FFFD}");
    }
}
