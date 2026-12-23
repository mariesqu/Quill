//! Claude Code CLI provider — shells out to the local `claude` binary so
//! users can ride their Claude Max / Pro subscription instead of paying
//! the OpenRouter roundtrip.
//!
//! Why: the Claude Code CLI (`claude -p`) authenticates with the
//! user's local Anthropic session (set up once via `claude login`) and
//! talks directly to Anthropic's servers. This avoids the double hop
//! through OpenRouter and lets the user pick between `haiku` (fast),
//! `sonnet` (balanced), and `opus` (max quality) via the usual aliases.
//!
//! Streaming: we read the CLI's stdout in 256-byte bursts and emit them
//! as they arrive, splitting only on UTF-8 boundaries so multi-byte
//! codepoints spanning a chunk boundary don't corrupt into `U+FFFD`.
//! A non-zero exit ends the stream with an error, whatever was printed before.
//!
//! The user text goes through stdin: as an argument, text starting with `-`
//! would be read as a flag, and long text exceeds the OS limit (about 32k
//! characters on Windows).
//!
//! The child process is configured with `kill_on_drop(true)` so a
//! cancelled stream (user hit CANCEL) tears down the spawned CLI
//! instead of leaking it in the background.

use async_trait::async_trait;
use futures_util::{stream, Stream};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdout, Command};
use tokio::task::JoinHandle;

use crate::core::config::Config;
use crate::providers::{ChunkStream, Provider};

pub struct ClaudeCliProvider {
    /// Model alias or full ID passed through as `--model <value>`. When
    /// empty, the flag is omitted and the CLI uses its configured default
    /// (typically the latest Sonnet). Common aliases: `haiku`, `sonnet`,
    /// `opus`.
    model: String,
    /// Program and leading arguments; the CLI flags are appended.
    command: Vec<String>,
    #[cfg_attr(windows, allow(dead_code))]
    places: Places,
}

/// Where to look for the CLI, besides its `PATH`.
///
/// An app opened from Finder or a Linux desktop does not get the `PATH` of the
/// user's shell. Asking a login shell would run the user's start-up files,
/// which can wait for input or take seconds, and the places below cover the
/// ways to install the CLI. They are looked at for every request, so that one
/// installed later is found without a restart; it takes a few file lookups.
#[derive(Default)]
#[cfg_attr(windows, allow(dead_code))] // there the system finds it
struct Places {
    path: OsString,
    dirs: Vec<PathBuf>,
    /// Has a directory with a `bin` for every version of node.
    nvm: PathBuf,
}

#[cfg_attr(windows, allow(dead_code))]
impl Places {
    fn usual() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let in_home = [
            ".local/bin",
            ".claude/local",
            ".npm-global/bin",
            ".volta/bin",
            ".bun/bin",
            ".asdf/shims",
            ".local/share/mise/shims",
            ".local/share/pnpm",
            "Library/pnpm",
            ".local/share/fnm/aliases/default/bin",
            "Library/Application Support/fnm/aliases/default/bin",
        ];
        let system = [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/home/linuxbrew/.linuxbrew/bin",
            "/usr/bin",
            "/snap/bin",
        ];
        Self {
            path: std::env::var_os("PATH").unwrap_or_default(),
            dirs: in_home
                .iter()
                .map(|dir| home.join(dir))
                .chain(system.iter().map(PathBuf::from))
                .collect(),
            nvm: home.join(".nvm/versions/node"),
        }
    }

    /// The directories on `PATH`. The CLI runs in another directory than
    /// Quill, so relative ones mean nothing.
    fn on_path(&self) -> Vec<PathBuf> {
        let dirs = std::env::split_paths(&self.path);
        dirs.filter(|dir| dir.is_absolute()).collect()
    }

    /// The usual places, then the versions of node, newest first.
    #[cfg(unix)]
    fn elsewhere(&self) -> Vec<PathBuf> {
        let mut versions: Vec<(Vec<u32>, PathBuf)> = std::fs::read_dir(&self.nvm)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                let numbers = name.trim_start_matches('v').split('.');
                let numbers = numbers.map(|n| n.parse().unwrap_or(0)).collect();
                (numbers, entry.path().join("bin"))
            })
            .collect();
        versions.sort_by(|a, b| b.cmp(a));
        let versions = versions.into_iter().map(|(_, bin)| bin);
        self.dirs.iter().cloned().chain(versions).collect()
    }

    /// The full path of `program`, and the `PATH` to run it with: npm installs
    /// a script that needs `node`.
    #[cfg(unix)]
    fn find(&self, program: &str) -> Option<(PathBuf, OsString)> {
        use std::os::unix::fs::PermissionsExt;
        let is_program = |file: &PathBuf| {
            let info = std::fs::metadata(file);
            info.is_ok_and(|info| info.is_file() && info.permissions().mode() & 0o111 != 0)
        };
        let dir_with = |name: &str, dirs: &[PathBuf]| {
            let has_it = |dir: &&PathBuf| is_program(&dir.join(name));
            dirs.iter().find(has_it).cloned()
        };
        let mut path = self.on_path();
        let elsewhere = self.elsewhere();
        let dir = match dir_with(program, &path) {
            Some(dir) => dir,
            None => {
                // First, because the node next to it is the one it belongs to.
                let dir = dir_with(program, &elsewhere)?;
                path.insert(0, dir.clone());
                dir
            }
        };
        if dir_with("node", &path).is_none() {
            path.extend(dir_with("node", &elsewhere));
        }
        let path = std::env::join_paths(path).unwrap_or_else(|_| self.path.clone());
        Some((dir.join(program), path))
    }
}

