"""Compare compact REST response bytes and o200k_base tokens against v1.6.0."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from urllib.request import Request, urlopen

import tiktoken


def fixture(root):
    def git(*args):
        env = dict(os.environ, GIT_AUTHOR_DATE="2025-01-01T00:00:00Z",
                   GIT_COMMITTER_DATE="2025-01-01T00:00:00Z")
        return subprocess.check_output(["git", *args], cwd=root, env=env).decode().strip()

    git("init", "-q", "-b", "main")
    for n in range(300):
        methods = "".join(
            f' @GetMapping("/items/{i}") String item{i}() {{ return "{n}-{i}"; }}\n'
            for i in range(8)
        )
        (root / f"Api{n}.java").write_text(
            'import org.springframework.web.bind.annotation.*;\n'
            f'@RestController @RequestMapping("/api/orders/{n}")\n'
            f'class Api{n} {{\n{methods}}}\n'
        )
    (root / "Dao.java").write_text(
        'import org.springframework.jdbc.core.JdbcTemplate;\n'
        'class Dao {\n JdbcTemplate db;\n'
        ' void run(){\n  db.queryForList("SELECT id FROM pay.orders");\n'
        '  db.queryForList("SELECT id FROM pay.users");\n }\n}\n'
    )
    git("add", ".")
    git("-c", "user.name=Benchmark", "-c", "user.email=test@example.invalid",
        "commit", "-qm", "fixture")
    git("clone", "-q", "--bare", ".", "scm/BENCH/demo.git")
    return git("rev-parse", "HEAD")


def compare(binary, root, sha, current, codec):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = str(sock.getsockname()[1])
    base = "http://127.0.0.1:" + port
    payloads = []

    def call(op, **args):
        args.update(project_key="BENCH", repo_slug="demo", git_ref=sha)
        req = Request(base + "/v1/code/" + op, json.dumps(args).encode(),
                      {"Content-Type": "application/json"})
        with urlopen(req, timeout=30) as res:
            body = res.read()
        payloads.append(body)
        result = json.loads(body)
        assert result["resolved_commit"] == sha and not result.get("truncated")
        return result

    def report(label):
        print(json.dumps(dict(binary=binary, task=label, calls=len(payloads),
                              bytes=sum(map(len, payloads)),
                              tokens=sum(len(codec.encode_ordinary(p.decode())) for p in payloads))))
        payloads.clear()

    env = dict(PATH=os.environ["PATH"], HOME=str(root), REPODEX_HOST="127.0.0.1",
               GIT_BASE_URL=str(root), REPODEX_PORT=port, RUST_LOG="error")
    with tempfile.TemporaryDirectory(dir=root) as data:
        server = subprocess.Popen([binary], env=dict(env, DATA_DIR=data))
        try:
            for _ in range(100):
                try:
                    with urlopen(base + "/healthz", timeout=1):
                        break
                except OSError:
                    time.sleep(.05)
            call("symbols", query="Api247.item4", match_mode="exact")
            report("control")
            if current:
                result = call("symbols", query="GET /api/orders/247/items/4", match_mode="exact")
                assert result["total_matches"] == 1
                hit = result["matches"][0]
                path, selector = hit["path"], hit["qualified_name"]
            else:
                result = call("usages", query="/api/orders/247", scope_filter="all", context_lines=0)
                assert result["total_matches"] == 1
                path = result["usages"][0]["path"]
                methods = call("outline", path=path)["symbols"][0]["children"]
                selector, = [m["qualified_name"] for m in methods if "/items/4" in m["signature"]]
            route = call("read", path=path, symbol_name=selector)["content"]
            assert "247-4" in route
            report("endpoint")
            dep, = call("dependents", query="pay.orders")["dependents"]
            size = payloads[-1]
            print(json.dumps(dict(binary=binary, task="dependency_only", calls=1,
                                  bytes=len(size), tokens=len(codec.encode_ordinary(size.decode())))))
            if current:
                selector = dep["matched_imports"][0].split()[-1]
            else:
                members = call("outline", path=dep["path"])["symbols"][0]["children"]
                selector, = [m["qualified_name"] for m in members
                             if m["kind"] == "function" and "pay.orders" in m["signature"]]
            sql = call("read", path=dep["path"], symbol_name=selector)["content"]
            assert "pay.orders" in sql and "pay.users" not in sql
            report("query")
            return route, sql
        finally:
            server.terminate()
            server.wait(timeout=10)


if __name__ == "__main__":
    _, baseline, candidate = sys.argv
    encoding = tiktoken.get_encoding("o200k_base")
    with tempfile.TemporaryDirectory() as tmp:
        workspace = Path(tmp)
        commit = fixture(workspace)
        before = compare(baseline, workspace, commit, False, encoding)
        after = compare(candidate, workspace, commit, True, encoding)
        assert before == after
