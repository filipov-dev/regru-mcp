//! Политика доступа к локальным файлам для `save_to`.

use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePolicyError(pub String);

impl fmt::Display for FilePolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FilePolicyError {}

#[derive(Debug, Clone)]
pub struct FilePolicy {
    roots: Vec<PathBuf>,
    base_dir: Option<PathBuf>,
    disabled: bool,
}

pub const LOCAL_FILES_DISABLED: &str = "local files are not available: this server cannot read \
    or write files on the agent's machine";

impl FilePolicy {
    pub fn with_defaults(extra: &[PathBuf]) -> Result<Self, FilePolicyError> {
        let cwd = std::env::current_dir().ok();
        let home = home_dir().and_then(|home| home.canonicalize().ok());
        let mut defaults = Vec::new();
        if let Some(cwd) = cwd.as_ref().and_then(|cwd| cwd.canonicalize().ok()) {
            if cwd.parent().is_none() || Some(&cwd) == home.as_ref() {
                tracing::warn!(
                    cwd = %cwd.display(),
                    "рабочий каталог слишком широкий и не добавлен в разрешённые корни файлов"
                );
            } else {
                defaults.push(cwd);
            }
        }
        match std::env::temp_dir().canonicalize() {
            Ok(tmp) => defaults.push(tmp),
            Err(err) => tracing::warn!(%err, "временный каталог недоступен"),
        }

        let mut policy = Self::new(extra)?;
        for root in defaults {
            policy.push_root(root);
        }
        policy.base_dir = cwd;
        Ok(policy)
    }

    pub fn new(roots: &[PathBuf]) -> Result<Self, FilePolicyError> {
        let mut policy = Self {
            roots: Vec::new(),
            base_dir: None,
            disabled: false,
        };
        for root in roots {
            let canonical = root.canonicalize().map_err(|err| {
                FilePolicyError(format!(
                    "allowed path `{}` is not accessible: {err}",
                    root.display()
                ))
            })?;
            if !canonical.is_dir() {
                return Err(FilePolicyError(format!(
                    "allowed path `{}` is not a directory",
                    root.display()
                )));
            }
            policy.push_root(canonical);
        }
        Ok(policy)
    }

    pub fn disabled() -> Self {
        Self {
            roots: Vec::new(),
            base_dir: None,
            disabled: true,
        }
    }

    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    pub fn with_base_dir(mut self, base_dir: impl Into<PathBuf>) -> Self {
        self.base_dir = Some(base_dir.into());
        self
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    fn push_root(&mut self, root: PathBuf) {
        if !self.roots.contains(&root) {
            self.roots.push(root);
        }
    }

    pub fn check_write(&self, path: &str) -> Result<PathBuf, FilePolicyError> {
        self.ensure_enabled()?;
        let absolute = self.absolute(path)?;
        let file_name = match absolute.components().next_back() {
            Some(Component::Normal(name)) => name.to_owned(),
            _ => {
                return Err(FilePolicyError(format!(
                    "`{path}` must end with a file name"
                )));
            }
        };
        let parent = absolute
            .parent()
            .ok_or_else(|| FilePolicyError(format!("`{path}` has no parent directory")))?;
        let parent = parent
            .canonicalize()
            .map_err(|err| self.io_error(path, &err))?;
        self.ensure_inside(path, &parent)?;
        let target = parent.join(file_name);
        if target.symlink_metadata().is_ok() {
            return Err(FilePolicyError(format!(
                "`{path}` already exists; choose a new file name (existing files are never overwritten)"
            )));
        }
        Ok(target)
    }

    fn ensure_enabled(&self) -> Result<(), FilePolicyError> {
        if self.disabled {
            return Err(FilePolicyError(LOCAL_FILES_DISABLED.to_owned()));
        }
        Ok(())
    }

    fn absolute(&self, path: &str) -> Result<PathBuf, FilePolicyError> {
        if path.trim().is_empty() {
            return Err(FilePolicyError("file path is empty".into()));
        }
        let path = Path::new(path);
        if path.is_absolute() {
            return Ok(path.to_path_buf());
        }
        match &self.base_dir {
            Some(base) => Ok(base.join(path)),
            None => Err(FilePolicyError(format!(
                "`{}` is not an absolute path",
                path.display()
            ))),
        }
    }

    fn ensure_inside(&self, original: &str, canonical: &Path) -> Result<(), FilePolicyError> {
        if self.roots.iter().any(|root| canonical.starts_with(root)) {
            return Ok(());
        }
        Err(FilePolicyError(format!(
            "`{original}` is outside the allowed directories ({}); the user can allow more \
             directories for the server's profile with `regru-mcp ui`",
            self.describe_roots()
        )))
    }

    fn io_error(&self, path: &str, err: &io::Error) -> FilePolicyError {
        let reason = match err.kind() {
            io::ErrorKind::NotFound => "does not exist".to_owned(),
            io::ErrorKind::PermissionDenied => "is not accessible (permission denied)".to_owned(),
            _ => format!("is not accessible: {err}"),
        };
        FilePolicyError(format!("`{path}` {reason}"))
    }

    pub fn describe_roots(&self) -> String {
        if self.disabled {
            return "none (local files are disabled)".to_owned();
        }
        if self.roots.is_empty() {
            return "none".to_owned();
        }
        self.roots
            .iter()
            .map(|root| display_path(root))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(local) = text.strip_prefix(r"\\?\") {
        local.to_owned()
    } else {
        text
    }
}

fn home_dir() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn check_write_allows_new_file_inside_root_and_blocks_outside() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("root");
        let outside = base.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("existing.json"), "{}").unwrap();

        let policy = FilePolicy::new(std::slice::from_ref(&root))
            .unwrap()
            .with_base_dir(&root);

        let target = policy.check_write("out.json").unwrap();
        assert_eq!(target, root.join("out.json"));

        assert!(policy.check_write("existing.json").is_err());
        assert!(policy.check_write("../outside/leak.json").is_err());
    }
}
