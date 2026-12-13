# `repodex`

> Stateless Git & Tree-sitter Code Intelligence REST API for AI coding agents.

`repodex` is a lightweight, high-performance Rust REST API that gives isolated AI coding agents (PR reviewers, documentation generators, architecture analyzers, MCP gateways) instant structural code reading, AST symbol outlines, symbol search, and AST-filtered usage discovery over remote Git repositories — **without** working-tree checkouts or heavyweight Language Server Protocol (LSP) daemons.

Optimized for **Bitbucket Data Center**, while compatible with GitHub, GitLab, and any standard Git HTTP server via configurable URL templates.

---

## Architecture

```mermaid
flowchart LR
    Agent["AI Coding Agent / MCP Gateway"]
    API["repodex REST + MCP (Axum + rmcp)"]
    Pool["Bare Repo LRU Disk Pool\n(Zero Working-Tree Checkouts\nSingleflight Fetch + Idle Eviction)"]
    Cache["Tree-sitter AST Engine\n+ Moka RAM Cache (blob_sha + language -> Symbols)"]
    Git["Upstream Git Server\n(Bitbucket DC / GitHub / GitLab)"]

    Agent -- "POST /mcp or REST /v1/*" --> API
    Pool --> Trees["Tree metadata by repository + commit SHA"]
    API --> Pool
    API --> Cache
    Pool -- "git clone --bare --filter=blob:limit\ngit fetch (TTL + singleflight)" --> Git
    Pool -- "git ls-tree / cat-file --batch" --> Cache
```

### Core Properties
- **Zero working-tree checkouts:** Stores repositories strictly as bare repos (`{project}/{repo}.git`). Concurrent reads across `main`, feature branches, commit SHAs, and PR refs (`pr:123`) never conflict.
- **Transparent lazy clone & singleflight sync:** No `initialize` endpoint. Concurrent requests for the same repo/ref coalesce into a single upstream `git clone`/`git fetch`, gated by `SYNC_TTL_SECONDS`. Locally available commit SHAs skip ref refreshes. Partial clones may still need blob downloads.
- **Disk budget & idle LRU eviction:** Enforces `MAX_DISK_BUDGET_BYTES`. Evicts oldest bare repos idle for at least `IDLE_EVICTION_SECONDS` (default 30 min); returns `503 Service Unavailable` with `Retry-After` if all cached repos are actively leased.
- **`blob_sha`-keyed Tree-sitter cache & `git grep` + Rayon acceleration:** Parses Java, Go, Rust, TypeScript/TSX, JavaScript, and Python in parallel across CPU cores (with seamless plain-text fallback for `.yaml`, `.md`, `.sql`, etc.), pre-filters `/v1/code/usages` natively via `git grep` over packfiles, caches compact `SymbolNode` hierarchies by Git `blob_sha`, and drops raw AST trees immediately.
- **OpenAPI 3.1 + Native Stateless MCP (`2026-07-28` via `rmcp`):** Live acyclic OpenAPI 3.1 spec at `/openapi.json`, interactive Scalar docs at `/docs`, and a built-in **stateless Streamable HTTP MCP endpoint** at `POST /mcp` exposing all 15 tools (9 code intelligence + 6 Bitbucket DC SCM/PR workflow tools) directly to MCP clients.

---

## Choosing tools

| Task | Start with | Follow up |
|---|---|---|
| Explore a repository | `get_directory_tree` with a narrow prefix | `search_symbols` with exact for known names, substring for discovery |
| Inspect an implementation | `get_file_outline` | `read_code_batch` for up to 20 reads at one SHA or `read_code_segment` for one |
| Check impact | `find_file_dependents` with a path | `find_code_usages` with call_sites_only, then verify in source |
| Find text, configuration or comments | `find_code_usages` with all and a literal query | Narrow with path_glob |
| Check rationale | `get_code_history` | Supply path when specifying a symbol |

Pin `resolved_commit` for follow-up reads. When `truncated` is true, narrow the scope before drawing conclusions. Check each batch item's `ok`. For more than 400 lines continue by range, omitting `symbol_name`.

