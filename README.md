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
- **`blob_sha`-keyed Tree-sitter cache & `git grep` + Rayon acceleration:** Parses Java, Go, Rust, TypeScript/TSX, JavaScript, Python, C#, Kotlin, YAML, XML and SQL in parallel across CPU cores with plain-text fallback for other extensions, pre-filters `/v1/code/usages` natively via `git grep` over packfiles, caches compact `SymbolNode` hierarchies by Git `blob_sha`, and drops raw AST trees immediately.
- **OpenAPI 3.1 + Native Stateless MCP (`2026-07-28` via `rmcp`):** Download [openapi.json](openapi.json) without starting the server. The file includes all 17 tools with the default contribution prefix. For deployment-specific imports, use the live spec at `/openapi.json`, interactive Scalar docs at `/docs`, and a built-in **stateless Streamable HTTP MCP endpoint** at `POST /mcp` exposing 14 read tools and up to 3 optional write tools directly to MCP clients.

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
| Java | Types, records, annotations, members and overloads | Imports, direct type references, Spring injection and implementation candidates |
| Go | Types, interfaces, methods, functions and declarations | Package directory suffixes, including grouped and aliased imports |
| TypeScript, TSX, JavaScript, JSX | Classes, functions, bindings and exports | Relative imports, re-exports, index files and static require |
| Python | Classes, methods and functions | Dotted and relative imports, including package initializers |
| Rust | Modules, types, traits, functions and variants | Identifier-boundary matching on use statements |
| C# (`.cs`) | Namespaces, types, records, constructors, methods, properties, fields and attributes | Namespace, static and alias using directives |
| Kotlin (`.kt`, `.kts`) | Classes, objects, functions, properties and type aliases | Explicit Java/Kotlin imports in either direction, aliases and wildcard candidates |
| YAML (`.yaml`, `.yml`) | Mapping keys, nested paths and sequence items | Configuration key queries |
| Properties (`.properties`) | Text reads | Literal configuration key queries |
| XML (`.xml`, `.csproj`, `.props`, `.targets`, `.wsdl`) | Elements with optional id or name | Text search only |
| SQL (`.sql`) | DDL objects, columns and full DML statements | Table read/write candidates from statements and view queries |
| Other text | Line reads and literal or regex search | No AST call-site classification |

Copy `qualified_name` from the outline into `symbol_name` for reads, batch items and history. For example, use `Pay.Service.Read`, `server.ports[0].number`, `config.item[port]` or `pay.users.age`. YAML multi-document paths start with a zero-based document index. A literal dotted key uses bracket notation such as `app["a.b"]`. XML repeated siblings after the first receive numeric suffixes. YAML scalar values and XML text stay out of signatures. Reads return whole source lines, which may contain adjacent values.

Search containers and tables as `struct`, leaf keys and columns as `field`, SQL routines as `function` and indexes as `constant`. Use text search for dynamic queries and configuration dependencies. Call-site filtering covers programming languages only. Use explicit line ranges for ambiguous overloads outside Java. The five new grammars are best effort, especially for templates, vendor SQL and generated files. No template execution, alias expansion or external entity resolution occurs. Each new index is limited to 2,048 symbols, 48 traversal levels and paths of about 512 bytes. Limit hits set `truncated` in symbol searches and require text or line reads for direct access. Diff annotations may be partial.

Import matches are candidates. Explicit query tokens can broaden path results. Wildcards may be unused, implicit Java references can be absent, and Go modules with the same directory suffix may overlap. Project aliases, dynamic loading, transitive re-exports and runtime dispatch require manual verification. Size limits also restrict coverage.

### Spring application review

The Java analyzer targets Spring Framework 6+ and Spring Boot 3+ source patterns. It uses the existing Java tree and a commit-scoped dependency scan. No build, classpath, runtime or version detector is required.

| Task | Tool and input | Evidence |
|---|---|---|
| Find a controller handler | `search_symbols` with `query: "GET /api/orders/{id}"`, `match_mode: "exact"`, `kinds: ["method"]` | Declared route in the signature and a Java read selector |
| Find annotations | `search_symbols` with `query: "@Transactional"`, `match_mode: "exact"` | Declarations with that syntactic annotation name, including custom annotations |
| Locate consumers | `find_file_dependents` with `path: "src/main/java/pay/Payment.java"` | Direct `IMPLEMENTS`, `EXTENDS`, `TYPE`, `INJECT` and `BEAN` references |
| Check property impact | `find_file_dependents` with `query: "payment.retry-count"` | YAML and properties keys, Java `@Value` placeholders, configuration prefixes and simple fields |

