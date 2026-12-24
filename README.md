# 🪶 Quill

> Better writing in any app. Select a text, press a shortcut, and get it corrected, rewritten or translated, by the AI model you choose.

![Quill showing the corrections in a paragraph: removed words in red, added words in green](docs/images/fix-grammar.png)

Quill is free and open source. It has no account, no subscription and no tracking. Your text goes only to the AI service you choose, or nowhere at all if the model runs on your own computer.

---

## What it can do

| Action | What you get |
|---|---|
| **Rewrite** | The same message, clearer |
| **Fix Grammar** | Spelling, grammar and punctuation corrected, with every change marked. Click a change to keep your own wording |
| **Translate** | Your text in another language. Two languages of your choice are always one click away |
| **Shorter** | About half the length, with the key message kept |
| **Formal** | A professional tone |
| **Expand** | About twice the length, with more detail |
| **Coach** | Two or three suggestions, without changing your text |

You can also run two actions in one go (**Fix → Formal**, **Fix → Translate**, **Polish → Short**) and [add your own actions](docs/configuration.md#your-own-actions).

## How it works

1. **Select** a text in any app.
2. **Press the shortcut**: `Ctrl+Shift+Space`, on a Mac too. A small card opens next to your text.
3. **Choose an action.** The answer appears as it is written.
4. **Press Replace** to put it in place of your text, or Copy to use it somewhere else.

Your text stays as it is until you press Replace. Quill waits in the menu bar (Mac) or next to the clock (Windows and Linux). Closing its window doesn't end it; choose **Quit Quill** in the feather menu for that.

## The workspace

Open Quill again, or choose **Open workspace** in the feather menu, for a full window with:

| Page | What it is for |
|---|---|
| **Write** | Type or paste a longer text and work on it |
| **History** | Find earlier results, mark favourites, export them |
| **Tutor** | An explanation of what was changed and why, and short lessons made from your own texts |
| **Compare** | Two actions on the same text, side by side |
| **Voice** | How you write, and words to avoid, so that results sound like you |
| **Settings** | AI service, model, shortcut, languages, light or dark |

## Where it runs

| System | State |
|---|---|
| **macOS** 12 or later | Works, tried by hand on macOS 27 with an Apple chip |
| **Windows** 10 and 11 | Passes the automatic tests, but this version has not been tried by hand yet |
| **Linux** with X11 | Early version. Works in automatic tests with real editors, but has not been tried by hand on a full desktop yet |
| **Linux** with Wayland | Only the window works: paste a text there and copy the result. The shortcut, reading and pasting need X11 |

### Install

Get the file for your system from the [latest release](https://github.com/mariesqu/Quill/releases/latest):

| System | File | Then |
|---|---|---|
| macOS | `.dmg` | Drag Quill to Applications and open it. macOS stops it the first time: click **Done**, then **Open Anyway** under **System Settings > Privacy & Security** |
| Windows | `.msi` | Open it. If Windows warns you, click **More info**, then **Run anyway** |
| Ubuntu 22.04, Debian 12, or later | `.deb` | `sudo apt install ./quill_*_amd64.deb` in the folder with the download |
| Other Linux systems | `.tar.gz` | Unpack it and follow its `README.txt` |

The release page has the steps in detail. You can also [build Quill yourself](#build-and-run).

**On a Mac,** the first press of the shortcut makes macOS ask for permission, because Quill has to read the selected text and paste the result. Turn on Quill under **System Settings > Privacy & Security > Accessibility**. macOS 27 calls that page **Device Control and Data Access**. After an update, turn Quill off and on again there.

**On Linux,** Wayland keeps apps from reading and typing in other apps' windows. Ubuntu and Fedora use it by default, and some systems no longer offer X11. Quill tells you when its window opens. On a desktop without a tray, `Ctrl+Q` in a Quill window quits. A terminal inside an editor, such as the one in VS Code, can't be told apart from the editor: the shortcut presses `Ctrl+C` there, which can stop a running program.

## Choose your AI

Quill opens Settings on the first start. Pick one service:

| Service | Good to know | You need |
|---|---|---|
| **OpenRouter** | Many models with one account | A key from [openrouter.ai](https://openrouter.ai) |
| **OpenAI** | | A key from OpenAI |
| **Ollama** | Runs on your computer. Works offline, and your text never leaves it | [Ollama](https://ollama.com) and a model, for example `ollama pull gemma3:4b` |
| **Claude CLI** | Uses your Claude subscription, without a key | [Claude Code](https://claude.com/claude-code), signed in |
| **Other** | Any service that works like OpenAI's, such as Groq or LM Studio | Its address, and its key if it has one |

## Your privacy

- **Your text** is sent only when you start an action, and only to the service you chose.
- **Your key** is saved in a file on your computer and is sent only to the service it belongs to.
- **Your history** stays on your computer, in the folder `.quill` in your home folder. It is on by default; [you can turn it off](docs/configuration.md#all-settings).
- **No tracking:** no statistics and no crash reports.

---

## For developers

Quill is one Rust program with a [Slint](https://slint.dev) interface. There is no browser engine, no Node.js and no background service.

### Build and run

You need [Rust](https://rustup.rs) 1.95 or later, and the Xcode Command Line Tools (macOS), the Microsoft C++ Build Tools (Windows), or these packages (Ubuntu and Debian):

```bash
sudo apt install build-essential pkg-config libgtk-3-dev libayatana-appindicator3-dev libssl-dev libfontconfig1-dev libfreetype-dev
```

Then:

```bash
git clone https://github.com/mariesqu/Quill
cd Quill

# macOS: builds target/macos/Quill.app
scripts/macos/bundle.sh
open target/macos/Quill.app

# Windows: builds target\release\quill.exe
# Linux: builds target/release/quill
cargo build --release
```

macOS ties the permission to one build. After a rebuild, turn Quill off and on again on that page.

### Test

```bash
cargo fmt --check
cargo clippy --all-targets --features smoke -- -D warnings
cargo test --lib --test engine_integration
```

GitHub runs these on Windows, macOS and Linux for every pull request.

### Keyboard

`Ctrl` is `Cmd` on a Mac, except in the shortcut that opens Quill.

| Where | Keys | What happens |
|---|---|---|
| Card | `Enter` | Replace, when the answer is complete |
| Card | `Ctrl+Enter` | The main button |
| Card | `Ctrl+K` | Open the list of actions |
| Card | `Ctrl+R` | Try again |
| Card | `Ctrl+C` | Copy the result, or what is selected in it |
| Card | `Ctrl+D` | Fix Grammar: marked changes or clean text |
| Card | `Alt+↓`, `Alt+↑` | Fix Grammar: next or previous change |
| Card | `Esc` | Stop the answer, or close the card |
| Workspace | `Ctrl+Enter` | Run |
| Workspace | `Esc` | Close the window; Quill keeps running |
| Linux without a tray | `Ctrl+Q` | Quit Quill |

### Find your way

| Path | Contents |
|---|---|
| `src/core/` | Settings, actions, prompts, history, finding changes |
| `src/providers/` | One file for each AI service |
| `src/engine/` | What happens between the shortcut and the answer |
| `src/platform/` | Everything that depends on the operating system |
| `src/ui/` | The windows; the `.slint` files are in `src/ui/slint/` |
| `config/` | Default settings and the built-in actions, compiled into the program |

More: [architecture](docs/architecture.md), [all settings](docs/configuration.md), [contributing](CONTRIBUTING.md), [changes](CHANGELOG.md).

## Help

- Something doesn't work, or you have an idea: [open an issue](https://github.com/mariesqu/Quill/issues). The log files `quill.log.*` in the folder `.quill` in your home folder help to find the cause.
- A security problem: please [report it privately](SECURITY.md).

## License

[MIT](LICENSE). The font [Inter](resources/fonts/Inter-LICENSE.txt) is under the SIL Open Font License.
