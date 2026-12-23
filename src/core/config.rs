#![allow(dead_code)] // some helpers live on the lib side for tests
use anyhow::{Context, Result};
use dirs::home_dir;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Shipped default configuration — embedded at compile time from `config/default.yaml`.
/// Users override these via `~/.quill/config/user.yaml`.
pub const DEFAULT_YAML: &str = include_str!("../../config/default.yaml");

/// User config directory — `~/.quill/config/`. This is where `user.yaml` lives
/// and where mutations from the Settings UI are written.
fn user_config_dir() -> PathBuf {
    home_dir().unwrap_or_default().join(".quill").join("config")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonaConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_tone")]
    pub tone: String,
    #[serde(default)]
    pub style: String,
    #[serde(default)]
    pub avoid: String,
}

impl Default for PersonaConfig {
    fn default() -> Self {
        // Mirror `default_tone()` used by serde so `Config::default()`
        // and loading a YAML with no `persona:` block produce the same
        // value. Before this was `#[derive(Default)]` which gave
        // `tone = ""` and drifted from the YAML's "natural".
        Self {
            enabled: false,
            tone: default_tone(),
            style: String::new(),
            avoid: String::new(),
        }
    }
}

fn default_tone() -> String {
    "natural".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryConfig {
    // History defaults to ON for new users. Quill is explicitly a tool
    // where going back to a previous rewrite/translation is part of the
    // workflow, and there is no sensitive data being stored — just the
    // text the user deliberately ran through a prompt. Users who want
    // strict no-history can flip this to false via Settings or yaml.
    #[serde(default = "default_history_enabled")]
    pub enabled: bool,
    #[serde(default = "default_max_entries")]
    pub max_entries: usize,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            enabled: default_history_enabled(),
            max_entries: default_max_entries(),
        }
    }
}

fn default_history_enabled() -> bool {
    true
}

fn default_max_entries() -> usize {
    10_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TutorConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auto_explain: bool,
    #[serde(default = "default_lesson_language")]
    pub lesson_language: String,
}

impl Default for TutorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_explain: false,
            lesson_language: default_lesson_language(),
        }
    }
}

fn default_lesson_language() -> String {
    "auto".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ClipboardMonitorConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Template {
    pub name: String,
    pub mode: String,
    pub instruction: String,
}

/// Two pinned translation targets shown as quick-action buttons on the
/// Tier 1 overlay. User customisable — for most monolingual users these
/// stay at the defaults, but bilingual / multilingual users (the whole
/// reason Translate is a first-class mode) can swap them to the pair
/// they translate between most.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinnedTranslate {
    #[serde(default = "default_pinned_a")]
    pub a: String,
    #[serde(default = "default_pinned_b")]
    pub b: String,
}

fn default_pinned_a() -> String {
    "en".into()
}
fn default_pinned_b() -> String {
    "fr".into()
}

impl Default for PinnedTranslate {
    fn default() -> Self {
        Self {
            a: default_pinned_a(),
            b: default_pinned_b(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OverlayConfig {
    #[serde(default)]
    pub pinned_translate: PinnedTranslate,
}

/// The appearance of both windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    /// Follow the system, also while Quill runs.
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    /// Its name in user.yaml.
    pub fn id(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// Any other name means the system.
    pub fn from_id(id: &str) -> Self {
        let is_it = |choice: &Self| choice.id().eq_ignore_ascii_case(id.trim());
        Self::ALL.into_iter().find(is_it).unwrap_or_default()
    }
}

/// Accepts anything: a value that cannot be read here would make `load_config`
/// drop every other setting of the user as well.
impl<'de> Deserialize<'de> for ThemeChoice {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_yaml::Value::deserialize(deserializer)?;
        Ok(Self::from_id(value.as_str().unwrap_or_default()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UiConfig {
    #[serde(default)]
    pub theme: ThemeChoice,
    #[serde(default)]
    pub overlay: OverlayConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default = "default_model")]
    pub model: String,
    /// The key to send. [`load_config`] leaves it out when the saved one
    /// belongs to another provider or server.
    #[serde(default)]
    pub api_key: Option<String>,
    /// The [`key_owner`] of the key in user.yaml, also when `api_key` is left
    /// out because of it.
    #[serde(default)]
    pub api_key_for: Option<String>,
    /// `api_key` comes from QUILL_API_KEY, which counts for every provider.
    #[serde(skip)]
    pub api_key_from_env: bool,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub hotkey: Option<String>,
    /// Global hotkey that summons the Tier 2 command palette. Default
    /// `Ctrl+Shift+P` — a familiar shortcut for anyone coming from
    /// VS Code, Sublime, or Slack. `None` skips registration.
    #[serde(default = "default_palette_hotkey")]
    pub hotkey_palette: Option<String>,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_true")]
    pub stream: bool,
    #[serde(default)]
    pub persona: PersonaConfig,
    #[serde(default)]
    pub history: HistoryConfig,
    #[serde(default)]
    pub tutor: TutorConfig,
    #[serde(default)]
    pub clipboard_monitor: ClipboardMonitorConfig,
    #[serde(default)]
    pub templates: Vec<Template>,
    #[serde(default)]
    pub ui: UiConfig,
    #[serde(default)]
    pub custom_modes: HashMap<String, serde_yaml::Value>,
    #[serde(default)]
    pub custom_chains: HashMap<String, serde_yaml::Value>,
}

fn default_palette_hotkey() -> Option<String> {
    Some("Ctrl+Shift+P".into())
}

fn default_provider() -> String {
    "openrouter".into()
}
fn default_model() -> String {
    "google/gemma-3-27b-it".into()
}
fn default_language() -> String {
    "auto".into()
}
fn default_true() -> bool {
    true
}

/// The name `build_provider` and Settings know a provider by. Any unknown one
/// is taken for an OpenAI-compatible server.
pub fn provider_id(provider: &str) -> &'static str {
    match provider {
        "openrouter" => "openrouter",
        "openai" => "openai",
        "ollama" => "ollama",
        "claude-cli" | "claude_cli" | "claude" => "claude-cli",
        _ => "generic",
    }
}

/// The address of a provider when `base_url` names none.
pub fn default_address(provider: &str) -> &'static str {
    match provider_id(provider) {
        "openrouter" => "https://openrouter.ai/api/v1",
        "openai" => "https://api.openai.com/v1",
        "ollama" => "http://localhost:11434",
        "claude-cli" => "", // it has none
        // LM Studio on this computer. Settings offers it too, and saves it as
        // "no address".
        _ => "http://localhost:1234/v1",
    }
}

/// `base_url`, or the address of the provider without one.
fn address_of<'a>(provider: &str, base_url: &'a str) -> &'a str {
    match base_url.trim() {
        "" => default_address(provider),
        address => address,
    }
}

/// The shortcut when the user has chosen none.
pub const DEFAULT_SHORTCUT: &str = "Ctrl+Shift+Space";

impl Config {
    /// The shortcut that opens the card. An empty one means the default.
    pub fn shortcut(&self) -> &str {
        match self.hotkey.as_deref().unwrap_or_default().trim() {
            "" => DEFAULT_SHORTCUT,
            shortcut => shortcut,
        }
    }

