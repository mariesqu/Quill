//! The rules behind the Settings tab, as plain data: what may be saved, what
//! has to be written to user.yaml for it, and what needs a restart.
//!
//! Only values that were changed are written. Everything else in user.yaml
//! stays as the user wrote it.

use serde_json::{json, Map, Value};

use crate::core::config::{Config, ThemeChoice};

/// The ids of the providers, and their names.
pub const PROVIDERS: [(&str, &str); 5] = [
    ("openrouter", "OpenRouter"),
    ("openai", "OpenAI"),
    ("ollama", "Ollama"),
    ("claude-cli", "Claude CLI"),
    ("generic", "Other (OpenAI-compatible)"),
];

/// What `main` registers when no shortcut is set.
const DEFAULT_SHORTCUT: &str = "Ctrl+Shift+Space";
const OPENROUTER: &str = "https://openrouter.ai/api/v1";

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Values {
    pub provider: String,
    pub model: String,
    pub server: String,
    pub shortcut: String,
    pub translate: [String; 2],
    pub theme: ThemeChoice,
    /// A new key, or nothing to keep the saved one.
    pub api_key: String,
}

/// What is wrong with a field, or nothing.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Problems {
    pub model: String,
    pub server: String,
    pub api_key: String,
    pub shortcut: String,
}

pub struct Settings {
    /// What this process was started with.
    running: Values,
    /// What user.yaml has. The key itself is never kept here.
    saved: Values,
    has_key: bool,
    /// The provider the saved key was made by, as far as that is known.
    key_owner: Option<String>,
    new_key: bool,
}

pub fn needs_key(provider: &str) -> bool {
    !matches!(provider, "ollama" | "claude-cli")
}

/// The address can only be changed for a server of the user's own.
pub fn needs_server(provider: &str) -> bool {
    matches!(provider, "ollama" | "generic")
}

pub fn model_example(provider: &str) -> &'static str {
    match provider {
        "openrouter" => "For example google/gemma-3-27b-it",
        "openai" => "For example gpt-4o-mini",
        "ollama" => "The name that “ollama list” shows",
        "claude-cli" => "haiku, sonnet or opus. Empty for its default",
        _ => "The name your server uses",
    }
}

fn default_server(provider: &str) -> &'static str {
    match provider {
        "openrouter" => OPENROUTER,
        "openai" => "https://api.openai.com/v1",
        "ollama" => "http://localhost:11434",
        _ => "http://localhost:1234/v1",
    }
}

impl Settings {
    pub fn new(config: &Config) -> Self {
        // `build_provider` knows these other names, and takes any other one
        // for an OpenAI-compatible server.
        let provider = match config.provider.as_str() {
            "claude" | "claude_cli" => "claude-cli",
            known if PROVIDERS.iter().any(|(id, _)| *id == known) => known,
            _ => "generic",
        };
        let shortcut = config.hotkey.as_deref().unwrap_or_default().trim();
        let pinned = &config.ui.overlay.pinned_translate;
        let values = Values {
            provider: provider.into(),
            model: config.model.clone(),
            server: config.base_url.clone().unwrap_or_default(),
            shortcut: if shortcut.is_empty() {
                DEFAULT_SHORTCUT.into()
            } else {
                shortcut.into()
            },
            translate: [pinned.a.clone(), pinned.b.clone()],
            theme: config.ui.theme,
            api_key: String::new(),
        };
        let has_key = config.api_key.as_ref().is_some_and(|k| !k.is_empty());
        Self {
            running: values.clone(),
            saved: values,
            has_key,
            key_owner: needs_key(provider).then(|| provider.into()),
            new_key: false,
        }
    }

    /// What the form starts with.
    pub fn values(&self) -> Values {
        let mut values = self.saved.clone();
        values.server = self.server_of(&values.provider);
        values
    }

    /// The address that belongs to `provider`.
    ///
    /// One in user.yaml is used for every provider, so it must not outlive the
    /// choice it was made for: it would send the key of one provider to
    /// another. The built-in configuration used to name that of OpenRouter, and
    /// copies of it still do.
    pub fn server_of(&self, provider: &str) -> String {
        let saved = self.saved.server.as_str();
        let is_builtin = saved.trim_end_matches('/') == OPENROUTER && provider != "openrouter";
        if provider == self.saved.provider && !saved.is_empty() && !is_builtin {
            saved.into()
        } else {
            default_server(provider).into()
        }
    }

    /// The model to start with after `provider` was chosen. Providers do not
    /// share the names of their models.
    pub fn model_of(&self, provider: &str) -> String {
        if provider == self.saved.provider {
            self.saved.model.clone()
        } else {
            String::new()
        }
    }