/// Said when the CLI is in none of the [`Places`].
#[cfg(unix)]
const NOT_FOUND: &str = "Quill did not find `claude` on the PATH, in Homebrew or in the usual \
     folders of npm, nvm and the installer. Install the Claude Code CLI \
     (`npm install -g @anthropic-ai/claude-code`) and sign in with `claude login`.";

impl ClaudeCliProvider {
    pub fn new(cfg: &Config) -> Self {
        Self {
            model: cfg.model.clone(),
            command: vec!["claude".into()],
            places: Places::usual(),
        }
    }
}

#[async_trait]
impl Provider for ClaudeCliProvider {
    async fn stream_completion(&self, system: &str, user: &str) -> Result<ChunkStream, String> {
        // We invoke the CLI in a "pure LLM completion" shape, not as an
        // agent. Claude Code's default system prompt turns it into an
        // agentic assistant (tool use, CLAUDE.md discovery, project-aware
        // context). For a rewrite/translate prompt that's wrong — we want
        // the model to act on OUR system prompt alone. Key flags:
        //   --system-prompt  replaces Claude's default system prompt
        //   --tools ""       disables all tools
        //   --permission-mode bypassPermissions  no approval prompts
        //   --output-format text  plain stdout (no JSON envelope)
        //   current_dir(temp)  avoid picking up cwd-level CLAUDE.md
        tracing::info!(
            model = %self.model,
            system_len = system.len(),
            user_len = user.len(),
            "claude-cli: spawning child"
        );

        #[cfg(unix)]
        let (command, path) = if self.command[0].contains('/') {
            (self.command.clone(), None)
        } else {
            let (program, path) = self.places.find(&self.command[0]).ok_or(NOT_FOUND)?;
            let mut command = self.command.clone();
            command[0] = program.to_string_lossy().into_owned();
            (command, Some(path))
        };
        #[cfg(not(unix))]
        let (command, path) = (self.command.clone(), None);

        let mut child = spawn_claude(&command, path, &self.model, system).map_err(|e| {
            tracing::error!(error = %e, "claude-cli: spawn failed");
            format!(
                "Failed to launch `claude`: {e}. Install the Claude Code CLI \
                     (`npm install -g @anthropic-ai/claude-code`), sign in with \
                     `claude login`, and make sure it's on PATH."
            )
        })?;

        // Write in the background: the child may fill the stdout pipe before
        // it has read all of its input, so writing first could deadlock.
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "claude stdin not captured".to_string())?;
        let user = user.to_string();
        tokio::spawn(async move {
            // Fails when the child exits early; its exit status tells why.
            if let Err(e) = stdin.write_all(user.as_bytes()).await {
                tracing::warn!(error = %e, "claude-cli: stdin write failed");
            }
        });

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "claude stdout not captured".to_string())?;
        // Drain stderr into a background task so a full pipe buffer can't
        // block the CLI. Keep the text for deferred error reporting when
        // the child exits non-zero.
        let stderr_task = child.stderr.take().map(|mut s| {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let _ = s.read_to_end(&mut buf).await;
                String::from_utf8_lossy(&buf).to_string()
            })
        });

        tracing::info!("claude-cli: child spawned, streaming stdout");
        Ok(Box::pin(stdout_chunk_stream(stdout, child, stderr_task)))
    }
}

