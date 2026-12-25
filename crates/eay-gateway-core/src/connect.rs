//! Connects coding tools on this machine to the gateway by editing their own config files, and undoes it.
//! Only the keys the gateway needs are touched. What they held before is kept in a file next to the
//! config, so the command line and every running gateway see the same state.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, TableLike};

/// Sent when no key is given: the tool needs one, the gateway accepts any on this machine.
const ANY_KEY: &str = "eay-gateway";
const CODEX_PROVIDER: &str = "model_providers.eay";

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("unknown tool '{0}'; supported: claude-code, codex, antigravity")]
    UnknownTool(String),
    #[error("{0} was not found on this computer; install it and start it once first")]
    NotInstalled(&'static str),
    #[error("{0} was not connected by eay-gateway, so there is nothing to undo")]
    NotConnected(&'static str),
    #[error("nothing was changed: {} changed since connecting. Use force to restore the old values anyway", .0.join(", "))]
    Edited(Vec<String>),
    #[error("{0}")]
    BadRequest(String),
    #[error("{}: {reason}; the file was left as it is", path.display())]
    BadConfig { path: PathBuf, reason: String },
    #[error("{0}")]
    Io(String),
}

/// The folders the tools keep their config in.
pub struct Dirs {
    pub claude: PathBuf,
    pub codex: PathBuf,
    /// Shared by the Antigravity CLI, app and editor extensions.
    pub antigravity: PathBuf,
}

impl Dirs {
    pub fn from_env() -> Result<Self, ConnectError> {
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = var("HOME").or_else(|| var("USERPROFILE"));
        let in_home =
            |default: &str| home.as_ref().map(|h| h.join(default)).ok_or_else(|| ConnectError::Io("cannot find your home folder".into()));
        let dir = |name: &str, default: &str| var(name).map_or_else(|| in_home(default), Ok);
        Ok(Self {
            claude: dir("CLAUDE_CONFIG_DIR", ".claude")?,
            codex: dir("CODEX_HOME", ".codex")?,
            antigravity: in_home(".gemini/config")?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Uses this gateway.
    Connected,
    /// Uses the tool's own default service.
    NotConnected,
    /// Set up for another address.
    Elsewhere,
    /// The config file cannot be read; see `error`.
    Unreadable,
}

#[derive(Debug, Serialize)]
pub struct ToolState {
    pub id: &'static str,
    pub name: &'static str,
    pub config_path: PathBuf,
    pub installed: bool,
    pub state: State,
    /// Where the tool sends its requests, unless it is its default service.
    pub base_url: Option<String>,
    /// Connected by eay-gateway, so `disconnect` can undo it.
    pub managed: bool,
    pub error: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Tool {
    ClaudeCode,
    Codex,
    Antigravity,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Change {
    previous: Option<Value>,
    written: Option<Value>,
}

/// Config key → what it held before and what `connect` wrote.
type Backup = BTreeMap<String, Change>;

/// `http://host:port`, without the `/v1` some tools want at the end.
pub fn normalize_url(url: &str) -> Result<String, ConnectError> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix("/v1").unwrap_or(url);
    match url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) {
        Some(host) if !host.is_empty() && !host.contains(char::is_whitespace) => Ok(url.to_string()),
        _ => Err(ConnectError::BadRequest(format!("'{url}' is not an http:// or https:// address"))),
    }
}

/// Whether both addresses mean the same gateway; the loopback names count as one.
fn same_gateway(a: &str, b: &str) -> bool {
    let plain = |u: &str| {
        let u = normalize_url(u).ok()?.to_ascii_lowercase();
        Some(u.replace("://localhost", "://127.0.0.1").replace("://[::1]", "://127.0.0.1"))
    };
    plain(a).is_some_and(|a| Some(a) == plain(b))
}

pub fn list(dirs: &Dirs, url: &str) -> Vec<ToolState> {
    [Tool::ClaudeCode, Tool::Codex, Tool::Antigravity].iter().map(|t| t.state(dirs, url)).collect()
}

/// Points `tool` at the gateway on `url`. Without a `key`, one set by an earlier connect stays.
pub fn connect(dirs: &Dirs, tool: &str, url: &str, key: Option<&str>) -> Result<ToolState, ConnectError> {
    let tool = Tool::find(tool)?;
    let url = normalize_url(url)?;
    let key = key.map(str::trim).filter(|k| !k.is_empty());
    if !tool.installed(dirs) {
        return Err(ConnectError::NotInstalled(tool.name()));
    }
    let path = tool.config(dirs);
    let mut config = Config::load(&path)?;
    let mut backup = load_backup(&path)?.unwrap_or_default();
    let mut changed = false;
    for (name, value) in tool.wanted(&config, &backup, &url, key) {
        let current = config.get(name);
        if current == value {
            continue;
        }
        // The first backup wins, unless the user has set a value of their own since.
        let previous = match backup.remove(name) {
            Some(c) if c.written == current => c.previous,
            _ => current,
        };
        config.set(name, value.as_ref()).map_err(|reason| ConnectError::BadConfig { path: path.clone(), reason })?;
        backup.insert(name.to_string(), Change { previous, written: value });
        changed = true;
    }
    if changed {
        // Backup first: if the second write fails, connecting again or disconnecting still works.
        save(&backup_path(&path), &json!(backup).to_string())?;
        save(&path, &config.text()?)?;
    }
    Ok(tool.state(dirs, &url))
}

/// Puts back what `connect` replaced. Values edited since then stop it, unless `force` is set.
pub fn disconnect(dirs: &Dirs, tool: &str, url: &str, force: bool) -> Result<ToolState, ConnectError> {
    let tool = Tool::find(tool)?;
    let path = tool.config(dirs);
    let backup = load_backup(&path)?.ok_or(ConnectError::NotConnected(tool.name()))?;
    let mut config = Config::load(&path)?;
    let mut edited: Vec<String> = Vec::new();
    for (name, change) in &backup {
        let current = config.get(name);
        if current != change.written && current != change.previous {
            edited.push(name.clone());
        }
        config.set(name, change.previous.as_ref()).map_err(|reason| ConnectError::BadConfig { path: path.clone(), reason })?;
    }
    // Options the user added to a provider that `connect` made: Codex refuses to start with only those left.
    if tool == Tool::Codex && config.get("model_providers.eay.name").is_none() {
        edited.extend(config.remove_table(CODEX_PROVIDER).into_iter().map(|k| format!("{CODEX_PROVIDER}.{k}")));
    }
    if !edited.is_empty() && !force {
        return Err(ConnectError::Edited(edited));
    }
    save(&path, &config.text()?)?;
    let file = backup_path(&path);
    std::fs::remove_file(&file).map_err(|e| ConnectError::Io(format!("cannot remove {}: {e}", file.display())))?;
    Ok(tool.state(dirs, url))
}

impl Tool {
    fn find(id: &str) -> Result<Self, ConnectError> {
        match id {
            "claude-code" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            "antigravity" => Ok(Self::Antigravity),
            _ => Err(ConnectError::UnknownTool(id.to_string())),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex CLI",
            Self::Antigravity => "Antigravity",
        }
    }

    fn config(self, dirs: &Dirs) -> PathBuf {
        match self {
            Self::ClaudeCode => dirs.claude.join("settings.json"),
            Self::Codex => dirs.codex.join("config.toml"),
            Self::Antigravity => dirs.antigravity.join("config.json"),
        }
    }

    /// The config folder is there after the first start. A gateway started at login has a short PATH.
    fn installed(self, dirs: &Dirs) -> bool {
        let (dir, command) = match self {
            Self::ClaudeCode => (&dirs.claude, "claude"),
            Self::Codex => (&dirs.codex, "codex"),
            Self::Antigravity => (&dirs.antigravity, "agy"),
        };
        let on_path = || {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let found =
                std::env::split_paths(&path).any(|p| ["", ".exe", ".cmd"].iter().any(|ext| p.join(format!("{command}{ext}")).is_file()));
            found
        };
        dir.is_dir() || on_path()
    }

    /// The address the config sends requests to; None for the tool's default service.
    fn base_url(self, config: &Config) -> Option<String> {
        let text = |name: &str| config.get(name).and_then(|v| v.as_str().map(String::from));
        match self {
            Self::ClaudeCode => text("env.ANTHROPIC_BASE_URL"),
            Self::Codex => {
                let provider = text("model_provider").filter(|p| p != "openai")?;
                Some(text(&format!("model_providers.{provider}.base_url")).unwrap_or(provider))
            }
            Self::Antigravity => text("gateway.url").filter(|_| config.get("gateway.enabled") != Some(json!(false))),
        }
    }

    fn wanted(self, config: &Config, backup: &Backup, url: &str, key: Option<&str>) -> Vec<(&'static str, Option<Value>)> {
        let token = match self {
            Self::ClaudeCode => "env.ANTHROPIC_AUTH_TOKEN",
            Self::Codex => "model_providers.eay.experimental_bearer_token",
            Self::Antigravity => "gateway.apiKey",
        };
        let ours = self.base_url(config).is_some_and(|b| same_gateway(&b, url))
            || backup.get(token).is_some_and(|c| c.written.is_some() && c.written == config.get(token));
        let keep_key = key.is_none() && ours;
        let mut out = Vec::new();
        match self {
            Self::ClaudeCode => {
                out.push(("env.ANTHROPIC_BASE_URL", Some(json!(url))));
                // Not ANTHROPIC_API_KEY: Claude Code asks the user to approve that one first.
                if !(keep_key && config.get(token).is_some()) {
                    out.push((token, Some(json!(key.unwrap_or(ANY_KEY)))));
                }
            }
            Self::Codex => {
                // Codex names its own models, which the gateway does not route. A gateway model id stays.
                if !config.get("model").is_some_and(|m| m.as_str().is_some_and(|m| m == "auto" || m.contains('/'))) {
                    out.push(("model", Some(json!("auto"))));
                }
                out.push(("model_provider", Some(json!("eay"))));
                out.push(("model_providers.eay.name", Some(json!("eay-gateway"))));
                out.push(("model_providers.eay.base_url", Some(json!(format!("{url}/v1")))));
                out.push(("model_providers.eay.wire_api", Some(json!("responses"))));
                if !keep_key {
                    // With `env_key`, Codex only starts from a shell that exports the variable.
                    out.push(("model_providers.eay.env_key", None));
                    out.push((token, key.map(|k| json!(k))));
                }
            }
            Self::Antigravity => {
                out.push(("gateway.enabled", Some(json!(true))));
                out.push(("gateway.url", Some(json!(url))));
                out.push(("gateway.wireProtocol", Some(json!("openai"))));
                // It asks for a Google login when the key is missing.
                if !(keep_key && config.get(token).is_some()) {
                    out.push((token, Some(json!(key.unwrap_or(ANY_KEY)))));
                }
            }
        }
        out
    }

    fn state(self, dirs: &Dirs, url: &str) -> ToolState {
        let path = self.config(dirs);
        let (state, base_url, error) = match Config::load(&path) {
            Err(e) => (State::Unreadable, None, Some(e.to_string())),
            Ok(config) => match self.base_url(&config) {
                None => (State::NotConnected, None, None),
                Some(b) if same_gateway(&b, url) => (State::Connected, Some(b), None),
                Some(b) => (State::Elsewhere, Some(b), None),
            },
        };
        ToolState {
            id: match self {
                Self::ClaudeCode => "claude-code",
                Self::Codex => "codex",
                Self::Antigravity => "antigravity",
            },
            name: self.name(),
            installed: self.installed(dirs),
            managed: backup_path(&path).exists(),
            config_path: path,
            state,
            base_url,
            error,
        }
    }
}

fn backup_path(config: &Path) -> PathBuf {
    config.with_extension("eay-backup.json")
}

fn read(path: &Path) -> Result<Option<String>, ConnectError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ConnectError::BadConfig { path: path.to_path_buf(), reason: format!("cannot be read ({e})") }),
    }
}

fn load_backup(config: &Path) -> Result<Option<Backup>, ConnectError> {
    let path = backup_path(config);
    let Some(text) = read(&path)? else { return Ok(None) };
    serde_json::from_str(&text).map(Some).map_err(|e| ConnectError::BadConfig { path, reason: format!("is not a valid backup ({e})") })
}

/// Replaces the file in one step. It may hold a key: a new file is private, an existing one keeps its mode.
fn save(path: &Path, text: &str) -> Result<(), ConnectError> {
    // Dotfile managers link these files; replace the target, not the link.
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if let Ok(old) = std::fs::metadata(&path) {
            std::fs::set_permissions(&tmp, old.permissions())?;
        }
        std::fs::rename(&tmp, &path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        ConnectError::Io(format!("cannot write {}: {e}", path.display()))
    })
}

