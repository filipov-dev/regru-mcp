//! Codex: запись `[mcp_servers.<имя>]` в `$CODEX_HOME/config.toml`.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, Value, value};

use super::{ServerSpec, is_own_command};
use crate::ui::Ui;

pub const CODEX_HOME_ENV: &str = "CODEX_HOME";

pub fn codex_home(env_value: Option<OsString>, home: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    if let Some(dir) = env_value.filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    home.map(|home| home.join(".codex"))
        .context("cannot determine the home directory; set CODEX_HOME")
}

pub fn default_codex_home() -> anyhow::Result<PathBuf> {
    codex_home(std::env::var_os(CODEX_HOME_ENV), dirs::home_dir())
}

pub fn config_path(codex_home: &Path) -> PathBuf {
    codex_home.join("config.toml")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviousEntry {
    pub keys: Vec<String>,
    pub own: bool,
}

pub fn apply_entry(
    doc: &mut DocumentMut,
    spec: &ServerSpec,
) -> anyhow::Result<Option<PreviousEntry>> {
    let servers = doc
        .entry("mcp_servers")
        .or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_mut()
        .context("`mcp_servers` in the Codex config is not a table; edit it manually")?;

    let args = Array::from_iter(spec.args.iter().map(String::as_str));
    let Some(entry) = servers.get_mut(&spec.name) else {
        servers.insert(&spec.name, Item::Table(new_entry(spec, args)));
        return Ok(None);
    };
    if let Some(table) = entry.as_table_like_mut()
        && table
            .get("command")
            .and_then(Item::as_str)
            .is_some_and(is_own_command)
    {
        let keys = table.iter().map(|(key, _)| key.to_owned()).collect();
        set_value(table, "command", spec.command.as_str().into());
        set_value(table, "args", args.into());
        return Ok(Some(PreviousEntry { keys, own: true }));
    }
    let keys = match entry {
        Item::Table(table) => {
            let keys = table.iter().map(|(key, _)| key.to_owned()).collect();
            table.clear();
            table.insert("command", value(spec.command.as_str()));
            table.insert("args", value(args));
            keys
        }
        other => {
            let keys = vec![format!("<{}>", other.type_name())];
            *other = Item::Table(new_entry(spec, args));
            keys
        }
    };
    Ok(Some(PreviousEntry { keys, own: false }))
}

fn set_value(table: &mut dyn TableLike, key: &str, mut new: Value) {
    if let Some(old) = table.get(key).and_then(Item::as_value) {
        *new.decor_mut() = old.decor().clone();
    }
    match table.get_mut(key) {
        Some(item) => *item = Item::Value(new),
        None => {
            table.insert(key, Item::Value(new));
        }
    }
}

fn new_entry(spec: &ServerSpec, args: Array) -> Table {
    let mut table = Table::new();
    table.insert("command", value(spec.command.as_str()));
    table.insert("args", value(args));
    table
}

pub fn render_entry(spec: &ServerSpec) -> anyhow::Result<String> {
    let mut doc = DocumentMut::new();
    apply_entry(&mut doc, spec)?;
    Ok(doc.to_string())
}

pub fn register(
    ui: &mut dyn Ui,
    codex_home: &Path,
    spec: &ServerSpec,
    yes: bool,
) -> anyhow::Result<bool> {
    let path = config_path(codex_home);
    let original = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", path.display())),
    };
    let mut doc: DocumentMut = original
        .parse()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let previous = apply_entry(&mut doc, spec)?;

    let mut message = format!(
        "Codex config {} will get:\n\n{}",
        path.display(),
        render_entry(spec)?.trim_end()
    );
    if let Some(previous) = &previous {
        let name = &spec.name;
        let keys = previous.keys.join(", ");
        message.push_str(&if previous.own {
            format!(
                "\n\nIt updates `command` and `args` of the existing `{name}` entry (keys: {keys}) and keeps the rest."
            )
        } else {
            format!("\n\nIt replaces the existing `{name}` entry of another server (keys: {keys}).")
        });
    }
    ui.say(&message);
    if !yes && !ui.confirm("Write the Codex config?", false)? {
        return Ok(false);
    }

    let updated = doc.to_string();
    if updated == original {
        ui.say("Codex config already up to date.");
        return Ok(true);
    }
    if !codex_home.exists() {
        fs::create_dir_all(codex_home)
            .with_context(|| format!("failed to create {}", codex_home.display()))?;
    }
    fs::write(&path, updated).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(true)
}

pub fn ensure_scope(scope: super::Scope) -> anyhow::Result<()> {
    if scope != super::Scope::User {
        bail!("Codex supports only `--scope user` (config in $CODEX_HOME/config.toml)");
    }
    Ok(())
}
