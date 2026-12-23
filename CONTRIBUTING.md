# Contributing to Quill

Thank you for your interest in contributing! This document covers everything you need to get started.

---

## Table of Contents

- [Code of Conduct](#code-of-conduct)
- [Ways to Contribute](#ways-to-contribute)
- [Development Setup](#development-setup)
- [Project Structure](#project-structure)
- [Making Changes](#making-changes)
- [Pull Request Guidelines](#pull-request-guidelines)
- [Coding Standards](#coding-standards)

---

## Code of Conduct

This project follows the [Contributor Covenant Code of Conduct](CODE_OF_CONDUCT.md). By participating, you agree to uphold it. Report unacceptable behaviour to the maintainer via GitHub.

---

## Ways to Contribute

- **Bug reports** — open an issue using the bug report template
- **Feature requests** — open an issue using the feature request template
- **Code** — fix a bug, implement a feature request, improve tests
- **Documentation** — fix typos, improve explanations, add examples
- **Platform support** — Linux needs someone to write its part of `src/platform/`

If you plan a large change, open an issue first to discuss the approach before investing time in a PR.

---

## Development Setup

You need [Rust](https://rustup.rs) 1.95 or later, and:

- **Windows** — Microsoft C++ Build Tools
- **macOS** — Xcode Command Line Tools (`xcode-select --install`)
- **Linux** — the packages listed in [`.github/workflows/ci.yml`](.github/workflows/ci.yml). Quill builds there but is not usable yet

```bash
git clone https://github.com/YOUR_USERNAME/Quill
cd Quill
cargo run
```

On macOS, use `scripts/macos/bundle.sh` to try the parts that need the Accessibility permission.

Quill saves its settings in `~/.quill/config/user.yaml`, outside the repository. See [docs/configuration.md](docs/configuration.md).

### Quality gates

```bash
cargo fmt --check
cargo clippy --all-targets --features smoke -- -D warnings
cargo test --lib --test engine_integration
```

---

## Project Structure

The README has [the folders](README.md#find-your-way), and [docs/architecture.md](docs/architecture.md) explains how the parts work together.

---

## Making Changes

1. Create a branch from `main`:
   ```bash
   git checkout -b fix/your-bug-description
   # or
   git checkout -b feat/your-feature-name
   ```

2. Make your changes, keeping commits focused and atomic.

3. Add or update tests for any logic changes in `src/`.

4. Run the [quality gates](#quality-gates).

5. Push and open a PR against `main`.

---

## Pull Request Guidelines

- **One concern per PR** — don't mix a bug fix with a refactor
- **Describe the change** — fill in the PR template (what, why, how to test)
- **Link the issue** — use `Closes #123` in the PR body
- **Keep it small** — large PRs are hard to review; split if needed
- **Keep all systems building** — GitHub checks Windows, macOS and Linux

---

## Coding Standards

### Rust

- Style enforced by **`cargo fmt`** — run it before committing
- Clippy must be clean, with the command from the [quality gates](#quality-gates)
- Use `anyhow::Result` for functions whose errors reach the user or the log
- Only `src/platform/` may call the operating system
- Never block the main thread or a Tokio worker — use `tokio::task::spawn_blocking` for the disk and system calls
- No API keys or texts of the user in code, tests or logs

### Slint

- Colours, sizes and fonts come from `src/ui/slint/theme.slint`
- Every control works with the keyboard and has an accessible name

### Commit messages

Follow [Conventional Commits](https://www.conventionalcommits.org/):

```
feat: add Wayland hotkey support
fix: correct chain_step event payload
docs: update provider setup guide
test: add prompt builder persona tests
chore: bump reqwest to 0.12
```

---

Thank you for contributing!
