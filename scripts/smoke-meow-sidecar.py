#!/usr/bin/env python3
"""Exercise the Meow sidecar with a disposable profile and loopback traffic only."""

import argparse
import base64
import http.client
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Fixture(BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"meow-verge-loopback"
        if self.path == "/provider":
            body = json.dumps({"proxies": [{
                "name": "Fixture node", "type": "socks5", "server": "127.0.0.1", "port": self.server.server_port,
            }]}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args):
        pass


def free_ports():
    with socket.socket() as first, socket.socket() as second:
        first.bind(("127.0.0.1", 0))
        second.bind(("127.0.0.1", 0))
        return first.getsockname()[1], second.getsockname()[1]


class UnixConnection(http.client.HTTPConnection):
    def __init__(self, path, timeout):
        super().__init__("localhost", timeout=timeout)
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(os.fspath(self.path))


def exercise(binary, transport):
    control, mixed = free_ports()
    secret = secrets.token_urlsafe(24)
    with tempfile.TemporaryDirectory(prefix="meow-verge-smoke-") as directory, ThreadingHTTPServer(
        ("127.0.0.1", 0), Fixture
    ) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        profile_dir = Path(directory)
        config = profile_dir / "config.yaml"
        log = profile_dir / "core.log"
        fixture = f"http://127.0.0.1:{server.server_port}"
        profile = {
            "mixed-port": mixed,
            "allow-lan": False,
            "bind-address": "127.0.0.1",
            "external-controller": f"127.0.0.1:{control}",
            "mode": "rule",
            "log-level": "info",
            "tun": {"enable": False},
            "proxy-providers": {
                "Local": {"type": "http", "url": f"{fixture}/provider", "path": "provider.yaml"}
            },
            "proxy-groups": [{"name": "Choice", "type": "select", "proxies": ["DIRECT", "REJECT"]}],
            "rules": ["IP-CIDR,127.0.0.0/8,Choice,no-resolve", "MATCH,REJECT"],
        }
        token_path = profile_dir / "controller-secret"
        with os.fdopen(os.open(token_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as token_file:
            token_file.write(secret)
        cmd = [str(binary), "-d", directory, "-f", str(config), "--secret-file", str(token_path)]
        unix_path = profile_dir / "controller.sock" if transport == "unix" else None
        if unix_path is not None:
            cmd += ["--ext-ctl-unix", str(unix_path)]
        else:
            cmd += ["--ext-ctl", profile["external-controller"]]
        config.write_text(json.dumps(profile), encoding="utf-8")

        def controller_connection(timeout):
            if unix_path is not None:
                return UnixConnection(unix_path, timeout)
            return http.client.HTTPConnection("127.0.0.1", control, timeout=timeout)
        env = os.environ.copy()
        env.pop("CLASH_HOME_DIR", None)
        check = subprocess.run([*cmd, "-t"], env=env, capture_output=True, text=True, timeout=25)
        if check.returncode != 0:
            raise RuntimeError(f"profile validation failed: {check.stdout}{check.stderr}".replace(secret, "[redacted]"))

        def request(method, path, want, body=None, authenticated=True):
            headers = {"Content-Type": "application/json"}
            if authenticated:
                headers["Authorization"] = f"Bearer {secret}"
            with_response = controller_connection(timeout=5)
            try:
                with_response.request(method, path, None if body is None else json.dumps(body), headers)
                response = with_response.getresponse()
                data = response.read()
                if response.status != want:
                    raise AssertionError(f"{method} {path}: HTTP {response.status}; expected {want}: {data!r}")
                return json.loads(data) if response.status == 200 and data else None
            finally:
                with_response.close()

        def websocket_snapshot(path, authenticated=True):
            connection = controller_connection(timeout=5)
            connection.connect()
            key = base64.b64encode(secrets.token_bytes(16)).decode()
            if authenticated:
                path += f"?token={secret}"
            try:
                connection.sock.sendall(
                    (f"GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\n"
                     f"Upgrade: websocket\r\nSec-WebSocket-Key: {key}\r\n"
                     "Sec-WebSocket-Version: 13\r\n\r\n").encode()
                )
                with connection.sock.makefile("rb") as frame:
                    status = frame.readline().split()
                    assert status[1] == (b"101" if authenticated else b"401"), status
                    if not authenticated:
                        return None
                    while frame.readline().strip():
                        pass
                    header = frame.read(2)
                    assert header and header[0] == 0x81 and not header[1] & 0x80, header
                    length = header[1]
                    if length == 126:
                        length = int.from_bytes(frame.read(2), "big")
                    elif length == 127:
                        length = int.from_bytes(frame.read(8), "big")
                    assert length < 1_048_576
                    return json.loads(frame.read(length))
            finally:
                connection.close()

        with log.open("wb") as log_output:
            process = subprocess.Popen(cmd, env=env, stdout=log_output, stderr=subprocess.STDOUT)
            try:
                deadline = time.monotonic() + 20
                while True:
                    try:
                        version = request("GET", "/version", 200)
                        break
                    except OSError:
                        if process.poll() is not None or time.monotonic() >= deadline:
                            raise RuntimeError("Meow controller never became ready") from None
                        time.sleep(0.1)
                assert version["meta"] is True and version.get("version"), version
                request("GET", "/version", 401, authenticated=False)
                websocket_snapshot("/traffic", authenticated=False)
                ws_traffic = websocket_snapshot("/traffic")
                assert {"up", "down", "upTotal", "downTotal"} <= ws_traffic.keys(), ws_traffic
                assert "Choice" in request("GET", "/group", 200)["proxies"]
                request("PUT", "/proxies/Choice", 204, {"name": "REJECT"})
                assert request("GET", "/proxies/Choice", 200)["now"] == "REJECT"
                request("PUT", "/proxies/Choice", 204, {"name": "DIRECT"})
                assert request("GET", "/proxies/Choice", 200)["now"] == "DIRECT"
                request("PUT", "/providers/proxies/Local", 204)
                providers = request("GET", "/providers/proxies", 200)["providers"]
                assert any(p["name"] == "Fixture node" for p in providers["Local"]["proxies"]), providers["Local"]
                assert request("GET", "/rules", 200)["rules"]
                request("PATCH", "/configs", 204, {"mode": "direct"})
                assert request("GET", "/configs", 200)["mode"].lower() == "direct"
                request("PATCH", "/configs", 204, {"mode": "rule"})
                stream = controller_connection(timeout=7)
                try:
                    stream.request("GET", "/traffic", headers={"Authorization": f"Bearer {secret}"})
                    traffic = stream.getresponse()
                    assert traffic.status == 200
                    baseline = json.loads(traffic.readline())
                    through = http.client.HTTPConnection("127.0.0.1", mixed, timeout=5)
                    try:
                        through.request("GET", f"{fixture}/target")
                        response = through.getresponse()
                        assert response.status == 200 and response.read() == b"meow-verge-loopback"
                    finally:
                        through.close()
                    for _ in range(5):
                        sample = json.loads(traffic.readline())
                        if sample["downTotal"] > baseline["downTotal"]:
                            break
                    else:
                        raise AssertionError("proxied loopback traffic did not increase downTotal")
                finally:
                    stream.close()
                profile["proxy-groups"][0]["name"] = "Reloaded"
                profile["rules"][0] = "IP-CIDR,127.0.0.0/8,Reloaded,no-resolve"
                config.write_text(json.dumps(profile), encoding="utf-8")
                request("PUT", "/configs?force=true", 204, {"path": str(config)})
                proxies = request("GET", "/proxies", 200)["proxies"]
                assert "Reloaded" in proxies and "Choice" not in proxies
                request("GET", "/version", 401, authenticated=False)
                print(f"Meow {version['version']} ({transport}): validation, auth, select, provider refresh, "
                      "rule query, live mode, mixed proxy, HTTP/WebSocket traffic and full reload passed")
            except Exception:
                print(log.read_text(encoding="utf-8", errors="replace").replace(secret, "[redacted]"))
                raise
            finally:
                if process.poll() is None:
                    process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)
                server.shutdown()
                worker.join(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("meow", type=Path, help="path to the actual bundled Meow sidecar")
    parser.add_argument("--controller", choices=("http", "unix"), default="http")
    args = parser.parse_args()
    exercise(args.meow.resolve(strict=True), args.controller)