/// A tool's config file, addressed by dotted key.
enum Config {
    Json(JsonConfig),
    Toml(DocumentMut),
}

impl Config {
    /// A missing or empty file is an empty config.
    fn load(path: &Path) -> Result<Self, ConnectError> {
        let text = read(path)?.unwrap_or_default();
        let bad = |reason: String| ConnectError::BadConfig { path: path.to_path_buf(), reason };
        if path.extension().is_some_and(|e| e == "toml") {
            return text.parse().map(Self::Toml).map_err(|e| bad(format!("is not valid TOML ({})", e.to_string().trim())));
        }
        // Only Antigravity's file has this name.
        let block = if path.file_name().is_some_and(|n| n == "config.json") { "gateway" } else { "env" };
        JsonConfig::parse(&text, block).map(Self::Json).map_err(|e| bad(format!("is not valid JSON ({e})")))
    }

    fn get(&self, key: &str) -> Option<Value> {
        match self {
            Self::Json(json) => json.values.get(json.name(key)?).cloned(),
            Self::Toml(doc) => {
                let item = key.split('.').try_fold(doc.as_item(), |i, k| i.as_table_like()?.get(k))?;
                // Every key used here is a string; anything else only has to count as different.
                Some(item.as_str().map_or_else(|| json!({ "toml": item.to_string().trim() }), |s| json!(s)))
            }
        }
    }

