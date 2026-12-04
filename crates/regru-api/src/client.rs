//! Клиент обоих контуров REG.RU (`cloudvps` и `regru2`).
//!
//! Границы безопасности:
//! - учётные данные загружаются из [`CredentialStore`] по имени профиля;
//! - пароль `regru2` передаётся только в теле `POST` (`input_data`), никогда в query/URL;
//! - бизнес-ошибки `regru2` при `HTTP 200` (`result: "error"`) нормализуются в [`RegRuError`];
//! - известные секреты (Bearer-токен и пароль) вырезаются из ошибок и ответов ([`RegRuClient::scrub`]).

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::credentials::{CredentialStore, RegRuCredentials};
use crate::error::{RegRuError, truncated_body};
use crate::spec::{Api, HttpMethod};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
pub const READ_TIMEOUT: Duration = Duration::from_secs(120);
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const SCRUBBED: &str = "[redacted]";

/// Клиент REG.RU с доступом к обоим контурам API.
#[derive(Clone)]
pub struct RegRuClient {
    http: reqwest::Client,
    cloudvps_base: reqwest::Url,
    regru2_base: reqwest::Url,
    store: Arc<dyn CredentialStore>,
    profile: String,
    max_response_bytes: usize,
    timeout: Option<Duration>,
    secrets: Arc<Mutex<Vec<String>>>,
}

impl fmt::Debug for RegRuClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegRuClient")
            .field("profile", &self.profile)
            .field("cloudvps_base", &self.cloudvps_base.as_str())
            .field("regru2_base", &self.regru2_base.as_str())
            .field("max_response_bytes", &self.max_response_bytes)
            .finish_non_exhaustive()
    }
}