/// Spawn the CLI with `kill_on_drop(true)` so a cancelled ChunkStream
/// terminates the child when the stream future is dropped. If the bare
/// name isn't found on Windows (e.g., claude is installed as a `.cmd`
/// shim and PATHEXT resolution doesn't catch it), retry once with the
/// `.cmd` suffix.
///
/// `path` replaces the `PATH` of the child.
fn spawn_claude(
    command: &[String],
    path: Option<OsString>,
    model: &str,
    system: &str,
) -> std::io::Result<Child> {
    let build_cmd = |bin: &str, lead: &[String]| {
        let mut cmd = Command::new(bin);
        if let Some(path) = &path {
            cmd.env("PATH", path);
        }
        cmd.args(lead)
            .arg("-p")
            .arg("--output-format")
            .arg("text")
            .arg("--permission-mode")
            .arg("bypassPermissions")
            .arg("--tools")
            .arg("");
        if !system.is_empty() {
            cmd.arg("--system-prompt").arg(system);
        }
        if !model.is_empty() {
            cmd.arg("--model").arg(model);
        }
        // No positional prompt: `claude -p` then reads it from stdin.
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            // Running from a neutral directory keeps Claude from
            // inadvertently discovering a project-level CLAUDE.md (Quill's
            // cwd could be the user's dev repo). `--system-prompt` above
            // already replaces the default system prompt, but this is a
            // belt-and-braces isolation against any context leakage.
            .current_dir(std::env::temp_dir());
        cmd
    };

    match build_cmd(&command[0], &command[1..]).spawn() {
        Ok(c) => Ok(c),
        Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::NotFound => {
            // npm installs ship a `.cmd` shim on Windows; std's PATHEXT
            // resolution doesn't cover .cmd, so retry explicitly.
            build_cmd(&format!("{}.cmd", command[0]), &command[1..]).spawn()
        }
        Err(e) => Err(e),
    }
}

/// Build a `ChunkStream` that reads `stdout` in 256-byte bursts, emits
/// every complete-UTF-8 prefix as a `String` chunk, and preserves any
/// trailing partial codepoint for the next read. On EOF, the child is
/// awaited; if it failed, the stream ends with an error.
fn stdout_chunk_stream(
    stdout: ChildStdout,
    child: Child,
    stderr_task: Option<JoinHandle<String>>,
) -> impl Stream<Item = Result<String, String>> + Send {
    let output = CliOutput {
        stdout,
        buf: Vec::new(),
        child,
        stderr_task,
    };
    stream::unfold(Some(output), |output| async { output?.next().await })
}

struct CliOutput {
    stdout: ChildStdout,
    /// Bytes read but not emitted yet: at most a partial codepoint, unless
    /// the output is not UTF-8.
    buf: Vec<u8>,
    child: Child,
    stderr_task: Option<JoinHandle<String>>,
}

impl CliOutput {
    /// The next item, with `None` as the state when it is the last one.
    async fn next(mut self) -> Option<(Result<String, String>, Option<Self>)> {
        let mut bytes = [0u8; 256];
        loop {
            match self.stdout.read(&mut bytes).await {
                Ok(0) if self.buf.is_empty() => {
                    let error = self.exit_error().await?;
                    return Some((Err(error), None));
                }
                Ok(0) => {
                    let tail = String::from_utf8_lossy(&self.buf).into_owned();
                    self.buf.clear();
                    // The next read reports EOF again.
                    return Some((Ok(tail), Some(self)));
                }
                Ok(n) => {
                    self.buf.extend_from_slice(&bytes[..n]);
                    // Longest valid-UTF-8 prefix becomes the emitted chunk;
                    // the trailing partial codepoint (if any) carries over to
                    // the next read.
                    let valid_up_to = match std::str::from_utf8(&self.buf) {
                        Ok(_) => self.buf.len(),
                        Err(e) => e.valid_up_to(),
                    };
                    if valid_up_to == 0 {
                        continue;
                    }
                    let rest = self.buf.split_off(valid_up_to);
                    let text = String::from_utf8(std::mem::replace(&mut self.buf, rest))
                        .unwrap_or_default();
                    return Some((Ok(text), Some(self)));
                }
                Err(e) => {
                    tracing::error!(error = %e, "claude-cli: stdout read error");
                    let message =
                        format!("The answer was cut off: reading from `claude` failed ({e}).");
                    return Some((Err(message), None));
                }
            }
        }
    }