- Search by path alone for all verbs. Routes combine literal class and method paths on directly annotated controllers. `ANY` indicates no explicit verb. A method appears once with one matching route. Inspect its annotations for alternatives, headers, versions and conditions. Route templates preserve placeholders. External routing, custom composed annotations and functional routers require source review.
- Annotation searches use the name written in source. Use a short name for imported annotations. Search `@Service`, `@Component`, `@Bean`, `@Scheduled` or an internal annotation, then batch read only the relevant declarations. Route and injection extraction additionally checks imports or qualified types.
- Injection evidence covers typed fields, annotated methods, bean parameters and single constructors on components. Lombok constructor candidates are marked explicitly. Check qualifiers, active profiles, test fixtures and module boundaries before inferring runtime behavior. Filter results with `path_glob` as needed.
- Configuration matches compare keys case-insensitively and ignore hyphens. Simple properties files support literal keys only. No value resolution, environment lookup or profile selection occurs. Key matches omit values. Ordinary source reads and declaration outlines may contain secrets.
- Dependency labels are human-readable evidence. New SQL labels can include a complete selector. Use the returned file path and selector for reads at the same SHA. Java and SQL dependency results are limited to 64 labels per file. When `truncated` is set, narrow the query or inspect source.

### SQL review

Use `get_file_outline` on a standalone `.sql` file. Top-level SELECT (including UNION), INSERT, UPDATE, DELETE and basic MERGE statements appear as `function` symbols. Copy the exact `qualified_name` into `symbol_name` for single reads, batch reads or history. A predicate-only change can affect the whole statement in a diff. Reads return full lines, so statements sharing a line may appear together.

- Search for `UPDATE` with `kinds: ["function"]` and `path_glob: "**/*.sql"`. The first update to a table might be `pay.orders.UPDATE[0]`. Ordinals count per file, target spelling and operation. SELECT uses the first physical source encountered, including sources inside CTEs, or `SELECT[0]` if there is none. Pin the commit before reusing selectors.
- Use `find_file_dependents` with a table or view definition path, or `query: "pay.orders"` and `path_glob: "**/*.sql"`. The path mode considers unqualified references as candidates. A qualified query matches that spelling only. A bare name can match several schemas. Unquoted comparisons ignore ASCII case. Preserve double quotes and case for quoted names.
- Outline `imports` and dependency `matched_imports` carry deduplicated labels such as `READ SELECT pay.orders` and `WRITE UPDATE pay.orders`. Source relations include JOINs, nested queries and CTE bodies. CTE names and aliases are local. Verify candidates in source, especially for search paths, vendor syntax, views and migrations. Reads and writes describe syntactic roles, not database privileges or actual execution.
- Consecutive simple INSERT VALUES statements on the same target share a range and count. Read groups over 400 lines in chunks. Signatures omit literal values. Review filters, join cardinality and transaction boundaries. SQL is never executed. Stored routine bodies, dynamic queries and full column lineage are outside this analysis.

### Java persistence review

Use `find_file_dependents` with a DDL path, entity path or table name such as `pay.orders`. Leave `path_glob` unset to include both Java and SQL. A filter like `**/repo/*.java` limits the results but entity definitions elsewhere in the same snapshot can still participate in resolution. The service caches file-local facts by blob and resolves entity names for the requested commit. Duplicate entity names cannot establish a unique table mapping.

