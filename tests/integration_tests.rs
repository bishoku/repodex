use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

use repodex::{build_router, AppState, Config};

// ============================================================================
// Test Fixture Helpers (Real Local Bare Git Repositories — Zero Network)
// ============================================================================

fn run_git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Repodex Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Repodex Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("git command should run");
    assert!(
        output.status.success(),
        "git {:?} failed in {}: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn write_repo_file(work_dir: &Path, rel_path: &str, content: &str) {
    let full = work_dir.join(rel_path);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(full, content).unwrap();
}

/// Create a real upstream bare Git repo at `<upstream_root>/scm/<project>/<repo>.git`
/// populated with Java, Go, Rust, TypeScript, Python, and YAML files across `main`, `feature/v2`,
/// and a simulated Bitbucket PR ref `refs/pull-requests/42/from`.
fn create_multilang_upstream_repo(upstream_root: &Path, project: &str, repo: &str) -> PathBuf {
    let work_dir = tempfile::tempdir().unwrap();
    run_git(work_dir.path(), &["init", "-b", "main"]);

    // Java file
    write_repo_file(
        work_dir.path(),
        "src/main/java/com/example/PaymentService.java",
        r#"package com.example;

import java.math.BigDecimal;
import java.util.UUID;

/**
 * Core payment processing service.
 */
@Service
public class PaymentService {
    public static final String DEFAULT_CURRENCY = "USD";
    private final AuditLogger auditLogger;

    /**
     * Charges a customer account.
     */
    @Transactional
    public String charge(String accountId, BigDecimal amount) {
        // Note: charge must be idempotent
        String note = "Calling charge for " + accountId;
        auditLogger.record(note);
        return UUID.randomUUID().toString();
    }

    public boolean refund(String txId) {
        return txId != null && !txId.isEmpty();
    }
}
"#,
    );

    write_repo_file(
        work_dir.path(),
        "src/main/java/com/example/CheckoutController.java",
        r#"package com.example;

import java.math.BigDecimal;

public class CheckoutController {
    private final PaymentService paymentService;

    public String submitCheckout(String accountId, BigDecimal amount) {
        // invoke charge on paymentService
        String label = "charge";
        return paymentService.charge(accountId, amount);
    }
}
"#,
    );

    // Go file
    write_repo_file(
        work_dir.path(),
        "pkg/ledger/ledger.go",
        r#"package ledger

import "fmt"

// Ledger tracks account balances.
type Ledger struct {
	Currency string
}

// RecordEntry appends a transaction entry.
func (l *Ledger) RecordEntry(id string, amount int64) string {
	return fmt.Sprintf("%s:%d:%s", id, amount, l.Currency)
}

func FormatReceipt(id string) string {
	return "receipt-" + id
}
"#,
    );

    // Rust file
    write_repo_file(
        work_dir.path(),
        "crates/engine/src/risk.rs",
        r#"use std::collections::HashMap;

/// Evaluates transaction risk scores.
#[derive(Debug, Clone)]
pub struct RiskEngine {
    pub threshold: u32,
}

impl RiskEngine {
    /// Returns true if the score exceeds the configured threshold.
    pub fn is_high_risk(&self, score: u32) -> bool {
        score >= self.threshold
    }
}

pub fn normalize_score(raw: u32) -> u32 {
    raw.min(100)
}
"#,
    );

    // TypeScript file
    write_repo_file(
        work_dir.path(),
        "web/src/client.ts",
        r#"import { fetchJson } from "./http";

/**
 * Payment HTTP client.
 */
export class PaymentClient {
  private readonly baseUrl: string;

  async submitPayment(amount: number): Promise<string> {
    return fetchJson(`${this.baseUrl}/charge`, { amount });
  }
}

export const MAX_RETRIES = 3;
"#,
    );

    write_repo_file(
        work_dir.path(),
        "web/src/checkout.ts",
        r#"import { PaymentClient } from "./client";

export async function runCheckout(client: PaymentClient, amount: number): Promise<string> {
  return client.submitPayment(amount);
}
"#,
    );

    // Python file
    write_repo_file(
        work_dir.path(),
        "scripts/reconcile.py",
        r#"import json

DEFAULT_LIMIT = 100


class Reconciler:
    """Reconciles daily settlement batches."""

    @staticmethod
    def verify_batch(batch_id: str) -> bool:
        """Verify that a batch identifier is valid."""
        return len(batch_id) > 0


def run_reconciliation(batch_id: str) -> bool:
    return Reconciler.verify_batch(batch_id)
"#,
    );

    // YAML configuration
    write_repo_file(
        work_dir.path(),
        "config/app.yaml",
        "service:\n  name: payment-gateway\n  currency: USD\n",
    );

    run_git(work_dir.path(), &["add", "."]);
    run_git(
        work_dir.path(),
        &["commit", "-m", "Initial multi-language commit"],
    );

    // Create feature/v2 branch with an added file AND a modification inside PaymentService.charge
    run_git(work_dir.path(), &["checkout", "-b", "feature/v2"]);
    write_repo_file(
        work_dir.path(),
        "src/main/java/com/example/PaymentService.java",
        r#"package com.example;

import java.math.BigDecimal;
import java.util.UUID;

/**
 * Core payment processing service.
 */
@Service
public class PaymentService {
    public static final String DEFAULT_CURRENCY = "USD";
    private final AuditLogger auditLogger;

    /**
     * Charges a customer account with idempotency check.
     */
    @Transactional
    public String charge(String accountId, BigDecimal amount) {
        // Note: charge must be idempotent
        if (amount.signum() <= 0) {
            throw new IllegalArgumentException("Amount must be positive");
        }
        String note = "Calling charge for " + accountId;
        auditLogger.record(note);
        return UUID.randomUUID().toString();
    }

    public boolean refund(String txId) {
        return txId != null && !txId.isEmpty();
    }
}
"#,
    );
    write_repo_file(
        work_dir.path(),
        "src/main/java/com/example/V2Feature.java",
        r#"package com.example;

public class V2Feature {
    public String executeV2() {
        return "v2-active";
    }
}
"#,
    );
    run_git(work_dir.path(), &["add", "."]);
    run_git(
        work_dir.path(),
        &[
            "commit",
            "-m",
            "Add V2Feature and validate positive charge amount",
        ],
    );
    let feature_sha = run_git(work_dir.path(), &["rev-parse", "HEAD"]);

    // Switch back to main
    run_git(work_dir.path(), &["checkout", "main"]);

    // Clone into a bare upstream repository matching Bitbucket DC URL layout
    let bare_path = upstream_root
        .join("scm")
        .join(project)
        .join(format!("{repo}.git"));
    std::fs::create_dir_all(bare_path.parent().unwrap()).unwrap();
    run_git(
        upstream_root,
        &[
            "clone",
            "--bare",
            work_dir.path().to_str().unwrap(),
            bare_path.to_str().unwrap(),
        ],
    );

    // Simulate a Bitbucket Data Center PR ref: refs/pull-requests/42/from -> feature/v2 commit
    run_git(
        &bare_path,
        &["update-ref", "refs/pull-requests/42/from", &feature_sha],
    );

    bare_path
}

fn create_simple_upstream_repo(
    upstream_root: &Path,
    project: &str,
    repo: &str,
    payload: &str,
) -> PathBuf {
    let work_dir = tempfile::tempdir().unwrap();
    run_git(work_dir.path(), &["init", "-b", "main"]);
    write_repo_file(
        work_dir.path(),
        "README.md",
        &format!("# {repo}\n\n{payload}\n"),
    );
    run_git(work_dir.path(), &["add", "."]);
    run_git(work_dir.path(), &["commit", "-m", "Initial commit"]);

    let bare_path = upstream_root
        .join("scm")
        .join(project)
        .join(format!("{repo}.git"));
    std::fs::create_dir_all(bare_path.parent().unwrap()).unwrap();
    run_git(
        upstream_root,
        &[
            "clone",
            "--bare",
            work_dir.path().to_str().unwrap(),
            bare_path.to_str().unwrap(),
        ],
    );
    bare_path
}

fn test_config(upstream_root: &Path, data_dir: &Path) -> Config {
    Config {
        git_base_url: format!("file://{}", upstream_root.display()),
        git_url_template: "{base_url}/scm/{project}/{repo}.git".to_string(),
        data_dir: data_dir.to_path_buf(),
        ..Config::default()
    }
}

async fn send_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    auth_token: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    if let Some(tok) = auth_token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let req_body = match body {
        Some(v) => Body::from(serde_json::to_vec(&v).unwrap()),
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes).to_string() }));
    (status, headers, json)
}

// ============================================================================
// 1. Lazy Bare Clone, Branch Isolation, PR Shorthand & Commit SHA Fast-Path
// ============================================================================

#[tokio::test]
async fn test_lazy_bare_clone_and_concurrent_branch_isolation() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    create_multilang_upstream_repo(upstream.path(), "PAY", "payment-gateway");

    let state = AppState::new(test_config(upstream.path(), data.path())).unwrap();
    let app = build_router(state);

    // Concurrently query `main`, `feature/v2`, and Bitbucket PR shorthand `pr:42`
    let (res_main, res_feature, res_pr) = tokio::join!(
        send_json(
            &app,
            "POST",
            "/v1/code/tree",
            Some(json!({
                "project_key": "PAY",
                "repo_slug": "payment-gateway",
                "git_ref": "main",
                "max_depth": 10
            })),
            None
        ),
        send_json(
            &app,
            "POST",
            "/v1/code/tree",
            Some(json!({
                "project_key": "PAY",
                "repo_slug": "payment-gateway",
                "git_ref": "feature/v2",
                "max_depth": 10
            })),
            None
        ),
        send_json(
            &app,
            "POST",
            "/v1/code/tree",
            Some(json!({
                "project_key": "PAY",
                "repo_slug": "payment-gateway",
                "git_ref": "pr:42",
                "max_depth": 10
            })),
            None
        )
    );

    assert_eq!(res_main.0, StatusCode::OK);
    assert_eq!(res_feature.0, StatusCode::OK);
    assert_eq!(res_pr.0, StatusCode::OK);

    let main_entries: Vec<&str> = res_main.2["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let feature_entries: Vec<&str> = res_feature.2["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();

    assert!(!main_entries.contains(&"src/main/java/com/example/V2Feature.java"));
    assert!(feature_entries.contains(&"src/main/java/com/example/V2Feature.java"));
    assert_eq!(
        res_feature.2["resolved_commit"],
        res_pr.2["resolved_commit"]
    );
    assert_ne!(
        res_main.2["resolved_commit"],
        res_feature.2["resolved_commit"]
    );

    // Verify bare repository on disk (no working-tree checkout!)
    let bare_dir = data.path().join("PAY").join("payment-gateway.git");
    assert!(bare_dir.join("HEAD").exists());
    assert!(!bare_dir.join("src").exists());

    // Deterministic follow-up read using the 40-char resolved_commit SHA
    let sha = res_main.2["resolved_commit"].as_str().unwrap();
    assert_eq!(sha.len(), 40);
    let (status, _, body) = send_json(
        &app,
        "POST",
        "/v1/code/tree",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "git_ref": sha,
            "glob": "*.java",
            "max_depth": 10
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["resolved_commit"].as_str().unwrap(), sha);
    assert_eq!(body["total_entries"].as_u64().unwrap(), 2);
}