### Bitbucket PR review

1. Discover the repository with `list_projects`, `list_repositories` and `list_branches` as needed. Find the PR with `list_pull_requests`.
2. Read `get_pull_request` with comments. At the comment limit earlier discussions may be missing.
3. Call `get_code_diff` with `head_ref="pr:42"` and omit `base_ref`. Start large reviews with `include_patch=false`. Compare `from_commit` with `head_commit` and refresh metadata on mismatch. The diff base is the merge base, which can differ from `to_commit`.
4. Read additions on `head_commit` and removals on `base_commit` using `old_path` for renames. Inspect candidate callers, cite exact lines and disclose incomplete coverage.
5. Recheck the PR head and existing feedback before using `add_pull_request_comment`. Only post on explicit request with write tools enabled.

### Analysis coverage

| Language | Structural analysis | Import matching with a target path |
|---|---|---|
| Java | Types, records, annotations, members and overloads | Package-qualified types, static imports and wildcard candidates |
| Go | Types, interfaces, methods, functions and declarations | Package directory suffixes, including grouped and aliased imports |
| TypeScript, TSX, JavaScript, JSX | Classes, functions, bindings and exports | Relative imports, re-exports, index files and static require |
| Python | Classes, methods and functions | Dotted and relative imports, including package initializers |
| Rust | Modules, types, traits, functions and variants | Identifier-boundary matching on use statements |
| Other text | Line reads and literal or regex search | No AST call-site classification |

Import matches are candidates. Explicit query tokens can broaden path results. Wildcards may be unused, implicit Java references can be absent, and Go modules with the same directory suffix may overlap. Project aliases, dynamic loading, transitive re-exports and runtime dispatch require manual verification. Size limits also restrict coverage.

### Freshness and diagnostics

Moving refs refresh on demand after `SYNC_TTL_SECONDS` (60 seconds by default). There is no background poll. Full tree listings share a process-local cache keyed by repository and resolved SHA, weighted to approximately 32 MiB with ten minutes of idle expiry. A new commit gets a separate entry. Targeted reads can bypass the cache. Parsed indexes are shared by blob and grammar.

Set `RUST_LOG=repodex=debug` and `LOG_FORMAT=json` for phase timings in microseconds, tree hits, scan cache counts and result limits. These events omit request arguments and source text. The HTTP timeout is 120 seconds. Cancellation requests termination of direct Git children. CPU work already running on blocking workers can finish after a timeout. Large diffs still buffer Git output even in compact mode.

See [OpenShift and Kubernetes deployment](deploy/README.md) and [benchmark methodology](BENCHMARKS.md).

## Quickstart

### Docker Run
```bash
docker run --rm -p 8080:8080 \
  -e GIT_BASE_URL="https://git.example.com" \
  -e GIT_AUTH_TOKEN="your-pat-token" \
  -v repodex_data:/data \
  docker.io/bishoku/repodex:v1.0.0
```

### Docker Compose
```bash
cp .env.example .env
# Edit .env with your GIT_BASE_URL and GIT_AUTH_TOKEN
docker compose up --build
```

### Local Development (`cargo run`)
```bash
cp .env.example .env
GIT_BASE_URL="https://git.example.com" cargo run
```

Verify the server is healthy and inspect the OpenAPI 3.1 spec:
```bash
curl http://localhost:8080/healthz
curl http://localhost:8080/openapi.json
# Interactive docs: http://localhost:8080/docs
```

---

## Bitbucket Data Center Guide

`repodex` defaults to Bitbucket Data Center's URL layout (`{base_url}/scm/{project}/{repo}.git`):