    /// Whether the saved key can be used for `provider`.
    pub fn has_key_for(&self, provider: &str) -> bool {
        self.has_key && self.key_owner.as_deref().is_none_or(|p| p == provider)
    }

    pub fn check(&self, form: &Values) -> Problems {
        let mut problems = Problems::default();
        // Claude CLI has a model of its own to fall back on.
        if form.model.trim().is_empty() && form.provider != "claude-cli" {
            problems.model = "Enter the name of a model.".into();
        }
        if needs_server(&form.provider) && !is_address(form.server.trim()) {
            problems.server = "Enter an address that starts with http:// or https://.".into();
        }
        if needs_key(&form.provider)
            && form.api_key.trim().is_empty()
            && !self.has_key_for(&form.provider)
        {
            problems.api_key = if form.provider == "generic" {
                "Enter a key. If your server needs none, any word will do.".into()
            } else {
                "This provider needs a key.".into()
            };
        }
        problems.shortcut = check_shortcut(form.shortcut.trim())
            .err()
            .unwrap_or_default();
        problems
    }

    /// What to write to user.yaml for a form without problems. Nothing if
    /// nothing was changed.
    pub fn updates(&self, form: &Values) -> Option<Value> {
        let form = self.clean(form);
        let mut updates = Map::new();
        let mut set = |name: &str, new: &str, old: &str| {
            if new != old {
                updates.insert(name.into(), new.into());
            }
        };
        set("provider", &form.provider, &self.saved.provider);
        set("model", &form.model, &self.saved.model);
        set("base_url", &form.server, &self.saved.server);
        set("hotkey", &form.shortcut, &self.saved.shortcut);
        set("api_key", &form.api_key, "");
        let mut ui = Map::new();
        if form.theme != self.saved.theme {
            ui.insert("theme".into(), form.theme.id().into());
        }
        if form.translate != self.saved.translate {
            let [a, b] = &form.translate;
            let pinned = json!({ "pinned_translate": { "a": a, "b": b } });
            ui.insert("overlay".into(), pinned);
        }
        if !ui.is_empty() {
            updates.insert("ui".into(), ui.into());
        }
        (!updates.is_empty()).then_some(Value::Object(updates))
    }

    /// The address that `values` lead to. None in the file means that of the
    /// provider.
    fn address(values: &Values) -> &str {
        match values.server.as_str() {
            "" => default_server(&values.provider),
            server => server,
        }
    }

    /// What user.yaml has after `form` was saved.
    fn clean(&self, form: &Values) -> Values {
        let shortcut = form.shortcut.trim();
        let mut clean = Values {
            provider: form.provider.clone(),
            model: form.model.trim().into(),
            server: self.saved.server.clone(),
            shortcut: if shortcut.is_empty() {
                DEFAULT_SHORTCUT.into()
            } else {
                shortcut.into()
            },
            translate: form.translate.clone(),
            theme: form.theme,
            api_key: if needs_key(&form.provider) {
                form.api_key.trim().into()
            } else {
                String::new()
            },
        };
        let server = match form.provider.as_str() {
            p if needs_server(p) => form.server.trim().to_string(),
            p => self.server_of(p),
        };
        // Claude CLI has no address.
        if form.provider != "claude-cli" && server != Self::address(&clean) {
            clean.server = server;
        }
        clean
    }

    /// `form` is in user.yaml now. Returns what to tell the user.
    pub fn was_saved(&mut self, form: &Values) -> String {
        let mut saved = self.clean(form);
        if !std::mem::take(&mut saved.api_key).is_empty() {
            self.has_key = true;
            self.new_key = true;
            self.key_owner = Some(saved.provider.clone());
        }
        self.saved = saved;
        let (new, old) = (&self.saved, &self.running);
        let provider = new.provider != old.provider;
        let changed = [
            (provider, "provider"),
            (new.model != old.model, "model"),
            (
                !provider && Self::address(new) != Self::address(old),
                "server address",
            ),
            (self.new_key, "API key"),
            (new.shortcut != old.shortcut, "shortcut"),
            (new.translate != old.translate, "translations"),
        ];
        let changed: Vec<&str> = changed.iter().filter(|c| c.0).map(|c| c.1).collect();
        match changed.split_last() {
            None => "Saved.".into(),
            Some((last, [])) => format!("Saved. Restart Quill to use the new {last}."),
            Some((last, rest)) => format!(
                "Saved. Restart Quill to use the new {} and {last}.",
                rest.join(", ")
            ),
        }
    }
}