    /// Where requests go, without a slash at the end.
    pub fn address(&self) -> &str {
        address_of(&self.provider, self.base_url.as_deref().unwrap_or_default())
            .trim_end_matches('/')
    }
}

/// Whom a key entered for `provider` at `base_url` belongs to. It is only ever
/// sent there.
///
/// That is the provider, followed by the server (scheme, host and port) unless
/// it is the provider's own one: the key of a proxy is not one of the provider.
pub fn key_owner(provider: &str, base_url: &str) -> String {
    let server = |address: &str| {
        reqwest::Url::parse(address).map_or_else(
            |_| address.to_owned(),
            |url| url.origin().ascii_serialization(),
        )
    };
    let id = provider_id(provider);
    let used = server(address_of(id, base_url));
    if id == "claude-cli" || (id != "generic" && used == server(default_address(id))) {
        id.into()
    } else {
        format!("{id} {used}")
    }
}

/// Is the loaded config complete enough to actually call a provider?
///
/// Mirrors the frontend's `isSetupComplete` heuristic in `App.jsx`:
///   - A provider must be selected (non-empty).
///   - Non-local providers (anything other than Ollama) need an API key.
///   - Ollama needs no key — it talks to a local HTTP endpoint.
///
/// Used by `main.rs` at startup to decide whether to force-open the
/// first-run wizard instead of leaving the user staring at an empty
/// Tier 1 overlay.
pub fn config_is_usable(cfg: &Config) -> bool {
    if cfg.provider.is_empty() {
        return false;
    }
    // Local providers (no API key needed): Ollama talks to a local daemon;
    // the Claude CLI uses the user's logged-in Anthropic session.
    if cfg.provider == "ollama"
        || cfg.provider == "claude-cli"
        || cfg.provider == "claude_cli"
        || cfg.provider == "claude"
    {
        return true;
    }
    cfg.api_key.as_ref().map(|k| !k.is_empty()).unwrap_or(false)
}

impl Default for Config {
    fn default() -> Self {
        Self {
            provider: default_provider(),
            model: default_model(),
            api_key: None,
            api_key_for: None,
            api_key_from_env: false,
            base_url: None,
            hotkey: None,
            hotkey_palette: default_palette_hotkey(),
            language: default_language(),
            stream: default_true(),
            persona: PersonaConfig::default(),
            history: HistoryConfig::default(),
            tutor: TutorConfig::default(),
            clipboard_monitor: ClipboardMonitorConfig::default(),
            templates: Vec::new(),
            ui: UiConfig::default(),
            custom_modes: HashMap::new(),
            custom_chains: HashMap::new(),
        }
    }
}

/// Load and merge: embedded defaults → user.yaml → env vars.
pub fn load_config() -> Config {
    Store::default().read().0
}

fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Where the settings of the user are kept. The default is the real place;
/// tests use a directory and an environment of their own.
#[derive(Clone)]
pub struct Store {
    /// Has `user.yaml`.
    pub dir: PathBuf,
    /// The environment, which wins over the file.
    pub env: fn(&str) -> Option<String>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            dir: user_config_dir(),
            env: process_env,
        }
    }
}

impl Store {
    /// Merge `updates` into user.yaml.
    pub fn save(&self, updates: serde_json::Value) -> Result<()> {
        save_user_config_in(&self.dir, updates, &self.env)
    }

    /// The settings, and what is wrong with user.yaml. With a mistake in the
    /// file, the settings are the built-in ones.
    pub fn read(&self) -> (Config, Option<String>) {
        read_config_in(&self.dir, &self.env)
    }

    fn welcomed(&self) -> PathBuf {
        self.dir.join("welcomed")
    }

    /// Whether the user has been told that Quill is ready, and how to use it.
    /// A file of its own, because writing user.yaml would drop its comments.
    pub fn was_welcomed(&self) -> bool {
        self.welcomed().exists()
    }

    pub fn set_welcomed(&self) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.welcomed(), "")?;
        Ok(())
    }
}

#[cfg(test)]
fn load_config_in(dir: &Path, env: &dyn Fn(&str) -> Option<String>) -> Config {
    read_config_in(dir, env).0
}

/// See [`Store::read`].
fn read_config_in(dir: &Path, env: &dyn Fn(&str) -> Option<String>) -> (Config, Option<String>) {
    let mut problem = None;
    let user_path = dir.join("user.yaml");
    // Explicit error handling on user.yaml parse: we intentionally keep the
    // original file on disk if it fails to parse. A silent overwrite (the
    // previous behaviour) would clobber a user's hand-edited config on the
    // next Settings save — catastrophic data loss for something that might
    // just be a stray tab. Instead we log loudly and load defaults; the
    // caller (`Store::save`) will also back up before overwriting.
    let mut user = match std::fs::read_to_string(&user_path) {
        Ok(text) => match serde_yaml::from_str::<serde_yaml::Value>(&text) {
            Ok(mut v) => {
                if name_key_owner(&mut v) {
                    if let Err(e) = write_key_owner(&user_path, &text, &v) {
                        tracing::warn!("the owner of the API key could not be saved: {e:#}");
                    }
                }
                v
            }
            Err(e) => {
                tracing::error!(
                    path = %user_path.display(),
                    "user.yaml parse error, using defaults: {e}"
                );
                problem = Some(e.to_string());
                serde_yaml::Value::Null
            }
        },
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::error!("user.yaml cannot be read, using defaults: {e}");
                problem = Some(e.to_string());
            }
            serde_yaml::Value::Null
        }
    };
    // Normalize hand-edited hotkey fields BEFORE merging. Without this, a user
    // who writes `hotkey_palette: null` in user.yaml to disable the palette
    // hotkey would see the default survive: `merge_yaml`'s null-is-noop arm
    // preserves the base's `"Ctrl+Shift+P"`, contradicting the README.
    // Normalization rewrites null → `""` for the palette field so the merge
    // actually propagates the clear; main.rs filters empty strings to None.
    // Idempotent, so save-path normalization still works unchanged.
    normalize_hotkey_fields(&mut user);
    let mut cfg = with_defaults(user).unwrap_or_else(|e| {
        tracing::error!("merged config failed to deserialize into Config, using defaults: {e}");
        problem = Some(e.to_string());
        Config::default()
    });

    // Env var overrides
    if let Some(v) = env("QUILL_PROVIDER") {
        cfg.provider = v;
    }
    if let Some(v) = env("QUILL_MODEL") {
        cfg.model = v;
    }
    if let Some(v) = env("QUILL_BASE_URL") {
        cfg.base_url = Some(v);
    }
    // After the provider and its address, which decide about the saved key.
    if cfg.api_key.as_deref().is_none_or(str::is_empty) {
        cfg.api_key_for = None;
    } else {
        let owner = key_owner(&cfg.provider, cfg.base_url.as_deref().unwrap_or_default());
        if cfg.api_key_for.as_ref() != Some(&owner) {
            tracing::warn!(saved_for = ?cfg.api_key_for, needed_for = owner, "the saved API key is not used");
            cfg.api_key = None;
        }
    }
    if let Some(v) = env("QUILL_API_KEY") {
        cfg.api_key = Some(v);
        cfg.api_key_from_env = true;
    }

    (cfg, problem)
}

