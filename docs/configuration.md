# Configuration

The Settings and Voice pages cover what most people need. Everything else is in one file:

| System | File |
|---|---|
| macOS | `~/.quill/config/user.yaml` |
| Windows | `%USERPROFILE%\.quill\config\user.yaml` |

Write only what you want to change; the rest keeps its default. After editing the file by hand, quit Quill (feather menu, **Quit Quill**) and start it again. Changes made in Quill itself count at once. If the file has a mistake, Quill says so.

## All settings

```yaml
# AI service
provider: openrouter          # openrouter | openai | ollama | claude-cli | generic
model: google/gemma-3-27b-it  # claude-cli: haiku | sonnet | opus, or a full name
api_key: null
api_key_for: null             # whom the key is for; written by Quill, see below
base_url: null                # null = the address of the chosen provider
stream: true                  # show the answer while it is being written

# Use
hotkey: null                  # null = Ctrl+Shift+Space
language: auto                # language of the results; auto = that of the text

ui:
  theme: system               # system | light | dark
  overlay:
    pinned_translate:         # the two translations in the list of actions
      a: "en"
      b: "fr"

# Voice
persona:
  enabled: false
  tone: natural               # natural | casual | professional | witty | direct | warm
  style: ""                   # "Short sentences. British spelling."
  avoid: ""                   # "leverage, circle back"

# History and tutor
history:
  enabled: true
  max_entries: 10000          # the oldest entries are removed first

tutor:
  enabled: false              # needs the history
  auto_explain: false         # explain every result without being asked
  lesson_language: auto       # auto = the language you use most

# Offer to work on every text you copy
clipboard_monitor:
  enabled: false

templates: []                 # reserved; does nothing yet
```

**Shortcut:** write it like `Ctrl+Shift+Space`. `Ctrl`, `Alt` (or `Option`), `Shift` and `Cmd` (or `Win`) are possible. On a Mac, `Ctrl` is the Control key.

**The key and `api_key_for`:** Quill notes for which service a key was saved and sends it nowhere else. When you put another key into the file yourself, remove the `api_key_for` line.

**`base_url`** counts for every provider. Remove it when you change the provider. For `generic` without an address, Quill uses `http://localhost:1234/v1`, the address of LM Studio.

## Example: Groq

```yaml
provider: generic
model: llama-3.3-70b-versatile
base_url: https://api.groq.com/openai/v1
api_key: gsk_xxxx
```

## Environment variables

These win over the file:

| Variable | Instead of |
|---|---|
| `QUILL_PROVIDER` | `provider` |
| `QUILL_MODEL` | `model` |
| `QUILL_BASE_URL` | `base_url` |
| `QUILL_API_KEY` | `api_key`. Used for whichever provider is chosen |
| `RUST_LOG` | How much is logged, for example `quill=info` |

## Your own actions

```yaml
custom_modes:
  simplify:
    label: "Simplify"
    icon: "🧒"
    prompt: |
      Rewrite so a 12-year-old can understand it easily.
      Use short sentences and everyday words.
      Return only the simplified text.

custom_chains:
  simplify_translate:
    label: "Simplify → Translate"
    icon: "🌐"
    steps: [simplify, translate]
    description: "Simplify first, then translate"
```

`label`, `icon` and `prompt` are required for an action; `label`, `icon` and `steps` for a chain. An action with the name of a built-in one replaces it. The built-in ones are in [`config/modes.yaml`](../config/modes.yaml). `{language}` in a prompt becomes the chosen language.

## Files

All of them are in `~/.quill/`:

| File | Contents |
|---|---|
| `config/user.yaml` | Your settings, with the key as plain text. On macOS only you can read the file |
| `history.db` | Your history (SQLite) |
| `quill.log.*` | The log, one file per day |