impl RegRuClient {
    pub fn new(
        cloudvps_base: reqwest::Url,
        regru2_base: reqwest::Url,
        store: Arc<dyn CredentialStore>,
        profile: String,
        max_response_bytes: usize,
    ) -> Result<Self, RegRuError> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .user_agent(format!("regru-mcp/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| RegRuError::Network(err.to_string()))?;
        Ok(Self {
            http,
            cloudvps_base,
            regru2_base,
            store,
            profile,
            max_response_bytes,
            timeout: None,
            secrets: Arc::new(Mutex::new(Vec::new())),
        })
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn max_response_bytes(&self) -> usize {
        self.max_response_bytes
    }

    pub fn with_response_limit(&self, limit: usize) -> Self {
        let mut clone = self.clone();
        clone.max_response_bytes = limit;
        clone
    }

    pub fn with_timeout(&self, timeout: Option<Duration>) -> Self {
        let mut clone = self.clone();
        clone.timeout = timeout;
        clone
    }

    /// Проверяет, какие контуры авторизованы в хранилище профиля.
    pub fn loaded_credentials(&self) -> Result<Option<RegRuCredentials>, RegRuError> {
        let creds = self
            .store
            .load(&self.profile)
            .map_err(|err| RegRuError::Store(err.to_string()))?;
        if let Some(ref c) = creds {
            self.remember_secrets(c);
        }
        Ok(creds)
    }

    fn remember_secrets(&self, creds: &RegRuCredentials) {
        let mut guard = self
            .secrets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for secret in creds.secrets() {
            if !secret.is_empty() && !guard.iter().any(|existing| existing == secret) {
                guard.push(secret.to_owned());
            }
        }
    }

    /// Вырезает все известные секреты профиля из произвольного текста.
    pub fn scrub(&self, mut text: String) -> String {
        let guard = self
            .secrets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for secret in guard.iter() {
            if !secret.is_empty() && text.contains(secret.as_str()) {
                text = text.replace(secret.as_str(), SCRUBBED);
            }
        }
        text
    }

    fn scrub_err(&self, err: RegRuError) -> RegRuError {
        match err {
            RegRuError::Network(msg) => RegRuError::Network(self.scrub(msg)),
            RegRuError::AuthRejected { contour, message } => RegRuError::AuthRejected {
                contour,
                message: self.scrub(message),
            },
            RegRuError::IpNotAllowed(msg) => RegRuError::IpNotAllowed(self.scrub(msg)),
            RegRuError::Store(msg) => RegRuError::Store(self.scrub(msg)),
            RegRuError::Http { status, body } => RegRuError::Http {
                status,
                body: self.scrub(body),
            },
            RegRuError::Api { code, message } => RegRuError::Api {
                code,
                message: self.scrub(message),
            },
            RegRuError::Json(msg) => RegRuError::Json(self.scrub(msg)),
            other => other,
        }
    }

    /// Выполняет запрос к `api.cloudvps.reg.ru`.
    pub async fn cloudvps_call(
        &self,
        method: HttpMethod,
        path: &str,
        query: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<Value, RegRuError> {
        let result = self.cloudvps_call_inner(method, path, query, body).await;
        result.map_err(|err| self.scrub_err(err))
    }

    async fn cloudvps_call_inner(
        &self,
        method: HttpMethod,
        path: &str,
        query: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<Value, RegRuError> {
        if !is_plain_path(path) {
            return Err(RegRuError::InvalidPath(path.to_owned()));
        }
        let creds = self
            .loaded_credentials()?
            .ok_or_else(|| RegRuError::NoCredentials {
                profile: self.profile.clone(),
                contour: "CloudVPS",
            })?;
        let token = creds
            .cloudvps_token()
            .ok_or_else(|| RegRuError::NoCredentials {
                profile: self.profile.clone(),
                contour: "CloudVPS",
            })?;

        let mut url = join_base_and_path(&self.cloudvps_base, path)?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                if !v.is_empty() {
                    pairs.append_pair(k, v);
                }
            }
        }

        let req_method = match method {
            HttpMethod::Get => reqwest::Method::GET,
            HttpMethod::Post => reqwest::Method::POST,
            HttpMethod::Put => reqwest::Method::PUT,
            HttpMethod::Delete => reqwest::Method::DELETE,
        };
        let mut req = self
            .http
            .request(req_method, url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(json_body) = body {
            req = req.json(json_body);
        }
        if let Some(timeout) = self.timeout {
            req = req.timeout(timeout);
        }

        let response = req
            .send()
            .await
            .map_err(|err| RegRuError::Network(err.to_string()))?;
        let status = response.status();
        let bytes = read_limited_body(response, self.max_response_bytes).await?;

        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(RegRuError::AuthRejected {
                contour: "CloudVPS",
                message: format!("HTTP {}: {}", status.as_u16(), truncated_body(&bytes)),
            });
        }
        if !status.is_success() {
            return Err(RegRuError::Http {
                status: status.as_u16(),
                body: truncated_body(&bytes),
            });
        }
        if status.as_u16() == 204 || bytes.is_empty() {
            return Ok(serde_json::json!({
                "status": status.as_u16(),
                "message": "Operation completed with no response body."
            }));
        }
        serde_json::from_slice(&bytes).map_err(|err| RegRuError::Json(err.to_string()))
    }

    /// Выполняет `POST` запрос к `api.reg.ru/api/regru2/<method_path>`.
    pub async fn regru2_call(
        &self,
        path: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, RegRuError> {
        let result = self.regru2_call_inner(path, params).await;
        result.map_err(|err| self.scrub_err(err))
    }

    async fn regru2_call_inner(
        &self,
        path: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, RegRuError> {
        if !is_plain_path(path) {
            return Err(RegRuError::InvalidPath(path.to_owned()));
        }
        let creds = self
            .loaded_credentials()?
            .ok_or_else(|| RegRuError::NoCredentials {
                profile: self.profile.clone(),
                contour: "REG.API v2",
            })?;
        let regru2 = creds.regru2().ok_or_else(|| RegRuError::NoCredentials {
            profile: self.profile.clone(),
            contour: "REG.API v2",
        })?;

        let url = join_base_and_path(&self.regru2_base, path)?;

        let mut input_data = params.clone();
        // Учётные данные добавляются клиентом последними, чтобы параметры вызова не могли их подменить.
        input_data.insert(
            "username".to_owned(),
            Value::String(regru2.username().to_owned()),
        );
        input_data.insert(
            "password".to_owned(),
            Value::String(regru2.password().to_owned()),
        );

        let input_data_json =
            serde_json::to_string(&input_data).map_err(|err| RegRuError::Json(err.to_string()))?;

        let mut req = self
            .http
            .post(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&[
                ("input_format", "json"),
                ("output_format", "json"),
                ("io_encoding", "utf8"),
                ("input_data", input_data_json.as_str()),
            ]);
        if let Some(timeout) = self.timeout {
            req = req.timeout(timeout);
        }

        let response = req
            .send()
            .await
            .map_err(|err| RegRuError::Network(err.to_string()))?;
        let status = response.status();
        let bytes = read_limited_body(response, self.max_response_bytes).await?;

        if !status.is_success() {
            return Err(RegRuError::Http {
                status: status.as_u16(),
                body: truncated_body(&bytes),
            });
        }

        let value: Value =
            serde_json::from_slice(&bytes).map_err(|err| RegRuError::Json(err.to_string()))?;

        if value.get("result").and_then(Value::as_str) == Some("error") {
            let code = value
                .get("error_code")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let text = value
                .get("error_text")
                .and_then(Value::as_str)
                .unwrap_or("unknown REG.API v2 error")
                .to_owned();
            if let Some(ref c) = code {
                if c == "ACCESS_DENIED_BY_IP" || c.contains("IP_ACCESS") {
                    return Err(RegRuError::IpNotAllowed(text));
                }
                if matches!(
                    c.as_str(),
                    "PASSWORD_AUTH_FAILED" | "INVALID_AUTH" | "AUTH_ERROR" | "NO_AUTH"
                ) {
                    return Err(RegRuError::AuthRejected {
                        contour: "REG.API v2",
                        message: format!("{c}: {text}"),
                    });
                }
            }
            return Err(RegRuError::Api {
                code,
                message: text,
            });
        }

        Ok(value)
    }

    /// Проверяет учётные данные CloudVPS живым read-only запросом.
    pub async fn verify_cloudvps(&self) -> Result<Value, RegRuError> {
        self.cloudvps_call(HttpMethod::Get, "/v1/balance_data", &[], None)
            .await
    }

    /// Проверяет учётные данные REG.API v2 живым read-only запросом.
    pub async fn verify_regru2(&self) -> Result<Value, RegRuError> {
        self.regru2_call("/user/get_balance", &Map::new()).await
    }

    /// Проверяет, настроены ли учётные данные указанного контура.
    pub fn has_contour(&self, api: Api) -> Result<bool, RegRuError> {
        let Some(creds) = self.loaded_credentials()? else {
            return Ok(false);
        };
        Ok(match api {
            Api::CloudVps => creds.has_cloudvps(),
            Api::RegRu2 => creds.has_regru2(),
        })
    }
}

/// Проверяет, что путь — простой абсолютный путь без `%`, `.`, `..`, query и фрагмента.
pub fn is_plain_path(path: &str) -> bool {
    if !path.starts_with('/') || path.contains('?') || path.contains('#') || path.contains('%') {
        return false;
    }
    if path == "/" {
        return false;
    }
    if path.ends_with('/') {
        return false;
    }
    path.split('/').skip(1).all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'@'))
    })
}