1. **Personal Access Token (PAT):** Create a read-only HTTP access token in Bitbucket DC and pass it via `GIT_AUTH_TOKEN` with `GIT_AUTH_SCHEME=bearer` (default). For HTTP token authentication use Git 2.31+ with [--config-env](https://git-scm.com/docs/git/2.31.0). The Git subprocess receives the header through its environment. Keep credentials out of remote URLs.
2. **Pull Request Shorthand (`pr:<id>`):** Pass `"git_ref": "pr:123"` in any `/v1/code/*` request; `repodex` automatically fetches and resolves `refs/pull-requests/123/from` to its exact 40-char `resolved_commit`.
3. **Partial Clone Blob Filtering:** Clones and fetches use `--filter=blob:limit=$MAX_FILE_BYTES --no-tags`, avoiding downloading large binary assets while keeping source files fast and local.
4. **GitHub / GitLab Usage:** Override `GIT_URL_TEMPLATE`:
   ```bash
   GIT_BASE_URL=https://github.com
   GIT_URL_TEMPLATE="{base_url}/{project}/{repo}.git"
   ```

---

## Configuration Reference

| Variable | Default | Description |
| :--- | :--- | :--- |
| `REPODEX_HOST` | `0.0.0.0` | HTTP bind address |
| `REPODEX_PORT` | `8080` | HTTP listen port |
| `GIT_BASE_URL` | `https://bitbucket.example.com` | Upstream Git host base URL |
| `GIT_URL_TEMPLATE` | `{base_url}/scm/{project}/{repo}.git` | Clone URL template (`{base_url}`, `{project}`, `{repo}`) |
| `GIT_AUTH_TOKEN` | *(empty)* | Optional PAT token passed via `Authorization` header |
| `GIT_AUTH_SCHEME` | `bearer` | `bearer` or `basic` |
| `GIT_SSL_CAINFO` | *(empty)* | Optional custom CA bundle path for `git` |
| `DATA_DIR` | `./data/repos` | Directory storing bare repositories |
| `MAX_DISK_BUDGET_BYTES` | `5368709120` (5 GiB) | Max total disk usage across all cached bare repos |
| `IDLE_EVICTION_SECONDS` | `1800` (30 min) | Minimum idle time before a repo is eligible for LRU eviction |
| `SYNC_TTL_SECONDS` | `60` | Minimum interval before re-fetching a cached ref |
| `MAX_FILE_BYTES` | `524288` (512 KiB) | Partial-clone blob limit and max single file size |
| `SYMBOL_CACHE_MAX_ENTRIES` | `20000` | Max parsed `blob_sha` symbol tables in RAM |
| `API_AUTH_TOKEN` | *(empty)* | If set, requires `Authorization: Bearer <token>` on all routes except `/healthz` |
| `ENABLE_WRITE_TOOLS` | `false` | Set `true` to enable `POST /v1/pr/comment` (`add_pull_request_comment`) |
| `BITBUCKET_API_BASE_URL` | *(defaults to `GIT_BASE_URL`)* | Optional override when Bitbucket REST API URL differs from Git clone host |
| `LOG_FORMAT` | `pretty` | `pretty` or `json` structured logging |

---

## API Tour

### 1. File AST Outline (`POST /v1/code/outline`)
Get imports and hierarchical symbols with signatures, annotations, doc comments, and line spans — without method bodies:
```bash
curl -s -X POST http://localhost:8080/v1/code/outline \
  -H "Content-Type: application/json" \
  -d '{
    "project_key": "PAY",
    "repo_slug": "payment-service",
    "git_ref": "pr:123",
    "path": "src/main/java/com/example/PaymentService.java"
  }' | jq
```

### 2. Targeted Symbol or Line-Range Read (`POST /v1/code/read`)
Read a single method by qualified AST name (or by `start_line` / `end_line`):
```bash
curl -s -X POST http://localhost:8080/v1/code/read \
  -H "Content-Type: application/json" \
  -d '{
    "project_key": "PAY",
    "repo_slug": "payment-service",
    "git_ref": "main",
    "path": "src/main/java/com/example/PaymentService.java",
    "symbol_name": "PaymentService.charge"
  }' | jq
```

**Java overloads.** Use the parameter types as declared in the source, for example `PaymentService.charge(String, BigDecimal)`. You can include the package name. Omit parameter names, annotations and modifiers. Whitespace is optional. Generic arguments, arrays and varargs are supported.

Single reads, batch items and history return `INVALID_INPUT` with candidate signatures and line ranges when a Java method name is ambiguous. A batch still returns the other items. The same selectors work in symbol searches. Outlines and search results retain the original `qualified_name`. For overloaded methods, `affected_symbols`, `enclosing_symbol` and `symbol_matched` include parameter types for follow-up reads. Call-site filtering is syntactic and cannot infer the runtime overload.

### 3. Repository-Wide Symbol Search (`POST /v1/code/symbols`)
Search AST symbol definitions across all supported source files, ignoring comments and strings:
```bash
curl -s -X POST http://localhost:8080/v1/code/symbols \
  -H "Content-Type: application/json" \
  -d '{
    "project_key": "PAY",
    "repo_slug": "payment-service",
    "query": "charge",
    "match_mode": "substring",
    "kinds": ["method", "function"]
  }' | jq
```

### 4. AST-Filtered Code Usages (`POST /v1/code/usages`)
Find call sites (`call_sites_only`) or non-comment/non-string references (`code_only`) with `enclosing_symbol` context:
```bash
curl -s -X POST http://localhost:8080/v1/code/usages \
  -H "Content-Type: application/json" \
  -d '{
    "project_key": "PAY",
    "repo_slug": "payment-service",
    "query": "charge",
    "scope_filter": "call_sites_only",
    "context_lines": 2
  }' | jq
```

### 5. AST-Aware PR / Commit Diff (`POST /v1/code/diff`)
Compare two refs (`main` vs `pr:123`) and see which AST symbols each hunk affects:
```bash
curl -s -X POST http://localhost:8080/v1/code/diff \
  -H "Content-Type: application/json" \
  -d '{
    "project_key": "PAY",
    "repo_slug": "payment-service",
    "base_ref": "main",
    "head_ref": "pr:123",
    "include_patch": true
  }' | jq
```

### 6. Commit & Symbol History (`POST /v1/code/history`)
Trace the exact commit history of a file or a specific AST symbol (`git log -L`):
```bash
curl -s -X POST http://localhost:8080/v1/code/history \
  -H "Content-Type: application/json" \
  -d '{
    "project_key": "PAY",
    "repo_slug": "payment-service",
    "path": "src/main/java/com/example/PaymentService.java",
    "symbol_name": "PaymentService.charge",
    "limit": 10
  }' | jq
```

### 7. Batched Reads (`POST /v1/code/read_batch`) & Dependents (`POST /v1/code/dependents`)
Read up to 20 symbols/line ranges in one round-trip, or discover files importing a target module/file:
```bash
curl -s -X POST http://localhost:8080/v1/code/dependents \
  -H "Content-Type: application/json" \
  -d '{
    "project_key": "PAY",
    "repo_slug": "payment-service",
    "path": "web/src/client.ts"
  }' | jq
```

The import list includes TypeScript re-exports, literal CommonJS `require()` calls and local Python imports. Dependents are candidates based on import text. Dynamic module paths and transitive re-exports are not resolved.

Java enum constants and Rust enum variants use `constant`, Java record components use `field`, annotation elements use `method`, and Rust type aliases use `struct` like TypeScript aliases. Go declarations expose each named field, variable and constant separately.

### 8. Native Stateless MCP Endpoint (`POST /mcp` — Protocol `2026-07-28`)
Every tool advertises a self-contained `inputSchema` and `outputSchema` derived from the corresponding OpenAPI 3.1 operation. The output describes successful `structuredContent`. Check `isError` before decoding the result. Domain errors use the shared REST error body.

Nullable MCP fields use `anyOf` for compatibility with Kuadrant MCP Gateway 1.0.x. Omission and explicit `null` remain supported for nullable fields. After upgrading repodex, refresh gateway discovery to pick up the new definitions.

Connect any MCP Streamable HTTP client directly to `http://localhost:8080/mcp` (strictly stateless; no session IDs required):
```bash
curl -s -X POST http://localhost:8080/mcp \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' | jq
```

---

## License

MIT — see [LICENSE](LICENSE).