- Check `matched_imports` for Java imports, JPA table and relationship mappings, native SQL reads/writes and JPQL candidates. Query `pay.orders.order_id` for explicit column bindings and simple JPQL property uses. Field and getter annotations from javax and jakarta are supported, including Id, Column, JoinColumn, JoinTable, Transient and the four basic relationship types. Inspect annotations for precision, scale and nullability. Only explicit table names establish database mappings.
- Use `get_file_outline` or search for `SELECT` with `kinds: ["function"]`. Copy the exact selector into reads, batch requests and history. Examples include `Repo.find.SQL.SELECT[0]` and `Repo.find.JPQL.SELECT[0]`. Embedded symbols point at Java lines, including delimiters and adjacent code. An identifier backed by a local class constant points to its initializer. Edit the owning Java declaration or text, not the query selector.
- Static query candidates include Spring Data `@Query`, `@NativeQuery`, count queries, named JPA queries including containers and calls named `createNativeQuery` or `createQuery`. String literals, text blocks, literal concatenation and bounded same-class constant references are supported. SQL bind markers are normalized only during analysis. Source annotations and line reads can contain literal values.
- JDBC candidates require a declared receiver type from an import or fully qualified name. Supported calls include Spring `JdbcTemplate` / `JdbcOperations` and their named-parameter equivalents (query variants, update, batchUpdate, execute), `JdbcClient.sql`, `java.sql.Connection.prepareStatement` and `java.sql.Statement` execute variants and addBatch. Inspect `JDBC READ SELECT pay.orders Dao.find` in `matched_imports` and read `Dao.find.SQL.SELECT[0]` alongside its method.
- JDBC and JPA calls can reference static local String or var initializers. A reassignment anywhere in the method excludes that local. Plain JdbcTemplate batches also accept static String arrays or multiple SQL arguments. Each statement is analyzed independently. Malformed JDBC statements, callbacks without explicit SQL, dynamic fragments and cross-file constants may be absent. Use text search to check omissions.
- JPQL/HQL analysis covers basic SELECT/FROM, UPDATE, DELETE and direct association joins including JOIN FETCH. Verify candidates against source. No classpath or receiver type inference, naming strategy execution, dynamic SQL, SpEL evaluation, Criteria API or runtime SQL generation. Unsupported expressions may be absent. Up to 256 queries, 64 KiB per expression and 512 KiB of analyzed query text per Java file. Use text search for missed references.

### Database impact candidates

- For a column change, try `find_file_dependents(query: "pay.orders.status")`. Flat SQL statements, native queries and JDBC calls can expose `READ COLUMN` and `WRITE COLUMN` references. Qualified aliases can disambiguate joins. Unqualified columns with multiple sources, nested scopes, CTEs and star expansion are omitted from column resolution. Check table-level matches too.
- For Java references to a public static final SQL string or interface constant, an explicit import, static import or same-package reference can connect a caller to a constant in another file. Read the caller and the field separately. Duplicate definitions are ambiguous. Dynamic expressions and cross-file concatenation are outside this analysis.
- Spring Data candidates require a direct JpaRepository, CrudRepository or PagingAndSortingRepository base, an explicitly mapped table and recognizable direct entity properties. Simple find/read/get/search/count/exists/delete/remove methods, And/Or predicates, In, Between, IsNull, Like, Containing and one OrderBy property are supported. Verify generated behavior in the application.
- Embedded parsing memoizes repeated statements within one file. Rejected input has a separate 128 KiB allowance and total attempts are capped at 512. A budget hit marks analysis partial. Unsupported SQL may be absent even when the limit is not reached.

### Freshness and diagnostics

Moving refs refresh on demand after `SYNC_TTL_SECONDS` (30 seconds by default). There is no background poll. Replicas refresh independently. For consistent reads, reuse the first `resolved_commit` as `git_ref`. For PRs, pin both `base_commit` and `head_commit` as `base_ref` and `head_ref` when narrowing a diff. Full tree listings share a process-local cache keyed by repository and resolved SHA, weighted to approximately 32 MiB with ten minutes of idle expiry. A new commit gets a separate entry. Targeted reads can bypass the cache. Parsed indexes are shared by blob and grammar.

Set `RUST_LOG=repodex=debug` and `LOG_FORMAT=json` for phase timings in microseconds, tree hits, scan cache counts and result limits. These events omit request arguments and source text. The HTTP timeout is 120 seconds. Cancellation requests termination of direct Git children. CPU work already running on blocking workers can finish after a timeout. Large diffs still buffer Git output even in compact mode.

See [OpenShift and Kubernetes deployment](deploy/README.md) and [benchmark methodology](BENCHMARKS.md).

## Quickstart

