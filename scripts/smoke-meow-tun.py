#!/usr/bin/env python3
"""Exercise real Meow Linux TUN data-plane I/O in a fresh network namespace."""

import argparse
import contextlib
import http.client
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import socket
import socketserver
import stat
import subprocess
import sys
import tempfile
import threading
import time


DEVICE = "mvr-smoke"
DESTINATION = "198.18.0.42"
DESTINATION_PORT = 18080
TARGET = f"{DESTINATION}:{DESTINATION_PORT}"
REQUEST = b"GET /tunnel-proof HTTP/1.1"
TOKEN = b"mvr-private-tun-path"
PARENT_MARKER = "MVR_TUN_SMOKE_PARENT"


def namespace():
    return os.stat("/proc/self/ns/net")


def ip(*args, check=True):
    return subprocess.run(
        ["ip", *args], capture_output=True, text=True, check=check, timeout=5
    )


def ip_json(*args):
    return json.loads(ip("-j", *args).stdout)


def link():
    return next((item for item in ip_json("-d", "-s", "link", "show") if item["ifname"] == DEVICE), None)


def packet_counts(record):
    stats = record.get("stats64") or record["stats"]
    return (stats["rx"]["packets"], stats["tx"]["packets"])


class Connector(socketserver.StreamRequestHandler):
    def handle(self):
        self.connection.settimeout(4)
        if self.rfile.readline(256).strip() != f"CONNECT {TARGET} HTTP/1.1".encode():
            return
        while self.rfile.readline(1024).strip():
            pass
        self.wfile.write(b"HTTP/1.1 200 Connection established\r\n\r\n")
        self.wfile.flush()
        if self.rfile.readline(256).strip() != REQUEST:
            return
        while self.rfile.readline(1024).strip():
            pass
        self.server.hits.append(TARGET)
        self.wfile.write(
            b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: "
            + str(len(TOKEN)).encode()
            + b"\r\n\r\n"
            + TOKEN
        )
        self.wfile.flush()


class Fixture(socketserver.ThreadingTCPServer):
    daemon_threads = True

    def __init__(self):
        self.hits = []
        super().__init__(("127.0.0.1", 0), Connector)


def direct_request():
    # No HTTP proxy argument, DNS, or proxy-aware client. The kernel must
    # send this socket's synthetic destination to the namespace's TUN.
    with socket.create_connection((DESTINATION, DESTINATION_PORT), timeout=2) as stream:
        stream.sendall(REQUEST + b"\r\nHost: " + TARGET.encode() + b"\r\nConnection: close\r\n\r\n")
        response = http.client.HTTPResponse(stream)
        response.begin()
        if response.status != 200:
            raise AssertionError(f"sink returned unexpected HTTP {response.status}")
        return response.read(512)


def require_blocked(phase):
    try:
        body = direct_request()
    except OSError:
        # Includes RemoteDisconnected: a REJECT may close before headers.
        return
    raise AssertionError(f"{phase}: synthetic destination unexpectedly answered {body!r}")


def controller_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