    /// Sets a key, or removes it and the parents this leaves empty.
    fn set(&mut self, key: &str, value: Option<&Value>) -> Result<(), String> {
        match self {
            Self::Json(json) => {
                let name = json.name(key).ok_or_else(|| format!("{key} cannot be set"))?;
                match value {
                    Some(v) => json.values.insert(name.to_string(), v.clone()),
                    None => json.values.shift_remove(name),
                };
                Ok(())
            }
            Self::Toml(doc) => {
                let (parents, name) = match key.rsplit_once('.') {
                    Some((p, n)) => (p.split('.').collect(), n),
                    None => (Vec::new(), key),
                };
                match value {
                    Some(v) => set_toml(doc.as_table_mut(), &parents, name, v.as_str().ok_or_else(|| format!("{key} is not text"))?),
                    None => {
                        remove_toml(doc.as_table_mut(), &parents, name);
                        Ok(())
                    }
                }
            }
        }
    }

    /// Removes a TOML table with all it holds, and returns the names of its keys.
    fn remove_table(&mut self, key: &str) -> Vec<String> {
        let Self::Toml(doc) = self else { return Vec::new() };
        let Some((parent, name)) = key.rsplit_once('.') else { return Vec::new() };
        let table = doc.get(parent).and_then(|p| p.as_table_like()?.get(name)?.as_table_like());
        let keys = table.map(|t| t.iter().map(|(k, _)| k.to_string()).collect()).unwrap_or_default();
        remove_toml(doc.as_table_mut(), &[parent], name);
        keys
    }