### Docker Run
```bash
docker run --rm -p 8080:8080 \
  -e GIT_BASE_URL="https://git.example.com" \
  -e GIT_AUTH_TOKEN="your-pat-token" \
  -v repodex_data:/data \
  docker.io/bishoku/repodex:v1.7.0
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
| `GIT_AUTH_TOKEN_HEADER` | *(empty)* | Header carrying the caller's Bitbucket credential |
| `GIT_USER_NAME_HEADER` | *(empty)* | Header carrying the Git display name |
| `GIT_USER_EMAIL_HEADER` | *(empty)* | Header carrying the Git email |
| `GIT_AUTH_TOKEN` | *(empty)* | Optional PAT token passed via `Authorization` header |
| `GIT_USER_NAME` | `Repodex Agent` | Display name for both commit author and committer |
| `GIT_USER_EMAIL` | `repodex@localhost` | Email for both commit author and committer |
| `GIT_AUTH_SCHEME` | `bearer` | `bearer` or `basic` |
| `GIT_SSL_CAINFO` | *(empty)* | Optional custom CA bundle path for `git` |
| `DATA_DIR` | `./data/repos` | Directory storing bare repositories |
| `MAX_DISK_BUDGET_BYTES` | `5368709120` (5 GiB) | Max total disk usage across all cached bare repos |
| `IDLE_EVICTION_SECONDS` | `1800` (30 min) | Minimum idle time before a repo is eligible for LRU eviction |
| `SYNC_TTL_SECONDS` | `30` | Minimum interval before re-fetching a cached ref |
| `MAX_FILE_BYTES` | `524288` (512 KiB) | Partial-clone blob limit and max single file size |
| `SYMBOL_CACHE_MAX_ENTRIES` | `20000` | Max parsed `blob_sha` symbol tables in RAM |
| `API_AUTH_TOKEN` | *(empty)* | If set, requires `Authorization: Bearer <token>` on all routes except `/healthz` |
| `ENABLE_WRITE_TOOLS` | `false` | Set `true` to enable `POST /v1/pr/comment` (`add_pull_request_comment`) |
| `ENABLE_CODE_CONTRIBUTION` | `false` | Enable commit/push and Bitbucket PR creation together |
| `CODE_CONTRIBUTION_BRANCH_PREFIX` | `repodex/` | Non-empty branch namespace ending in / |
| `BITBUCKET_API_BASE_URL` | *(defaults to `GIT_BASE_URL`)* | Optional override when Bitbucket REST API URL differs from Git clone host |
| `LOG_FORMAT` | `pretty` | `pretty` or `json` structured logging |

---

## Per-request Bitbucket credentials

Leave all three header settings empty to keep using deployment credentials. Set all three to distinct, non-reserved HTTP header names to enable header mode. Invalid or partial configuration prevents startup.

```dotenv
GIT_AUTH_TOKEN_HEADER=X-Bitbucket-Token
GIT_USER_NAME_HEADER=X-Bitbucket-User-Name
GIT_USER_EMAIL_HEADER=X-Bitbucket-User-Email
```

Clients must send each configured header exactly once on every REST operation under `/v1` (including status) and each MCP `tools/call`, including reads. Discovery, initialization, docs and health checks do not need Git credentials. The existing Repodex `Authorization: Bearer …` check remains independent. Header names and secrets never become tool arguments.

```http
POST /v1/code/tree HTTP/1.1
Authorization: Bearer <repodex-access-token>
X-Bitbucket-Token: <user-pat>
X-Bitbucket-User-Name: Example Developer
X-Bitbucket-User-Email: developer@example.org
Content-Type: application/json