/// The settings in `user`, and the built-in ones for the rest.
fn with_defaults(user: serde_yaml::Value) -> serde_yaml::Result<Config> {
    let defaults: serde_yaml::Value =
        serde_yaml::from_str(DEFAULT_YAML).unwrap_or(serde_yaml::Value::Null);
    serde_yaml::from_value(merge_yaml(defaults, user))
}

const KEY_OWNER: &str = "api_key_for";

/// The text of a field, or nothing.
fn text_in<'a>(value: &'a serde_yaml::Value, name: &str) -> &'a str {
    value
        .get(name)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .trim()
}

/// Add the owner to a user.yaml that has a key without one. Returns whether it
/// did.
///
/// It is the provider and address of the file itself: that is where every
/// version so far has sent this key. The environment does not count, and a
/// provider that needs no key becomes the owner as well. Either way the key
/// may have been entered for somebody else, so it is then asked for again.
fn name_key_owner(user: &mut serde_yaml::Value) -> bool {
    if text_in(user, "api_key").is_empty() || !text_in(user, KEY_OWNER).is_empty() {
        return false;
    }
    // Read directly: one wrong value anywhere in the file would make all of
    // `with_defaults` fall back to the built-in provider.
    let provider = match text_in(user, "provider") {
        "" => default_provider(),
        provider => provider.into(),
    };
    let owner = key_owner(&provider, text_in(user, "base_url"));
    if let Some(map) = user.as_mapping_mut() {
        map.insert(KEY_OWNER.into(), owner.into());
    }
    true
}

/// Write the owner that [`name_key_owner`] has added to `named`, so that it
/// stays the same when the provider in the file changes. The rest of `text`,
/// with the comments of the user, stays.
fn write_key_owner(path: &Path, text: &str, named: &serde_yaml::Value) -> Result<()> {
    let owner = text_in(named, KEY_OWNER);
    // One without a value may be there.
    let is_other = |line: &&str| !line.starts_with(KEY_OWNER);
    let lines: Vec<&str> = text.trim_end().lines().filter(is_other).collect();
    let mut new = format!("{}\n{KEY_OWNER}: {owner}\n", lines.join("\n"));
    let is_same = |v: serde_yaml::Value| v == *named;
    if !serde_yaml::from_str(&new).is_ok_and(is_same) {
        new = serde_yaml::to_string(named)?; // written in some other style
    }
    // The file itself, if this is a link.
    let path = path.canonicalize()?;
    write_private(&path, &new)
}

/// See [`Store::save`].
fn save_user_config_in(
    dir: &Path,
    updates: serde_json::Value,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("user.yaml");

    // Load existing user.yaml. If it fails to parse we do NOT treat that as
    // "start from scratch" — a silent overwrite would erase a user's hand-
    // edited config. Instead the broken text is backed up before the write
    // below, and we proceed with an empty base.
    let mut broken: Option<String> = None;
    let mut existing = if path.exists() {
        let text = std::fs::read_to_string(&path)?;
        match serde_yaml::from_str::<serde_yaml::Value>(&text) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("user.yaml parse error ({e}); backing it up before overwrite");
                broken = Some(text);
                serde_yaml::Value::Null
            }
        }
    } else {
        serde_yaml::Value::Null
    };

    let mut updates_yaml: serde_yaml::Value =
        serde_json::from_value(updates).context("converting updates to yaml")?;

    // Drop any helper fields the frontend may include (e.g. `api_key_set`,
    // which is emitted by `get_config` as a masking sibling and has no
    // meaning in user.yaml).
    strip_virtual_fields(&mut updates_yaml);

    // "Keep existing" semantics for `api_key`: `get_config` masks the key
    // to an empty string, so if the Settings round-trip sends back `api_key: ""`
    // it means "user didn't change it, preserve what's on disk". We strip
    // the empty field so `merge_yaml` leaves the stored value untouched.
    strip_empty_api_key(&mut updates_yaml);

    // Empty overlay `hotkey` → strip, so the on-disk value stays intact and
    // main.rs' fallback to the compiled-in default kicks in. Rationale: the
    // overlay MUST have a working hotkey — clearing the field is interpreted
    // as "give me the default", never as "run without an overlay hotkey".
    //
    // Empty `hotkey_palette` → DO NOT strip. The palette hotkey is optional
    // and clearing it expresses "disable the palette hotkey". Stripping here
    // preserved the old on-disk value through `merge_yaml`, re-registering
    // the predecessor hotkey on next boot — the user's explicit clear was
    // silently reverted. Writing `hotkey_palette: ""` makes the clear persist;
    // `load_config` yields `Some("")`, and `main.rs` filters empty strings out
    // of `palette_hotkey_spec` so no registration happens.
    //
    // `null` is normalized to `""` for `hotkey_palette` because `merge_yaml`
    // drops null overlays (see the `(_, o) if o != Value::Null => o` arm),
    // which would otherwise let the old on-disk value survive.
    normalize_hotkey_fields(&mut updates_yaml);

    // A key never gets into the file without its owner, and one that is there
    // already keeps the one it has when the provider changes.
    name_key_owner(&mut existing);
    if text_in(&updates_yaml, "api_key").is_empty() {
        if let Some(map) = updates_yaml.as_mapping_mut() {
            map.remove(KEY_OWNER);
        }
    } else if text_in(&updates_yaml, KEY_OWNER).is_empty() {
        let saved = with_defaults(existing.clone()).unwrap_or_default();
        let chosen = |name: &str, variable: &str, saved: String| {
            // An empty text clears the setting; it is not a missing one.
            let new = updates_yaml.get(name).and_then(|new| new.as_str());
            new.map(|new| new.trim().to_owned())
                .or_else(|| env(variable))
                .unwrap_or(saved)
        };
        let provider = chosen("provider", "QUILL_PROVIDER", saved.provider);
        let base_url = chosen(
            "base_url",
            "QUILL_BASE_URL",
            saved.base_url.unwrap_or_default(),
        );
        if let Some(map) = updates_yaml.as_mapping_mut() {
            map.insert(KEY_OWNER.into(), key_owner(&provider, &base_url).into());
        }
    }

    // Privacy guard: if a field is currently sourced from an environment
    // variable, DO NOT write it back to user.yaml. Without this, the Settings
    // panel round-trip (load merged config → user edits other fields → save
    // full config back) would persist the env-var secret to disk, leaking it.
    strip_env_overridden_fields(&mut updates_yaml, env);

    let merged = merge_yaml(existing, updates_yaml);
    let text = serde_yaml::to_string(&merged)?;

    if let Some(broken) = broken {
        back_up(&path, &broken)?;
    }
    write_private(&path, &text)
}

