# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability in `repodex` (such as path traversal, command/flag injection, credential leakage, or denial-of-service), please **do not** open a public GitHub issue.

Instead, report it privately via GitHub Security Advisories ("Report a vulnerability" under the repository's **Security** tab). Include:

- A clear description of the vulnerability and affected endpoint or component.
- Steps to reproduce or a minimal proof-of-concept.
- Potential impact and suggested remediation, if known.

## Security Design Principles in `repodex`

- **Zero persisted Git credentials:** `GIT_AUTH_TOKEN` is passed ephemerally via `git -c http.extraHeader=...` and is never written to `.git/config`, remote URLs, or logs.
- **Strict input validation:** `project_key`, `repo_slug`, `git_ref`, and file `path` parameters are strictly validated against path traversal and Git flag injection.
- **Non-root container execution:** The official Docker image runs as unprivileged user `repodex` (UID `10001`).
- **Optional API authentication:** Set `API_AUTH_TOKEN` to require `Authorization: Bearer <token>` on all routes except `/healthz`.