    /// Log how much a successful run wrote to stderr, but not what: it may
    /// quote the prompt. This runs in the background, because a process the CLI
    /// left behind can keep the pipe open.
    fn log_stderr_len(&mut self) {
        if let Some(task) = self.stderr_task.take() {
            tokio::spawn(async move {
                if let Ok(stderr) = task.await {
                    tracing::info!(stderr_len = stderr.len(), "claude-cli: finished");
                }
            });
        }
    }

    /// Wait for the child to exit. `None` means it succeeded.
    async fn exit_error(&mut self) -> Option<String> {
        let status = match self.child.wait().await {
            Ok(status) if status.success() => {
                self.log_stderr_len();
                return None;
            }
            Ok(status) => status.to_string(),
            Err(e) => e.to_string(),
        };
        let stderr = match self.stderr_task.take() {
            Some(task) => task.await.unwrap_or_default(),
            None => String::new(),
        };
        // Not logged: stderr may quote the prompt.
        tracing::warn!(status, stderr_len = stderr.len(), "claude-cli: failed");
        Some(match stderr.trim() {
            "" => format!("`claude` failed ({status}). Run `claude` in a terminal to see why."),
            stderr => format!("`claude` failed ({status}): {stderr}"),
        })
    }
}

/// The CLI is replaced by a shell script, so no test runs the real one.
#[cfg(all(test, unix))]
mod tests {
    use std::time::Duration;

    use futures_util::StreamExt;

    use super::*;

    /// A provider whose `claude` is `script`; the CLI arguments are `"$@"`.
    fn stub(script: &str) -> ClaudeCliProvider {
        ClaudeCliProvider {
            model: "haiku".into(),
            command: ["/bin/sh", "-c", script, "claude"]
                .map(String::from)
                .to_vec(),
            places: Places::default(),
        }
    }

    fn write_script(path: &std::path::Path, text: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test]
    async fn a_minimal_path_finds_the_cli_and_its_node_also_when_installed_later() {
        let dir = crate::core::history::TestDir::new();
        let at = |name: &str| dir.0.join(name);
        // Finder's PATH, without the real `claude` or `node` of this computer.
        std::fs::create_dir_all(at("system")).unwrap();
        let provider = ClaudeCliProvider {
            model: String::new(),
            command: vec!["claude".into()],
            places: Places {
                path: format!("{}:relative:", at("system").display()).into(),
                dirs: vec![at("local"), at("brew")],
                nvm: at("nvm"),
            },
        };
        let answer = || async {
            let mut stream = provider.stream_completion("sys", "Hi").await?;
            let mut text = String::new();
            while let Some(item) = stream.next().await {
                text.push_str(&item?);
            }
            Ok::<_, String>(text)
        };
        assert_eq!(answer().await.unwrap_err(), NOT_FOUND);

        // Only a program counts, and node 20 is newer than node 9.
        write_script(&at("nvm/v9.0.0/bin/claude"), "#!/bin/sh\necho old\n");
        write_script(
            &at("nvm/v20.1.0/bin/claude"),
            "#!/bin/sh\n/bin/cat; echo \"$PATH\"\n",
        );
        write_script(&at("nvm/v20.1.0/bin/node"), "");
        std::fs::create_dir_all(at("local/claude")).unwrap();
        let (system, node) = (at("system"), at("nvm/v20.1.0/bin"));
        let expected = format!("Hi{}:{}\n", node.display(), system.display());
        assert_eq!(answer().await.unwrap(), expected);

        // One without its own node gets it from elsewhere.
        write_script(&at("brew/claude"), "#!/bin/sh\necho \"$PATH\"\n");
        let brew = at("brew");
        let dirs = [&brew, &system, &node].map(|d| d.display().to_string());
        assert_eq!(answer().await.unwrap(), dirs.join(":") + "\n");

        // The one on the PATH wins.
        write_script(&at("system/claude"), "#!/bin/sh\necho mine\n");
        assert_eq!(answer().await.unwrap(), "mine\n");
    }