    fn text(&self) -> Result<String, ConnectError> {
        match self {
            Self::Toml(doc) => Ok(doc.to_string()),
            Self::Json(json) => json.text().map_err(|e| ConnectError::Io(e.to_string())),
        }
    }
}

/// JSON settings. Only `block` is taken apart; the rest stays the text it was, in its order.
struct JsonConfig {
    root: IndexMap<String, Box<RawValue>>,
    block: &'static str,
    values: IndexMap<String, Value>,
    indent: String,
}

impl JsonConfig {
    fn parse(text: &str, block: &'static str) -> serde_json::Result<Self> {
        let root: IndexMap<String, Box<RawValue>> = if text.trim().is_empty() { IndexMap::new() } else { serde_json::from_str(text)? };
        let values = root.get(block).map(|e| serde_json::from_str(e.get())).transpose()?.unwrap_or_default();
        let indent: String = text.lines().nth(1).unwrap_or_default().chars().take_while(|c| matches!(c, ' ' | '\t')).collect();
        Ok(Self { root, block, values, indent: if indent.is_empty() { "  ".into() } else { indent } })
    }

    /// The name in the block of a dotted key.
    fn name<'a>(&self, key: &'a str) -> Option<&'a str> {
        key.strip_prefix(self.block)?.strip_prefix('.')
    }

    fn text(&self) -> serde_json::Result<String> {
        let mut root = self.root.clone();
        if self.values.is_empty() {
            root.shift_remove(self.block);
        } else {
            let values = self.pretty(&self.values)?.replace('\n', &format!("\n{}", self.indent));
            root.insert(self.block.into(), RawValue::from_string(values)?);
        }
        Ok(self.pretty(&root)? + "\n")
    }

    fn pretty(&self, value: &impl Serialize) -> serde_json::Result<String> {
        let mut out = Vec::new();
        let format = serde_json::ser::PrettyFormatter::with_indent(self.indent.as_bytes());
        value.serialize(&mut serde_json::Serializer::with_formatter(&mut out, format))?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

fn set_toml(at: &mut dyn TableLike, parents: &[&str], name: &str, value: &str) -> Result<(), String> {
    if let Some((first, rest)) = parents.split_first() {
        let child = at.entry(first).or_insert_with(|| {
            let mut table = toml_edit::Table::new();
            table.set_implicit(!rest.is_empty()); // no empty `[model_providers]` line
            Item::Table(table)
        });
        let child = child.as_table_like_mut().ok_or_else(|| format!("{first} is not a table"))?;
        return set_toml(child, rest, name, value);
    }
    let mut new = toml_edit::Value::from(value);
    match at.get_mut(name).and_then(Item::as_value_mut) {
        // Keeps a comment on the same line.
        Some(old) => {
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
        None => {
            at.insert(name, Item::Value(new));
        }
    }
    Ok(())
}

fn remove_toml(at: &mut dyn TableLike, parents: &[&str], name: &str) {
    let Some((first, rest)) = parents.split_first() else {
        at.remove(name);
        return;
    };
    let Some(child) = at.get_mut(first).and_then(Item::as_table_like_mut) else { return };
    remove_toml(child, rest, name);
    if child.is_empty() {
        at.remove(first);
    }
}

#[cfg(test)]
mod tests;
