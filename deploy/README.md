# Kubernetes & OpenShift Deployment Manifests

These manifests are designed to run out of the box on both standard **Kubernetes** and **OpenShift** (`restricted-v2` Security Context Constraint).

## Files

- `configmap.yaml` — Non-secret runtime configuration (`GIT_BASE_URL`, disk budget, sync TTL, etc.).
- `secret.example.yaml` — Template for `GIT_AUTH_TOKEN` and optional `API_AUTH_TOKEN`.
- `deployment.yaml` — Stateless `Deployment` with `readOnlyRootFilesystem: true`, `runAsNonRoot: true`, `capabilities.drop: ["ALL"]`, `emptyDir` cache volume, and `/healthz` probes (no hardcoded `runAsUser` so OpenShift's arbitrary UID assignment works cleanly).
- `service.yaml` — Internal `ClusterIP` service on port `8080`.
- `route.yaml` — Optional OpenShift `Route` with edge TLS termination.

## Quick Deploy

```bash
# 1. Edit configmap.yaml with your GIT_BASE_URL (e.g. Bitbucket DC URL)
# 2. Create the secret (do not commit real tokens!)
oc create secret generic repodex-secrets \
  --from-literal=GIT_AUTH_TOKEN="your-readonly-pat" \
  --from-literal=API_AUTH_TOKEN="optional-api-bearer-token"

# 3. Apply manifests (replace `oc` with `kubectl` on vanilla Kubernetes)
oc apply -f deploy/configmap.yaml
oc apply -f deploy/deployment.yaml
oc apply -f deploy/service.yaml

# 4. (Optional, OpenShift only) Expose externally via TLS Route
oc apply -f deploy/route.yaml
```

## Gateway registration and upgrades

The manifest pins the v1.1.1 multi-architecture image. After rollout check `/healthz`, configure the gateway upstream with the service URL ending in `/mcp` and provide the configured Bearer token. Refresh discovery and check for 14 tools by default. ENABLE_WRITE_TOOLS adds PR comments. ENABLE_CODE_CONTRIBUTION adds commit/push and PR creation. Restrict credentials and callers before enabling writes. CODE_CONTRIBUTION_BRANCH_PREFIX defaults to repodex/ and is shared by all callers.

For REST imports fetch `/openapi.json` with the same authorization. Use OpenAPI 3.1 schema semantics for annotations next to local references. Each replica needs a separate writable cache directory. The in-process locks do not coordinate shared volumes.

## Contribution identity and writable Git home

For repositories enforcing committer identity, set `GIT_USER_NAME` and `GIT_USER_EMAIL` in the ConfigMap to the service account display name and email associated with the push token. Restart the deployment after updating the ConfigMap. Inspect the author and committer on the next pushed commit.

The image and deployment set `HOME=/tmp/repodex-home`. Repodex creates this directory on startup under the existing writable `/tmp` volume. Keep the root filesystem read-only. Custom manifests must provide a writable `/tmp` and avoid overriding HOME with `/`. Manual `git config --global` changes live only for the pod lifetime. The application passes commit identity directly to Git, so `git config --global --list` does not show these environment settings.