    async fn collect(script: &str, user: &str) -> (String, Option<String>) {
        let work = async {
            let mut stream = stub(script).stream_completion("sys", user).await?;
            let mut text = String::new();
            while let Some(item) = stream.next().await {
                match item {
                    Ok(chunk) => text.push_str(&chunk),
                    Err(e) => {
                        assert!(stream.next().await.is_none(), "an error ends the stream");
                        return Ok((text, Some(e)));
                    }
                }
            }
            Ok::<_, String>((text, None))
        };
        tokio::time::timeout(Duration::from_secs(10), work)
            .await
            .expect("the CLI stream hung")
            .expect("the CLI could not be started")
    }

    #[tokio::test]
    async fn user_text_goes_through_stdin_and_not_the_arguments() {
        let (text, error) = collect(r#"printf '<%s>' "$@"; cat"#, "--help é").await;
        assert_eq!(error, None);
        assert_eq!(
            text,
            "<-p><--output-format><text><--permission-mode><bypassPermissions>\
             <--tools><><--system-prompt><sys><--model><haiku>--help é"
        );
    }

    #[tokio::test]
    async fn long_input_and_output_do_not_deadlock() {
        // Output first, so a provider that writes all input before reading
        // would block; then echo more than a command line can hold.
        let user = "x".repeat(3_000_000);
        let (text, error) = collect("head -c 300000 /dev/zero | tr '\\0' y; cat", &user).await;
        assert_eq!(error, None);
        assert_eq!(text.len(), 3_300_000);
        assert!(text.ends_with(&user));
    }

    #[tokio::test]
    async fn failure_after_output_is_an_error_not_text() {
        let (text, error) = collect("cat; echo 'usage limit' >&2; exit 3", "Hi").await;
        assert_eq!(text, "Hi");
        assert_eq!(
            error.as_deref(),
            Some("`claude` failed (exit status: 3): usage limit")
        );
    }

    #[tokio::test]
    async fn failure_with_empty_stderr_is_an_error() {
        // Exits without reading stdin, so writing the prompt fails as well.
        let (text, error) = collect("exit 1", &"x".repeat(300_000)).await;
        assert_eq!(text, "");
        assert_eq!(
            error.as_deref(),
            Some("`claude` failed (exit status: 1). Run `claude` in a terminal to see why.")
        );
    }

    #[tokio::test]
    async fn stderr_of_a_successful_run_is_ignored() {
        let (text, error) = collect("cat; echo warning >&2", "Hi").await;
        assert_eq!((text.as_str(), error), ("Hi", None));
    }

    #[tokio::test]
    async fn stderr_length_of_a_successful_run_is_logged_but_not_its_text() {
        crate::core::history::test_log();
        // An unusual length, to find it among the messages of other tests.
        let secret = "private-words-".repeat(457);
        let (text, error) = collect(&format!("cat; printf {secret} >&2"), "Hi").await;
        assert_eq!((text.as_str(), error), ("Hi", None));
        let expected = format!("stderr_len={}", secret.len());
        // Logged in the background, so it may come after the result.
        for _ in 0..100 {
            let log = crate::core::history::test_log();
            assert!(!log.contains("private-words"), "{log}");
            if log.contains(&expected) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{expected} was not logged");
    }

    #[tokio::test]
    async fn a_process_that_keeps_stderr_open_does_not_delay_success() {
        let start = std::time::Instant::now();
        let (text, error) = collect("cat; sleep 5 >/dev/null </dev/null &", "Hi").await;
        assert_eq!((text.as_str(), error), ("Hi", None));
        assert!(start.elapsed() < Duration::from_secs(4));
    }

    #[tokio::test]
    async fn multi_byte_character_split_across_writes() {
        let script = r"cat >/dev/null; printf '\303'; sleep 0.1; printf '\251'";
        let (text, error) = collect(script, "Hi").await;
        assert_eq!((text.as_str(), error), ("é", None));
    }

    #[tokio::test]
    async fn dropping_the_stream_kills_the_cli() {
        let mut stream = stub("echo $$; exec sleep 60")
            .stream_completion("sys", "Hi")
            .await
            .unwrap();
        let pid = stream.next().await.unwrap().unwrap().trim().to_string();
        let alive = || {
            let kill = std::process::Command::new("kill")
                .args(["-0", &pid])
                .stderr(Stdio::null())
                .status();
            kill.unwrap().success()
        };
        assert!(alive());
        drop(stream);
        for _ in 0..100 {
            if !alive() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the CLI is still running");
    }
}