/// Процентное кодирование одного сегмента URL-пути.
pub fn encode_path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn join_base_and_path(base: &reqwest::Url, path: &str) -> Result<reqwest::Url, RegRuError> {
    let mut url = base.clone();
    let base_path = url.path().trim_end_matches('/');
    let combined = format!("{base_path}{path}");
    url.set_path(&combined);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

async fn read_limited_body(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, RegRuError> {
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| RegRuError::Network(err.to_string()))?
    {
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(RegRuError::TooLarge { limit });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::credentials::{InMemoryStore, RegRu2Credentials};

    fn test_client(server: &MockServer, creds: RegRuCredentials) -> RegRuClient {
        let store = Arc::new(InMemoryStore::new());
        store.save("test", &creds).unwrap();
        let base: reqwest::Url = server.uri().parse().unwrap();
        let regru2_base: reqwest::Url = format!("{}/api/regru2", server.uri()).parse().unwrap();
        RegRuClient::new(
            base,
            regru2_base,
            store,
            "test".to_owned(),
            DEFAULT_MAX_RESPONSE_BYTES,
        )
        .unwrap()
    }

    #[test]
    fn plain_path_validation_rejects_traversal_and_percent_encoding() {
        assert!(is_plain_path("/v1/reglets/123"));
        assert!(is_plain_path("/v1/ips/2001:db8::1"));
        assert!(is_plain_path("/zone/add_alias"));
        assert!(!is_plain_path("v1/reglets"));
        assert!(!is_plain_path("/v1/reglets/"));
        assert!(!is_plain_path("/v1/../secret"));
        assert!(!is_plain_path("/v1/actio%6E"));
        assert!(!is_plain_path("/v1/reglets?foo=1"));
    }

    #[tokio::test]
    async fn cloudvps_sends_bearer_handles_204_and_scrubs_token_on_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/balance_data"))
            .and(header("Authorization", "Bearer tok-secret-123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"balance": 100})))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/v1/reglets/42"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/oops"))
            .respond_with(ResponseTemplate::new(500).set_body_string("echo tok-secret-123"))
            .mount(&server)
            .await;

        let client = test_client(
            &server,
            RegRuCredentials::new(Some("tok-secret-123".into()), None),
        );

        let bal = client
            .cloudvps_call(HttpMethod::Get, "/v1/balance_data", &[], None)
            .await
            .unwrap();
        assert_eq!(bal["balance"], 100);

        let del = client
            .cloudvps_call(HttpMethod::Delete, "/v1/reglets/42", &[], None)
            .await
            .unwrap();
        assert_eq!(del["status"], 204);

        let err = client
            .cloudvps_call(HttpMethod::Get, "/v1/oops", &[], None)
            .await
            .unwrap_err()
            .to_string();
        assert!(!err.contains("tok-secret-123"));
        assert!(err.contains(SCRUBBED));
    }

    #[tokio::test]
    async fn regru2_sends_credentials_in_post_body_and_turns_200_error_into_err() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/regru2/user/get_balance"))
            .and(body_string_contains("input_format=json"))
            .and(body_string_contains("pw-secret-999"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "result": "success",
                "answer": { "prepay": "500.00" }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/regru2/zone/add_alias"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "result": "error",
                "error_code": "ACCESS_DENIED_BY_IP",
                "error_text": "Access from 198.51.100.1 denied for pw-secret-999"
            })))
            .mount(&server)
            .await;

        let client = test_client(
            &server,
            RegRuCredentials::new(
                None,
                Some(RegRu2Credentials::new("user@example.com", "pw-secret-999")),
            ),
        );

        let ok = client
            .regru2_call("/user/get_balance", &Map::new())
            .await
            .unwrap();
        assert_eq!(ok["result"], "success");

        let err = client
            .regru2_call("/zone/add_alias", &Map::new())
            .await
            .unwrap_err();
        assert!(matches!(err, RegRuError::IpNotAllowed(_)));
        let msg = err.to_string();
        assert!(!msg.contains("pw-secret-999"));
        assert!(msg.contains(SCRUBBED));
    }

    #[tokio::test]
    async fn missing_contour_credentials_fails_before_http() {
        let server = MockServer::start().await;
        let client = test_client(
            &server,
            RegRuCredentials::new(Some("only-cloud".into()), None),
        );
        let err = client
            .regru2_call("/user/get_balance", &Map::new())
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            RegRuError::NoCredentials {
                contour: "REG.API v2",
                ..
            }
        ));
    }
}
