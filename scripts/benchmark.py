"""Compare local release binaries against one ephemeral Git upstream (Python 3.10+)."""
import json
import os
from pathlib import Path
import socket
import statistics
import subprocess
import sys
import tempfile
import time
from urllib.request import urlopen, Request


def fixture(root, mixed=False, sql=False, persistence=False, jdbc=False):
    work = root / "work"
    work.mkdir()

    def git(*args):
        return subprocess.check_output(["git", *args], cwd=work).decode().strip()

    git("init", "-q", "-b", "main")
    git("config", "user.email", "bench@example.invalid")
    git("config", "user.name", "Benchmark")
    for n in range(1500):
        (work / f"File{n}.java").write_text(
            f"class File{n} {{\n" +
            "".join(f" int get{i}() {{ return {n}; }}\n" for i in range(12)) + "}\n"
        )
    # Optional mixed workload adds 300 unique files in each new grammar.
    if mixed:
        for n in range(300):
            for ext, body in (
                ("cs", f"namespace Pay; class Service{n} {{ public int Read() => {n}; }}"),
                ("kt", f"package pay\nclass Service{n} {{ fun read() = {n}\n}}\n"),
                ("yaml", f"app{n}:\n  ports: [80, 443]\n"),
                ("xml", f'<project><item id="item{n}"/></project>'),
                ("sql", f"CREATE TABLE t{n} (id INT, name TEXT);"),
            ):
                (work / f"mixed{n}.{ext}").write_text(body)
    if persistence:
        (work / "Order.java").write_text(
            '@Entity @Table(schema="pay", name="orders") class Order { @Id long id; }'
        )
        for n in range(300):
            (work / f"Repo{n}.java").write_text(
                f'interface Repo{n} {{\n'
                ' @Query("select o from Order o where o.id = :id") Object find(long id);\n'
                ' @NativeQuery("SELECT * FROM pay.orders WHERE id = ?1") Object read(long id);\n}'
            )
    if jdbc:
        for n in range(300):
            (work / f"Dao{n}.java").write_text(
                'import org.springframework.jdbc.core.JdbcTemplate;\n'
                f'class Dao{n} {{ JdbcTemplate db; void run(long id) {{\n'
                ' String sql = "SELECT * FROM pay.orders WHERE id = ?";\n'
                ' db.queryForList(sql, id);\n'
                ' db.execute("DELETE FROM broken WHERE (");\n'
                ' db.update("UPDATE pay.orders SET processed = 1 WHERE id = ?", id);\n'
                '} }'
            )
    if sql:
        for n in range(300):
            (work / f"report{n}.sql").write_text(
                f"WITH q AS (SELECT id FROM pay.orders WHERE id > {n}) "
                "SELECT * FROM q JOIN pay.users u ON q.id=u.id;\n"
                f"UPDATE pay.orders SET status='ok' WHERE id={n};\n"
                f"INSERT INTO audit.events SELECT * FROM pay.orders WHERE id={n};\n"
            )
        (work / "bulk.sql").write_text("INSERT INTO codes VALUES (1);\n" * 5000)
    (work / "large.txt").write_text("first line\n" * 50000)
    git("add", ".")
    git("commit", "-qm", "base")
    (work / "large.txt").write_text("replacement\n" * 50000)
    git("commit", "-qam", "head")
    remote = root / "scm" / "BENCH" / "demo.git"
    remote.parent.mkdir(parents=True)
    git("clone", "--quiet", "--no-local", "--bare", ".", str(remote))
    return git("rev-parse", "HEAD")


def run(binary, root, sha, sql=False, persistence=False, jdbc=False):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(PATH=os.environ["PATH"], HOME=str(root), REPODEX_HOST="127.0.0.1",
               REPODEX_PORT=str(port), GIT_BASE_URL=str(root), RUST_LOG="error")
    base = f"http://127.0.0.1:{port}"
    common = dict(project_key="BENCH", repo_slug="demo", git_ref=sha)

    def request(route, **params):
        args = {**common, **params}
        if route == "diff":
            args.pop("git_ref")
        req = Request(base + "/v1/code/" + route, json.dumps(args).encode(),
                      {"Content-Type": "application/json"})
        start = time.perf_counter()
        with urlopen(req, timeout=60) as response:
            result = json.load(response)
        elapsed = 1000 * (time.perf_counter() - start)
        assert result.get("resolved_commit", result.get("head_commit")) == sha
        if route == "symbols":
            assert result["total_matches"] == 18000
        if route == "dependents":
            assert result["total_dependents"] == 300, result
        if route == "usages":
            assert result["total_matches"] == 1
        if route == "read_batch":
            assert all(item["ok"] for item in result["results"])
        return elapsed

    with tempfile.TemporaryDirectory(dir=root) as data:
        proc = subprocess.Popen([binary], env=dict(env, DATA_DIR=data, MAX_FILE_BYTES="1048576"))
        try:
            for _ in range(100):
                try:
                    with urlopen(base + "/healthz", timeout=2):
                        break
                except OSError:
                    time.sleep(.05)
            request("outline", path="large.txt")  # exclude initial clone
            timings = {"cold_symbols": request("symbols", query="get", limit=20)}
            for path, args in [
                ("symbols", dict(query="get", limit=20)),
                ("usages", dict(query="File1478", scope_filter="code_only")),
                ("diff", dict(head_ref=sha, include_patch=False)),
                ("read_batch", dict(items=[dict(path="large.txt", start_line=i*2000+1,
                                               end_line=i*2000+10) for i in range(20)])),
            ]:
                timings[path] = statistics.median(request(path, **args) for _ in range(9))
            if sql:
                timings["sql_dependents"] = statistics.median(
                    request("dependents", query="pay.orders", path_glob="**/*.sql")
                    for _ in range(9)
                )
            if persistence:
                timings["java_dependents"] = statistics.median(
                    request("dependents", query="pay.orders", path_glob="Repo*.java")
                    for _ in range(9)
                )
            if jdbc:
                timings["jdbc_dependents"] = statistics.median(
                    request("dependents", query="pay.orders", path_glob="Dao*.java")
                    for _ in range(9)
                )
            # Resident memory after the workload, excluding exited Git children.
            timings["resident_kib"] = int(subprocess.check_output(
                ["ps", "-o", "rss=", "-p", str(proc.pid)]))
            return timings
        finally:
            proc.terminate()
            proc.wait(timeout=10)


if __name__ == "__main__":
    binaries = [arg for arg in sys.argv[1:] if arg not in ("--mixed", "--sql", "--persistence", "--jdbc")]
    if not binaries:
        sys.exit("Usage: python3 scripts/benchmark.py [--mixed] [--sql] [--persistence] [--jdbc] BINARY [BINARY ...]")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        sql = "--sql" in sys.argv
        persistence = "--persistence" in sys.argv
        jdbc = "--jdbc" in sys.argv
        sha = fixture(root, mixed="--mixed" in sys.argv, sql=sql, persistence=persistence, jdbc=jdbc)
        for iteration in range(5):
            for binary in binaries[::1 if iteration % 2 == 0 else -1]:
                print(json.dumps({"binary": binary, **run(binary, root, sha, sql, persistence, jdbc)}), flush=True)