// ============================================================================
// 2. Tree-sitter Outline & Targeted Symbol Read (+ Typo Suggestions)
// ============================================================================

#[tokio::test]
async fn test_outline_across_languages_and_symbol_read() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    create_multilang_upstream_repo(upstream.path(), "PAY", "payment-gateway");

    let state = AppState::new(test_config(upstream.path(), data.path())).unwrap();
    let app = build_router(state);

    // Java outline
    let (status, _, java_outline) = send_json(
        &app,
        "POST",
        "/v1/code/outline",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "path": "src/main/java/com/example/PaymentService.java"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(java_outline["language"], "java");
    assert_eq!(java_outline["imports"].as_array().unwrap().len(), 2);
    let cls = &java_outline["symbols"][0];
    assert_eq!(cls["name"], "PaymentService");
    assert_eq!(cls["kind"], "class");
    assert!(cls["annotations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a == "@Service"));
    let charge_sym = cls["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "charge")
        .expect("charge method should exist");
    assert_eq!(charge_sym["qualified_name"], "PaymentService.charge");
    assert!(!charge_sym["signature"].as_str().unwrap().contains("UUID"));
    assert!(charge_sym["annotations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a == "@Transactional"));

    // Go, Rust, TypeScript, Python, and YAML outlines
    for (path, expected_lang, expected_sym) in [
        ("pkg/ledger/ledger.go", "go", "Ledger.RecordEntry"),
        ("crates/engine/src/risk.rs", "rust", "RiskEngine"),
        ("web/src/client.ts", "typescript", "PaymentClient"),
        ("scripts/reconcile.py", "python", "Reconciler"),
        ("config/app.yaml", "yaml", "service.currency"),
    ] {
        let (st, _, out) = send_json(
            &app,
            "POST",
            "/v1/code/outline",
            Some(json!({
                "project_key": "PAY",
                "repo_slug": "payment-gateway",
                "path": path
            })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "outline failed for {path}");
        assert_eq!(out["language"], expected_lang);
        if !expected_sym.is_empty() {
            let syms_json = out["symbols"].to_string();
            assert!(
                syms_json.contains(expected_sym),
                "expected '{expected_sym}' in outline for {path}: {syms_json}"
            );
        }
    }

    // Targeted read by symbol_name: "PaymentService.charge"
    let (st, _, read_sym) = send_json(
        &app,
        "POST",
        "/v1/code/read",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "path": "src/main/java/com/example/PaymentService.java",
            "symbol_name": "PaymentService.charge"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(read_sym["symbol_matched"], "PaymentService.charge");
    let content = read_sym["content"].as_str().unwrap();
    assert!(content.contains("public String charge("));
    assert!(!content.contains("public boolean refund("));

    // Typo in symbol_name returns 404 SYMBOL_NOT_FOUND with Levenshtein suggestion
    let (st, _, err_body) = send_json(
        &app,
        "POST",
        "/v1/code/read",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "path": "src/main/java/com/example/PaymentService.java",
            "symbol_name": "PaymentService.charg"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(err_body["error_code"], "SYMBOL_NOT_FOUND");
    assert!(err_body["suggestion"]
        .as_str()
        .unwrap()
        .contains("PaymentService.charge"));

    // Line reads remain available on indexed YAML files
    let (st, _, yaml_read) = send_json(
        &app,
        "POST",
        "/v1/code/read",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "path": "config/app.yaml",
            "start_line": 1,
            "end_line": 2
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(yaml_read["content"]
        .as_str()
        .unwrap()
        .contains("payment-gateway"));
}

// ============================================================================
// 3. Symbol Search & AST-Filtered Usages
// ============================================================================

#[tokio::test]
async fn test_symbol_search_and_ast_filtered_usages() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    create_multilang_upstream_repo(upstream.path(), "PAY", "payment-gateway");

    let state = AppState::new(test_config(upstream.path(), data.path())).unwrap();
    let app = build_router(state);

    // Search symbols across repository (ignores comments/strings)
    let (st, _, sym_res) = send_json(
        &app,
        "POST",
        "/v1/code/symbols",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "query": "charge",
            "kinds": ["method"]
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sym_res["total_matches"], 1);
    assert_eq!(
        sym_res["matches"][0]["qualified_name"],
        "PaymentService.charge"
    );

    // Usages with scope_filter: "all" includes comments and strings
    let (st, _, usages_all) = send_json(
        &app,
        "POST",
        "/v1/code/usages",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "query": "charge",
            "scope_filter": "all",
            "path_glob": "*.java"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let all_count = usages_all["total_matches"].as_u64().unwrap();
    assert!(
        all_count >= 5,
        "expected comments+strings+code matches, got {all_count}"
    );

    // Usages with scope_filter: "code_only" excludes comments and string literals
    let (st, _, usages_code) = send_json(
        &app,
        "POST",
        "/v1/code/usages",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "query": "charge",
            "scope_filter": "code_only",
            "path_glob": "*.java"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let code_count = usages_code["total_matches"].as_u64().unwrap();
    assert!(
        code_count < all_count,
        "code_only ({code_count}) should exclude comment/string matches from all ({all_count})"
    );

    // Usages with scope_filter: "call_sites_only" finds only actual call invocations
    let (st, _, usages_calls) = send_json(
        &app,
        "POST",
        "/v1/code/usages",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "query": "charge",
            "scope_filter": "call_sites_only",
            "path_glob": "*.java"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(usages_calls["total_matches"], 1);
    let call = &usages_calls["usages"][0];
    assert_eq!(
        call["path"],
        "src/main/java/com/example/CheckoutController.java"
    );
    assert_eq!(
        call["enclosing_symbol"],
        "CheckoutController.submitCheckout"
    );
    assert!(call["snippet"]
        .as_str()
        .unwrap()
        .contains("paymentService.charge("));
}

// ============================================================================
// 4. Disk Budget & Idle LRU Eviction (503 Retry-After -> Evict -> 200 OK)
// ============================================================================

#[tokio::test]
async fn test_disk_budget_exhaustion_and_lru_eviction() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();

    let repo1_upstream =
        create_simple_upstream_repo(upstream.path(), "OPS", "repo-one", "payload-1");
    create_simple_upstream_repo(upstream.path(), "OPS", "repo-two", "payload-2");
    create_simple_upstream_repo(upstream.path(), "OPS", "repo-three", "payload-3");

    // Measure actual bare repo size and set budget to allow 2 repos, but NOT 3 repos.
    let single_repo_bytes = repodex::git::ops::dir_size_bytes(&repo1_upstream);
    let tight_budget = (single_repo_bytes * 2) + (single_repo_bytes / 2);

    let mut cfg = test_config(upstream.path(), data.path());
    cfg.max_disk_budget_bytes = tight_budget;
    cfg.idle_eviction_seconds = 2;

    let state = AppState::new(cfg).unwrap();
    let app = build_router(state);

    // 1. Access Repo 1 -> 200 OK
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/v1/code/tree",
        Some(json!({ "project_key": "OPS", "repo_slug": "repo-one" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Small delay so Repo 1 is strictly older than Repo 2 in LRU order
    tokio::time::sleep(Duration::from_millis(150)).await;

    // 2. Access Repo 2 -> 200 OK
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/v1/code/tree",
        Some(json!({ "project_key": "OPS", "repo_slug": "repo-two" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 3. Immediately access Repo 3 while both Repo 1 & Repo 2 are active -> 503 DISK_BUDGET_EXHAUSTED
    let (st, headers, err) = send_json(
        &app,
        "POST",
        "/v1/code/tree",
        Some(json!({ "project_key": "OPS", "repo_slug": "repo-three" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(err["error_code"], "DISK_BUDGET_EXHAUSTED");
    assert!(err["retry_after_seconds"].as_u64().unwrap() >= 1);
    let retry_after_hdr = headers
        .get(header::RETRY_AFTER)
        .expect("Retry-After header must be present")
        .to_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(retry_after_hdr >= 1);

    // 4. Wait for Repo 1's idle lease (2s) to expire, keeping Repo 2 fresh
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/v1/code/tree",
        Some(json!({ "project_key": "OPS", "repo_slug": "repo-two" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(1200)).await;

    // 5. Request Repo 3 again -> evicts Repo 1 automatically and succeeds with 200 OK!
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/v1/code/tree",
        Some(json!({ "project_key": "OPS", "repo_slug": "repo-three" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Confirm Repo 1 was evicted from disk and status reflects Repo 2 + Repo 3
    assert!(!data.path().join("OPS").join("repo-one.git").exists());
    assert!(data.path().join("OPS").join("repo-three.git").exists());

    let (st, _, status_body) = send_json(&app, "GET", "/v1/status", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_body["cached_repos_count"], 2);
}

// ============================================================================
// 5. OpenAPI 3.1 Validity, Healthz, Auth Middleware & Input Validation
// ============================================================================

#[tokio::test]
async fn test_openapi_31_healthz_auth_and_validation() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();

    let mut cfg = test_config(upstream.path(), data.path());
    cfg.api_auth_token = Some("test-secret-token".to_string());

    let state = AppState::new(cfg).unwrap();
    let app = build_router(state);

    // /healthz is exempt from API_AUTH_TOKEN
    let (st, _, health) = send_json(&app, "GET", "/healthz", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["status"], "ok");

    // /v1/status rejects missing token
    let (st, _, unauth) = send_json(&app, "GET", "/v1/status", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(unauth["error_code"], "UNAUTHORIZED");

    // /openapi.json returns valid OpenAPI 3.1.0 with all /v1/code/* endpoints
    let (st, _, spec) = send_json(
        &app,
        "GET",
        "/openapi.json",
        None,
        Some("test-secret-token"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(spec["openapi"], "3.1.0");

    let paths = spec["paths"].as_object().unwrap();
    for expected in [
        "/healthz",
        "/v1/status",
        "/v1/code/tree",
        "/v1/code/outline",
        "/v1/code/read",
        "/v1/code/read_batch",
        "/v1/code/symbols",
        "/v1/code/usages",
        "/v1/code/diff",
        "/v1/code/history",
        "/v1/code/dependents",
        "/v1/scm/projects",
        "/v1/scm/repos",
        "/v1/scm/branches",
        "/v1/pr/list",
        "/v1/pr/get",
    ] {
        assert!(
            paths.contains_key(expected),
            "OpenAPI spec missing path {expected}"
        );
    }

    let schemas = spec["components"]["schemas"].as_object().unwrap();
    for (path_key, path_item) in paths {
        if let Some(post_op) = path_item.get("post") {
            let schema_ref = post_op["requestBody"]["content"]["application/json"]["schema"]
                ["$ref"]
                .as_str()
                .unwrap_or_else(|| panic!("Missing requestBody $ref for {path_key}"));
            let schema_name = schema_ref
                .strip_prefix("#/components/schemas/")
                .expect("valid component schema ref");
            let schema = schemas
                .get(schema_name)
                .unwrap_or_else(|| panic!("Missing component schema {schema_name}"));
            assert_eq!(
                schema["type"], "object",
                "OpenAPI request schema {schema_name} for {path_key} must declare unambiguous root type 'object'"
            );
            assert!(
                schema.get("allOf").is_none(),
                "OpenAPI request schema {schema_name} for {path_key} must not use top-level allOf"
            );
            assert!(
                schema["properties"].is_object(),
                "OpenAPI request schema {schema_name} for {path_key} must declare properties"
            );
        }
    }

    // Verify ZERO recursive $ref cycles across all OpenAPI component schemas
    fn assert_acyclic(
        name: &str,
        schemas: &serde_json::Map<String, Value>,
        stack: &mut Vec<String>,
    ) {
        assert!(
            !stack.iter().any(|s| s == name),
            "Recursive OpenAPI schema cycle detected: {:?} -> {name}",
            stack
        );
        stack.push(name.to_string());
        if let Some(schema) = schemas.get(name) {
            let mut refs = Vec::new();
            collect_refs(schema, &mut refs);
            for target in refs {
                assert_acyclic(&target, schemas, stack);
            }
        }
        stack.pop();
    }
    fn collect_refs(val: &Value, out: &mut Vec<String>) {
        match val {
            Value::Object(map) => {
                if let Some(r) = map.get("$ref").and_then(Value::as_str) {
                    if let Some(name) = r.strip_prefix("#/components/schemas/") {
                        out.push(name.to_string());
                    }
                }
                for v in map.values() {
                    collect_refs(v, out);
                }
            }
            Value::Array(arr) => {
                for v in arr {
                    collect_refs(v, out);
                }
            }
            _ => {}
        }
    }
    for name in schemas.keys() {
        let mut stack = Vec::new();
        assert_acyclic(name, schemas, &mut stack);
    }

    // Path traversal is strictly rejected
    let (st, _, bad) = send_json(
        &app,
        "POST",
        "/v1/code/tree",
        Some(json!({
            "project_key": "../etc",
            "repo_slug": "passwd"
        })),
        Some("test-secret-token"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(bad["error_code"], "INVALID_INPUT");
}

// ============================================================================
// 6. AST-Aware Diff (POST /v1/code/diff) & Symbol History (POST /v1/code/history)
// ============================================================================

#[tokio::test]
async fn test_ast_aware_diff_and_symbol_history() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    create_multilang_upstream_repo(upstream.path(), "PAY", "payment-gateway");

    let state = AppState::new(test_config(upstream.path(), data.path())).unwrap();
    let app = build_router(state);

    // Diff main -> pr:42 with patches included
    let (st, _, diff) = send_json(
        &app,
        "POST",
        "/v1/code/diff",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "base_ref": "main",
            "head_ref": "pr:42"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(diff["total_files"], 2);
    assert!(diff["total_additions"].as_u64().unwrap() >= 5);

    let files = diff["files"].as_array().unwrap();
    let payment_diff = files
        .iter()
        .find(|f| f["path"] == "src/main/java/com/example/PaymentService.java")
        .expect("PaymentService.java should appear in diff");
    assert_eq!(payment_diff["status"], "modified");
    assert!(payment_diff["affected_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s == "PaymentService.charge"));
    assert!(payment_diff["hunks"][0]["patch"].is_string());

    let v2_diff = files
        .iter()
        .find(|f| f["path"] == "src/main/java/com/example/V2Feature.java")
        .expect("V2Feature.java should appear in diff");
    assert_eq!(v2_diff["status"], "added");
    assert!(v2_diff["affected_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s == "V2Feature.executeV2"));

    // Compact summary mode (`include_patch: false`) omits raw patch text
    let (st, _, compact_diff) = send_json(
        &app,
        "POST",
        "/v1/code/diff",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "base_ref": "main",
            "head_ref": "pr:42",
            "include_patch": false
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(compact_diff["files"][0]["hunks"][0].get("patch").is_none());

    // Symbol-level history via `git log -L` for PaymentService.charge on feature/v2
    let (st, _, hist) = send_json(
        &app,
        "POST",
        "/v1/code/history",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "git_ref": "feature/v2",
            "path": "src/main/java/com/example/PaymentService.java",
            "symbol_name": "PaymentService.charge",
            "limit": 10
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hist["symbol_matched"], "PaymentService.charge");
    let commits = hist["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 2);
    assert!(commits[0]["subject"]
        .as_str()
        .unwrap()
        .contains("validate positive charge amount"));
    assert!(commits[1]["subject"]
        .as_str()
        .unwrap()
        .contains("Initial multi-language commit"));
}

// ============================================================================
// 7. Batched Reads (POST /v1/code/read_batch) & Dependents (POST /v1/code/dependents)
// ============================================================================

#[tokio::test]
async fn test_read_batch_partial_success_and_dependents() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    create_multilang_upstream_repo(upstream.path(), "PAY", "payment-gateway");

    let state = AppState::new(test_config(upstream.path(), data.path())).unwrap();
    let app = build_router(state);

    // Batched read with 2 valid items and 1 missing symbol -> 200 OK with partial success
    let (st, _, batch) = send_json(
        &app,
        "POST",
        "/v1/code/read_batch",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "items": [
                {
                    "path": "src/main/java/com/example/PaymentService.java",
                    "symbol_name": "PaymentService.charge"
                },
                {
                    "path": "pkg/ledger/ledger.go",
                    "symbol_name": "Ledger.RecordEntry"
                },
                {
                    "path": "src/main/java/com/example/PaymentService.java",
                    "symbol_name": "PaymentService.nonExistent"
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let results = batch["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[0]["symbol_matched"], "PaymentService.charge");
    assert_eq!(results[1]["ok"], true);
    assert_eq!(results[1]["symbol_matched"], "Ledger.RecordEntry");
    assert_eq!(results[2]["ok"], false);
    assert_eq!(results[2]["error"]["error_code"], "SYMBOL_NOT_FOUND");
    assert!(results[2]["error"]["suggestion"].is_string());

    // Dependents: find files importing web/src/client.ts (PaymentClient)
    let (st, _, deps) = send_json(
        &app,
        "POST",
        "/v1/code/dependents",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "path": "web/src/client.ts"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(deps["total_dependents"], 1);
    assert_eq!(deps["dependents"][0]["path"], "web/src/checkout.ts");
    assert!(deps["dependents"][0]["matched_imports"][0]
        .as_str()
        .unwrap()
        .contains("PaymentClient"));
}

// ============================================================================
// 8. Native Stateless MCP Streamable HTTP Endpoint (POST /mcp, 2026-07-28)
// ============================================================================

async fn send_mcp_json(
    app: &axum::Router,
    method: &str,
    body: Option<Value>,
    protocol_version: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri("/mcp")
        .header(header::HOST, "localhost:8080")
        .header(header::ACCEPT, "application/json, text/event-stream");
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    if let Some(ver) = protocol_version {
        builder = builder.header("MCP-Protocol-Version", ver);
        if ver == "2026-07-28" {
            if let Some(ref v) = body {
                if let Some(m) = v.get("method").and_then(Value::as_str) {
                    builder = builder.header("Mcp-Method", m);
                }
                if let Some(n) = v
                    .get("params")
                    .and_then(|p| p.get("name").or_else(|| p.get("uri")))
                    .and_then(Value::as_str)
                {
                    builder = builder.header("Mcp-Name", n);
                }
            }
        }
    }
    let req_body = match body {
        Some(v) => Body::from(serde_json::to_vec(&v).unwrap()),
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes).to_string() }));
    (status, headers, json)
}

#[tokio::test]
async fn test_stateless_mcp_streamable_http_2026_07_28() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    create_multilang_upstream_repo(upstream.path(), "PAY", "payment-gateway");

    let state = AppState::new(test_config(upstream.path(), data.path())).unwrap();
    let app = build_router(state);

    let meta_2026 = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "mcp-inspector", "version": "1.0.0" },
        "io.modelcontextprotocol/clientCapabilities": {}
    });

    // 1a. Modern 2026-07-28 `server/discover` -> advertises 2026-07-28 + resultType: "complete"
    let (st, _, discover_res) = send_mcp_json(
        &app,
        "POST",
        Some(json!({
            "jsonrpc": "2.0",
            "id": "discover-1",
            "method": "server/discover",
            "params": { "_meta": meta_2026 }
        })),
        Some("2026-07-28"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "discover_res={discover_res}");
    assert_eq!(discover_res["result"]["resultType"], "complete");
    assert!(discover_res["result"]["supportedVersions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "2026-07-28"));

    // 1b. Legacy `initialize` negotiates requested protocol version (e.g. 2025-11-25)
    let (st, _, init_res) = send_mcp_json(
        &app,
        "POST",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0.0" }
            }
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(init_res["result"]["protocolVersion"], "2025-11-25");
    assert!(init_res["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("base_ref=base_commit"));
    assert_eq!(init_res["result"]["serverInfo"]["name"], "repodex");

    // 2. notifications/initialized -> 202 Accepted
    let (st, _, _) = send_mcp_json(
        &app,
        "POST",
        Some(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })),
        Some("2025-11-25"),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    // 3. Modern 2026-07-28 `tools/list` -> MUST include resultType: "complete" and the 14 read tools
    let (st, _, list_res) = send_mcp_json(
        &app,
        "POST",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": { "_meta": meta_2026 }
        })),
        Some("2026-07-28"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list_res["result"]["resultType"], "complete");
    let tools = list_res["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 14);
    assert!(tools
        .iter()
        .all(|t| t["annotations"]["readOnlyHint"] == true));

    // 4. Modern 2026-07-28 `tools/call` -> get_code_diff returns resultType: "complete", structuredContent & isError: false
    let (st, _, call_res) = send_mcp_json(
        &app,
        "POST",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "get_code_diff",
                "arguments": {
                    "project_key": "PAY",
                    "repo_slug": "payment-gateway",
                    "base_ref": "main",
                    "head_ref": "pr:42",
                    "include_patch": false
                },
                "_meta": meta_2026
            }
        })),
        Some("2026-07-28"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(call_res["result"]["resultType"], "complete");
    assert_eq!(call_res["result"]["isError"], false);
    assert_eq!(call_res["result"]["structuredContent"]["total_files"], 2);

    // 5. Domain error via `tools/call` -> isError: true with structuredContent
    let (st, _, err_call) = send_mcp_json(
        &app,
        "POST",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "read_code_segment",
                "arguments": {
                    "project_key": "PAY",
                    "repo_slug": "payment-gateway",
                    "path": "src/main/java/com/example/PaymentService.java",
                    "symbol_name": "PaymentService.charg"
                },
                "_meta": meta_2026
            }
        })),
        Some("2026-07-28"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(err_call["result"]["resultType"], "complete");
    assert_eq!(err_call["result"]["isError"], true);
    assert_eq!(
        err_call["result"]["structuredContent"]["error_code"],
        "SYMBOL_NOT_FOUND"
    );

    // 6. Prompts (`prompts/list` & `prompts/get`)
    let (st, _, prompts_res) = send_mcp_json(
        &app,
        "POST",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "prompts/list",
            "params": { "_meta": meta_2026 }
        })),
        Some("2026-07-28"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "prompts_res={prompts_res}");
    assert_eq!(prompts_res["result"]["resultType"], "complete");
    assert_eq!(
        prompts_res["result"]["prompts"].as_array().unwrap().len(),
        3
    );

    let (st, _, prompt_get) = send_mcp_json(
        &app,
        "POST",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "prompts/get",
            "params": {
                "name": "review_pull_request",
                "arguments": {
                    "project_key": "PAY",
                    "repo_slug": "payment-gateway",
                    "pr_id": "42"
                },
                "_meta": meta_2026
            }
        })),
        Some("2026-07-28"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "prompt_get={prompt_get}");
    assert_eq!(prompt_get["result"]["resultType"], "complete");
    assert!(prompt_get["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap()
        .contains("pr:42"));

    let review = prompt_get["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    for term in [
        "from_commit",
        "base_ref=base_commit",
        "head_ref=head_commit",
        "git_ref",
        "old_path",
        "truncated",
    ] {
        assert!(review.contains(term), "{term}");
    }

    // 7. Resources (`resources/list` & `resources/read`)
    let (st, _, resources_res) = send_mcp_json(
        &app,
        "POST",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "resources/list",
            "params": { "_meta": meta_2026 }
        })),
        Some("2026-07-28"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "resources_res={resources_res}");
    assert_eq!(resources_res["result"]["resultType"], "complete");
    assert_eq!(
        resources_res["result"]["resources"][0]["uri"],
        "repodex://playbook/workflows"
    );

    let (st, _, read_res) = send_mcp_json(
        &app,
        "POST",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "resources/read",
            "params": {
                "uri": "repodex://playbook/workflows",
                "_meta": meta_2026
            }
        })),
        Some("2026-07-28"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "read_res={read_res}");
    assert_eq!(read_res["result"]["resultType"], "complete");
    let playbook = read_res["result"]["contents"][0]["text"].as_str().unwrap();
    for term in [
        "repodex Agent Playbook",
        "resolved_commit",
        "git_ref",
        "base_ref=base_commit",
        "head_ref=head_commit",
    ] {
        assert!(playbook.contains(term), "{term}");
    }
}

// ============================================================================
// 9. Phase 2: Bitbucket DC REST API, Auto-Base PR Diff, Commit Diff & Write Guard
// ============================================================================

async fn spawn_mock_bitbucket_server(main_sha: String, pr_sha: String) -> String {
    use axum::routing::{get, post};
    use axum::{Json, Router};

    let main_sha_pr = main_sha.clone();
    let pr_sha_pr = pr_sha.clone();
    let main_sha_br = main_sha.clone();
    let pr_sha_br = pr_sha.clone();

    let mock_app = Router::new()
        .route(
            "/rest/api/1.0/projects",
            get(|| async {
                Json(json!({
                    "isLastPage": true,
                    "values": [
                        { "key": "PAY", "name": "Payments Platform", "description": "Core payment services" }
                    ]
                }))
            }),
        )
        .route(
            "/rest/api/1.0/projects/PAY/repos",
            get(|| async {
                Json(json!({
                    "isLastPage": true,
                    "values": [
                        {
                            "slug": "payment-gateway",
                            "name": "Payment Gateway",
                            "description": "Gateway API",
                            "defaultBranch": "main",
                            "project": { "key": "PAY" }
                        }
                    ]
                }))
            }),
        )
        .route(
            "/rest/api/1.0/projects/PAY/repos/payment-gateway/branches",
            get(move || {
                let m = main_sha_br.clone();
                let p = pr_sha_br.clone();
                async move {
                    Json(json!({
                        "isLastPage": true,
                        "values": [
                            { "id": "refs/heads/main", "displayId": "main", "latestCommit": m, "isDefault": true },
                            { "id": "refs/heads/feature/v2", "displayId": "feature/v2", "latestCommit": p, "isDefault": false }
                        ]
                    }))
                }
            }),
        )
        .route(
            "/rest/api/1.0/projects/PAY/repos/payment-gateway/pull-requests",
            get(|| async {
                Json(json!({
                    "isLastPage": true,
                    "values": [
                        {
                            "id": 42,
                            "title": "Validate positive charge amount",
                            "state": "OPEN",
                            "updatedDate": 1700000000000_i64,
                            "author": { "user": { "displayName": "Alice Dev" } },
                            "fromRef": { "displayId": "feature/v2" },
                            "toRef": { "displayId": "main" },
                            "properties": { "commentCount": 2 }
                        }
                    ]
                }))
            }).post(|Json(body):Json<Value>|async move {
                assert_eq!(body["fromRef"]["id"],"refs/heads/repodex/rest");
                assert_eq!(body["toRef"]["id"],"refs/heads/main");
                assert_eq!(body["reviewers"][0]["user"]["name"],"alice");
                if body["title"]=="Duplicate" {
                    return (StatusCode::CONFLICT,Json(json!({"errors":[{"exceptionName":"DuplicatePullRequestException"}]})));
                }
                (StatusCode::CREATED,Json(json!({"id":73,"state":"OPEN","links":{"self":[{"href":"https://example.invalid/pr/73"}]}})))
            }),
        )
        .route(
            "/rest/api/1.0/projects/PAY/repos/payment-gateway/pull-requests/42",
            get(move || {
                let m = main_sha_pr.clone();
                let p = pr_sha_pr.clone();
                async move {
                    Json(json!({
                        "id": 42,
                        "title": "Validate positive charge amount",
                        "description": "Adds positive amount guard and V2Feature.",
                        "state": "OPEN",
                        "author": { "user": { "displayName": "Alice Dev" } },
                        "fromRef": { "displayId": "feature/v2", "latestCommit": p },
                        "toRef": { "displayId": "main", "latestCommit": m },
                        "reviewers": [
                            { "user": { "displayName": "Bob Reviewer" }, "status": "APPROVED" }
                        ]
                    }))
                }
            }),
        )
        .route(
            "/rest/api/1.0/projects/PAY/repos/payment-gateway/pull-requests/42/activities",
            get(|axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String,String>>| async move {
                if params.get("start").is_none_or(|s| s == "0") {
                    return Json(json!({"values":[{"action":"OPENED"}],"isLastPage":false,"nextPageStart":73}));
                }
                assert_eq!(params["start"], "73");
                Json(json!({
                    "isLastPage": true,
                    "values": [
                        { "action": "RESCOPED" },
                        { "action": "OPENED" },
                        {
                            "action": "COMMENTED",
                            "commentAnchor": {
                                "path": "src/main/java/com/example/PaymentService.java",
                                "line": 20
                            },
                            "comment": {
                                "id": 101,
                                "text": "Please also guard against null amount.",
                                "author": { "displayName": "Bob Reviewer" },
                                "createdDate": 1700000001000_i64,
                                "state": "OPEN",
                                "comments": [
                                    {
                                        "id": 102,
                                        "text": "Good catch, will add null check.",
                                        "author": { "displayName": "Alice Dev" },
                                        "createdDate": 1700000002000_i64
                                    }
                                ]
                            }
                        }
                    ]
                }))
            }),
        )
        .route(
            "/rest/api/1.0/projects/PAY/repos/payment-gateway/pull-requests/42/comments",
            post(|Json(body): Json<Value>| async move {
                Json(json!({
                    "id": 205,
                    "text": body["text"].as_str().unwrap_or("")
                }))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn test_phase2_bitbucket_discovery_pr_workflows_and_auto_base_diff() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let bare_upstream = create_multilang_upstream_repo(upstream.path(), "PAY", "payment-gateway");

    let main_sha = run_git(&bare_upstream, &["rev-parse", "refs/heads/main"]);
    let pr_sha = run_git(&bare_upstream, &["rev-parse", "refs/pull-requests/42/from"]);
    let mock_bb_url = spawn_mock_bitbucket_server(main_sha.clone(), pr_sha.clone()).await;

    // 1. Default config (`enable_write_tools = false`)
    let mut cfg = test_config(upstream.path(), data.path());
    cfg.bitbucket_api_base_url = Some(mock_bb_url.clone());
    let state = AppState::new(cfg).unwrap();
    let app = build_router(state);

    // Discovery: projects, repos, branches
    let (st, _, projects) =
        send_json(&app, "POST", "/v1/scm/projects", Some(json!({})), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(projects["projects"][0]["key"], "PAY");

    let (st, _, repos) = send_json(
        &app,
        "POST",
        "/v1/scm/repos",
        Some(json!({ "project_key": "PAY" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(repos["repositories"][0]["repo_slug"], "payment-gateway");

    let (st, _, branches) = send_json(
        &app,
        "POST",
        "/v1/scm/branches",
        Some(json!({ "project_key": "PAY", "repo_slug": "payment-gateway" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(branches["count"], 2);

    // PR list & PR get (with include_comments: true filtering out RESCOPED/OPENED noise)
    let (st, _, prs) = send_json(
        &app,
        "POST",
        "/v1/pr/list",
        Some(json!({ "project_key": "PAY", "repo_slug": "payment-gateway" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prs["pull_requests"][0]["id"], 42);

    let (st, _, pr_detail) = send_json(
        &app,
        "POST",
        "/v1/pr/get",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "pr_id": 42,
            "include_comments": true
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pr_detail["to_branch"], "main");
    assert_eq!(pr_detail["reviewers"][0]["status"], "APPROVED");
    // Only the 2 flattened comments should appear (RESCOPED/OPENED stripped!)
    let comments = pr_detail["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[0]["id"], 101);
    assert_eq!(comments[1]["parent_id"], 101);

    // A concurrent push changes the Git ref after REST has selected a snapshot.
    run_git(
        &bare_upstream,
        &["update-ref", "refs/pull-requests/42/from", &main_sha],
    );

    // Auto-base PR diff: omit `base_ref`, pass ONLY `head_ref: "pr:42"`!
    let (st, _, pr_diff) = send_json(
        &app,
        "POST",
        "/v1/code/diff",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "head_ref": "pr:42",
            "include_patch": false
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pr_diff["base_commit"], main_sha);
    assert_eq!(pr_diff["head_commit"], pr_sha);
    assert_eq!(pr_diff["total_files"], 2);

    // Single-commit diff: omit `base_ref`, pass ONLY 40-char commit SHA!
    let (st, _, commit_diff) = send_json(
        &app,
        "POST",
        "/v1/code/diff",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "head_ref": pr_sha,
            "include_patch": false
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(commit_diff["base_commit"], main_sha);
    assert_eq!(commit_diff["total_files"], 2);

    // PR commit history with auto-base (`git_ref: "pr:42"`, no `base_ref`) -> only 1 PR commit!
    let (st, _, pr_hist) = send_json(
        &app,
        "POST",
        "/v1/code/history",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "git_ref": "pr:42"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pr_hist["resolved_commit"], pr_sha);
    assert_eq!(pr_hist["commits"].as_array().unwrap().len(), 1);

    // Write tool guard: posting a comment returns 403 WRITE_TOOLS_DISABLED when disabled
    let (st, _, forbidden) = send_json(
        &app,
        "POST",
        "/v1/pr/comment",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "pr_id": 42,
            "text": "Looks great!"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(forbidden["error_code"], "WRITE_TOOLS_DISABLED");

    // 2. With `enable_write_tools = true`, inline comment succeeds
    let mut write_cfg = test_config(upstream.path(), data.path());
    write_cfg.bitbucket_api_base_url = Some(mock_bb_url);
    write_cfg.enable_write_tools = true;
    let write_app = build_router(AppState::new(write_cfg).unwrap());

    let (st, _, created) = send_json(
        &write_app,
        "POST",
        "/v1/pr/comment",
        Some(json!({
            "project_key": "PAY",
            "repo_slug": "payment-gateway",
            "pr_id": 42,
            "text": "Consider adding a null check.",
            "path": "src/main/java/com/example/PaymentService.java",
            "line": 20,
            "line_type": "ADDED"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(created["id"], 205);
    assert_eq!(
        created["path"],
        "src/main/java/com/example/PaymentService.java"
    );
}

#[tokio::test]
async fn default_head_is_independent_of_last_fetch_and_regex_preserves_totals() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let bare = create_multilang_upstream_repo(upstream.path(), "PAY", "gateway");
    let main = run_git(&bare, &["rev-parse", "main"]);
    let app = build_router(AppState::new(test_config(upstream.path(), data.path())).unwrap());
    let (st, _, pr) = send_json(
        &app,
        "POST",
        "/v1/code/tree",
        Some(json!({
            "project_key":"PAY","repo_slug":"gateway","git_ref":"pr:42"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_ne!(pr["resolved_commit"], main);
    let mut request = json!({"project_key":"PAY","repo_slug":"gateway","path_glob":"*.java","query":r"\x63harge","is_regex":true,"limit":1});
    let (st, _, hits) =
        send_json(&app, "POST", "/v1/code/usages", Some(request.clone()), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hits["resolved_commit"], main);
    assert_eq!(hits["total_matches"], 2);
    assert_eq!(hits["truncated"], true);
    assert_eq!(hits["usages"].as_array().unwrap().len(), 1);
    request["limit"] = json!(10);
    request["query"] = json!("charge");
    request["is_regex"] = json!(false);
    let (_, _, full) = send_json(&app, "POST", "/v1/code/usages", Some(request), None).await;
    assert_eq!(hits["usages"][0], full["usages"][0]);
    assert_eq!(hits["total_matches"], full["total_matches"]);
}

#[tokio::test]
async fn diff_uses_both_versions_and_excludes_unchanged_context() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let repo = upstream.path().join("scm/PAY/gateway.git");
    std::fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    let before = "struct Pay;\nimpl Pay {\n fn untouched() {}\n fn removed() {}\n fn kept() {}\n fn updated() { run(); }\n}\n";
    write_repo_file(&repo, "a.rs", before);
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "initial"]);
    run_git(&repo, &["checkout", "-b", "feature"]);
    write_repo_file(
        &repo,
        "a.rs",
        &before
            .replace(" fn removed() {}\n", "")
            .replace("run();", "check();"),
    );
    run_git(&repo, &["commit", "-am", "update"]);
    let app = build_router(AppState::new(test_config(upstream.path(), data.path())).unwrap());
    for context in [0, 3, 10] {
        let (st, _, diff) = send_json(
            &app,
            "POST",
            "/v1/code/diff",
            Some(json!({
                "project_key":"PAY","repo_slug":"gateway","base_ref":"main","head_ref":"feature",
                "context_lines":context,"include_patch":false
            })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{diff}");
        assert_eq!(
            diff["files"][0]["affected_symbols"],
            json!(["Pay.removed", "Pay.updated"]),
            "{diff}"
        );
    }
}

#[tokio::test]
async fn ranked_search_and_literal_batch_paths_survive_git_quoting() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let repo = upstream.path().join("scm/PAY/gateway.git");
    std::fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    let old = "a/Ödeme b/eski \"ad\".rs";
    let new = "z/Ödeme b/yeni\t[1].rs";
    write_repo_file(&repo, old, "fn charge() {}\n");
    write_repo_file(
        &repo,
        "a.rs",
        "fn recharge() {}\nfn charge_now() {}\nfn CHARGE() {}\n",
    );
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "initial"]);
    run_git(&repo, &["checkout", "-b", "feature"]);
    write_repo_file(&repo, new, "fn charge() {}\n");
    run_git(&repo, &["rm", old]);
    write_repo_file(&repo, "Örnek.rs", "fn other() {}\n");
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "rename"]);
    let app = build_router(AppState::new(test_config(upstream.path(), data.path())).unwrap());
    let (st, _, diff) = send_json(
        &app,
        "POST",
        "/v1/code/diff",
        Some(json!({
            "project_key":"PAY","repo_slug":"gateway","base_ref":"main","head_ref":"feature"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{diff}");
    let files = diff["files"].as_array().unwrap();
    assert!(
        files
            .iter()
            .any(|f| f["path"] == new && f["old_path"] == old && f["status"] == "renamed"),
        "{diff}"
    );
    assert!(files
        .iter()
        .any(|f| f["path"] == "Örnek.rs" && f["affected_symbols"] == json!(["other"])));
    for (mode, count) in [("exact", 2), ("prefix", 3), ("substring", 4)] {
        let (st,_,res) = send_json(&app,"POST","/v1/code/symbols",Some(json!({
            "project_key":"PAY","repo_slug":"gateway","git_ref":"feature","query":"charge","match_mode":mode,"limit":1
        })),None).await;
        assert_eq!(st, StatusCode::OK, "{res}");
        assert_eq!(res["total_matches"], count);
        assert_eq!(res["matches"][0]["path"], new);
        assert_eq!(res["truncated"], true);
    }
    let (st,_,batch) = send_json(&app,"POST","/v1/code/read_batch",Some(json!({
        "project_key":"PAY","repo_slug":"gateway","git_ref":"feature","items":[{"path":new},{"path":"a.rs"},{"path":new}]
    })),None).await;
    assert_eq!(st, StatusCode::OK, "{batch}");
    assert_eq!(batch["results"][0]["path"], new);
    assert_eq!(batch["results"][0]["ok"], true);
    assert_eq!(batch["results"][2], batch["results"][0]);
}

#[tokio::test]
async fn pr_with_unrelated_histories_does_not_return_a_two_dot_diff() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let repo = create_multilang_upstream_repo(upstream.path(), "PAY", "gateway");
    let tree = run_git(&repo, &["rev-parse", "main^{tree}"]);
    let disconnected = run_git(&repo, &["commit-tree", &tree, "-m", "unrelated"]);
    run_git(
        &repo,
        &["update-ref", "refs/pull-requests/42/from", &disconnected],
    );
    let app = build_router(AppState::new(test_config(upstream.path(), data.path())).unwrap());
    let (st, _, res) = send_json(
        &app,
        "POST",
        "/v1/code/diff",
        Some(json!({
            "project_key":"PAY","repo_slug":"gateway","base_ref":"main","head_ref":"pr:42"
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert!(res["message"].as_str().unwrap().contains("common ancestor"));
}

#[tokio::test]
async fn java_overload_selection_round_trips_across_tools() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let repo = upstream.path().join("scm/PAY/gateway.git");
    std::fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    let source = "package com.acme;\nclass Pay {\n  void save(String id) { first(); }\n  void save(@Valid final String id, boolean audit) { second(); }\n}\n";
    write_repo_file(&repo, "Pay.java", source);
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "initial"]);
    write_repo_file(
        &repo,
        "Pay.java",
        &source.replace("second()", "auditEvent()"),
    );
    run_git(&repo, &["commit", "-am", "audit"]);
    let sha = run_git(&repo, &["rev-parse", "HEAD"]);
    let app = build_router(AppState::new(test_config(upstream.path(), data.path())).unwrap());
    let request = |symbol: &str| json!({"project_key":"PAY","repo_slug":"gateway","path":"Pay.java","symbol_name":symbol});
    let key = "Pay.save(String,boolean)";
    for uri in ["/v1/code/read", "/v1/code/history"] {
        let (st, _, error) = send_json(&app, "POST", uri, Some(request("Pay.save")), None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error_code"], "INVALID_INPUT");
        let suggestion = error["suggestion"].as_str().unwrap();
        assert!(
            suggestion.contains("Pay.save(String) [3-3]")
                && suggestion.contains("Pay.save(String,boolean) [4-4]")
        );
        let (st, _, body) = send_json(
            &app,
            "POST",
            uri,
            Some(request("com.acme.Pay.save(String, boolean)")),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["symbol_matched"], key);
        if uri.ends_with("history") {
            assert_eq!(body["commits"][0]["subject"], "audit");
        } else {
            assert_eq!(body["start_line"], 4);
            assert!(body["content"].as_str().unwrap().contains("auditEvent"));
        }
    }
    let (_, _, batch) = send_json(
        &app,
        "POST",
        "/v1/code/read_batch",
        Some(json!({
            "project_key":"PAY","repo_slug":"gateway","items":[
                {"path":"Pay.java","symbol_name":"save"},
                {"path":"Pay.java","symbol_name":"save(String)"}
            ]
        })),
        None,
    )
    .await;
    assert_eq!(batch["results"][0]["error"]["error_code"], "INVALID_INPUT");
    assert_eq!(batch["results"][1]["start_line"], 3);
    let (_, _, matches) = send_json(
        &app,
        "POST",
        "/v1/code/symbols",
        Some(json!({
            "project_key":"PAY","repo_slug":"gateway","query":key,"match_mode":"exact"
        })),
        None,
    )
    .await;
    assert_eq!(matches["total_matches"], 1);
    assert_eq!(matches["matches"][0]["qualified_name"], "Pay.save");
    assert_eq!(matches["matches"][0]["start_line"], 4);
    let (_, _, diff) = send_json(
        &app,
        "POST",
        "/v1/code/diff",
        Some(json!({
            "project_key":"PAY","repo_slug":"gateway","head_ref":sha
        })),
        None,
    )
    .await;
    assert_eq!(diff["files"][0]["affected_symbols"], json!([key]));
    for (name, ambiguous) in [("Pay.save", true), (key, false)] {
        let (_, _, call) = send_mcp_json(
            &app,
            "POST",
            Some(json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                    "name":"read_code_segment","arguments":request(name),
                    "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                        "io.modelcontextprotocol/clientInfo":{"name":"test","version":"1"},
                        "io.modelcontextprotocol/clientCapabilities":{}}
                }
            })),
            Some("2026-07-28"),
        )
        .await;
        assert_eq!(call["result"]["isError"], ambiguous, "{call}");
        let content = &call["result"]["structuredContent"];
        if ambiguous {
            assert_eq!(content["error_code"], "INVALID_INPUT");
        } else {
            assert_eq!(content["start_line"], 4);
        }
    }
}

#[tokio::test]
async fn rest_and_mcp_contracts() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let repo = create_multilang_upstream_repo(upstream.path(), "PAY", "payment-gateway");
    let mut cfg = test_config(upstream.path(), data.path());
    cfg.bitbucket_api_base_url = Some(
        spawn_mock_bitbucket_server(
            run_git(&repo, &["rev-parse", "refs/heads/main"]),
            run_git(&repo, &["rev-parse", "refs/pull-requests/42/from"]),
        )
        .await,
    );
    cfg.enable_write_tools = true;
    cfg.enable_code_contribution = true;
    let base = run_git(&repo, &["rev-parse", "main"]);
    let app = build_router(AppState::new(cfg).unwrap());
    let (_, _, spec) = send_json(&app, "GET", "/openapi.json", None, None).await;
    assert_eq!(spec["info"]["version"], env!("CARGO_PKG_VERSION"));
    let (_, _, list) = send_mcp_json(
        &app,
        "POST",
        Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})),
        Some("2025-06-18"),
    )
    .await;
    let tools = list["result"]["tools"].as_array().expect("tools/list");
    assert_eq!(tools.len(), 17);

    fn check_schema(node: &Value, allow_refs: bool) {
        match node {
            Value::Object(map) => {
                assert!(allow_refs || !map.contains_key("$ref"));
                if let Some(kind) = map.get("type") {
                    assert!(kind.is_string(), "Kuadrant requires a scalar type: {node}");
                }
                map.values().for_each(|item| check_schema(item, allow_refs));
            }
            Value::Array(items) => items.iter().for_each(|item| check_schema(item, allow_refs)),
            _ => {}
        }
    }
    check_schema(&spec["components"]["schemas"], true);
    let file = "src/main/java/com/example/PaymentService.java";
    let mut cases = json!({});
    let mut paths: Vec<_> = spec["paths"].as_object().unwrap().iter().collect();
    paths.sort_by_key(|(path, _)| path.as_str() != "/v1/code/commit");
    for (uri, entry) in paths {
        let Some(post) = entry.get("post") else {
            continue;
        };
        let name = post["operationId"].as_str().unwrap();
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        if tool["inputSchema"]["properties"].get("git_ref").is_some() {
            let tip = post["description"].as_str().unwrap();
            assert!(
                tip.contains("resolved_commit") && tip.contains("git_ref"),
                "{name}"
            );
        }
        if let Some(tip) = post["description"].as_str() {
            assert!(
                tool["description"].as_str().unwrap().contains(tip),
                "{name}"
            );
        }
        for key in ["inputSchema", "outputSchema"] {
            assert_eq!(tool[key]["type"], "object");
            check_schema(&tool[key], false);
        }
        let mut args = match name {
            "commit_code_changes" => {
                json!({"mode":"create_branch","base_branch":"main","base_commit":base,"branch_name":"repodex/rest","commit_message":"Add tests","changes":[{"operation":"create_file","path":"src/test/java/PayTest.java","content":"class PayTest {}"}]})
            }
            "create_pull_request" => {
                json!({"source_branch":"repodex/rest","source_commit":run_git(&repo,&["rev-parse","repodex/rest"]),"target_branch":"main","title":"Test payment","reviewers":["alice"]})
            }
            "get_file_outline" | "read_code_segment" | "find_file_dependents" => {
                json!({"path":file,"git_ref":null})
            }
            "read_code_batch" => {
                json!({"items":[{"path":file,"start_line":null},{"path":"missing.java"}]})
            }
            "search_symbols" | "find_code_usages" => json!({"query":"charge","limit":null}),
            "get_code_diff" => json!({"head_ref":"pr:42","base_ref":"main"}),
            "list_repositories" => json!({"project_key":"PAY"}),
            "get_pull_request" => json!({"pr_id":42}),
            "add_pull_request_comment" => json!({"pr_id":42,"text":"Review","path":file,"line":20}),
            _ => json!({}),
        };
        if !matches!(name, "list_projects" | "list_repositories") {
            args["project_key"] = json!("PAY");
            args["repo_slug"] = json!("payment-gateway");
        }
        let (status, _, rest) = send_json(&app, "POST", uri, Some(args.clone()), None).await;
        assert_eq!(status, StatusCode::OK, "{name}: {rest}");
        let mut mcp_args = args.clone();
        if name == "commit_code_changes" {
            mcp_args["branch_name"] = json!("repodex/mcp");
            assert_eq!(
                rest["commit_sha"],
                run_git(&repo, &["rev-parse", "repodex/rest"])
            );
        }
        let (_,_,call) = send_mcp_json(&app,"POST",Some(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":mcp_args}})),Some("2025-06-18")).await;
        let result = &call["result"];
        assert_eq!(result["isError"], false, "{name}: {call}");
        if name == "commit_code_changes" {
            let mut expected = rest.clone();
            expected["branch_name"] = json!("repodex/mcp");
            expected["commit_sha"] = json!(run_git(&repo, &["rev-parse", "repodex/mcp"]));
            assert_eq!(result["structuredContent"], expected);
        } else {
            assert_eq!(result["structuredContent"], rest, "{name}");
        }
        if name == "create_pull_request" {
            let mut duplicate = args.clone();
            duplicate["title"] = json!("Duplicate");
            let (status, _, error) = send_json(&app, "POST", uri, Some(duplicate), None).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(error["error_code"], "PULL_REQUEST_ALREADY_EXISTS");
        }
        cases[name] = json!({"input":args,"output":rest});
    }
    assert_eq!(cases.as_object().unwrap().len(), tools.len());
    // CI runs Draft 2020-12 validation without adding a Rust runtime dependency.
    if let Some(path) = std::env::var_os("REPODEX_CONTRACTS") {
        std::fs::write(
            path,
            serde_json::to_vec(&json!({"tools":tools,"spec":spec,"cases":cases})).unwrap(),
        )
        .unwrap();
    }
}

#[tokio::test]
async fn write_discovery_matches_independent_switches() {
    for (comments, contribution, count) in [
        (false, false, 14),
        (true, false, 15),
        (false, true, 16),
        (true, true, 17),
    ] {
        let data = TempDir::new().unwrap();
        let mut cfg = test_config(data.path(), data.path());
        cfg.enable_write_tools = comments;
        cfg.enable_code_contribution = contribution;
        cfg.code_contribution_branch_prefix = "agents/".into();
        let app = build_router(AppState::new(cfg).unwrap());
        let (_, _, spec) = send_json(&app, "GET", "/openapi.json", None, None).await;
        let (_, _, list) = send_mcp_json(
            &app,
            "POST",
            Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})),
            Some("2025-06-18"),
        )
        .await;
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), count);
        for (name, path, on) in [
            ("add_pull_request_comment", "/v1/pr/comment", comments),
            ("commit_code_changes", "/v1/code/commit", contribution),
            ("create_pull_request", "/v1/pr/create", contribution),
        ] {
            assert_eq!(spec["paths"].get(path).is_some(), on);
            let tool = tools.iter().find(|t| t["name"] == name);
            assert_eq!(tool.is_some(), on);
            if !on {
                let (_,_,call)=send_mcp_json(&app,"POST",Some(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":{}}})),Some("2025-06-18")).await;
                assert!(call["error"].is_object(), "{call}");
            } else if name != "add_pull_request_comment" {
                assert!(tool.unwrap()["description"]
                    .as_str()
                    .unwrap()
                    .contains("agents/"));
            }
        }
        if !contribution {
            for (path, body) in [
                (
                    "/v1/code/commit",
                    json!({"project_key":"P","repo_slug":"r","mode":"append_commit","base_commit":"abc","branch_name":"main","commit_message":"hello","changes":[]}),
                ),
                (
                    "/v1/pr/create",
                    json!({"project_key":"P","repo_slug":"r","source_branch":"main","target_branch":"other","source_commit":"abc","title":"hello"}),
                ),
            ] {
                assert_eq!(
                    send_json(&app, "POST", path, Some(body), None).await.0,
                    StatusCode::FORBIDDEN
                );
            }
        }
    }
}

#[tokio::test]
async fn contributions_are_atomic_and_guard_branch_tips() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let repo = create_simple_upstream_repo(upstream.path(), "PAY", "gateway", "example");
    let mut cfg = test_config(upstream.path(), data.path());
    cfg.enable_code_contribution = true;
    let app = build_router(AppState::new(cfg).unwrap());
    let base = run_git(&repo, &["rev-parse", "main"]);
    let post = |body| send_json(&app, "POST", "/v1/code/commit", Some(body), None);
    let create = json!({"project_key":"PAY","repo_slug":"gateway","mode":"create_branch","base_commit":base,"base_branch":"main","branch_name":"repodex/test","commit_message":"add tests","changes":[
        {"operation":"create_file","path":"Pay.java","content":"class Pay {\n    int run(int x) { return x; }\n    int run(String x) { return 0; }\n}\n"},
        {"operation":"create_file","path":"data[1].xyz","content":"one\r\ntwo\r\nthree\r\n"}
    ]});
    let mut bad = create.clone();
    bad["branch_name"] = json!("main");
    assert_eq!(post(bad).await.0, StatusCode::FORBIDDEN);
    let (status, _, res) = post(create.clone()).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["syntax_checked"], json!(["Pay.java"]));
    assert_eq!(post(create).await.2["error_code"], "BRANCH_ALREADY_EXISTS");
    let first = run_git(&repo, &["rev-parse", "repodex/test"]);
    assert_eq!(res["commit_sha"], first);
    assert_eq!(
        run_git(&repo, &["log", "-1", "--format=%an|%ae|%cn|%ce", &first]),
        "Repodex Agent|repodex@localhost|Repodex Agent|repodex@localhost"
    );
    let append = json!({"project_key":"PAY","repo_slug":"gateway","mode":"append_commit","base_commit":first,"branch_name":"repodex/test","commit_message":"cover overload","changes":[
        {"operation":"replace_symbol","path":"Pay.java","symbol_name":"Pay.run(String)","content":"int run(String x) { return x.length(); }"},
        {"operation":"append_member","path":"Pay.java","symbol_name":"Pay","content":"void test() {}"},
        {"operation":"replace_text","path":"data[1].xyz","old_text":"one","new_text":"bir"},
        {"operation":"replace_lines","path":"data[1].xyz","start_line":3,"end_line":3,"content":"üç"}
    ]});
    for edit in [
        json!({"operation":"replace_symbol","path":"Pay.java","symbol_name":"Pay.run","content":"void run() {}"}),
        json!({"operation":"append_member","path":"Pay.java","symbol_name":"Pay","content":"int run(int x) { return 2; }"}),
        json!({"operation":"create_file","path":"README.md/conflict","content":"oops"}),
        json!({"operation":"create_file","path":"../bad","content":"oops"}),
        json!({"operation":"create_file","path":"x.json","content":"{"}),
        json!({"operation":"replace_text","path":"Pay.java","old_text":"int","new_text":"void"}),
        json!({"operation":"replace_text","path":"Pay.java","old_text":"class Pay","new_text":"class {"}),
        json!({"operation":"replace_text","path":"Pay.java","old_text":"class Pay","new_text":"class Pay"}),
    ] {
        let mut bad = append.clone();
        bad["changes"] = json!([{"operation":"create_file","path":"A.txt","content":"ok"},edit]);
        let (status, _, res) = post(bad).await;
        assert!(status.is_client_error(), "{edit}: {res}");
    }
    let mut overlap = append.clone();
    overlap["changes"][3]["start_line"] = json!(1);
    assert_eq!(post(overlap).await.2["error_code"], "OVERLAPPING_CHANGES");
    assert_eq!(run_git(&repo, &["rev-parse", "repodex/test"]), first);
    let (status, _, res) = post(append.clone()).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(
        post(append.clone()).await.2["error_code"],
        "BASE_COMMIT_CHANGED"
    );
    assert_eq!(run_git(&repo,&["show","repodex/test:Pay.java"]),"class Pay {\n    int run(int x) { return x; }\n    int run(String x) { return x.length(); }\n    void test() {}\n}");
    assert_eq!(
        run_git(&repo, &["show", "repodex/test:data[1].xyz"]),
        "bir\r\ntwo\r\nüç"
    );
    let race = |value| {
        let mut body = append.clone();
        body["base_commit"] = res["commit_sha"].clone();
        body["changes"] = json!([{"operation":"replace_text","path":"README.md","old_text":"example","new_text":value}]);
        post(body)
    };
    let (a, b) = tokio::join!(race("A"), race("B"));
    assert!(
        matches!(
            (a.0, b.0),
            (StatusCode::OK, StatusCode::CONFLICT) | (StatusCode::CONFLICT, StatusCode::OK)
        ),
        "{a:?} {b:?}"
    );
    assert_eq!(
        run_git(&repo, &["rev-parse", "repodex/test^"]),
        res["commit_sha"]
    );
    assert_eq!(run_git(&repo, &["rev-parse", "main"]), base);
}

#[cfg(unix)]
#[tokio::test]
async fn contribution_preserves_modes_and_rejects_symlinks_and_gitlinks() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let repo = create_simple_upstream_repo(upstream.path(), "PAY", "gateway", "example");
    let work = upstream.path().join("fixture");
    run_git(
        upstream.path(),
        &["clone", repo.to_str().unwrap(), "fixture"],
    );
    std::os::unix::fs::symlink("README.md", work.join("link")).unwrap();
    let sha = run_git(&work, &["rev-parse", "HEAD"]);
    run_git(&work, &["add", "link"]);
    run_git(&work, &["update-index", "--chmod=+x", "README.md"]);
    run_git(
        &work,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &sha,
            "module",
        ],
    );
    run_git(&work, &["commit", "-m", "modes"]);
    run_git(&work, &["push", "origin", "main"]);
    let mut cfg = test_config(upstream.path(), data.path());
    cfg.enable_code_contribution = true;
    let app = build_router(AppState::new(cfg).unwrap());
    let mut body = json!({"project_key":"PAY","repo_slug":"gateway","mode":"create_branch","base_commit":run_git(&repo,&["rev-parse","main"]),"base_branch":"main","branch_name":"repodex/test","commit_message":"edit","changes":[]});
    for path in ["link", "link/file", "module", "module/file"] {
        body["changes"] = json!([{"operation":"create_file","path":path,"content":"x"}]);
        let (status, _, result) =
            send_json(&app, "POST", "/v1/code/commit", Some(body.clone()), None).await;
        assert!(status.is_client_error(), "{path} {result}");
    }
    body["changes"] = json!([{"operation":"replace_text","path":"README.md","old_text":"example","new_text":"changed"}]);
    let (status, _, result) = send_json(&app, "POST", "/v1/code/commit", Some(body), None).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert!(run_git(&repo, &["ls-tree", "repodex/test", "README.md"]).starts_with("100755"));
}

#[cfg(unix)]
#[tokio::test]
async fn remote_hook_checks_configured_identity_and_hides_sensitive_output() {
    use std::os::unix::fs::PermissionsExt;
    let upstream = TempDir::new().unwrap();
    let repo = create_simple_upstream_repo(upstream.path(), "PAY", "gateway", "example");
    let hook = repo.join("hooks/pre-receive");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook,r#"#!/bin/sh
read old new ref
if [ "$(git log -1 --format='%an|%ae|%cn|%ce' "$new")" != "Example Bot|bot@example.org|Example Bot|bot@example.org" ]; then
  echo "Verify Committer rejected the update. private-hook-detail" >&2
  exit 1
fi
"#).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let body = json!({"project_key":"PAY","repo_slug":"gateway","mode":"create_branch","base_branch":"main","base_commit":run_git(&repo,&["rev-parse","main"]),"branch_name":"repodex/identity","commit_message":"add tests","changes":[{"operation":"create_file","path":"A.txt","content":"example"}]});
    for configured in [false, true] {
        let data = TempDir::new().unwrap();
        let mut cfg = test_config(upstream.path(), data.path());
        cfg.enable_code_contribution = true;
        if configured {
            cfg.git_user_name = "Example Bot".into();
            cfg.git_user_email = "bot@example.org".into();
        }
        let app = build_router(AppState::new(cfg).unwrap());
        let (status, _, res) =
            send_json(&app, "POST", "/v1/code/commit", Some(body.clone()), None).await;
        if configured {
            assert_eq!(status, StatusCode::OK, "{res}");
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{res}");
            assert_eq!(res["error_code"], "PUSH_REJECTED");
            assert!(
                res["message"].as_str().unwrap().contains("GIT_USER_EMAIL"),
                "{res}"
            );
            assert!(!res.to_string().contains("private-hook-detail"));
        }
    }
}

#[tokio::test]
async fn extended_languages_share_symbol_read_history_search_batch_and_diff() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let files = [
        (
            "Dao.java",
            "java",
            "Dao.find.SQL.SELECT[0]",
            r#"import org.springframework.jdbc.core.JdbcTemplate;
class Dao {
 JdbcTemplate db;
 void find() {
   db.execute("SELECT * FROM pay.users WHERE (");
   db.queryForList("SELECT * FROM pay.orders WHERE id = 42");
   db.execute("DELETE FROM pay.users WHERE (");
 }
 void unrelated() {}
}"#,
        ),
        (
            "a.go",
            "go",
            "GoAnswer",
            "package answer\nfunc GoAnswer() int { return 42 }\n",
        ),
        (
            "a.rs",
            "rust",
            "rust_answer",
            "fn rust_answer() -> i32 { 42 }\n",
        ),
        (
            "a.py",
            "python",
            "py_answer",
            "def py_answer():\n    return 42\n",
        ),
        (
            "a.js",
            "javascript",
            "jsAnswer",
            "function jsAnswer() { return 42; }\n",
        ),
        (
            "a.ts",
            "typescript",
            "tsAnswer",
            "function tsAnswer(): number { return 42; }\n",
        ),
        (
            "a.tsx",
            "tsx",
            "TsxAnswer",
            "function TsxAnswer() { return <div>42</div>; }\n",
        ),
        (
            "A.cs",
            "csharp",
            "Pay.A.Read",
            "namespace Pay;\nclass A {\n public int Read() => 42;\n}\n",
        ),
        (
            "B.kt",
            "kotlin",
            "pay.B.getCount",
            "package pay\nclass B {\n fun getCount() = 42\n}\n",
        ),
        (
            "app.yaml",
            "yaml",
            "server.ports[0].number",
            "server:\n  ports:\n    - number: 42\n",
        ),
        (
            "app.xml",
            "xml",
            "config.item[port]",
            "<config>\n<item id=\"port\">42</item>\n</config>\n",
        ),
        (
            "db.sql",
            "sql",
            "pay.users.age",
            "CREATE TABLE pay.users (\n age INT DEFAULT 42\n);\n",
        ),
        (
            "updates.sql",
            "sql",
            "pay.users.UPDATE[0]",
            "UPDATE pay.users\nSET age = 1\nWHERE age = 42;\n",
        ),
        (
            "report.sql",
            "sql",
            "pay.users.SELECT[0]",
            "WITH picked AS (SELECT * FROM pay.users)\nSELECT * FROM picked\nWHERE age > 42;\n",
        ),
        (
            "archive.sql",
            "sql",
            "audit.users.INSERT[0]",
            "INSERT INTO audit.users(age)\nSELECT age FROM pay.users WHERE age = 42;\n",
        ),
        (
            "remove.sql",
            "sql",
            "other.users.DELETE[0]",
            "DELETE FROM other.users\nWHERE age = 42;\n",
        ),
    ];
    run_git(work.path(), &["init", "-b", "main"]);
    for val in ["41", "42"] {
        for (path, _, _, source) in files {
            write_repo_file(work.path(), path, &source.replace("42", val));
        }
        run_git(work.path(), &["add", "."]);
        run_git(work.path(), &["commit", "-m", val]);
    }
    let sha = run_git(work.path(), &["rev-parse", "HEAD"]);
    run_git(
        upstream.path(),
        &[
            "clone",
            "--bare",
            work.path().to_str().unwrap(),
            "scm/PAY/demo.git",
        ],
    );
    let app = build_router(AppState::new(test_config(upstream.path(), data.path())).unwrap());
    let call = async |op: &str, mut args: Value| {
        args["project_key"] = json!("PAY");
        args["repo_slug"] = json!("demo");
        let (status, _, result) =
            send_json(&app, "POST", &format!("/v1/code/{op}"), Some(args), None).await;
        assert_eq!(status, StatusCode::OK, "{op}: {result}");
        result
    };
    let diff = call("diff", json!({"head_ref":sha,"context_lines":0})).await;
    let java = call("outline", json!({"path":"Dao.java"})).await;
    assert!(java.to_string().contains("Dao.unrelated"));
    assert!(!java.to_string().contains("pay.users"));
    let jdbc = call("dependents", json!({"query":"pay.orders"})).await;
    assert_eq!(
        jdbc["dependents"][0]["matched_imports"],
        json!(["JDBC READ SELECT pay.orders Dao.find.SQL.SELECT[0]"]),
        "{jdbc}"
    );
    let deps = call("dependents", json!({"path":"db.sql"})).await;
    assert_eq!(deps["matched_tokens"], json!(["pay.users"]));
    assert_eq!(deps["total_dependents"], 3, "{deps}");
    assert_eq!(
        deps["dependents"][2]["matched_imports"],
        json!(["WRITE UPDATE pay.users pay.users.UPDATE[0]"])
    );
    let by_query = call(
        "dependents",
        json!({"query":"PAY.USERS","path_glob":"**/*.sql"}),
    )
    .await;
    assert_eq!(deps["dependents"], by_query["dependents"]);
    let all = call(
        "dependents",
        json!({"query":"users","path_glob":"**/*.sql"}),
    )
    .await;
    assert_eq!(all["total_dependents"], 4, "{all}");
    let aliases = call("dependents", json!({"query":"picked"})).await;
    assert_eq!(aliases["total_dependents"], 0);
    let mut items = vec![];
    for (path, lang, name, _) in files {
        let args = json!({"path":path,"symbol_name":name});
        let outline = call("outline", json!({"path":path})).await;
        assert_eq!(outline["language"], lang);
        assert!(outline.to_string().contains(name), "{outline}");
        let search = call("symbols", json!({"query":name,"match_mode":"exact"})).await;
        assert_eq!(search["matches"][0]["qualified_name"], name, "{search}");
        assert!(call("read", args.clone()).await["content"]
            .as_str()
            .unwrap()
            .contains("42"));
        assert_eq!(call("history", args.clone()).await["symbol_matched"], name);
        let file = diff["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == path)
            .unwrap();
        assert!(
            file["affected_symbols"].to_string().contains(name),
            "{file}"
        );
        items.push(args);
    }
    let batch = call("read_batch", json!({"items":items})).await;
    assert!(
        batch["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["ok"] == true),
        "{batch}"
    );
}

#[tokio::test]
async fn persistence_dependencies_and_source_ranges_follow_the_requested_commit() {
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    run_git(work.path(), &["init", "-b", "main"]);
    write_repo_file(
        work.path(),
        "User.java",
        r#"package pay;
@jakarta.persistence.Entity @jakarta.persistence.Table(name="users",schema="pay")
class User { @Id Long id; }"#,
    );
    write_repo_file(
        work.path(),
        "Repo.java",
        r#"package pay;
interface Repo {
 @Query("select p from Purchase p join fetch p.customer where p.id > 1")
 Object find();
}"#,
    );
    write_repo_file(
        work.path(),
        "schema.sql",
        "CREATE TABLE pay.orders (id INT);",
    );
    write_repo_file(work.path(), "report.sql", "SELECT * FROM pay.orders;");
    write_repo_file(work.path(), "Use.java", "import pay.Order; class Use {}");
    let mut commits = Vec::new();
    for table in ["orders", "archived"] {
        write_repo_file(
            work.path(),
            "Order.java",
            &format!(
                r#"package pay;
import jakarta.persistence.*;
@Entity(name="Purchase") @Table(schema="pay",name="{table}")
class Order {{
 @Id @Column(name="order_id") Long id;
 @ManyToOne User customer;
}}"#
            ),
        );
        write_repo_file(
            work.path(),
            "Native.java",
            &format!(
                r#"interface Native {{
 @Query(value = """
 SELECT * FROM pay.{table}
 WHERE id = :id
 """, nativeQuery = true)
 Object read(long id);
}}"#
            ),
        );
        run_git(work.path(), &["add", "."]);
        run_git(work.path(), &["commit", "-m", table]);
        commits.push(run_git(work.path(), &["rev-parse", "HEAD"]));
    }
    run_git(
        upstream.path(),
        &[
            "clone",
            "--bare",
            work.path().to_str().unwrap(),
            "scm/PAY/demo.git",
        ],
    );
    let app = build_router(AppState::new(test_config(upstream.path(), data.path())).unwrap());
    let call = async |op: &str, mut args: Value| {
        args["project_key"] = json!("PAY");
        args["repo_slug"] = json!("demo");
        let (status, _, result) =
            send_json(&app, "POST", &format!("/v1/code/{op}"), Some(args), None).await;
        assert_eq!(status, StatusCode::OK, "{op}: {result}");
        result
    };
    for i in [0, 1, 0] {
        let dep = call(
            "dependents",
            json!({"path":"schema.sql","git_ref":commits[i]}),
        )
        .await;
        assert_eq!(dep["total_dependents"], if i == 0 { 4 } else { 1 }, "{dep}");
        assert_eq!(
            dep.to_string().contains("READ JPQL Purchase -> pay.orders"),
            i == 0,
            "{dep}"
        );
        let join = call(
            "dependents",
            json!({"query":"pay.users","git_ref":commits[i],"path_glob":"Repo.java"}),
        )
        .await;
        assert_eq!(join["total_dependents"], 1, "{join}");
    }
    let reverse = call(
        "dependents",
        json!({"path":"Order.java","git_ref":commits[0]}),
    )
    .await;
    for path in [
        "Use.java",
        "schema.sql",
        "report.sql",
        "Native.java",
        "Repo.java",
    ] {
        assert!(reverse.to_string().contains(path), "{path}: {reverse}");
    }
    let col = call(
        "dependents",
        json!({"query":"pay.orders.order_id","git_ref":commits[0]}),
    )
    .await;
    assert_eq!(col["total_dependents"], 2, "{col}");
    assert!(col.to_string().contains("JPQL PROPERTY Purchase.id"));
    let name = "Native.read.SQL.SELECT[0]";
    let args = json!({"path":"Native.java","symbol_name":name});
    let search = call("symbols", json!({"query":name,"match_mode":"exact"})).await;
    assert_eq!(search["total_matches"], 1, "{search}");
    let read = call("read", args.clone()).await;
    assert!(read["content"].as_str().unwrap().contains("pay.archived"));
    let batch=call("read_batch",json!({"items":[args.clone(),{"path":"Repo.java","symbol_name":"Repo.find.JPQL.SELECT[0]"}]})).await;
    assert!(
        batch["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["ok"] == true),
        "{batch}"
    );
    let hist = call("history", args).await;
    assert_eq!(hist["symbol_matched"], name);
    let diff = call("diff", json!({"head_ref":commits[1],"context_lines":0})).await;
    let native = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "Native.java")
        .unwrap();
    assert_eq!(native["affected_symbols"], json!(["Native.read", name]));
}

#[tokio::test]
async fn spring_discovery_returns_readable_selectors_and_keys_without_values() {
    let work = TempDir::new().unwrap();
    let upstream = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    run_git(work.path(), &["init", "-b", "main"]);
    for (path,source) in [
      ("Controller.java",r#"package pay;
import org.springframework.web.bind.annotation.*;
import org.springframework.beans.factory.annotation.Value;
import org.springframework.transaction.annotation.Transactional;
@RestController @RequestMapping("/api/orders")
class Controller {
 @Value("${payment.retry-count:secret}") int retry;
 Controller(Payment p){}
 @GetMapping("/{id}") @Transactional
 String find(long id){return "found";}
 @PostMapping String find(String id){return id;}
}"#),
      ("Payment.java","package pay; interface Payment {}"),
      ("Impl.java","package pay; import org.springframework.stereotype.Service; @Service class Impl implements Payment {}"),
      ("Settings.java",r#"import org.springframework.boot.context.properties.ConfigurationProperties;
@ConfigurationProperties(prefix="payment") class Settings { int retryCount; }"#),
      ("application.yml","payment:\n  retry-count: secret\n"),
      ("application-prod.properties","payment.retry-count=secret\n"),
      ("Dao.java",r#"package pay; import org.springframework.jdbc.core.JdbcTemplate;
class Dao { JdbcTemplate db; void run(){db.queryForList(Queries.FIND);} }"#)
    ] {write_repo_file(work.path(),path,source)}
    let mut commits = Vec::new();
    for t in ["orders", "archive"] {
        write_repo_file(
            work.path(),
            "Queries.java",
            &format!(
                r#"package pay; class Queries {{ public static final String FIND="SELECT status FROM pay.{t}"; }}"#
            ),
        );
        run_git(work.path(), &["add", "."]);
        run_git(work.path(), &["commit", "-m", t]);
        commits.push(run_git(work.path(), &["rev-parse", "HEAD"]));
    }
    run_git(
        upstream.path(),
        &[
            "clone",
            "--bare",
            work.path().to_str().unwrap(),
            "scm/PAY/demo.git",
        ],
    );
    let app = build_router(AppState::new(test_config(upstream.path(), data.path())).unwrap());
    let call = async |op: &str, mut args: Value| {
        args["project_key"] = json!("PAY");
        args["repo_slug"] = json!("demo");
        let (status, _, value) =
            send_json(&app, "POST", &format!("/v1/code/{op}"), Some(args), None).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        value
    };
    for query in ["GET /api/orders/{id}", "/api/orders/{id}", "@Transactional"] {
        let hit = call(
            "symbols",
            json!({"query":query,"kinds":["method"],"match_mode":"exact"}),
        )
        .await;
        assert_eq!(hit["total_matches"], 1, "{hit}");
        let sym = &hit["matches"][0];
        assert_eq!(sym["qualified_name"], "Controller.find(long)");
        let read=call("read",json!({"path":sym["path"],"symbol_name":sym["qualified_name"],"git_ref":hit["resolved_commit"]})).await;
        assert!(read["content"].as_str().unwrap().contains("found"));
    }
    let deps = call("dependents", json!({"path":"Payment.java"})).await;
    assert_eq!(deps["total_dependents"], 2, "{deps}");
    assert!(deps
        .to_string()
        .contains("INJECT Payment Controller.Controller"));
    let keys = call("dependents", json!({"query":"payment.retry-count"})).await;
    assert_eq!(keys["total_dependents"], 4, "{keys}");
    assert!(!keys.to_string().contains("secret"));
    let values = call("symbols", json!({"query":"@Value"})).await;
    assert_eq!(values["total_matches"], 1);
    assert!(!values.to_string().contains("secret"));
    for i in [0, 1, 0] {
        let sql = call(
            "dependents",
            json!({"query":"pay.orders.status","path_glob":"Dao.java","git_ref":commits[i]}),
        )
        .await;
        assert_eq!(sql["total_dependents"], 1 - i, "{sql}");
    }
}