@contextlib.contextmanager
def run_core(binary, sink, enabled):
    port = controller_port()
    secret = secrets.token_urlsafe(24)
    with tempfile.TemporaryDirectory(prefix="mvr-tun-smoke-") as directory:
        root = Path(directory)
        profile = root / "config.yaml"
        token = root / "controller-secret"
        log = root / "core.log"
        profile.write_text(
            json.dumps(
                {
                    "allow-lan": False,
                    "log-level": "debug",
                    "mode": "rule",
                    "ipv6": False,
                    "dns": {"enable": False},
                    "tun": {
                        "enable": enabled,
                        "device": DEVICE,
                        "stack": "gvisor",
                        "auto-route": False,
                        "auto-detect-interface": False,
                        "dns-hijack": [],
                    },
                    "proxies": [
                        {"name": "Sink", "type": "http", "server": "127.0.0.1", "port": sink}
                    ],
                    "proxy-groups": [
                        {"name": "Proof", "type": "select", "proxies": ["REJECT", "Sink"]}
                    ],
                    "rules": [f"IP-CIDR,{DESTINATION}/32,Proof,no-resolve", "MATCH,REJECT"],
                }
            ),
            encoding="utf-8",
        )
        with os.fdopen(os.open(token, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as stream:
            stream.write(secret)
        env = {
            key: value for key, value in os.environ.items()
            if not key.casefold().endswith("_proxy") and key != "CLASH_HOME_DIR"
        }
        cmd = [
            str(binary), "-d", str(root), "-f", str(profile), "--secret-file", str(token),
            "--ext-ctl", f"127.0.0.1:{port}",
        ]

        def request(method, path, status, body=None):
            connection = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
            try:
                connection.request(
                    method, path, None if body is None else json.dumps(body),
                    {"Authorization": f"Bearer {secret}", "Content-Type": "application/json"},
                )
                response = connection.getresponse()
                payload = response.read(1024 * 1024)
                if response.status != status:
                    raise AssertionError(f"{method} {path}: expected HTTP {status}, got {response.status}")
                return json.loads(payload) if payload else None
            finally:
                connection.close()

        with log.open("wb") as output:
            process = subprocess.Popen(cmd, env=env, stdout=output, stderr=subprocess.STDOUT)
            try:
                deadline = time.monotonic() + 15
                while True:
                    try:
                        version = request("GET", "/version", 200)
                        break
                    except OSError:
                        if process.poll() is not None or time.monotonic() >= deadline:
                            raise RuntimeError("isolated Meow controller did not become ready") from None
                        time.sleep(0.05)
                if not version.get("meta") or not version.get("version"):
                    raise AssertionError("incorrect authenticated controller version")
                yield request, process
                if process.poll() is not None:
                    raise RuntimeError(f"Meow exited during smoke: {process.returncode}")
            except BaseException:
                print(log.read_text(errors="replace")[-8192:].replace(secret, "[redacted]"), file=sys.stderr)
                raise
            finally:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)


def exercise(binary):
    marker = os.environ.pop(PARENT_MARKER, None)
    if marker is None:
        raise RuntimeError("private namespace receipt missing")
    parent_pid, parent_fd = (int(value) for value in marker.split(":"))
    try:
        parent_net = os.fstat(parent_fd)
    finally:
        os.close(parent_fd)
    here = namespace()
    if parent_pid != os.getppid() or (here.st_dev, here.st_ino) == (parent_net.st_dev, parent_net.st_ino):
        raise RuntimeError("refusing to operate outside the newly isolated network namespace")
    initial = ip_json("link", "show")
    if [device["ifname"] for device in initial] != ["lo"]:
        raise RuntimeError("refusing a namespace that already contains a non-loopback interface")
    ip("link", "set", "lo", "up")

    with Fixture() as fixture:
        worker = threading.Thread(target=fixture.serve_forever, daemon=True)
        worker.start()
        try:
            with run_core(binary, fixture.server_address[1], False) as (request, _):
                if request("GET", "/configs", 200)["tun"]["enable"] or link() is not None:
                    raise AssertionError("TUN-disabled Meow activated its TUN device")
                require_blocked("TUN disabled")
                if fixture.hits:
                    raise AssertionError("disabled TUN reached the synthetic sink")

            with run_core(binary, fixture.server_address[1], True) as (request, process):
                deadline = time.monotonic() + 10
                while (current := link()) is None:
                    if time.monotonic() >= deadline or process.poll() is not None:
                        raise RuntimeError("authenticated Meow never created the real TUN device")
                    time.sleep(0.05)
                if not request("GET", "/configs", 200)["tun"]["enable"]:
                    raise AssertionError("controller did not report enabled TUN")
                if current.get("linkinfo", {}).get("info_kind") != "tun" or "UP" not in current["flags"]:
                    raise AssertionError(f"expected an active kernel TUN interface: {current}")
                # No default route or external network. Only this one synthetic
                # destination can enter TUN, and Meow routes it to loopback.
                ip("route", "replace", f"{DESTINATION}/32", "dev", DEVICE)
                if ip_json("route", "get", DESTINATION)[0].get("dev") != DEVICE:
                    raise AssertionError("synthetic destination did not route through the TUN device")
                request("PUT", "/proxies/Proof", 204, {"name": "REJECT"})
                require_blocked("TUN active but route rejected")
                if fixture.hits:
                    raise AssertionError("REJECT leaked traffic to the fixture")
                request("PUT", "/proxies/Proof", 204, {"name": "Sink"})
                before = packet_counts(link())
                if direct_request() != TOKEN or fixture.hits != [TARGET]:
                    raise AssertionError("TUN traffic did not reach the controlled sink exactly once")
                after = packet_counts(link())
                if not all(new > old for old, new in zip(before, after, strict=True)):
                    raise AssertionError(f"kernel TUN did not carry bidirectional packets: {before} → {after}")
            if link() is not None:
                raise AssertionError("TUN device survived shutdown of its owning Meow")
        finally:
            fixture.shutdown()
            worker.join(timeout=5)
    print("Meow private Linux TUN: disabled and REJECT blocked; active path reached synthetic sink")


def wait_for_isolated_worker(command, *, env, parent_net, timeout):
    # unshare execs the worker, which starts a core process. Put both in a
    # dedicated group: subprocess.run(timeout=...) only kills its direct child.
    process = subprocess.Popen(
        command, env=env, pass_fds=(parent_net,), start_new_session=True,
    )
    previous_term = signal.getsignal(signal.SIGTERM)

    def terminate(signum, _frame):
        raise SystemExit(128 + signum)

    try:
        signal.signal(signal.SIGTERM, terminate)
        return process.wait(timeout=timeout)
    except BaseException:
        # This group is private; never signal the invoking shell or host apps.
        # SIGKILL also catches descendants which ignore SIGTERM. Reap our child.
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGKILL)
        with contextlib.suppress(subprocess.TimeoutExpired):
            process.wait(timeout=5)
        raise
    finally:
        signal.signal(signal.SIGTERM, previous_term)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--meow", required=True, type=Path, help="verified Linux Meow binary")
    args = parser.parse_args()
    binary = args.meow.resolve(strict=True)
    if sys.platform != "linux" or not binary.is_file() or not os.access(binary, os.X_OK):
        raise RuntimeError("the privileged smoke requires Linux and an executable Meow")
    if not shutil.which("ip") or not shutil.which("unshare"):
        raise RuntimeError("the privileged smoke requires iproute2 and util-linux")
    if not Path("/dev/net/tun").exists() or not stat.S_ISCHR(Path("/dev/net/tun").stat().st_mode):
        raise RuntimeError("the required Linux character device /dev/net/tun is missing")
    if PARENT_MARKER in os.environ:
        exercise(binary)
        return
    parent_net = os.open("/proc/self/ns/net", os.O_RDONLY)
    try:
        env = os.environ | {PARENT_MARKER: f"{os.getpid()}:{parent_net}"}
        options = ["--net"] if os.geteuid() == 0 else ["--user", "--map-root-user", "--net"]
        result = wait_for_isolated_worker(
            ["unshare", *options, sys.executable, str(Path(__file__).resolve()), "--meow", str(binary)],
            env=env, parent_net=parent_net, timeout=90,
        )
    finally:
        os.close(parent_net)
    if result:
        raise RuntimeError("required isolated TUN smoke failed (namespace, privileges, or data plane)")


if __name__ == "__main__":
    main()
