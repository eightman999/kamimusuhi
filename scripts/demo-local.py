#!/usr/bin/env python3
"""Exercise the real resident and runtime against a loopback fixture.

Only Cargo may need the network to fetch locked dependencies. No API keys,
existing individuals, user configuration or external model servers are used.
"""
import argparse
import contextlib
import hashlib
import http.client
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
MODEL = "local-fixture"
FIRST = "本棚のラベルは薄明色です。"
ANSWER = "本棚のラベルを確認しました。"
SECOND = "本棚のラベルをもう一度確認してください。"
OTHER = "別の会話を始めます。"
RECALL = "履歴には「薄明色」と書かれています。"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


class Fixture(BaseHTTPRequestHandler):
    """Stateless. Only the history present in this HTTP request counts."""

    def log_message(self, *args):
        pass

    def reply(self, body, status=200):
        raw = json.dumps(body, ensure_ascii=False).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        if self.path == "/v1/models":
            self.reply({"object": "list", "data": [{"object": "model", "id": MODEL}]})
        else:
            self.reply({"error": "unexpected path"}, 404)

    def do_POST(self):
        if self.path == "/v1/kamimusuhi/talk":
            # CLI negative control, separate from the real resident.
            self.rfile.read(int(self.headers["Content-Length"]))
            self.reply({"error": "intake_unavailable", "task_id": "tabc12x",
                        "dispatched": False, "detail": "operator-only fixture"}, 503)
            return
        if self.path != "/v1/chat/completions" or self.headers.get("Authorization"):
            self.reply({"error": "unexpected request"}, 400)
            return
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if data.get("model") != MODEL:
            self.reply({"error": "wrong model"}, 400)
            return
        messages = data["messages"]
        prompt = messages[-1]["content"]
        workspace = messages[1]["content"] if len(messages) > 1 else ""
        _, separator, remainder = workspace.partition("[CONVERSATION_HISTORY]\n")
        history = json.loads(remainder.splitlines()[0]) if separator else []
        texts = [item["text"] for item in history]
        if OTHER in prompt:
            isolated = not history and all(FIRST not in m["content"] for m in messages)
            text = "別の会話です。" if isolated else "mixed subjects"
        elif SECOND in prompt:
            text = RECALL if texts == [FIRST, ANSWER] and all(
                item.get("evidence_id") for item in history
            ) else "missing history"
        elif FIRST in prompt:
            text = ANSWER
        elif prompt == "proxy-check":
            text = "proxy-ok"
        else:
            text = "これはローカルの動作確認用の固定応答です。"
        self.reply({
            "object": "chat.completion", "id": "fixture", "model": MODEL,
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": text}}],
            "usage": {"prompt_tokens": 50, "completion_tokens": 12, "total_tokens": 62},
        })


def build():
    subprocess.run(["cargo", "build", "--locked", "-p", "kamimusuhi-resident",
                    "-p", "kamimusuhi-runtime", "--bin", "kamimusuhi", "--bin",
                    "kamimusuhi-runtime"], cwd=REPO, check=True)
    meta = subprocess.check_output(["cargo", "metadata", "--locked", "--no-deps",
                                    "--format-version", "1"], cwd=REPO)
    return Path(json.loads(meta)["target_directory"]) / "debug"


