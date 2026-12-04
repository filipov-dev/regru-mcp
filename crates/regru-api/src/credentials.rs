//! Учётные данные REG.RU и их хранение по профилям.
//!
//! Один профиль хранит до двух независимых контуров авторизации:
//! - `cloudvps_token` — Bearer-токен для `api.cloudvps.reg.ru`;
//! - `regru2` (`username` + `password`) — логин и пароль для `api.reg.ru/api/regru2`.
//!
//! Оба контура опциональны: можно подключить только CloudVPS, только REG.API v2 или оба
//! сразу. Значения хранятся только в системном хранилище (Keychain на macOS, Credential
//! Manager на Windows, Secret Service на Linux) под записью `credentials:<профиль>` сервиса
//! [`KEYRING_SERVICE`].

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

/// Имя сервиса записей в системном хранилище учётных данных.
pub const KEYRING_SERVICE: &str = "dev.filipov.regru-mcp";

/// Префикс учётной записи с учётными данными профиля: `credentials:<профиль>`.
pub const CREDENTIALS_PREFIX: &str = "credentials:";

/// Учётная запись учётных данных профиля в системном хранилище.
pub fn credentials_account(profile: &str) -> String {
    format!("{CREDENTIALS_PREFIX}{profile}")
}

const USES_SECRET_SERVICE: bool = cfg!(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd"
));

const SECRET_SERVICE_HINT: &str = "no Secret Service (org.freedesktop.secrets) is available \
on the D-Bus session bus. regru-mcp stores credentials only in the system keychain. \
Run it in a desktop session with a keyring daemon (GNOME Keyring, KDE Wallet, KeePassXC with \
Secret Service integration). On a headless machine start a session bus and an unlocked \
keyring first, for example: dbus-run-session -- sh, then inside it \
gnome-keyring-daemon --unlock --components=secrets (reads the keyring password from stdin)";

/// Учётные данные для `api.reg.ru/api/regru2`.
///
/// `Debug` и `Display` не раскрывают пароль, чтобы он не попал в логи и ошибки.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegRu2Credentials {
    username: String,
    password: String,
}

impl RegRu2Credentials {
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            password: password.into(),
        }
    }

    /// Логин или email основного аккаунта REG.RU.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// Пароль аккаунта или отдельный API-пароль. Использовать только в теле POST-запроса.
    pub fn password(&self) -> &str {
        &self.password
    }
}

impl fmt::Debug for RegRu2Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RegRu2Credentials(***)")
    }
}

impl fmt::Display for RegRu2Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// Учётные данные обоих контуров REG.RU для одного профиля.
///
/// `Debug` и `Display` не раскрывают токен и пароль.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RegRuCredentials {
    #[serde(skip_serializing_if = "Option::is_none")]
    cloudvps_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    regru2: Option<RegRu2Credentials>,
}

impl RegRuCredentials {
    pub fn new(cloudvps_token: Option<String>, regru2: Option<RegRu2Credentials>) -> Self {
        Self {
            cloudvps_token: cloudvps_token.filter(|token| !token.is_empty()),
            regru2,
        }
    }

    pub fn cloudvps_token(&self) -> Option<&str> {
        self.cloudvps_token.as_deref()
    }

    pub fn regru2(&self) -> Option<&RegRu2Credentials> {
        self.regru2.as_ref()
    }

    pub fn has_cloudvps(&self) -> bool {
        self.cloudvps_token
            .as_deref()
            .is_some_and(|token| !token.is_empty())
    }

    pub fn has_regru2(&self) -> bool {
        self.regru2.is_some()
    }

    pub fn is_empty(&self) -> bool {
        !self.has_cloudvps() && !self.has_regru2()
    }

    pub fn set_cloudvps_token(&mut self, token: Option<String>) {
        self.cloudvps_token = token.filter(|value| !value.is_empty());
    }

    pub fn set_regru2(&mut self, regru2: Option<RegRu2Credentials>) {
        self.regru2 = regru2;
    }

    /// Все непустые секреты профиля, которые нужно вырезать из любых ответов и ошибок.
    pub fn secrets(&self) -> Vec<&str> {
        let mut out = Vec::new();
        if let Some(token) = self.cloudvps_token() {
            out.push(token);
        }
        if let Some(regru2) = self.regru2()
            && !regru2.password().is_empty()
        {
            out.push(regru2.password());
        }
        out
    }
}

impl fmt::Debug for RegRuCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegRuCredentials")
            .field("cloudvps", &self.has_cloudvps())
            .field("regru2", &self.has_regru2())
            .finish()
    }
}

impl fmt::Display for RegRuCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// Ошибка доступа к хранилищу учётных данных.
#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    /// Запись повреждена или имеет неожиданный формат.
    #[error(
        "the stored credentials of profile `{profile}` are damaged; store them again with \
         `regru-mcp auth login --profile {profile}`"
    )]
    Damaged { profile: String },
    /// Системное хранилище недоступно (нет демона, сессии или доступа).
    #[error("the system keychain is not available: {0}")]
    Unavailable(String),
    #[error("system keychain error: {0}")]
    Backend(String),
}

/// Хранилище учётных данных по профилям.
pub trait CredentialStore: Send + Sync {
    /// Учётные данные профиля; записи нет — `None`.
    fn load(&self, profile: &str) -> Result<Option<RegRuCredentials>, CredentialError>;
    fn save(&self, profile: &str, credentials: &RegRuCredentials) -> Result<(), CredentialError>;
    /// Удаление отсутствующей записи — не ошибка.
    fn delete(&self, profile: &str) -> Result<(), CredentialError>;
}

