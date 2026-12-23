# Security Policy

## Supported Versions

| Version | Supported |
|---|---|
| The latest release | Yes |
| Older ones | No |

---

## Reporting a Vulnerability

**Please do not open a public GitHub issue for security vulnerabilities.**

If you discover a security issue, report it privately:

1. Go to the [Security tab](https://github.com/mariesqu/Quill/security/advisories/new) of this repository
2. Click **"Report a vulnerability"**
3. Fill in the details — what you found, how to reproduce it, and potential impact

You will receive a response within **48 hours** acknowledging the report. We aim to release a fix within **14 days** for critical issues.

---

## Scope

Issues we consider in-scope:

- Arbitrary code execution via crafted config files or messages from other local programs
- API key leakage (written to logs, transmitted unexpectedly, exposed in UI)
- Local privilege escalation
- Clipboard data exfiltration beyond the user's selected text
- Injection attacks through AI provider responses rendered in the UI

Out of scope:

- Vulnerabilities in third-party AI providers (report to them directly)
- Issues requiring physical access to the user's machine
- Social engineering attacks

---

## Security Design Notes

Quill is designed with privacy as a first principle:

- **No telemetry** — no analytics, no crash reporting, no usage tracking
- **API keys** stored only in `~/.quill/config/user.yaml` (as plain text; on macOS readable only by you) or environment variables. A saved key is sent only to the provider it was saved for
- **History** stored locally in `~/.quill/history.db` — on by default, can be turned off, never synced
- **No network port** — a second copy of Quill uses a local socket (named pipe on Windows) to ask the first one to show its window. Nothing is read from that connection
- **Text you transform** is sent only to the AI provider you explicitly configured

---

## Disclosure Policy

We follow [responsible disclosure](https://en.wikipedia.org/wiki/Coordinated_vulnerability_disclosure). Once a fix is released, we will credit the reporter in the release notes unless they prefer to remain anonymous.