/// Keep the text of a broken `user.yaml` in `user.yaml.bak`, or under a
/// timestamped name if that cannot be written.
///
/// This copies instead of renaming, so the original is still in place if the
/// save fails afterwards.
fn back_up(path: &Path, text: &str) -> Result<()> {
    let bak = path.with_extension("yaml.bak");
    let Err(e) = write_private(&bak, text) else {
        tracing::error!("broken user.yaml copied to {}", bak.display());
        return Ok(());
    };
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ts_path = path.with_extension(format!("yaml.{ts}.bak"));
    write_private(&ts_path, text).context("backing up the broken user.yaml")?;
    tracing::error!(
        "backup to {} failed ({e}); broken user.yaml copied to {}",
        bak.display(),
        ts_path.display()
    );
    Ok(())
}

/// Create an empty file for text that may hold an API key. On Unix only its
/// owner can ever read it.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Remove a stale file instead of truncating it: it may have wider
        // permissions, or be held open by another user.
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }
    #[cfg(not(unix))]
    std::fs::File::create(path)
}

/// Atomic write: write to a .tmp sibling, fsync, then rename. Rename is atomic
/// on Windows NTFS and POSIX. A crash mid-write therefore leaves either the old
/// good file or the new good file — never a truncated user.yaml that the next
/// load would reject. A failed write leaves `path` untouched and removes the
/// .tmp file.
fn write_private(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let mut tmp_path = path.as_os_str().to_owned();
    tmp_path.push(".tmp");
    let tmp_path = PathBuf::from(tmp_path);

    let mut tmp =
        create_private(&tmp_path).with_context(|| format!("create {}", tmp_path.display()))?;
    // Durable flush — the rename is atomic but the ON-DISK state of the tmp
    // file is only guaranteed after sync_all.
    let written = tmp
        .write_all(text.as_bytes())
        .and_then(|()| tmp.sync_all())
        .with_context(|| format!("write {}", tmp_path.display()));
    // Closed before the rename and the removal: Windows needs that.
    drop(tmp);
    let result = written.and_then(|()| {
        std::fs::rename(&tmp_path, path)
            .with_context(|| format!("rename {} -> {}", tmp_path.display(), path.display()))
    });
    if result.is_err() {
        if let Err(e) = std::fs::remove_file(&tmp_path) {
            tracing::warn!("could not remove {}: {e}", tmp_path.display());
        }
    }
    result
}

/// Drop synthetic fields that `get_config` adds for the frontend but which
/// have no place in `user.yaml` (currently just `api_key_set`).
fn strip_virtual_fields(value: &mut serde_yaml::Value) {
    use serde_yaml::Value;
    if let Value::Mapping(map) = value {
        map.remove(Value::String("api_key_set".into()));
    }
}

/// Treat `api_key: ""` as "user didn't change it" — remove the empty field
/// so `merge_yaml` preserves whatever is currently on disk.
fn strip_empty_api_key(value: &mut serde_yaml::Value) {
    use serde_yaml::Value;
    if let Value::Mapping(map) = value {
        let key = Value::String("api_key".into());
        let should_strip = matches!(map.get(&key), Some(Value::String(s)) if s.is_empty())
            || matches!(map.get(&key), Some(Value::Null));
        if should_strip {
            map.remove(&key);
        }
    }
}

/// Asymmetric normalization for the two hotkey fields:
///
/// * `hotkey` (overlay) — strip empty/null. The overlay requires a working
///   binding; main.rs falls back to the compiled-in default when the on-disk
///   value is absent. Leaving `""` on disk would reach `HotkeyService::register`
///   which rejects unparseable specs, silently producing no overlay hotkey.
///
/// * `hotkey_palette` — PRESERVE empty as `""`, and normalize null → `""`.
///   The palette hotkey is optional; clearing it in Settings means "disable
///   the palette hotkey entirely". If we stripped the field, `merge_yaml`
///   would keep the previous on-disk value and the next boot would re-register
///   the old hotkey — clearing in Settings had no persistent effect. The
///   null→`""` conversion is required because `merge_yaml` drops null overlays
///   (see its `o != Value::Null` arm), which would ALSO let the stale base
///   survive. `load_config` reads `""` as `Some("")`, and main.rs filters
///   empty strings out of the palette registration path.
fn normalize_hotkey_fields(value: &mut serde_yaml::Value) {
    use serde_yaml::Value;
    if let Value::Mapping(map) = value {
        let hotkey = Value::String("hotkey".into());
        let strip_hotkey = matches!(map.get(&hotkey), Some(Value::String(s)) if s.trim().is_empty())
            || matches!(map.get(&hotkey), Some(Value::Null));
        if strip_hotkey {
            map.remove(&hotkey);
        }

        let palette = Value::String("hotkey_palette".into());
        let empty_or_null = matches!(map.get(&palette), Some(Value::String(s)) if s.trim().is_empty())
            || matches!(map.get(&palette), Some(Value::Null));
        if empty_or_null {
            map.insert(palette, Value::String(String::new()));
        }
    }
}

/// Remove fields from the update payload that are currently being supplied by
/// an environment variable. Prevents the Settings UI from persisting a
/// transient env-var secret into the on-disk user.yaml.
fn strip_env_overridden_fields(
    value: &mut serde_yaml::Value,
    env: &dyn Fn(&str) -> Option<String>,
) {
    use serde_yaml::Value;
    if let Value::Mapping(map) = value {
        const ENV_MAPPED: &[(&str, &str)] = &[
            ("api_key", "QUILL_API_KEY"),
            (KEY_OWNER, "QUILL_API_KEY"),
            ("provider", "QUILL_PROVIDER"),
            ("model", "QUILL_MODEL"),
            ("base_url", "QUILL_BASE_URL"),
        ];
        for (field, env_name) in ENV_MAPPED {
            if env(env_name).is_some() {
                map.remove(Value::String((*field).into()));
            }
        }
    }
}