/// Хранилище на базе системного keyring.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyringStore;

impl KeyringStore {
    fn entry(profile: &str) -> Result<keyring::Entry, CredentialError> {
        keyring::Entry::new(KEYRING_SERVICE, &credentials_account(profile))
            .map_err(|err| map_error(profile, err))
    }
}

fn map_error(profile: &str, err: keyring::Error) -> CredentialError {
    map_error_for(profile, err, USES_SECRET_SERVICE)
}

fn map_error_for(profile: &str, err: keyring::Error, secret_service: bool) -> CredentialError {
    match err {
        keyring::Error::BadEncoding(_) => CredentialError::Damaged {
            profile: profile.to_owned(),
        },
        keyring::Error::NoStorageAccess(details) | keyring::Error::PlatformFailure(details)
            if secret_service =>
        {
            CredentialError::Unavailable(format!("{SECRET_SERVICE_HINT}. Details: {details}"))
        }
        keyring::Error::NoStorageAccess(details) => {
            CredentialError::Unavailable(details.to_string())
        }
        other => CredentialError::Backend(other.to_string()),
    }
}

impl CredentialStore for KeyringStore {
    fn load(&self, profile: &str) -> Result<Option<RegRuCredentials>, CredentialError> {
        let stored = match Self::entry(profile)?.get_password() {
            Ok(stored) => stored,
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(err) => return Err(map_error(profile, err)),
        };
        serde_json::from_str(&stored)
            .map(Some)
            .map_err(|_| CredentialError::Damaged {
                profile: profile.to_owned(),
            })
    }

    fn save(&self, profile: &str, credentials: &RegRuCredentials) -> Result<(), CredentialError> {
        if credentials.is_empty() {
            return self.delete(profile);
        }
        let stored = serde_json::to_string(credentials)
            .map_err(|_| CredentialError::Backend("the credentials cannot be serialized".into()))?;
        Self::entry(profile)?
            .set_password(&stored)
            .map_err(|err| map_error(profile, err))
    }

    fn delete(&self, profile: &str) -> Result<(), CredentialError> {
        match Self::entry(profile)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(map_error(profile, err)),
        }
    }
}

/// Потокобезопасное хранилище в памяти для тестов.
#[derive(Debug, Default)]
pub struct InMemoryStore {
    entries: Mutex<HashMap<String, RegRuCredentials>>,
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, RegRuCredentials>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl CredentialStore for InMemoryStore {
    fn load(&self, profile: &str) -> Result<Option<RegRuCredentials>, CredentialError> {
        Ok(self.lock().get(profile).cloned())
    }

    fn save(&self, profile: &str, credentials: &RegRuCredentials) -> Result<(), CredentialError> {
        let mut entries = self.lock();
        if credentials.is_empty() {
            entries.remove(profile);
        } else {
            entries.insert(profile.to_owned(), credentials.clone());
        }
        Ok(())
    }

    fn delete(&self, profile: &str) -> Result<(), CredentialError> {
        self.lock().remove(profile);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_both_and_partial_contours() {
        let store = InMemoryStore::new();
        assert!(store.load("p1").unwrap().is_none());

        let cloud_only = RegRuCredentials::new(Some("tok-cloud-secret".into()), None);
        store.save("p1", &cloud_only).unwrap();
        let loaded = store.load("p1").unwrap().unwrap();
        assert_eq!(loaded.cloudvps_token(), Some("tok-cloud-secret"));
        assert!(loaded.regru2().is_none());

        let both = RegRuCredentials::new(
            Some("tok-cloud-secret".into()),
            Some(RegRu2Credentials::new("user@example.com", "pw-secret")),
        );
        store.save("p2", &both).unwrap();
        let loaded2 = store.load("p2").unwrap().unwrap();
        assert_eq!(loaded2.secrets(), vec!["tok-cloud-secret", "pw-secret"]);

        // Изоляция профилей и удаление.
        store.delete("p1").unwrap();
        assert!(store.load("p1").unwrap().is_none());
        assert!(store.load("p2").unwrap().is_some());
    }

    #[test]
    fn saving_empty_credentials_deletes_entry() {
        let store = InMemoryStore::new();
        store
            .save(
                "p1",
                &RegRuCredentials::new(Some("tok-secret".into()), None),
            )
            .unwrap();
        store.save("p1", &RegRuCredentials::default()).unwrap();
        assert!(store.load("p1").unwrap().is_none());
    }

    #[test]
    fn debug_and_display_never_reveal_secrets() {
        let creds = RegRuCredentials::new(
            Some("tok-SUPER-SECRET".into()),
            Some(RegRu2Credentials::new("admin", "pw-SUPER-SECRET")),
        );
        let dbg = format!("{creds:?}");
        let disp = format!("{creds}");
        assert!(!dbg.contains("tok-SUPER-SECRET"));
        assert!(!dbg.contains("pw-SUPER-SECRET"));
        assert!(!disp.contains("tok-SUPER-SECRET"));
        assert!(!disp.contains("pw-SUPER-SECRET"));
    }

    #[test]
    fn bad_encoding_never_leaks_bytes_and_linux_hint_mentions_secret_service() {
        let secret_bytes = b"not-utf8-secret-payload".to_vec();
        let err = map_error_for("default", keyring::Error::BadEncoding(secret_bytes), false);
        let text = err.to_string();
        assert!(!text.contains("not-utf8-secret-payload"));

        let linux_err = map_error_for(
            "default",
            keyring::Error::NoStorageAccess(Box::new(std::io::Error::other("no dbus"))),
            true,
        );
        assert!(linux_err.to_string().contains("Secret Service"));
    }
}
