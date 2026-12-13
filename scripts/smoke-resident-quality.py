"""Loopback smoke for resident → dialogue host → provider worker → two fixture models.

Build kamimusuhi and kamimusuhi-runtime first. All state (including the
reviewed test identity) lives in a fresh temporary directory. No credentials
or environment settings from an operator's real node are read.
"""

import argparse
import json
import os
import socket
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.request import Request, ProxyHandler, build_opener

BIND = "127.0.0.1"
OPENER = build_opener(ProxyHandler({}))


def api(base, path, data=None, *, expected=200):
    raw = json.dumps(data).encode() if data is not None else None
    request = Request(base + path, data=raw, headers={"Content-Type": "application/json"})
    try:
        response = OPENER.open(request, timeout=60)
    except HTTPError as error:
        response = error
    with response:
        body = json.load(response)
        if response.status != expected:
            raise RuntimeError(f"{path}: unexpected status {response.status}")
        return body


def answer(questions, grade):
    answers = {}
    for key, question in questions.items():
        labels = question["criteria"]
        choices = ["SPEAK", "NONE", "candidate-0", "SUPPORTED", "CONSISTENT",
                   "MET", "ACCEPT", "NOT_USED", "IRRELEVANT"]
        value = next((v for v in choices if v in labels), next(iter(labels)))
        if key.startswith("task_fit_") and grade == "repair":
            value = "UNMET"
        if key.startswith("response_gate_") and grade == "reject":
            value = "REJECT"
        answers[key] = {
            "type": "choice", "choice": value, "confidence": 1.0,
            "probabilities": {label: float(label == value) for label in labels},
        }
    return json.dumps({"answers": answers})


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def out(self, obj):
        response = json.dumps(obj).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(response)))
        self.end_headers()
        self.wfile.write(response)

    def do_GET(self):
        self.out({"data": [{"id": "model-1"}, {"id": "model-2"}]})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert "X-Kamimusuhi-Stage" not in self.headers
        assert "X-Kamimusuhi-Turn" not in self.headers
        assert "route_attempt" not in body
        model = body["model"]
        if model == "model-2":
            time.sleep(0.06)
        try:
            questions = json.loads(body["messages"][-1]["content"]).get("questions")
        except (AttributeError, TypeError, ValueError):
            questions = None
        if questions and "response_candidate" in questions and self.server.grade == "outage":
            self.send_error(503)
            return
        if questions:
            reply = answer(questions, self.server.grade)
            if "response_candidate" in questions:
                self.server.grade = "pass"
        else:
            self.server.count += 1
            reply = f"澪のローカルテストです。メッセージを受け取りました。({self.server.count})"
        self.out({"model": model, "choices": [
            {"message": {"role": "assistant", "content": reply}, "finish_reason": "stop"}
        ]})


def smoke(base, fixture):
    # Give both tiers a real successful completion sample. The second one
    # is deliberately slower, so selecting it later is evidence of reranking.
    for tier in ["local1", "local2"]:
        api(base, "/v1/chat/completions", {
            "model": tier, "messages": [{"role": "user", "content": "fixture warmup"}],
        })
    for index in range(5):
        fixture.grade = "repair" if index < 3 else "pass"
        reply = api(base, "/v1/kamimusuhi/talk", {
            "subject": "test", "message": f"{index}回目のローカルテストです。",
        })
        routes = reply["routes"]
        print("turn", index, [(r["stage"], r["tier"], r["quality_bps"], r["selection_reason"]) for r in routes])
        assert [r["stage"] for r in routes] == (["decision", "generation", "evaluation"]
                                               + (["generation", "evaluation"] if index < 3 else []))
        assert reply["route"]["stage"] == "generation" and reply["route"]["selected"]
        assert reply["route"]["quality_bps"] == 10000
        assert all(r["quality_bps"] is None for r in routes if r["stage"] != "generation")
        if index < 3:
            assert routes[1]["quality_bps"] == 0 and not routes[1]["selected"]
        if index == 2:
            assert reply["route"]["selection_reason"] == "generation_quality"
            assert reply["route"]["tier"] == "local2"
    history = api(base, "/v1/kamimusuhi/history", {"subject": "test"})
    assert len(history["turns"]) == 5 and history["turns"][-1]["routes"] == reply["routes"]
    fixture.grade = "reject"
    before = fixture.count
    refused = api(base, "/v1/kamimusuhi/talk", {
        "subject": "test", "message": "評価却下のテストです。",
    }, expected=502)
    assert refused["error"] == "gate_refused" and fixture.count == before + 1
    assert refused["routes"][1]["quality_bps"] == 0 and "response" not in refused
    # Both model endpoints fail at evaluation. The runtime's local
    # compatibility gate can deliver, but this is not a measured pass.
    fixture.grade = "outage"
    ungraded = api(base, "/v1/kamimusuhi/talk", {
        "subject": "fallback", "message": "評価停止のテストです。",
    })
    assert ungraded["route"]["selected"] and ungraded["route"]["quality_bps"] is None
    assert not ungraded["route"]["quality_recorded"]
    assert ungraded["routes"][-1]["stage"] == "evaluation" and not ungraded["routes"][-1]["ok"]
    print("PASS: quality routing, repair, refusal, missing evaluation and history")


