#!/usr/bin/env python3
"""Compare two resident binaries with identical loopback provider fixtures."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener


class Provider(ThreadingHTTPServer):
    request_queue_size = 64
    daemon_threads = False

    def __init__(self, model, *, listed=None, delay=0, concurrent=None, silent=False):
        self.model = model
        self.listed = model if listed is None else listed
        self.delay = delay
        self.concurrent = concurrent
        self.silent = silent
        self.lock = threading.Lock()
        self.calls = self.active = self.rejected = 0
        super().__init__(("127.0.0.1", 0), Handler)

    def tier(self, name, **overrides):
        return dict(
            {"name": name, "billing": "subscription", "model": self.model,
             "base_url": f"http://127.0.0.1:{self.server_port}/v1", "timeout_secs": 1,
             "probe_interval_secs": 60},
            **overrides,
        )


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def reply(self, status, body):
        wire = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(wire)))
        self.end_headers()
        self.wfile.write(wire)

    def do_GET(self):
        assert self.path == "/v1/models", self.path
        self.reply(200, {"data": [{"id": self.server.listed}]})

    def do_POST(self):
        assert self.path == "/v1/chat/completions", self.path
        self.rfile.read(int(self.headers["Content-Length"]))
        provider = self.server
        with provider.lock:
            provider.calls += 1
            if provider.concurrent is not None and provider.active >= provider.concurrent:
                provider.rejected += 1
                over_capacity = True
            else:
                over_capacity = False
                provider.active += 1
        if over_capacity:
            self.reply(429, {"error": "fixture capacity"})
            return
        try:
            time.sleep(provider.delay)
        finally:
            with provider.lock:
                provider.active -= 1
        if not provider.silent:
            self.reply(200, {"model": provider.listed,
                             "choices": [{"message": {"content": provider.listed}}]})


@contextmanager
def provider(*args, **kwargs):
    with Provider(*args, **kwargs) as server:
        worker = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02})
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


def request(url, path, data=None):
    headers = {"Content-Type": "application/json"}
    body = None if data is None else json.dumps(data).encode()
    opener = build_opener(ProxyHandler({}))
    try:
        response = opener.open(Request(url + path, data=body, headers=headers), timeout=8)
    except HTTPError as error:
        response = error
    with response:
        return response.code, json.load(response)


@contextmanager
def resident(binary, tiers):
    with tempfile.TemporaryDirectory(prefix="kamimusuhi-routing-bench-") as directory:
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        path = Path(directory) / "resident.json"
        path.write_text(json.dumps({
            "node": {"id": "routing-bench", "role": "cognition", "listen": f"127.0.0.1:{port}",
                     "token_env": "ROUTING_FIXTURE_UNUSED_AUTH"},
            "paths": {"root": directory}, "tiers": tiers,
            "routing": {"log_conversations": False},
        }))
        url = f"http://127.0.0.1:{port}"
        with subprocess.Popen(
            [binary, "serve", "--config", path], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
            env={"PATH": os.defpath, "KAMIMUSUHI_NODE_TOKEN": "routing-bench-fixture"},
        ) as child:
            try:
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline and child.poll() is None:
                    try:
                        status, body = request(url, "/status")
                        probes = body.get("routing", {}).get("tiers", {})
                        if status == 200 and all(probes.get(t["name"], {}).get("checked_at") for t in tiers):
                            break
                    except URLError:
                        pass
                    time.sleep(0.02)
                else:
                    raise RuntimeError(f"resident did not probe its fixtures: {binary}")
                yield url
            finally:
                if child.poll() is None:
                    child.terminate()
                    try:
                        child.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        child.kill()
                        child.wait()


def chat(url, model="auto"):
    started = time.perf_counter()
    status, result = request(url, "/v1/chat/completions", {
        "model": model, "messages": [{"role": "user", "content": "Routing fixture"}],
    })
    return status, result.get("kamimusuhi_route", {}).get("tier"), (time.perf_counter() - started) * 1000


def summarize(results):
    latencies = sorted(row[2] for row in results)
    return {"requests": len(results), "successful": sum(row[0] == 200 for row in results),
            "p95_ms": round(latencies[math.ceil(len(latencies) * 0.95) - 1], 1)}


def benchmark(binary):
    with provider("configured-model", listed="other") as missing, provider("answer") as good:
        with resident(binary, [missing.tier("primary", prefer_lanes=["FAST_CHAT"]), good.tier("backup")]) as url:
            catalog = summarize([chat(url) for _ in range(32)])
        catalog["wrong_model_calls"] = missing.calls
        catalog["compatible_model_calls"] = good.calls

    def burst(force_hai):
        with provider("primary", delay=0.05, concurrent=1) as hai, provider("backup") as good:
            tier = hai.tier("hai", prefer_lanes=["FAST_CHAT"], timeout_secs=4)
            with resident(binary, [tier, good.tier("backup")]) as url:
                concurrent = 16
                barrier = threading.Barrier(concurrent)

                def turn(_):
                    barrier.wait(timeout=5)
                    return chat(url, "hai" if force_hai else "auto")

                with ThreadPoolExecutor(max_workers=concurrent) as pool:
                    results = list(pool.map(turn, range(concurrent)))
            return dict(summarize(results), upstream_429=hai.rejected,
                        preferred_calls=hai.calls, fallback_calls=good.calls)

    with ExitStack() as stack:
        silent = [stack.enter_context(provider(f"silent-{i}", delay=1.2, silent=True)) for i in range(3)]
        good = stack.enter_context(provider("backup"))
        tiers = [server.tier(f"silent-{i}") for i, server in enumerate(silent)] + [good.tier("backup")]
        with resident(binary, tiers) as url:
            status, tier, elapsed_ms = chat(url)
            deadline = {"status": status, "tier": tier, "elapsed_ms": round(elapsed_ms, 1)}

    return {"catalog": catalog, "capacity_with_alternative": burst(False),
            "capacity_forced": burst(True), "fallback_deadline": deadline}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before", type=Path, required=True)
    parser.add_argument("--after", type=Path, required=True)
    args = parser.parse_args()
    result = {name: benchmark(binary.resolve()) for name, binary in vars(args).items()}
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