fn merge_yaml(base: serde_yaml::Value, overlay: serde_yaml::Value) -> serde_yaml::Value {
    use serde_yaml::Value;
    match (base, overlay) {
        (Value::Mapping(mut b), Value::Mapping(o)) => {
            for (k, v) in o {
                let entry = b.entry(k).or_insert(Value::Null);
                *entry = merge_yaml(entry.clone(), v);
            }
            Value::Mapping(b)
        }
        (_, o) if o != Value::Null => o,
        (b, _) => b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_yaml::Value;

    fn yaml(s: &str) -> Value {
        serde_yaml::from_str(s).expect("valid yaml fixture")
    }

    #[test]
    fn merge_overlays_scalars() {
        let base = yaml("provider: openrouter\nmodel: gemma");
        let overlay = yaml("model: gpt-4o");
        let merged = merge_yaml(base, overlay);
        assert_eq!(merged["provider"], Value::String("openrouter".into()));
        assert_eq!(merged["model"], Value::String("gpt-4o".into()));
    }

    #[test]
    fn merge_is_deep_for_nested_maps() {
        let base = yaml("persona:\n  enabled: false\n  tone: natural\n  style: ''\n");
        let overlay = yaml("persona:\n  enabled: true\n  tone: witty\n");
        let merged = merge_yaml(base, overlay);
        // Overlaid fields take precedence
        assert_eq!(merged["persona"]["enabled"], Value::Bool(true));
        assert_eq!(merged["persona"]["tone"], Value::String("witty".into()));
        // Base fields not in overlay survive
        assert_eq!(merged["persona"]["style"], Value::String("".into()));
    }

    #[test]
    fn overlay_null_does_not_clobber_base() {
        let base = yaml("provider: openrouter");
        let overlay = yaml("provider: null");
        let merged = merge_yaml(base, overlay);
        assert_eq!(merged["provider"], Value::String("openrouter".into()));
    }

    #[test]
    fn default_config_has_sane_fields() {
        let cfg = Config::default();
        assert_eq!(cfg.provider, "openrouter");
        assert_eq!(cfg.language, "auto");
        assert!(cfg.stream);
        // History now defaults to ON — see `default_history_enabled`
        // above for rationale (going back to a prior rewrite is a
        // first-class workflow, not an opt-in).
        assert!(cfg.history.enabled);
        assert!(!cfg.tutor.enabled);
        assert!(cfg.templates.is_empty());
        // Palette hotkey registered by default so Ctrl+Shift+P works
        // out of the box — see `default_palette_hotkey`.
        assert_eq!(cfg.hotkey_palette.as_deref(), Some("Ctrl+Shift+P"));
        // Pinned translate pair defaults for the overlay quick actions.
        assert_eq!(cfg.ui.overlay.pinned_translate.a, "en");
        assert_eq!(cfg.ui.overlay.pinned_translate.b, "fr");
    }

    #[test]
    fn embedded_defaults_parse_cleanly() {
        // Sanity-check that the DEFAULT_YAML string baked in at compile time is
        // syntactically valid and deserialises into a Config without panics.
        let v: Value = serde_yaml::from_str(DEFAULT_YAML).expect("DEFAULT_YAML parses");
        let _cfg: Config = serde_yaml::from_value(v).expect("DEFAULT_YAML deserialises");
    }

    /// A default address applies to every provider. One for OpenRouter sent
    /// "local" Ollama texts and OpenAI keys to OpenRouter.
    #[test]
    fn choosing_a_provider_never_keeps_the_address_of_another() {
        for provider in ["ollama", "openai", "openrouter", "generic"] {
            let defaults: Value = serde_yaml::from_str(DEFAULT_YAML).unwrap();
            let user = yaml(&format!("provider: {provider}"));
            let config: Config = serde_yaml::from_value(merge_yaml(defaults, user)).unwrap();
            assert_eq!(config.provider, provider);
            assert_eq!(config.base_url, None, "{provider}");
        }
    }

    #[test]
    fn an_address_of_the_user_is_kept() {
        let defaults: Value = serde_yaml::from_str(DEFAULT_YAML).unwrap();
        let user = yaml("provider: generic\nbase_url: http://localhost:1234/v1");
        let config: Config = serde_yaml::from_value(merge_yaml(defaults, user)).unwrap();
        assert_eq!(config.base_url.as_deref(), Some("http://localhost:1234/v1"));
    }

    #[test]
    fn default_yaml_matches_rust_defaults() {
        // Guardrail: DEFAULT_YAML and Config::default() must agree on every
        // field. Drift between them has already caused user-visible bugs
        // (e.g. history.enabled appearing differently from each source).
        // Any future field added to Config that isn't mirrored into the
        // YAML (or vice-versa) trips this test.
        let v: Value = serde_yaml::from_str(DEFAULT_YAML).expect("DEFAULT_YAML parses");
        let from_yaml: Config =
            serde_yaml::from_value(v).expect("DEFAULT_YAML deserialises into Config");
        let from_rust = Config::default();

        assert_eq!(from_yaml.provider, from_rust.provider);
        assert_eq!(from_yaml.model, from_rust.model);
        assert_eq!(from_yaml.api_key, from_rust.api_key);
        assert_eq!(from_yaml.api_key_for, from_rust.api_key_for);
        assert_eq!(from_yaml.base_url, from_rust.base_url);
        assert_eq!(from_yaml.hotkey, from_rust.hotkey);
        assert_eq!(from_yaml.hotkey_palette, from_rust.hotkey_palette);
        assert_eq!(from_yaml.language, from_rust.language);
        assert_eq!(from_yaml.stream, from_rust.stream);
        assert_eq!(from_yaml.persona.enabled, from_rust.persona.enabled);
        assert_eq!(from_yaml.persona.tone, from_rust.persona.tone);
        assert_eq!(from_yaml.history.enabled, from_rust.history.enabled);
        assert_eq!(from_yaml.history.max_entries, from_rust.history.max_entries);
        assert_eq!(from_yaml.tutor.enabled, from_rust.tutor.enabled);
        assert_eq!(from_yaml.tutor.auto_explain, from_rust.tutor.auto_explain);
        assert_eq!(
            from_yaml.tutor.lesson_language,
            from_rust.tutor.lesson_language
        );
        assert_eq!(
            from_yaml.clipboard_monitor.enabled,
            from_rust.clipboard_monitor.enabled
        );
        assert_eq!(from_yaml.templates.len(), from_rust.templates.len());
        assert_eq!(
            from_yaml.ui.overlay.pinned_translate.a,
            from_rust.ui.overlay.pinned_translate.a
        );
        assert_eq!(
            from_yaml.ui.overlay.pinned_translate.b,
            from_rust.ui.overlay.pinned_translate.b
        );
        assert_eq!(from_yaml.ui.theme, from_rust.ui.theme);
    }

    #[test]
    fn a_theme_that_is_not_known_means_the_system_and_keeps_the_rest() {
        for (theme, expected) in [
            ("system", ThemeChoice::System),
            ("light", ThemeChoice::Light),
            ("dark", ThemeChoice::Dark),
            ("' Dark '", ThemeChoice::Dark),
            ("sepia", ThemeChoice::System),
            ("''", ThemeChoice::System),
            ("null", ThemeChoice::System),
            ("7", ThemeChoice::System),
            ("[dark]", ThemeChoice::System),
            ("{ name: dark }", ThemeChoice::System),
        ] {
            let defaults: Value = serde_yaml::from_str(DEFAULT_YAML).unwrap();
            let user = yaml(&format!("model: mine\nui:\n  theme: {theme}"));
            let config: Config = serde_yaml::from_value(merge_yaml(defaults, user)).unwrap();
            assert_eq!(config.ui.theme, expected, "{theme}");
            assert_eq!(config.model, "mine", "{theme}");
            assert_eq!(config.ui.overlay.pinned_translate.b, "fr", "{theme}");
        }
        let without: Config = serde_yaml::from_str("model: mine").unwrap();
        assert_eq!(without.ui.theme, ThemeChoice::System);
    }

    #[test]
    fn a_saved_theme_keeps_the_other_settings_of_the_windows() {
        let dir = TestDir::new();
        let path = dir.0.join("user.yaml");
        let ui = "ui:\n  overlay:\n    pinned_translate:\n      a: de\n      b: ja\n";
        std::fs::write(&path, ui).unwrap();
        save_in(&dir.0, json!({"ui": {"theme": "dark"}})).unwrap();
        assert_eq!(read_yaml(&path), yaml(&format!("{ui}  theme: dark\n")));
        let saved = serde_yaml::to_value(ThemeChoice::Dark).unwrap();
        assert_eq!(saved, Value::String("dark".into()));
    }

    #[test]
    fn strip_virtual_fields_removes_api_key_set() {
        let mut v = yaml("api_key: foo\napi_key_set: true\nprovider: openai");
        strip_virtual_fields(&mut v);
        let map = v.as_mapping().unwrap();
        assert!(!map.contains_key(Value::String("api_key_set".into())));
        assert!(map.contains_key(Value::String("api_key".into())));
        assert!(map.contains_key(Value::String("provider".into())));
    }

    #[test]
    fn strip_virtual_fields_is_noop_when_absent() {
        let mut v = yaml("api_key: foo\nprovider: openai");
        let before = v.clone();
        strip_virtual_fields(&mut v);
        assert_eq!(v, before);
    }

    #[test]
    fn strip_empty_api_key_drops_empty_string() {
        let mut v = yaml("api_key: ''\nprovider: openai");
        strip_empty_api_key(&mut v);
        let map = v.as_mapping().unwrap();
        assert!(!map.contains_key(Value::String("api_key".into())));
        assert!(map.contains_key(Value::String("provider".into())));
    }

    #[test]
    fn strip_empty_api_key_drops_null() {
        let mut v = yaml("api_key: null\nprovider: openai");
        strip_empty_api_key(&mut v);
        let map = v.as_mapping().unwrap();
        assert!(!map.contains_key(Value::String("api_key".into())));
    }

    #[test]
    fn strip_empty_api_key_preserves_real_value() {
        let mut v = yaml("api_key: sk-real-value\nprovider: openai");
        strip_empty_api_key(&mut v);
        let map = v.as_mapping().unwrap();
        assert_eq!(
            map.get(Value::String("api_key".into())),
            Some(&Value::String("sk-real-value".into()))
        );
    }

    #[test]
    fn strip_empty_api_key_noop_when_field_missing() {
        let mut v = yaml("provider: openai");
        let before = v.clone();
        strip_empty_api_key(&mut v);
        assert_eq!(v, before);
    }

    #[test]
    fn normalize_hotkey_strips_empty_overlay_but_preserves_empty_palette() {
        let mut v = yaml("hotkey: ''\nhotkey_palette: ''\nprovider: openai");
        normalize_hotkey_fields(&mut v);
        let map = v.as_mapping().unwrap();
        // Overlay hotkey stripped → main.rs falls back to default.
        assert!(!map.contains_key(Value::String("hotkey".into())));
        // Palette empty-string persists → merge_yaml overwrites the on-disk
        // value, expressing the user's explicit clear.
        assert_eq!(
            map.get(Value::String("hotkey_palette".into())),
            Some(&Value::String(String::new()))
        );
        assert!(map.contains_key(Value::String("provider".into())));
    }

    #[test]
    fn normalize_hotkey_strips_null_overlay_and_rewrites_null_palette_to_empty() {
        let mut v = yaml("hotkey: null\nhotkey_palette: null");
        normalize_hotkey_fields(&mut v);
        let map = v.as_mapping().unwrap();
        assert!(!map.contains_key(Value::String("hotkey".into())));
        // null alone would be dropped by merge_yaml — normalize to "" so the
        // user's clear actually reaches disk.
        assert_eq!(
            map.get(Value::String("hotkey_palette".into())),
            Some(&Value::String(String::new()))
        );
    }

    #[test]
    fn normalize_hotkey_preserves_real_values() {
        let mut v = yaml("hotkey: 'Ctrl+Shift+Space'\nhotkey_palette: 'Ctrl+Shift+P'");
        normalize_hotkey_fields(&mut v);
        let map = v.as_mapping().unwrap();
        assert_eq!(
            map.get(Value::String("hotkey".into())),
            Some(&Value::String("Ctrl+Shift+Space".into()))
        );
        assert_eq!(
            map.get(Value::String("hotkey_palette".into())),
            Some(&Value::String("Ctrl+Shift+P".into()))
        );
    }

    #[test]
    fn normalize_hotkey_strips_whitespace_only_overlay() {
        let mut v = yaml("hotkey: '   '\nprovider: openai");
        normalize_hotkey_fields(&mut v);
        let map = v.as_mapping().unwrap();
        assert!(!map.contains_key(Value::String("hotkey".into())));
    }

    #[test]
    fn normalize_hotkey_rewrites_whitespace_only_palette_to_empty() {
        let mut v = yaml("hotkey_palette: '   '\n");
        normalize_hotkey_fields(&mut v);
        let map = v.as_mapping().unwrap();
        assert_eq!(
            map.get(Value::String("hotkey_palette".into())),
            Some(&Value::String(String::new()))
        );
    }

    #[test]
    fn normalize_hotkey_clear_palette_overrides_stored_value() {
        // End-to-end: user clears palette in Settings (empty string arrives)
        // and merge_yaml must overwrite the stored "Ctrl+Shift+P" so load_config
        // reads back Some("") which main.rs filters to no registration.
        let existing = yaml("hotkey_palette: 'Ctrl+Shift+P'\nprovider: openai");
        let mut updates = yaml("hotkey_palette: ''");
        normalize_hotkey_fields(&mut updates);
        let merged = merge_yaml(existing, updates);
        assert_eq!(
            merged["hotkey_palette"],
            Value::String(String::new()),
            "user's clear must survive the merge"
        );
    }

    // ── config_is_usable ────────────────────────────────────────────────────

    fn cfg_with(provider: &str, api_key: Option<&str>) -> Config {
        Config {
            provider: provider.into(),
            api_key: api_key.map(String::from),
            ..Config::default()
        }
    }

    #[test]
    fn usable_requires_non_empty_provider() {
        assert!(!config_is_usable(&cfg_with("", Some("sk-xyz"))));
    }

    #[test]
    fn ollama_is_usable_without_api_key() {
        assert!(config_is_usable(&cfg_with("ollama", None)));
        assert!(config_is_usable(&cfg_with("ollama", Some(""))));
    }

    #[test]
    fn claude_cli_is_usable_without_api_key() {
        // Accept every alias — users may spell it with hyphen, underscore,
        // or the bare "claude" short form.
        assert!(config_is_usable(&cfg_with("claude-cli", None)));
        assert!(config_is_usable(&cfg_with("claude_cli", None)));
        assert!(config_is_usable(&cfg_with("claude", None)));
        assert!(config_is_usable(&cfg_with("claude-cli", Some(""))));
    }

    #[test]
    fn openrouter_needs_api_key() {
        assert!(!config_is_usable(&cfg_with("openrouter", None)));
        assert!(!config_is_usable(&cfg_with("openrouter", Some(""))));
        assert!(config_is_usable(&cfg_with("openrouter", Some("sk-or-xyz"))));
    }

    #[test]
    fn openai_needs_api_key() {
        assert!(!config_is_usable(&cfg_with("openai", None)));
        assert!(config_is_usable(&cfg_with("openai", Some("sk-xyz"))));
    }

    #[test]
    fn generic_provider_needs_api_key() {
        assert!(!config_is_usable(&cfg_with("generic", None)));
        assert!(config_is_usable(&cfg_with("generic", Some("token"))));
    }

    // ── save_user_config ────────────────────────────────────────────────────

    use crate::core::history::TestDir;
    use serde_json::json;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn save_in(dir: &Path, updates: serde_json::Value) -> Result<()> {
        save_user_config_in(dir, updates, &no_env)
    }

    fn read_yaml(path: &Path) -> Value {
        yaml(&std::fs::read_to_string(path).unwrap())
    }

    fn file_names(dir: &TestDir) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    const BROKEN: &str = "api_key: sk-secret\nmodel: [unclosed\n";

    #[test]
    fn save_merges_into_the_existing_file() {
        let dir = TestDir::new();
        let conf = dir.0.join("a").join("config");
        save_in(&conf, json!({"language": "fr"})).unwrap();
        let path = conf.join("user.yaml");
        std::fs::write(
            &path,
            "api_key: sk-secret\nlanguage: fr\nhotkey_palette: Ctrl+P\npersona:\n  tone: witty\n",
        )
        .unwrap();
        save_in(
            &conf,
            json!({"api_key": "", "api_key_set": true, "hotkey": "", "hotkey_palette": null,
                   "language": "de", "persona": {"enabled": true}}),
        )
        .unwrap();
        assert_eq!(
            read_yaml(&path),
            yaml("api_key: sk-secret\napi_key_for: openrouter\nlanguage: de\nhotkey_palette: ''\npersona:\n  tone: witty\n  enabled: true\n")
        );
    }

    #[test]
    fn save_backs_up_a_broken_file() {
        let dir = TestDir::new();
        let path = dir.0.join("user.yaml");
        std::fs::write(&path, BROKEN).unwrap();
        std::fs::write(dir.0.join("user.yaml.bak"), "older backup").unwrap();
        save_in(&dir.0, json!({"language": "fr"})).unwrap();
        assert_eq!(read_yaml(&path), yaml("language: fr"));
        assert_eq!(
            std::fs::read_to_string(dir.0.join("user.yaml.bak")).unwrap(),
            BROKEN
        );
        assert_eq!(file_names(&dir), ["user.yaml", "user.yaml.bak"]);
    }

    #[test]
    fn failed_save_keeps_a_broken_original_in_place() {
        let dir = TestDir::new();
        let path = dir.0.join("user.yaml");
        std::fs::write(&path, BROKEN).unwrap();
        // A directory in the way of the temporary file makes the write fail.
        std::fs::create_dir(dir.0.join("user.yaml.tmp")).unwrap();
        assert!(save_in(&dir.0, json!({"language": "fr"})).is_err());
        assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), Some(BROKEN));
    }

    #[test]
    fn failed_save_keeps_a_valid_original_in_place() {
        let dir = TestDir::new();
        let path = dir.0.join("user.yaml");
        std::fs::write(&path, "api_key: sk-secret\n").unwrap();
        std::fs::create_dir(dir.0.join("user.yaml.tmp")).unwrap();
        assert!(save_in(&dir.0, json!({"language": "fr"})).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "api_key: sk-secret\n"
        );
    }

    #[test]
    fn failed_rename_leaves_no_temporary_file() {
        let dir = TestDir::new();
        // A file cannot be renamed over a directory.
        let path = dir.0.join("user.yaml");
        std::fs::create_dir(&path).unwrap();
        assert!(write_private(&path, "api_key: sk-secret\n").is_err());
        assert_eq!(file_names(&dir), ["user.yaml"]);
    }

    // ── the owner of the key ────────────────────────────────────────────────

    /// The config after a start with this user.yaml, and the file after it.
    fn start(text: &str) -> (TestDir, Config) {
        let dir = TestDir::new();
        std::fs::write(dir.0.join("user.yaml"), text).unwrap();
        let config = load_config_in(&dir.0, &no_env);
        (dir, config)
    }

    #[test]
    fn a_mistake_elsewhere_in_the_file_does_not_change_the_owner() {
        // `stream` is not a bool, so the built-in settings are used for now.
        let (dir, _) = start("provider: openai\napi_key: sk-openai\nstream: [oops]\n");
        let file = std::fs::read_to_string(dir.0.join("user.yaml")).unwrap();
        assert!(file.contains("api_key_for: openai\n"), "{file}");
    }

    #[test]
    fn a_key_entered_while_the_address_is_cleared_is_used() {
        let (dir, _) = start("provider: generic\nbase_url: https://old.example\napi_key: sk-old\n");
        let updates = json!({"provider": "openai", "base_url": "", "api_key": "sk-new"});
        save_in(&dir.0, updates).unwrap();
        let config = load_config_in(&dir.0, &no_env);
        assert_eq!(config.api_key.as_deref(), Some("sk-new"));
        assert_eq!(config.api_key_for.as_deref(), Some("openai"));
    }

    #[test]
    fn a_key_belongs_to_a_provider_and_its_server() {
        for (provider, address, owner) in [
            ("openrouter", "", "openrouter"),
            ("openai", "https://API.openai.com:443/v1/", "openai"),
            (
                "openai",
                "https://proxy.example/v1",
                "openai https://proxy.example",
            ),
            ("generic", "", "generic http://localhost:1234"),
            (
                "generic",
                "https://a.example/v1",
                "generic https://a.example",
            ),
            (
                "generic",
                "https://a.example/other",
                "generic https://a.example",
            ),
            ("generic", "http://a.example/v1", "generic http://a.example"),
            (
                "generic",
                "https://a.example@b.example/v1",
                "generic https://b.example",
            ),
            ("groq", "https://a.example", "generic https://a.example"),
            ("claude", "https://a.example", "claude-cli"),
            ("ollama", "", "ollama"),
        ] {
            assert_eq!(key_owner(provider, address), owner, "{provider} {address}");
        }
    }

    #[test]
    fn a_saved_key_is_used_only_for_its_owner() {
        for (file, used) in [
            ("api_key_for: openrouter", true),
            ("api_key_for: openai", false),
            ("provider: openai\napi_key_for: openrouter", false),
            ("base_url: https://b.example\napi_key_for: openrouter", false),
            ("provider: generic\nbase_url: https://a.example/v2\napi_key_for: generic https://a.example", true),
            ("provider: generic\nbase_url: https://b.example/v2\napi_key_for: generic https://a.example", false),
            ("provider: ollama\napi_key_for: openrouter", false),
        ] {
            let (_dir, config) = start(&format!("api_key: sk\n{file}\n"));
            assert_eq!(config.api_key.is_some(), used, "{file}");
            assert!(config.api_key_for.is_some(), "Settings can offer it again");
        }
        let (_dir, config) = start("api_key: ''\napi_key_for: openrouter\n");
        assert_eq!(config.api_key_for, None, "there is no key");
    }

    #[test]
    fn a_file_without_an_owner_gets_the_one_its_key_was_sent_to() {
        for (file, owner, used) in [
            ("# mine\napi_key: sk # secret", "openrouter", true),
            ("api_key: sk\nprovider: openai\n\n", "openai", true),
            (
                "api_key: sk\nprovider: generic\nbase_url: https://a.example/v1",
                "generic https://a.example",
                true,
            ),
            // Entered for nobody knows whom.
            ("api_key: sk\nprovider: ollama", "ollama", true),
            ("{api_key: sk, provider: openai}", "openai", true),
        ] {
            let (dir, config) = start(file);
            assert_eq!(config.api_key.is_some(), used, "{file}");
            assert_eq!(config.api_key_for.as_deref(), Some(owner));
            let path = dir.0.join("user.yaml");
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(text_in(&yaml(&text), KEY_OWNER), owner);
            if !file.starts_with('{') {
                assert!(text.starts_with(file.trim_end()), "comments stay: {text}");
            }
            // The next version of the file names another provider.
            let edited = text.replace("provider: openai", "provider: openrouter");
            let edited = edited.replace("provider: ollama", "provider: openai");
            if edited != text {
                std::fs::write(&path, edited).unwrap();
                assert_eq!(load_config_in(&dir.0, &no_env).api_key, None, "{file}");
            }
        }
        let (dir, _) = start("api_key: sk\napi_key_for: null # whom\n# end\n");
        let text = std::fs::read_to_string(dir.0.join("user.yaml")).unwrap();
        assert_eq!(text, "api_key: sk\n# end\napi_key_for: openrouter\n");
        for file in ["provider: openai\n", "api_key: null\n", "api_key: ''\n"] {
            let (dir, _) = start(file);
            let text = std::fs::read_to_string(dir.0.join("user.yaml")).unwrap();
            assert_eq!(text, file, "nothing to add");
        }
    }

    #[test]
    fn the_environment_decides_where_but_never_whose_the_saved_key_is() {
        let dir = TestDir::new();
        let path = dir.0.join("user.yaml");
        std::fs::write(&path, "api_key: sk\n").unwrap();
        let openai = |name: &str| (name == "QUILL_PROVIDER").then(|| "openai".to_string());
        let config = load_config_in(&dir.0, &openai);
        assert_eq!((config.provider.as_str(), config.api_key), ("openai", None));
        assert_eq!(text_in(&read_yaml(&path), KEY_OWNER), "openrouter");
        let elsewhere = |name: &str| (name == "QUILL_BASE_URL").then(|| "http://b".to_string());
        assert_eq!(load_config_in(&dir.0, &elsewhere).api_key, None);

        // A key from the environment is for whatever is configured.
        let both = |name: &str| match name {
            "QUILL_API_KEY" => Some("env".to_string()),
            name => openai(name),
        };
        let config = load_config_in(&dir.0, &both);
        assert_eq!(config.api_key.as_deref(), Some("env"));
        assert!(config.api_key_from_env);
        save_user_config_in(
            &dir.0,
            json!({"api_key": "env", "api_key_for": "openai"}),
            &both,
        )
        .unwrap();
        let file = read_yaml(&path);
        assert_eq!(
            (text_in(&file, "api_key"), text_in(&file, KEY_OWNER)),
            ("sk", "openrouter")
        );
        // Entered while the environment names the provider.
        save_user_config_in(&dir.0, json!({"api_key": "new"}), &openai).unwrap();
        assert_eq!(text_in(&read_yaml(&path), KEY_OWNER), "openai");
    }

    #[test]
    fn saving_keeps_the_key_with_its_owner() {
        let dir = TestDir::new();
        let path = dir.0.join("user.yaml");
        let loaded = || load_config_in(&dir.0, &no_env).api_key;
        std::fs::write(&path, "api_key: sk-or\n").unwrap();
        save_in(&dir.0, json!({"provider": "openai"})).unwrap();
        assert_eq!(loaded(), None, "that key is for OpenRouter");
        save_in(&dir.0, json!({"provider": "openrouter", "api_key": ""})).unwrap();
        assert_eq!(loaded().as_deref(), Some("sk-or"), "back to the owner");

        save_in(&dir.0, json!({"provider": "openai", "api_key": "sk-ai"})).unwrap();
        assert_eq!(loaded().as_deref(), Some("sk-ai"));
        assert_eq!(text_in(&read_yaml(&path), KEY_OWNER), "openai");
        let server = json!({"provider": "generic", "base_url": "http://a:1/v1", "api_key": "k"});
        save_in(&dir.0, server).unwrap();
        assert_eq!(loaded().as_deref(), Some("k"));
        save_in(&dir.0, json!({"base_url": "http://b:1/v1"})).unwrap();
        assert_eq!(loaded(), None);
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;

        fn mode(path: &Path) -> u32 {
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777
        }

        fn write_with_mode(path: &Path, text: &str, mode: u32) {
            std::fs::write(path, text).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }

        #[test]
        fn temporary_file_is_private_from_the_start() {
            let dir = TestDir::new();
            let tmp = dir.0.join("user.yaml.tmp");
            drop(create_private(&tmp).unwrap());
            assert_eq!(mode(&tmp), 0o600);

            write_with_mode(&tmp, "stale", 0o666);
            drop(create_private(&tmp).unwrap());
            assert_eq!(mode(&tmp), 0o600);
        }

        #[test]
        fn stale_temporary_file_never_receives_the_key() {
            let dir = TestDir::new();
            let path = dir.0.join("user.yaml");
            let tmp = dir.0.join("user.yaml.tmp");
            write_with_mode(&path, "api_key: sk-secret\n", 0o644);
            write_with_mode(&tmp, "", 0o644);
            // Another user who opened the readable stale file keeps access to
            // it whatever its mode becomes later.
            let mut other_user = std::fs::File::open(&tmp).unwrap();
            save_in(&dir.0, json!({"language": "fr"})).unwrap();
            let mut seen = String::new();
            other_user.read_to_string(&mut seen).unwrap();
            assert_eq!(seen, "");
            assert_eq!(mode(&path), 0o600);
            assert_eq!(file_names(&dir), ["user.yaml"]);
        }

        #[test]
        fn backups_are_private() {
            let dir = TestDir::new();
            let path = dir.0.join("user.yaml");
            let bak = dir.0.join("user.yaml.bak");
            write_with_mode(&path, BROKEN, 0o644);
            save_in(&dir.0, json!({"language": "fr"})).unwrap();
            assert_eq!(mode(&bak), 0o600);
        }

        #[test]
        fn timestamped_backup_is_private() {
            let dir = TestDir::new();
            let path = dir.0.join("user.yaml");
            write_with_mode(&path, BROKEN, 0o644);
            // A directory in the way forces the timestamped fallback name.
            std::fs::create_dir(dir.0.join("user.yaml.bak")).unwrap();
            save_in(&dir.0, json!({"language": "fr"})).unwrap();
            let names = file_names(&dir);
            assert_eq!(names.len(), 3, "{names:?}");
            let copy = names
                .iter()
                .find(|n| n.ends_with(".bak") && *n != "user.yaml.bak")
                .unwrap();
            assert_eq!(std::fs::read_to_string(dir.0.join(copy)).unwrap(), BROKEN);
            assert_eq!(mode(&dir.0.join(copy)), 0o600);
        }
    }
}