def request(port, path, payload=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        data = None if payload is None else json.dumps(payload).encode()
        conn.request("GET" if data is None else "POST", path, data,
                     {"Content-Type": "application/json"})
        response = conn.getresponse()
        body = response.read()
        return response.status, json.loads(body)
    finally:
        conn.close()


@contextlib.contextmanager
def serve(cmd, env, port, epoch):
    with subprocess.Popen(cmd, env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.DEVNULL) as child:
        try:
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                require(child.poll() is None, "resident exited before startup")
                try:
                    code, body = request(port, "/status")
                    if code == 200 and body["routing"]["active_primary"] == "local":
                        require(body["node"]["boot_epoch"] == epoch, "wrong boot epoch")
                        break
                except OSError:
                    pass
                time.sleep(0.08)
            else:
                raise RuntimeError("resident or fixture did not become ready")
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill()


def fingerprint(paths):
    return [hashlib.sha256(path.read_bytes()).digest() for path in paths]


def continuity(run, runtime, directory):
    """Test the original two-process handoff independently of resident chat."""
    def scenario(phase, resource, seed):
        return json.loads(run(runtime, "demo-continuity", "--dir", directory, "--phase",
                              phase, "--resource", resource, "--seed", seed))

    initial = json.loads(run(runtime, "init", "--dir", directory, "--resource", "fake-a",
                             "--seed", "1"))
    a = scenario("first", "fake-a", "10")
    b = scenario("resume", "fake-b", "20")
    require(initial["individual_id"] == a["individual_id"] == b["individual_id"]
            and a["boot_id"] != b["boot_id"], "continuity demo identity mismatch")
    require(a["proposal"]["activated"] and b["head_before"] == b["head_after"]
            and a["head_after"]["commit_id"] == b["head_before"]["commit_id"]
            and b["writer_epoch"] > a["writer_epoch"], "invalid continuity handoff")
    require(a["relationship"] == b["relationship"] and b["relationship"][0]["evidence_refs"]
            and b["library"]["chunk_id"] == a["library"]["chunk_id"]
            and b["library"]["hit_count"] and not b["library"]["imported_now"]
            and a["resource"]["implementation"] == "fake-a"
            and b["resource"]["implementation"] == "fake-b", "missing durable evidence")
    print("PASS  New process, same commit, relationship evidence and Library, Fake A → B",
          flush=True)


def exercise(binaries, home, provider_port, interactive, ui):
    # Keep test commands independent of an operator's home, URL discovery,
    # credential files and provider overrides.
    env = {
        "HOME": str(home), "USER": "demo", "PATH": os.defpath,
        "KAMIMUSUHI_NO_CLIENT_CREDENTIALS": "1",
    }
    cli = binaries / "kamimusuhi"
    runtime = binaries / "kamimusuhi-runtime"
    root = home / "demo 個体"
    config = root / "config/resident.json"
    individual = root / "runtime/individual"
    with contextlib.closing(socket.socket()) as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]

    def run(*cmd, code=0):
        result = subprocess.run(cmd, env=env, timeout=45, capture_output=True)
        if result.returncode != code:
            # No headers, conversation text or raw child diagnostics in the log.
            raise RuntimeError(f"{cmd[1]} exited {result.returncode}, expected {code}")
        return result.stdout

    def command(name, *args, code=0):
        return json.loads(run(cli, name, "--config", config, "--json", *args, code=code))

    def inspect():
        return json.loads(run(runtime, "inspect", "--dir", individual))

    continuity(run, runtime, home / "handoff")
    create = [cli, "setup", "--root", root, "--model", MODEL, "--port", str(port),
              "--provider-port", str(provider_port), "--json"]
    require(command("doctor", code=1)["ok"] is False, "missing config accepted")
    run(*create, "--port", "0", code=64)
    run(cli, "setup", "--root", root, "--model", MODEL, "--port", "11434", code=64)
    run(cli, "talk", "--config", config, "--model", MODEL, "unused", code=64)
    run(cli, "approve", "--config", config, "unused", "extra", code=64)
    failed = json.loads(run(cli, "talk", "--url", f"http://127.0.0.1:{provider_port}",
                            "--json", "receipt-check", code=1))
    require(failed == {"error": "intake_unavailable", "http_status": 503,
                       "task_id": "tabc12x", "dispatched": False},
            "failed turn lost its receipt or exposed operator diagnostics")
    require(not root.exists(), "invalid preflight created state")
    created = json.loads(run(*create))
    baseline = inspect()
    require(baseline["individual_id"] == created["individual_id"], "new identity mismatch")
    files = [config] + [individual / name for name in (
        "kamimusuhi.sqlite", "runtime.json", "identity-manifest.json", "trace.jsonl")]
    before = fingerprint(files)
    run(*create, code=64)
    report = command("doctor")
    require(report["ok"] and all(c["state"] == "pass" for c in report["checks"]), "doctor failed")
    changed = json.loads(config.read_bytes())
    changed["tiers"][0]["model"] = "unreviewed-model"
    alternative = home / "changed.json"
    alternative.write_text(json.dumps(changed), encoding="utf-8")
    review = json.loads(run(cli, "doctor", "--config", alternative, "--json", code=1))
    require(any(c["name"] == "identity" and c["state"] == "fail"
                for c in review["checks"]), "unreviewed model accepted")
    require(before == fingerprint(files), "existing data modified during preflight")
    print("PASS  Fresh setup, overwrite refusal, read-only doctor and identity change detection", flush=True)

    start = [cli, "serve", "--config", config]
    with serve(start, env, port, 1):
        run(*start, code=64)
        alternate_listener = json.loads(config.read_bytes())
        alternate_listener["node"]["listen"] = "127.0.0.1:0"
        alternative.write_text(json.dumps(alternate_listener), encoding="utf-8")
        run(cli, "serve", "--config", alternative, code=64)
        require((root / "current_state/boot_epoch").read_text() == "1", "duplicate boot recorded")
        require(command("status")["routing"]["active_primary"] == "local", "local tier missing")
        require(command("approvals") == {"approvals": []}, "expected a fresh approval board")
        run(cli, "task", "--config", config, "submit", "node.ping", "[]", code=64)
        run(cli, "talk", "--config", config, "--subject", "all", FIRST, code=64)
        for body in ({"subject": "all", "message": FIRST}, {"message": "あ" * 2731}):
            require(request(port, "/v1/kamimusuhi/talk", body)[0] == 400,
                    "reserved subject or oversize message accepted")
        for endpoint in ("talk", "history", "memory"):
            code, _ = request(port, "/v1/kamimusuhi/" + endpoint, {"subject": None, "message": FIRST})
            require(code == 400, "invalid subject accepted")
        trace = individual / "trace.jsonl"
        trace_before = fingerprint([trace])
        code, memory = request(port, "/v1/kamimusuhi/memory", {"subject": "reader"})
        require(code == 200 and memory["individual_id"] == created["individual_id"]
                and trace_before == fingerprint([trace]), "memory polling altered the trace")
        code, feed = request(port, "/v1/feed")
        require(code == 200 and feed["manual_only"] and feed["next_scheduled"] is None,
                "unexpected scheduled generation")
        proxy = command("ask", "proxy-check")
        require(proxy["choices"][0]["message"]["content"] == "proxy-ok", "proxy failed")
        print("PASS  Resident health and OpenAI-compatible proxy", flush=True)
        first = command("talk", "--subject", "reader", FIRST)
        require(first["response"] == ANSWER and first["individual_id"] == created["individual_id"],
                "first turn failed")
        require(first["route"]["tier"] == "local", "missing route attribution")
        require(first["history_saved"] and first["task_id"] and first["history_messages"] == 0,
                "invalid first turn receipt")
        code, history = request(port, "/v1/kamimusuhi/history", {"subject": "reader"})
        require(code == 200 and not history["partial"] and
                [t["kind"] for t in history["turns"]] == ["answered"] and
                history["turns"][0]["task_id"] == first["task_id"],
                "intake and answer were not folded")
        print("PASS  Individual replied and journaled one answer", flush=True)

    # Rehearse a stopped-node restore in this temporary directory only.
    # Absolute paths keep pointing at the original location. The backup
    # remains inert, with no second writer and no changes to its declarations.
    backup = home / "cold-backup"
    root.rename(backup)
    shutil.copytree(backup, root, symlinks=True)
    require(command("doctor")["ok"], "restored snapshot failed offline checks")
    require(inspect()["individual_id"] == created["individual_id"], "wrong restored identity")
    print("PASS  Stopped-node restore to a fresh directory at the same path", flush=True)

    # A new process receives only the existing config path. The HTTP fixture
    # has no transcript and answers the second question only with evidence.
    with serve(start, env, port, 2) as child:
        other = command("talk", "--subject", "visitor", OTHER)
        require(other["response"] == "別の会話です。", "subject history was mixed")
        second = command("talk", "--subject", "reader", SECOND)
        require(second["response"] == RECALL and second["history_messages"] == 2
                and second["history_saved"], "previous evidence missing after restart")
        require(first["turn_id"] != second["turn_id"] and
                first["individual_id"] == second["individual_id"], "turn identity mismatch")
        code, history = request(port, "/v1/kamimusuhi/history", {"subject": "reader"})
        require(code == 200 and [t["message"] for t in history["turns"]] == [FIRST, SECOND],
                "incorrect history after restart")
        after = inspect()
        require(after["root_commit_id"] == baseline["root_commit_id"] and
                after["individual_id"] == baseline["individual_id"], "lineage changed")
        require(command("doctor")["ok"], "post-restart checks failed")
        print("PASS  Restart, same individual and root, evidence-backed history, separate subject", flush=True)
        if ui:
            from check_local_ui import check_ui
            check_ui(port)
        if interactive:
            print(f"Local fixture → http://127.0.0.1:{port}/  (Ctrl+C to stop and remove demo data)", flush=True)
            raise RuntimeError(f"resident exited unexpectedly ({child.wait()})")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, help="use already built binaries")
    parser.add_argument("--interactive", action="store_true", help="keep the temporary UI open")
    parser.add_argument("--ui", action="store_true", help="also exercise the UI with optional Playwright")
    args = parser.parse_args()
    binaries = args.bin_dir.resolve() if args.bin_dir else build()
    with tempfile.TemporaryDirectory(prefix="kami-demo-") as tmp, \
            ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as provider:
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        try:
            exercise(binaries, Path(tmp), provider.server_port, args.interactive, args.ui)
        finally:
            provider.shutdown()
    print("PASS  Temporary local demo complete. No live model was evaluated.")


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(130)