def run(args, root, fixture):
    runtime = (args.bin_dir / "kamimusuhi-runtime").resolve()
    resident = (args.bin_dir / "kamimusuhi").resolve()
    env = {"PATH": os.defpath, "KAMIMUSUHI_PROVIDER_WORKER": str(runtime)}
    with socket.socket() as sock:
        sock.bind((BIND, args.port))
        port = sock.getsockname()[1]
    base = f"http://{BIND}:{port}"
    individual = root / "individual"

    def runtime_command(command, *flags):
        proc = subprocess.run([runtime, command, "--dir", individual, *flags],
                              capture_output=True, env=env, timeout=60)
        if proc.returncode:
            raise RuntimeError(f"fixture {command} failed")
        return json.loads(proc.stdout)

    runtime_command("init")
    path = individual / "runtime.json"
    cfg = json.loads(path.read_text())
    cfg["persona"].update(backend="openai-compatible", provider={
        "backend_id": "00000000000000000000000000001000", "base_url": base + "/v1",
        "locality": "local_host", "model": "kamimusuhi", "timeout_ms": 5000,
    })
    cfg["decision"] = "persona_api"
    path.write_text(json.dumps(cfg))
    conf = root / "resident.json"
    conf.write_text(json.dumps({
        "node": {"id": "fixture", "role": "continuity", "listen": f"{BIND}:{port}"},
        "paths": {"root": str(root)},
        "dialogue": {"runtime_binary": str(runtime), "dir": str(individual)},
        "tiers": [
            {"name": f"local{i}", "billing": "local", "base_url": f"http://{BIND}:{fixture.server_port}/v1",
             "model": f"model-{i}", "privacy_ok_for_private_memory": True, "node_local": True}
            for i in [1, 2]
        ],
    }))
    with subprocess.Popen([resident, "serve", "--config", conf], env=env,
                          stdout=subprocess.DEVNULL) as child:
        try:
            for _ in range(500):
                if child.poll() is not None:
                    raise RuntimeError("fixture resident exited during startup")
                try:
                    ctx = api(base, "/v1/identity-context")
                    break
                except URLError:
                    time.sleep(0.02)
            else:
                raise RuntimeError("fixture resident did not start")
            env["KAMIMUSUHI_IDENTITY_DECLARATIONS"] = json.dumps(ctx)
            status = runtime_command("identity-status")
            if status["state"] == "accept_required":
                status = runtime_command("identity-accept", "--review-token", status["review_token"])
            assert status["state"] == "continue"
            if args.serve:
                print(f"Fixture ready: {base} (Ctrl+C to stop)", flush=True)
                child.wait()
            else:
                smoke(base, fixture)
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait(5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=Path("target/debug"))
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument("--serve", action="store_true", help="Keep the fixture alive for a client test")
    options = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="km-routing-") as tmp, ThreadingHTTPServer((BIND, 0), Fixture) as server:
            server.grade = "pass"
            server.count = 0
            threading.Thread(target=server.serve_forever, daemon=True).start()
            run(options, Path(tmp), server)
    except KeyboardInterrupt:
        pass