{"project_key":"PAY","repo_slug":"gateway","git_ref":"main"}
```

Use the raw PAT for `GIT_AUTH_SCHEME=bearer`. For `basic`, send `username:PAT` in the token header, as with the existing environment credential. The name and email supply Git author and committer metadata. Repodex does not verify that they belong to the token holder. Use trusted gateway identity injection or a Bitbucket committer check if this matters. Missing or invalid headers return HTTP 401 on REST and a structured tool error on MCP. There is no fallback to `GIT_AUTH_TOKEN`, `GIT_USER_NAME` or `GIT_USER_EMAIL`.

### Access checks and caching

- Use matching Git and Bitbucket Data Center REST endpoints for the same installation. Use HTTPS without embedded credentials or redirects. Use a separate cache directory per upstream installation.
- Before opening shared repository data, including a local SHA, Repodex checks [repository read access](https://developer.atlassian.com/server/bitbucket/rest/v818/api-group-project/) with the caller's credentials. Only successful checks are cached. Keys combine a process-local HMAC of the credential with project and repository.
- The in-memory grant cache holds up to 10,000 entries for 30 seconds. Read revocations can take up to 30 seconds to affect cached access. Git synchronization has its own TTL. Push, PR and comment requests always use the current credentials.
- In header mode `/v1/status` reports only cached repositories with a current positive grant for this token on this replica. Counts and usage reflect that subset. A first status request may return an empty list.

### Trust boundary

Restrict upstream access to trusted clients, mask the three headers in proxy logs and traces, and keep credentials out of prompts. Map the three headers as required per invocation in vMCP. A caller-supplied header mapping does not verify identity.

Native MCP header mode is a private transport extension outside the [MCP OAuth authorization profile](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization#token-handling). For deployments requiring that profile, keep downstream PATs out of MCP requests. Have a trusted gateway obtain separate credentials and inject them on the REST hop. Never forward the MCP authorization token as the Git credential.

## Optional code contribution

Version 1.1 hides disabled tools from MCP discovery, OpenAPI and Scalar. Refresh gateway discovery after changing settings and restarting. There are 14 read tools by default, 15 with comments only, 16 with code contribution only and 17 with both. Existing enabled operations retain their contracts. Direct requests to disabled write endpoints with well-formed bodies return 403.

Enable `ENABLE_CODE_CONTRIBUTION=true` only for trusted callers. Configure API authentication and restrict the Git and Bitbucket account to the intended repositories and permissions. The branch prefix is the only branch restriction. Callers share the namespace and can append to each other's branches. This covers all text paths, including CI configuration. A push can trigger upstream CI. Repodex itself never compiles or runs repository code.

In environment mode, for Bitbucket Verify Committer, set both `GIT_USER_NAME` and `GIT_USER_EMAIL` to match the account used for push. These settings supply commit metadata. Authentication still uses `GIT_AUTH_TOKEN`. Empty values use the defaults independently. Repodex passes the identity directly to Git, overriding manual global identity settings for contributions.

On `PUSH_REJECTED`, inspect the message for a recognized identity, permission, branch conflict or hook restriction. Raw remote output is withheld because it can contain credentials. For a generic rejection, check the remote branch and Bitbucket hook logs before retrying.

1. Read the base branch and retain its full commit SHA. Use `commit_code_changes` (`POST /v1/code/commit`) only when authorized to **push immediately**. A single request creates one commit with a temporary index, the configured author and committer and no checkout.

```json
{
  "project_key": "PAY", "repo_slug": "gateway",
  "mode": "create_branch", "base_branch": "main",
  "base_commit": "0123456789abcdef0123456789abcdef01234567",
  "branch_name": "repodex/payment-tests", "commit_message": "Test empty payments",
  "changes": [
    {"operation": "append_member", "path": "src/test/java/PayTest.java",
     "symbol_name": "PayTest", "content": "@Test void rejectsEmpty() { assertThrows(IllegalArgumentException.class, () -> Pay.parse(\"\")); }"}
  ]
}
```

For follow-up edits use `append_commit`, omit `base_branch` and supply the current contribution branch SHA as `base_commit`. Creation requires an absent destination. Append requires the exact expected tip. Refresh and review conflicts before resubmitting.

| Operation | Input besides path and operation |
| --- | --- |
| `create_file` | `content` for a new UTF-8 file |
| `replace_text` | Unique literal `old_text` and `new_text` |
| `replace_lines` | Inclusive one-based `start_line`, `end_line` and `content` |
| `replace_symbol` | Java qualified `symbol_name` such as `Pay.parse(String)` and complete declaration in `content` |
| `append_member` | Java class, record or interface `symbol_name` and member declarations together in `content` |

All edits refer to the original snapshot. Overlaps, binary data, symlinks and submodules are rejected. Use at most 50 edits, 20 files and 512 KiB of serialized edits per request. Each file must fit `MAX_FILE_BYTES`. Check `syntax_checked` for files parsed with Tree-sitter or JSON. The five grammars introduced in v1.3.0 use text checks only for edits so partial parser support cannot block pushes. AST editing remains Java-only.

2. Inspect the pushed diff with `get_code_diff`. Pass the returned `commit_sha` as `source_commit` to `create_pull_request` (`POST /v1/pr/create`) for the same Bitbucket DC repository.

```json
{
  "project_key": "PAY", "repo_slug": "gateway",
  "source_branch": "repodex/payment-tests", "target_branch": "main",
  "source_commit": "abcdef0123456789abcdef0123456789abcdef01",
  "title": "Test empty payments", "description": "Tests pending CI."
}
```

The PR tracks the branch. Repodex checks the source tip immediately before requesting creation. PR failure leaves the pushed commit in place. After a timeout or conflict inspect the remote branch and open PRs before retrying.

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

OpenAPI and MCP schemas use `anyOf` for nullable type unions so REST imports also work with Kuadrant MCP Gateway 1.0.x. Re-import previously saved REST operations to update their schemas. Omission and explicit `null` remain supported for nullable fields. After upgrading repodex, refresh gateway discovery to pick up the new definitions.

Connect any MCP Streamable HTTP client directly to `http://localhost:8080/mcp` (strictly stateless; no session IDs required):
```bash
curl -s -X POST http://localhost:8080/mcp \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' | jq
```

---

## License

MIT — see [LICENSE](LICENSE).