fn is_address(text: &str) -> bool {
    ["http://", "https://"].iter().any(|scheme| {
        let host = text.strip_prefix(scheme).unwrap_or_default();
        !host.is_empty() && !host.starts_with(['/', ':']) && !host.contains(char::is_whitespace)
    })
}

/// A shortcut works in every app, so a plain key would take that key away.
fn check_shortcut(spec: &str) -> Result<(), String> {
    use global_hotkey::hotkey::Modifiers;

    if spec.is_empty() {
        return Ok(()); // the default one
    }
    let hotkey = crate::platform::hotkey::parse_hotkey_spec(spec)
        .map_err(|_| "Write it like Ctrl+Shift+Space.".to_string())?;
    let is_function_key = spec
        .rsplit(['+', '-'])
        .next()
        .is_some_and(|key| key.trim().len() > 1 && key.trim().starts_with(['F', 'f']));
    if (hotkey.mods - Modifiers::SHIFT).is_empty() && !is_function_key {
        return Err("Add Ctrl, Alt, Cmd or Win, so that the key itself stays usable.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(provider: &str, key: Option<&str>) -> Config {
        Config {
            provider: provider.into(),
            model: "m".into(),
            api_key: key.map(Into::into),
            ..Config::default()
        }
    }

    fn settings(provider: &str) -> Settings {
        Settings::new(&config(provider, Some("saved key")))
    }

    fn with(settings: &Settings, change: impl FnOnce(&mut Values)) -> Values {
        let mut form = settings.values();
        change(&mut form);
        form
    }

    #[test]
    fn an_unchanged_form_writes_nothing() {
        let mut s = settings("openrouter");
        let form = s.values();
        assert_eq!(s.check(&form), Problems::default());
        assert_eq!(s.updates(&form), None);
        assert_eq!(s.was_saved(&form), "Saved.");
    }

    #[test]
    fn only_what_was_changed_is_written() {
        let s = settings("openrouter");
        let form = with(&s, |f| f.model = " new model ".into());
        assert_eq!(s.updates(&form), Some(json!({ "model": "new model" })));
        let form = with(&s, |f| {
            f.shortcut = "Alt+Q".into();
            f.translate[1] = "ja".into();
        });
        assert_eq!(
            s.updates(&form),
            Some(json!({
                "hotkey": "Alt+Q",
                "ui": { "overlay": { "pinned_translate": { "a": "en", "b": "ja" } } },
            })),
            "the palette shortcut in particular is left alone"
        );
    }

    #[test]
    fn a_theme_is_written_alone_and_needs_no_restart() {
        let mut s = settings("openrouter");
        let dark = with(&s, |f| f.theme = ThemeChoice::Dark);
        assert_eq!(s.updates(&dark), Some(json!({ "ui": { "theme": "dark" } })));
        assert_eq!(s.was_saved(&dark), "Saved.");
        assert_eq!(s.values().theme, ThemeChoice::Dark);
        let both = with(&s, |f| {
            f.theme = ThemeChoice::System;
            f.translate[0] = "ja".into();
        });
        assert_eq!(
            s.updates(&both),
            Some(json!({ "ui": {
                "theme": "system",
                "overlay": { "pinned_translate": { "a": "ja", "b": "fr" } },
            } }))
        );
    }

    #[test]
    fn a_provider_never_gets_the_address_or_the_key_of_another() {
        let s = settings("openrouter");
        let form = with(&s, |f| {
            f.provider = "openai".into();
            f.server = s.server_of("openai");
        });
        assert_eq!(s.check(&form).api_key, "This provider needs a key.");
        let form = Values {
            api_key: " sk-new ".into(),
            ..form
        };
        assert_eq!(s.check(&form), Problems::default());
        // Without an address in the file, each provider uses its own.
        let updates = json!({ "provider": "openai", "api_key": "sk-new" });
        assert_eq!(s.updates(&form), Some(updates));

        // One that is there would be used for every provider.
        let mut config = config("openrouter", Some("k"));
        config.base_url = Some("https://proxy.example/v1".into());
        let s = Settings::new(&config);
        let form = with(&s, |f| {
            f.provider = "openai".into();
            f.server = s.server_of("openai");
            f.api_key = "sk-new".into();
        });
        let updates = s.updates(&form).unwrap();
        assert_eq!(updates["base_url"], "https://api.openai.com/v1");
    }

    /// The built-in configuration used to have the address of OpenRouter, and
    /// it was meant to be copied.
    #[test]
    fn the_address_of_openrouter_is_replaced_for_other_providers() {
        let mut config = config("ollama", None);
        config.base_url = Some(OPENROUTER.into());
        let s = Settings::new(&config);
        assert_eq!(s.values().server, "http://localhost:11434");
        let updates = json!({ "base_url": "http://localhost:11434" });
        assert_eq!(s.updates(&s.values()), Some(updates));
    }

    #[test]
    fn an_address_is_written_only_when_it_was_changed() {
        let mut s = settings("ollama");
        assert_eq!(s.updates(&s.values()), None);
        let form = with(&s, |f| f.server = "http://nas:11434".into());
        let updates = json!({ "base_url": "http://nas:11434" });
        assert_eq!(s.updates(&form), Some(updates));
        let text = "Saved. Restart Quill to use the new server address.";
        assert_eq!(s.was_saved(&form), text);
        assert_eq!(s.values().server, "http://nas:11434");
        let back = with(&s, |f| f.server = "http://localhost:11434".into());
        assert_eq!(s.was_saved(&back), "Saved.", "as this run already has it");
    }

    #[test]
    fn an_address_of_the_users_own_is_kept() {
        let mut config = config("openai", Some("k"));
        config.base_url = Some("https://proxy.example/v1".into());
        let s = Settings::new(&config);
        assert_eq!(s.updates(&s.values()), None);
        let form = with(&s, |f| f.model = "x".into());
        assert_eq!(s.updates(&form), Some(json!({ "model": "x" })));
    }

    #[test]
    fn a_saved_key_is_asked_for_again_only_for_another_provider() {
        let mut s = settings("openrouter");
        let to = |s: &Settings, provider: &str| {
            with(s, |f| {
                f.provider = provider.into();
                f.server = s.server_of(provider);
            })
        };
        let ollama = to(&s, "ollama");
        assert_eq!(s.check(&ollama).api_key, "");
        s.was_saved(&ollama);
        assert_eq!(s.check(&to(&s, "openrouter")).api_key, "");
        assert_ne!(s.check(&to(&s, "openai")).api_key, "");
        assert!(s.check(&to(&s, "generic")).api_key.contains("any word"));

        // Which provider this key is for is not known.
        let s = settings("claude_cli");
        assert_eq!(s.values().provider, "claude-cli");
        assert_eq!(s.check(&to(&s, "openai")).api_key, "");
        let without = Settings::new(&config("ollama", None));
        assert_ne!(without.check(&to(&without, "openai")).api_key, "");
    }

    #[test]
    fn the_text_fields_are_checked() {
        let s = settings("generic");
        let form = with(&s, |f| {
            f.model = "  ".into();
            f.server = "localhost:1234".into();
            f.shortcut = "Ctrl+Nonsense".into();
        });
        let problems = s.check(&form);
        assert_eq!(problems.model, "Enter the name of a model.");
        assert!(problems.server.contains("http://"));
        assert_eq!(problems.shortcut, "Write it like Ctrl+Shift+Space.");
        for server in ["http://", "https:///v1", "http://a b", "ftp://x", ""] {
            let form = with(&s, |f| f.server = server.into());
            assert_ne!(s.check(&form).server, "", "{server}");
        }
        for server in ["http://localhost:1234/v1", " https://x.example "] {
            let form = with(&s, |f| f.server = server.into());
            assert_eq!(s.check(&form).server, "", "{server}");
        }
    }

    #[test]
    fn a_shortcut_must_not_take_a_plain_key_away() {
        for (spec, fine) in [
            ("Ctrl+Shift+Space", true),
            ("cmd+k", true),
            ("Alt + Q", true),
            ("F5", true),
            ("Shift-F5", true),
            ("", true),
            ("A", false),
            ("Shift+A", false),
            ("F", false),
            ("Space", false),
            ("Ctrl", false),
            ("Ctrl+Shift", false),
        ] {
            assert_eq!(check_shortcut(spec).is_ok(), fine, "{spec:?}");
        }
        let s = settings("openrouter");
        let form = with(&s, |f| f.shortcut = " ".into());
        assert_eq!(s.updates(&form), None, "empty means the default");
    }

    #[test]
    fn a_restart_is_asked_for_only_what_differs_from_this_run() {
        let mut s = settings("openrouter");
        let form = with(&s, |f| f.model = "x".into());
        let one = "Saved. Restart Quill to use the new model.";
        assert_eq!(s.was_saved(&form), one);
        let form = with(&s, |f| {
            f.shortcut = "Alt+Q".into();
            f.api_key = "k".into();
        });
        assert_eq!(
            s.was_saved(&form),
            "Saved. Restart Quill to use the new model, API key and shortcut."
        );
        let form = with(&s, |f| {
            f.model = "m".into();
            f.shortcut = "Ctrl+Shift+Space".into();
        });
        assert_eq!(
            s.was_saved(&form),
            "Saved. Restart Quill to use the new API key."
        );
    }
}
