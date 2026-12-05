//! Учётные данные REG.RU из файла секрета (`credentials_file` в настройках HTTP-режима).
//!
//! В контейнере (Docker, Kubernetes) системного хранилища нет, поэтому учётные данные могут
//! приходить файлом секрета (`/run/secrets/regru-credentials.toml`). Файл должен быть
//! обычным файлом без прав для группы и остальных (`0600` или `0400`): права проверяются
//! у уже открытого файла (`fstat`), чтобы исключить подмену между проверкой и чтением.
//! Символическая ссылка допускается (так монтирует секреты Kubernetes): проверяется файл,
//! на который она ведёт.
//!
//! Содержимое файла в логи и ответы MCP не попадает.

use std::io::Read;
use std::path::Path;

use anyhow::{Context as _, anyhow, bail};
use regru_api::credentials::{RegRu2Credentials, RegRuCredentials};
use serde::Deserialize;
use zeroize::Zeroizing;

/// Верхняя граница размера файла учётных данных (токены и логин/пароль компактны).
const MAX_CREDENTIALS_FILE_BYTES: usize = 16 * 1024;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CredentialsFileDoc {
    cloudvps_token: Option<String>,
    regru2: Option<RegRu2FileDoc>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RegRu2FileDoc {
    username: String,
    password: String,
}

/// Читает и проверяет TOML-файл с учётными данными CloudVPS и/или REG.API v2.
pub fn load(path: &Path) -> anyhow::Result<RegRuCredentials> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("cannot open credentials file {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("cannot read credentials file {}", path.display()))?;
    if !metadata.is_file() {
        bail!("credentials file {} is not a regular file", path.display());
    }
    check_permissions(path, &metadata)?;

    let limit = MAX_CREDENTIALS_FILE_BYTES as u64 + 1;
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(limit)
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read credentials file {}", path.display()))?;
    if bytes.len() > MAX_CREDENTIALS_FILE_BYTES {
        bail!(
            "credentials file {} is larger than {MAX_CREDENTIALS_FILE_BYTES} bytes",
            path.display()
        );
    }
    let text = Zeroizing::new(
        String::from_utf8(std::mem::take(&mut *bytes))
            .map_err(|_| anyhow!("credentials file {} is not valid UTF-8", path.display()))?,
    );
    let doc: CredentialsFileDoc = toml::from_str(&text)
        .map_err(|err| anyhow!("cannot parse credentials file {}: {err}", path.display()))?;

    let cloudvps = doc
        .cloudvps_token
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let regru2 = match doc.regru2 {
        Some(r) => {
            let username = r.username.trim().to_owned();
            let password = r.password.trim().to_owned();
            if username.is_empty() || password.is_empty() {
                bail!(
                    "credentials file {}: `[regru2]` requires non-empty `username` and `password`",
                    path.display()
                );
            }
            Some(RegRu2Credentials::new(username, password))
        }
        None => None,
    };

    let creds = RegRuCredentials::new(cloudvps, regru2);
    if creds.is_empty() {
        bail!(
            "credentials file {} defines neither `cloudvps_token` nor `[regru2]`",
            path.display()
        );
    }
    Ok(creds)
}

#[cfg(unix)]
fn check_permissions(path: &Path, metadata: &std::fs::Metadata) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        bail!(
            "credentials file {} is accessible by other users (mode {mode:04o}): allow access \
             only for its owner (chmod 600, or mode 0400 for a Docker secret)",
            path.display()
        );
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_permissions(path: &Path, _metadata: &std::fs::Metadata) -> anyhow::Result<()> {
    bail!(
        "`credentials_file` {} is supported only on Unix (Docker and Kubernetes secrets); store \
         credentials in the system keychain with `regru-mcp auth login` instead",
        path.display()
    )
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn write(dir: &Path, name: &str, text: &str, mode: u32) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn loads_owner_only_credentials_file_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let content = r#"
cloudvps_token = "cvps-tok-123"

[regru2]
username = "ops@example.com"
password = "secret-password"
"#;
        for mode in [0o600, 0o400] {
            let path = write(dir.path(), &format!("creds-{mode:o}.toml"), content, mode);
            let creds = load(&path).unwrap();
            assert_eq!(creds.cloudvps_token(), Some("cvps-tok-123"));
            let r2 = creds.regru2().unwrap();
            assert_eq!(r2.username(), "ops@example.com");
            assert_eq!(r2.password(), "secret-password");
        }

        let target = dir.path().join("creds-600.toml");
        let link = dir.path().join("link.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(load(&link).is_ok());
    }

    #[test]
    fn rejects_open_permissions_or_empty_credentials_files() {
        let dir = tempfile::tempdir().unwrap();
        let valid = "cloudvps_token = \"tok\"\n";

        let open = write(dir.path(), "open.toml", valid, 0o644);
        let err = load(&open).unwrap_err().to_string();
        assert!(err.contains("accessible by other users"), "{err}");

        let empty = write(dir.path(), "empty.toml", "# empty\n", 0o600);
        let err = load(&empty).unwrap_err().to_string();
        assert!(
            err.contains("neither `cloudvps_token` nor `[regru2]`"),
            "{err}"
        );

        let bad_field = write(dir.path(), "bad.toml", "unknown = 1\n", 0o600);
        assert!(load(&bad_field).is_err());

        let subdir = dir.path().join("subdir");
        std::fs::create_dir(&subdir).unwrap();
        std::fs::set_permissions(&subdir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(load(&subdir).is_err());
    }
}
