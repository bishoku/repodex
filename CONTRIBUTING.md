# Contributing to `repodex`

Thank you for your interest in contributing to `repodex`!

## Development Setup

1. Install a stable Rust toolchain (`>= 1.88`) and Git 2.31 or newer.
2. Clone the repository and run the test suite:
   ```bash
   cargo fmt --all -- --check
   cargo clippy --all-targets -- -D warnings
   cargo test --all-targets
   ```
   All integration tests use ephemeral local Git repositories (`tempfile::TempDir`) and require zero external network access.

## Adding a New Tree-sitter Language

1. Add the `tree-sitter-<lang>` crate to `Cargo.toml`.
2. Register the file extension(s) and grammar in `src/analysis/languages.rs`.
3. Implement symbol extraction in `src/analysis/outline.rs` ensuring method/function bodies are stripped from signatures and the raw `Tree` is dropped before returning.
4. Add a sample source file and assertions to `tests/integration_tests.rs`.

## Pull Request Guidelines

- Keep PRs focused and include automated tests for new behavior or bug fixes.
- Ensure `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, and `cargo test --all-targets` pass cleanly.
- Never commit real hostnames, tokens, internal IPs, or credentials.

### Contract checks

Run `REPODEX_CONTRACTS=/tmp/contracts.json cargo test --locked --all-targets`, then `python3 tests/check_contracts.py /tmp/contracts.json` with the CI version of jsonschema installed. The check compares normalized SHA-256 fingerprints of REST routes, components and tools against `tests/contracts-v1.json`. Operation descriptions and summaries can change independently. Review any structural change and its migration implications before updating the affected fingerprints.

## OpenAPI snapshot

After a version or API documentation change, run
`REPODEX_UPDATE_OPENAPI=1 cargo test --locked --lib published_openapi_matches_all_tools`
and commit the generated `openapi.json`. The normal test suite checks it against
the schema with both write features enabled and the default branch prefix.
