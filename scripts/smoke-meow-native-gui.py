#!/usr/bin/env python3
"""Driver for smoke-meow-native-gui.sh; never run outside that isolation."""
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import queue
import re
import secrets
import socket
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time


PROXY_HOST = "proxy-stage.test"
PROXY_IP = "192.0.2.1"
DESTINATION = "198.18.0.42:18080"
DRIVER_ELEMENT = "element-6066-11e4-a52e-4f735466cecf"
TUN_ROW = "[data-setting-target='settings.sections.system.toggles.tunMode']"
TUN_SWITCH = TUN_ROW + " input[type='checkbox'][aria-label]"
TUN_TAB = "button[role='tab'][id$='-tun']"
TUN_DEVICE = "meow-tun"
ROW = ".MuiListItemButton-root"
GROUP = "Synthetic Group"
NODE = "Synthetic Node"


def ip(*args):
    return subprocess.check_output(["ip", *args], text=True, timeout=5)


def links():
    return {item["ifname"] for item in json.loads(ip("-j", "link", "show"))}


def eventually(description, condition, seconds=8):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = condition()
        if result:
            return result
        time.sleep(0.1)
    raise AssertionError(f"not observed: {description}")


@contextlib.contextmanager
def child(*args, **kwargs):
    process = subprocess.Popen(args, **kwargs)
    try:
        yield process
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=4)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=4)


class DNS(socketserver.BaseRequestHandler):
    def handle(self):
        packet, sock = self.request
        question_name = b"\x0bproxy-stage\x04test\0"
        if len(packet) < 12 + len(question_name) + 4 or not packet[12:].startswith(question_name):
            return
        kind, klass = struct.unpack("!HH", packet[12 + len(question_name):16 + len(question_name)])
        if klass != 1:
            return
        record = b""
        if kind == 1:
            record = b"\xc0\x0c" + struct.pack("!HHIH", 1, 1, 10, 4) + socket.inet_aton(PROXY_IP)
        header = packet[:2] + struct.pack("!5H", 0x8180, 1, bool(record), 0, 0)
        sock.sendto(header + packet[12:16 + len(question_name)] + record, self.client_address)


class Proxy(socketserver.StreamRequestHandler):
    def read_headers(self):
        for _ in range(50):
            line = self.rfile.readline(2048)
            if line == b"\r\n":
                return True
            if not line:
                return False
        return False

    def handle(self):
        self.connection.settimeout(4)
        line = self.rfile.readline(512).strip()
        if line != f"CONNECT {DESTINATION} HTTP/1.1".encode() or not self.read_headers():
            # Background IP-info traffic and other URLs never reach an upstream.
            return
        if self.server.reject.is_set():
            self.wfile.write(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
            self.wfile.flush()
            print("REJECT", flush=True)
            return
        self.wfile.write(b"HTTP/1.1 200 Connection established\r\n\r\n")
        self.wfile.flush()
        line = self.rfile.readline(512).strip()
        cold = line == b"GET /native-cold-proof HTTP/1.1"
        if not cold and line not in (b"GET /tunnel-proof HTTP/1.1", b"HEAD /tunnel-proof HTTP/1.1"):
            return
        if not self.read_headers():
            return
        # The core reports integer milliseconds; even on a fast runner a
        # successful probe must not be truncated to the UI's zero sentinel.
        time.sleep(0.020)
        self.wfile.write(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
        self.wfile.flush()
        print("COLD_CONNECT" if cold else "CONNECT", flush=True)


def serve(server):
    threading.Thread(target=server.serve_forever, daemon=True).start()


def peer(parent_inode):
    if (os.stat(f"/proc/{os.getppid()}/ns/net").st_ino != parent_inode
            or os.stat("/proc/self/ns/net").st_ino == parent_inode or links() != {"lo"}):
        raise RuntimeError("isolated synthetic uplink must start with only loopback")
    print("PEER", flush=True)
    if sys.stdin.readline().strip() != "CONFIGURE" or links() != {"lo", "mvr-peer"}:
        raise RuntimeError("peer did not receive isolated veth")
    ip("link", "set", "lo", "up")
    ip("link", "set", "mvr-peer", "up")
    ip("address", "add", f"{PROXY_IP}/24", "dev", "mvr-peer")
    with socketserver.UDPServer((PROXY_IP, 53), DNS) as dns, \
            socketserver.ThreadingTCPServer((PROXY_IP, 0), Proxy) as proxy:
        proxy.reject = threading.Event()
        proxy.daemon_threads = True
        serve(dns)
        serve(proxy)
        print(f"READY {proxy.server_address[1]}", flush=True)
        for command in sys.stdin:
            if command.strip() == "REJECT":
                proxy.reject.set()
                print("REJECTING", flush=True)
            elif command.strip() == "ALLOW":
                proxy.reject.clear()
                print("ALLOWING", flush=True)
            elif command.strip() == "LAN 27889":
                try:
                    with socket.create_connection(("192.0.2.2", 27889), timeout=1):
                        result = "LAN_ACCEPTED"
                except (ConnectionRefusedError, TimeoutError):
                    result = "LAN_REFUSED"
                print(result, flush=True)
            else:
                raise RuntimeError("unexpected fixture command")
        dns.shutdown()
        proxy.shutdown()


class WebDriver:
    def __init__(self, port):
        self.port = port
        self.session = ""

    def request(self, verb, route, payload=None):
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=12)
        try:
            body = None if payload is None else json.dumps(payload)
            connection.request(verb, route, body, {"Content-Type": "application/json"} if body else {})
            response = connection.getresponse()
            reply = json.loads(response.read(256 * 1024))
            if response.status != 200:
                raise AssertionError(f"WebDriver {verb} {route}: {response.status}: {reply['value']}")
            return reply["value"]
        finally:
            connection.close()

    def start(self):
        result = self.request("POST", "/session", {"capabilities": {"alwaysMatch": {
            "webkitgtk:browserOptions": {"binary": "/usr/bin/meow-verge-rev"}
        }}})
        self.session = "/session/" + result["sessionId"]

    def read(self, expression):
        return self.request("POST", self.session + "/execute/sync",
                            {"script": "return " + expression, "args": []})

    def element(self, description, expression):
        return eventually(description, lambda: self.read(expression))[DRIVER_ELEMENT]

    def click(self, description, expression):
        element = self.element(description, expression)
        self.request("POST", self.session + f"/element/{element}/click", {})

    def press(self, description, expression, key):
        element = self.element(description, expression)
        self.request("POST", self.session + f"/element/{element}/value", {"text": key})

    def hover(self, description, expression):
        element = self.element(description, expression)
        self.request("POST", self.session + "/actions", {"actions": [{
            "type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"},
            "actions": [{"type": "pointerMove", "duration": 100, "x": 0, "y": 0,
                         "origin": {DRIVER_ELEMENT: element}}]
        }]})


def open_tun_panel(driver):
    row = f"document.querySelector({json.dumps(TUN_ROW)})"
    tab = f"document.querySelector({json.dumps(TUN_TAB)})"
    switch = f"document.querySelector({json.dumps(TUN_SWITCH)})"
    selected = f"({tab})?.getAttribute('aria-selected') === 'true'"
    visible = f"Boolean(({row})?.getClientRects().length && ({switch}))"
    if not driver.read(selected):
        # WebKit's native click can press the tab but release on its parent
        # during initial layout. Use the button's normal keyboard activation,
        # which the packaged GUI exposes to users as well.
        driver.press("native TUN mode tab", tab, "\uE007")
    try:
        eventually("native TUN tab is selected", lambda: driver.read(selected), seconds=5)
        eventually("visible packaged TUN row and accessible checkbox", lambda: driver.read(visible))
    except AssertionError:
        snapshot = driver.read(f"""({{
            tabCount:document.querySelectorAll('[role=tab]').length,
            tunTab:Boolean({tab}),
            tunSelected:({tab})?.getAttribute('aria-selected') === 'true',
            rowPresent:Boolean({row}),
            rowRects:({row})?.getClientRects().length ?? 0,
            checkboxCount:({row})?.querySelectorAll('input[type=checkbox]').length ?? 0,
            switchRole:({switch})?.getAttribute('role') === 'switch',
            domReady:document.readyState === 'complete'
        }})""")
        print("TUN panel structure:", json.dumps(snapshot, sort_keys=True), flush=True)
        raise
    return switch, visible


def gui(root, proxy_port, events, peer_input, approval_digest=None, direct_window=False, cold_digest=None, lan_mode=None):
    profile = {
        "mode": "rule", "allow-lan": False, "log-level": "warning",
        "dns": {"enable": True, "proxy-server-nameserver": [f"udp://{PROXY_IP}:53"]},
        "proxies": [{"name": NODE, "type": "http", "server": PROXY_HOST, "port": proxy_port}],
        "proxy-groups": [{"name": GROUP, "type": "select", "proxies": [NODE]}],
        "rules": [f"MATCH,{GROUP}"],
    }
    preferences = (
        "language: zh\nenable_system_proxy: false\nenable_proxy_guard: false\n"
        f"enable_tun_mode: {'true' if cold_digest else 'false'}\n"
        "enable_auto_launch: false\nenable_silent_start: false\n"
        "auto_check_update: false\n"
        f"default_latency_test: http://{DESTINATION}/tunnel-proof\ndefault_latency_timeout: 2500\n"
    )
    for suffix in ("", ".dev"):  # packaged release and local compiled artifact
        directory = root / "data" / ("io.github.bryanheby.meow-verge-rev" + suffix)
        (directory / "profiles").mkdir(parents=True)
        (directory / "verge.yaml").write_text(preferences)
        (directory / "profiles.yaml").write_text(
            "current: Lfixture\nitems:\n- uid: Lfixture\n  type: local\n"
            "  name: Demo-local.yaml\n  file: local.yaml\n  updated: 1795840000\n")
        if lan_mode:
            profile = {**profile, "allow-lan": True}
            (directory / "config.yaml").write_text("mixed-port: 27889\nallow-lan: false\n")
        (directory / "profiles/local.yaml").write_text(json.dumps(profile))

    env = {k: v for k, v in os.environ.items() if not k.lower().endswith("_proxy")}
    for name in ("HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME",
                 "XDG_RUNTIME_DIR", "XDG_STATE_HOME"):
        directory = root / ("data" if name == "XDG_DATA_HOME" else name.lower())
        directory.mkdir(mode=0o700, exist_ok=True)
        env[name] = str(directory)
    for name in ("WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY", "DBUS_STARTER_ADDRESS", "DBUS_STARTER_BUS_TYPE"):
        env.pop(name, None)
    for kind in ("SYSTEM", "SESSION"):
        env[f"DBUS_{kind}_BUS_ADDRESS"] = f"unix:path={root}/no-{kind.lower()}-bus"
    env.update(GDK_BACKEND="x11", GSETTINGS_BACKEND="memory", XDG_SESSION_TYPE="x11",
               WEBKIT_DISABLE_COMPOSITING_MODE="1", LIBGL_ALWAYS_SOFTWARE="1",
               TAURI_WEBVIEW_AUTOMATION="true", LANG="C.UTF-8", LC_ALL="C.UTF-8")
    if direct_window:
        env.pop("TAURI_WEBVIEW_AUTOMATION")

    service_bin = ("/var/lib/meow-verge-service/install/meow-verge-service"
                   if approval_digest else "/usr/bin/meow-verge-service")
    cold = ColdBoot(root, profile, env, cold_digest, events) if cold_digest else None
    if cold:
        cold.seed()
    with child("Xvfb", "-displayfd", "1", "-screen", "0", "1280x850x24", "-nolisten", "tcp", "-ac",
               env=env, stdout=subprocess.PIPE, text=True) as display:
        env["DISPLAY"] = ":" + display.stdout.readline().strip()
        daemon = (contextlib.nullcontext() if cold or lan_mode == "sidecar" else
                  child(service_bin, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        with child("openbox", env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL), daemon as service:
            if cold:
                cold.assert_no_daemon_or_route()
            elif lan_mode != "sidecar":
                eventually("private native service socket", Path("/run/meow-verge-service/service.sock").is_socket)
            if direct_window:
                with child("/usr/bin/meow-verge-rev", env=env, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL) as app:
                    def visible_app():
                        if app.poll() is not None:
                            raise AssertionError("packaged app exited before mapping a window")
                        return subprocess.run(
                            ["xdotool", "search", "--onlyvisible", "--pid", str(app.pid)],
                            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                            timeout=3).returncode == 0

                    eventually("visible packaged app window", visible_app)
                    verify_upgraded_launch(service.pid, approval_digest)
                return
            with socket.socket() as temporary:
                temporary.bind(("127.0.0.1", 0))
                driver = WebDriver(temporary.getsockname()[1])
            # Child diagnostics can contain generated test configuration; keep
            # the CI receipt limited to test assertions, never raw app logs.
            with contextlib.ExitStack() as driver_scope:
                error_stream = (driver_scope.enter_context((root / "lan-webdriver.log").open("wb"))
                                if lan_mode else subprocess.DEVNULL)
                driver_scope.enter_context(child(
                    "WebKitWebDriver", f"--port={driver.port}", "--host=127.0.0.1", env=env,
                    stdout=subprocess.DEVNULL, stderr=error_stream,
                ))
                def ready():
                    try:
                        return driver.request("GET", "/status")["ready"]
                    except OSError:
                        return False
                eventually("private WebKitWebDriver", ready)
                driver.start()
                try:
                    if lan_mode:
                        exercise_lan(driver, root, lan_mode, service, events, peer_input)
                    elif cold:
                        cold.exercise(driver)
                    elif approval_digest:
                        eventually("packaged app in service mode",
                                   lambda: driver.read("document.body.innerText.includes('服务模式')"))
                        verify_upgraded_launch(service.pid, approval_digest)
                    else:
                        exercise(driver, events, peer_input)
                finally:
                    driver.request("DELETE", driver.session)


class ColdBoot:
    SERVICE = Path("/run/meow-verge-service/service.sock")
    CORE = Path("/usr/bin/verge-meow")
    CONTROLLER = Path("/run/meow-verge-service/users/0/verge-meow.sock")
    MAGIC = "A thing of beauty is a joy for ever. Its loveliness increases; it will never pass into nothingness."

    def __init__(self, root, profile, env, digest, events):
        self.root, self.digest, self.events = root, digest, events
        self.reattach = os.getenv("MVR_TEST_RECOVERED_REATTACH") == "1"
        # The executable here is the sanitized package under the existing
        # private overlay. The app itself receives the independent local profile.
        self.yaml = json.dumps({
            **profile, "tun": {"enable": True, "device": TUN_DEVICE,
                               "auto-route": "global", "dns-hijack": []},
        })
        self.env = env
        data = root / "data/io.github.bryanheby.meow-verge-rev"
        self.preferences = data / "verge.yaml"
        self.credentials = {"identity": {"Unix": {"uid": os.getuid(), "gid": os.getgid()}},
                            "app_data_dir": str(data), "token": None}
        self.token = secrets.token_hex(32)
        self.seed_status = None

    def seed_existing_app_proof(self):
        # Pure fixture for a previous compatible desktop launch. This token
        # was generated inside the disposable namespace and is never printed.
        directory = self.preferences.parent / ".linux-service-reattach"
        directory.mkdir(mode=0o700)
        token_file = directory / "proof.json"
        root = self.preferences.parent.resolve()
        contents = {
            "identity": {"Unix": {"uid": os.getuid(), "gid": os.getgid()}},
            "exact_root": str(root),
            "proof": {"generation": self.seed_status["active_generation"], "token": self.token},
            "core_sha256": self.digest,
        }
        fd = os.open(token_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        with os.fdopen(fd, "w") as proof:
            json.dump(contents, proof)

    def ipc(self, method, path, payload, session=None, protocol="2.8"):
        data = {"credentials": self.credentials, "payload": payload}
        if session is not None:
            data["session"] = session
        out = subprocess.check_output([
            "curl", "--silent", "--show-error", "--noproxy", "*", "--unix-socket", str(self.SERVICE),
            "--max-time", "4", "-H", "X-IPC-Magic: " + self.MAGIC,
            "-H", "X-Meow-Verge-Service-Protocol: " + protocol, "-X", method,
            "--json", json.dumps(data), "http://localhost" + path,
        ], timeout=5)
        return json.loads(out)

    def status(self):
        try:
            result = self.ipc("GET", "/status", None)
            return result["data"] if result["code"] == 0 else None
        except (subprocess.SubprocessError, OSError):
            return None

    @staticmethod
    def process_identity(pid):
        stat = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        return (pid, stat[19])

    @classmethod
    def process_ids(cls, binary):
        found = []
        for proc in Path("/proc").glob("[0-9]*"):
            try:
                if (proc / "exe").readlink() == Path("/usr/bin") / binary:
                    found.append(cls.process_identity(int(proc.name)))
            except (FileNotFoundError, PermissionError, ProcessLookupError):
                continue
        return found

    @staticmethod
    def physical_route(action):
        ip("route", action, "default", "via", PROXY_IP, "dev", "mvr-uplink")

    def prove_tun_traffic(self):
        # Neither just the existence of an interface nor a live /version
        # response demonstrates that the dataplane can actually forward.
        assert f"dev {TUN_DEVICE}" in ip("route", "get", DESTINATION.split(":")[0])
        code = subprocess.check_output([
            "curl", "--noproxy", "*", "--silent", "--show-error", "--fail",
            "--max-time", "5", "--output", "/dev/null", "--write-out", "%{http_code}",
            f"http://{DESTINATION}/native-cold-proof",
        ], timeout=6, text=True)
        assert code == "204" and self.events.get(timeout=4) == "COLD_CONNECT"

    def assert_no_daemon_or_route(self):
        assert not self.SERVICE.exists() and not self.process_ids("meow-verge-service")
        assert not ip("-4", "route", "show", "default").strip()
        assert not ip("-6", "route", "show", "default").strip()
        assert not self.CONTROLLER.exists() and TUN_DEVICE not in links()

    def seed(self):
        self.assert_no_daemon_or_route()
        direct = self.root / "direct"
        direct.mkdir(mode=0o700)
        conf, ipc = direct / "config.yaml", direct / "core.sock"
        conf.write_text(self.yaml)
        # Observe the executable's raw exit code independently; the daemon
        # observation below must in turn retain its own durable lease.
        result = subprocess.run(
            [str(self.CORE), "-d", str(direct), "-f", str(conf), "--ext-ctl-unix", str(ipc)],
            env=self.env, capture_output=True, timeout=17,
        )
        assert result.returncode == 75, "packaged core did not return typed no-route exit 75"
        assert not ipc.exists(), "core created IPC before physical binding"
        self.assert_no_daemon_or_route()
        print("VERIFIED exact packaged binary returned 75 before daemon IPC/TUN", flush=True)
        self.physical_route("add")
        with child("/usr/bin/meow-verge-service", env=self.env, stdout=subprocess.DEVNULL,
                   stderr=subprocess.DEVNULL) as daemon:
            eventually("seed private service IPC", self.status, seconds=8)
            result = self.ipc("POST", "/clash/start-verified-v8", {
                "runtime": {"core_path": str(self.CORE), "yaml": self.yaml, "assets": [], "remote_providers": []},
                "expected_core_sha256": self.digest, "proposed_session_token": self.token, "macos_proxy": None,
            })
            assert result["code"] == 0, "service seed did not persist verified intent"
            self.seed_status = self.status()
            assert self.seed_status and self.seed_status["core_pid"] and TUN_DEVICE in links()
            if self.reattach:
                self.seed_existing_app_proof()
            daemon.terminate()
            assert daemon.wait(timeout=8) == 0, "seed daemon did not exit cleanly"
        self.physical_route("del")
        self.assert_no_daemon_or_route()

    @classmethod
    def approved_worker_ids(cls, daemon_pid):
        children = set()
        for marker in Path(f"/proc/{daemon_pid}/task").glob("*/children"):
            try:
                children.update(map(int, marker.read_text().split()))
            except FileNotFoundError:
                continue
        result = []
        for pid in sorted(children):
            try:
                if Path(f"/proc/{pid}/exe").readlink().name == cls.CORE.name:
                    result.append(cls.process_identity(pid))
            except (FileNotFoundError, ProcessLookupError):
                continue
        return result

    def exercise(self, driver):
        tun, row_visible = open_tun_panel(driver)
        assert driver.read(f"({tun}).disabled") and not driver.read(f"({tun}).checked")
        self.assert_no_daemon_or_route()
        app = self.process_ids("meow-verge-rev")
        assert len(app) == 1, "need one exact packaged GUI process"
        print("VERIFIED native TUN row visible and disabled before daemon IPC and physical route", flush=True)

        log_path = self.root / "cold-daemon.log"
        with log_path.open("wb", buffering=0) as log, \
                child("/usr/bin/meow-verge-service", env=self.env, stdout=log, stderr=log) as daemon:
            daemon_key = self.process_identity(daemon.pid)
            eventually("late private daemon IPC", self.status, seconds=8)
            eventually("same GUI observes recovered owner waiting",
                       lambda: driver.read("document.body.innerText.includes('Meow 服务正在恢复上次的会话')"))
            def waiting_child():
                state = self.status()
                return (state if state and state["service_state"] == "RecoveringCore"
                        and state["core_pid"] else None)

            pending = eventually("daemon reports one approved pending core", waiting_child)
            pending_key = self.process_identity(pending["core_pid"])
            assert self.approved_worker_ids(daemon.pid) == [pending_key]
            # Cross both the old ten-second core wait and the old fifteen-second
            # supervisor deadline while recording the same Linux PID/start time.
            deadline = time.monotonic() + 17
            while time.monotonic() < deadline:
                assert self.approved_worker_ids(daemon.pid) == [pending_key]
                assert not self.CONTROLLER.exists() and TUN_DEVICE not in links()
                time.sleep(0.25)
            assert waiting_child()["core_pid"] == pending_key[0]
            print("VERIFIED one approved pending PID survives both old startup deadlines", flush=True)
            assert not self.CONTROLLER.exists() and TUN_DEVICE not in links()
            assert not ip("-4", "route", "show", "default").strip()
            assert driver.read(row_visible) and driver.read(f"({tun}).disabled")
            self.physical_route("add")

            def recovered():
                state = self.status()
                return (state if state and state["core_pid"] and
                        state["service_state"] == "Running" and self.CONTROLLER.is_socket() and TUN_DEVICE in links()
                        else None)

            final = eventually("same service starts the approved TUN generation", recovered, seconds=18)
            assert self.process_ids("meow-verge-rev") == app and self.process_identity(daemon.pid) == daemon_key
            assert self.process_ids("meow-verge-service") == [daemon_key], "service duplicated"
            for field in ("active_generation", "desired_generation"):
                assert final[field] == self.seed_status[field], f"owner {field} changed"
            pid = final["core_pid"]
            core_key = self.process_identity(pid)
            assert core_key == pending_key, "route appearance replaced the pending process"
            assert self.approved_worker_ids(daemon.pid) == [core_key], "missing or duplicate approved worker"
            with Path(f"/proc/{pid}/exe").open("rb") as binary:
                assert hashlib.file_digest(binary, "sha256").hexdigest() == self.digest
            version = subprocess.check_output([
                "curl", "--noproxy", "*", "--silent", "--fail", "--max-time", "2",
                "--unix-socket", str(self.CONTROLLER), "http://localhost/version",
            ], timeout=3)
            assert json.loads(version).get("version"), "private controller did not answer"
            self.prove_tun_traffic()
            # A real link-down event invalidates the former egress. Do not
            # restart the GUI, daemon, or child to get traffic back.
            self.physical_route("del")
            ip("link", "set", "mvr-uplink", "down")
            for _ in range(12):
                assert self.approved_worker_ids(daemon.pid) == [core_key]
                time.sleep(0.25)
            ip("link", "set", "mvr-uplink", "up")
            self.physical_route("add")

            def traffic_recovered():
                try:
                    self.prove_tun_traffic()
                    return True
                except (AssertionError, subprocess.SubprocessError, queue.Empty):
                    return False

            eventually("same core forwards after uplink loss and return", traffic_recovered, seconds=20)
            assert self.approved_worker_ids(daemon.pid) == [core_key] and self.status()["core_pid"] == pid
            assert self.process_ids("meow-verge-rev") == app and self.process_identity(daemon.pid) == daemon_key
            if self.reattach:
                try:
                    eventually("same GUI controls the verified recovered service",
                               lambda: driver.read(f"{row_visible} && !({tun}).disabled && ({tun}).checked"))
                except AssertionError:
                    try:
                        result = self.ipc("POST", "/clash/recovered-session-v9", None, session={
                            "generation": self.seed_status["active_generation"], "token": self.token,
                        }, protocol="2.9")
                        receipt = result.get("data") or {}
                        print("REATTACH SERVICE " + json.dumps({
                            "proofAccepted": result.get("code") == 0,
                            "matchingProcess": receipt.get("core_pid") == pid,
                            "matchingOwner": receipt.get("active_generation") == self.seed_status["active_generation"],
                            "matchingDesired": receipt.get("desired_generation") == self.seed_status["desired_generation"],
                            "matchingDigest": receipt.get("core_sha256") == self.digest,
                        }, sort_keys=True), flush=True)
                    except Exception as diagnostic_error:
                        print("REATTACH SERVICE unavailable: " + type(diagnostic_error).__name__, flush=True)
                    try:
                        ui = driver.request("POST", driver.session + "/execute/async", {
                            "script": """const done = arguments[arguments.length - 1];
                                setTimeout(() => done({unavailable: true}), 2000);
                                window.__TAURI_INTERNALS__.invoke('get_runtime_state', {}).then(state => done({
                                    mode: state.mode, service: state.service, boot: state.bootCorePhase,
                                    tunCapable: state.tunCapable, opInFlight: state.opInFlight,
                                    pending: Boolean(state.pendingAction),
                                    connected: state.coreConnectionGeneration != null,
                                })).catch(() => done({unavailable: true}));""",
                            "args": [],
                        })
                        print("REATTACH UI " + json.dumps(ui, sort_keys=True), flush=True)
                    except Exception as diagnostic_error:
                        print("REATTACH UI unavailable: " + type(diagnostic_error).__name__, flush=True)
                    raise
                assert self.approved_worker_ids(daemon.pid) == [core_key], "reattachment replaced the core"
                assert self.status()["active_generation"] == self.seed_status["active_generation"]
                print("VERIFIED original owner proof reattached GUI without a new owner generation or core", flush=True)
            else:
                eventually("same GUI represents service/owner state",
                           lambda: driver.read("document.body.innerText.includes('服务已恢复上次的会话')"))
                eventually("same GUI displays verified TUN without gaining write access",
                           lambda: driver.read(f"{row_visible} && ({tun}).disabled && ({tun}).checked"))
            assert re.search(r"(?m)^enable_tun_mode: true\s*$", self.preferences.read_text())
            print("VERIFIED same GUI/daemon, exact approved core, persisted TUN, and private captured HTTP 204", flush=True)
            print("VERIFIED same core PID forwards IPv4 after uplink loss and return", flush=True)

            if self.reattach:
                driver.press("turn off TUN through the reattached UI", tun, " ")
                eventually("reauthenticated GUI turns TUN off",
                           lambda: driver.read(f"!({tun})?.checked") and TUN_DEVICE not in links())
                print("VERIFIED reattached GUI can make an authorized TUN change", flush=True)
                return

            stop = self.ipc("DELETE", "/clash/stop", None,
                            {"generation": final["active_generation"], "token": self.token})
            assert stop["code"] == 0
            eventually("owned private TUN cleaned after Stop", lambda: TUN_DEVICE not in links())


def verify_upgraded_launch(service_pid, expected_digest):
    child_pids = Path(f"/proc/{service_pid}/task/{service_pid}/children")

    # The service can spawn its child from another runtime worker.
    def approved_child():
        for children in child_pids.parent.parent.glob("*/children"):
            try:
                pids = children.read_text().split()
            except FileNotFoundError:
                continue
            for pid in pids:
                exe = Path(f"/proc/{pid}/exe")
                try:
                    if exe.readlink().parent != Path("/var/lib/meow-verge-service/cores"):
                        continue
                    with exe.open("rb") as stream:
                        if hashlib.file_digest(stream, "sha256").hexdigest() == expected_digest:
                            return pid
                except FileNotFoundError:
                    continue
        return None

    pid = eventually("upgraded owned core process and matching executable digest", approved_child)
    controller = "/run/meow-verge-service/users/0/verge-meow.sock"
    def has_version():
        try:
            version = subprocess.check_output(
                ["curl", "--noproxy", "*", "--silent", "--fail",
                 "--max-time", "1", "--unix-socket", controller, "http://localhost/version"],
                text=True, timeout=2)
            return bool(json.loads(version).get("version"))
        except (subprocess.SubprocessError, ValueError):
            return False

    eventually("upgraded controller /version", has_version)
    assert approved_child() == pid, "the core changed while collecting its receipt"
    print(f"launched_sha256={expected_digest} service_mode=yes private_version=yes", flush=True)


def exercise(driver, events, peer_input):
    def receipt(expected):
        try:
            found = events.get(timeout=6)
        except queue.Empty:
            raise AssertionError(f"missing private proxy receipt {expected}") from None
        assert found == expected, f"expected peer receipt {expected}, received {found}"

    def text_row(caption, first_line=False):
        body = 'x.innerText.split("\\n")[0].trim()' if first_line else 'x.innerText.replace(/\\s/g,"")'
        return f"[...document.querySelectorAll({json.dumps(ROW)})].find(x=>{body}==={json.dumps(caption)})"

    visible = "e=>e.getClientRects().length>0&&getComputedStyle(e).visibility!=='hidden'"
    group = text_row(GROUP, first_line=True)
    node = ("[...document.querySelectorAll('[title]')].find(x=>"
            "x.title.split('\\n')[0]==='Synthetic Node')?.closest('.MuiListItemButton-root')")
    group_test = f"({group})?.querySelector('button[title=\"延迟测试\"]')"
    value = f"({node})?.querySelector('.the-delay')?.textContent.trim()"
    home = text_row("首页")
    proxies = text_row("代理")

    def open_proxies():
        driver.click("sidebar Proxies", proxies)
        driver.element("synthetic proxy group", group)
        if not driver.read(f"Boolean({node})"):
            driver.click("expand synthetic proxy group", group)
        driver.element("synthetic proxy node", node)

    def toggle(enabled):
        driver.click("sidebar Home", home)
        tun_switch, _visible = open_tun_panel(driver)
        assert driver.read(f"({tun_switch})?.checked") is (not enabled)
        driver.click("native TUN switch", tun_switch)
        eventually(f"TUN switch commits {enabled}", lambda: driver.read(f"({tun_switch})?.checked") is enabled)
        eventually(f"kernel TUN link present={enabled}", lambda: (TUN_DEVICE in links()) is enabled)
        print(f"kernel TUN={enabled}", flush=True)

    def measure(control, expected, event):
        if control == "node":
            driver.hover("synthetic proxy node", node)
            driver.click("single-node delay action",
                         f"[...(({node})?.querySelectorAll('.the-check,.the-delay')||[])].find({visible})")
            driver.hover("synthetic group header", group)
        else:
            driver.click("group delay action", group_test)
        receipt(event)
        result = eventually(f"{control} displays {expected}", lambda: driver.read(
            f"({value}) === 'Error'" if expected == "Error" else f"Number({value}) > 0"))
        assert result
        print(f"{control}: {expected}", flush=True)

    eventually("native service-mode Home", lambda: driver.read("document.body.innerText.includes('服务模式')"))
    assert links() == {"lo", "mvr-uplink"}, "unexpected pre-test network link"
    open_proxies()
    measure("node", "latency", "CONNECT")
    toggle(True)
    open_proxies()
    measure("node", "latency", "CONNECT")
    measure("group", "latency", "CONNECT")
    peer_input.write("REJECT\n")
    peer_input.flush()
    receipt("REJECTING")
    measure("node", "Error", "REJECT")
    measure("group", "Error", "REJECT")
    peer_input.write("ALLOW\n")
    peer_input.flush()
    receipt("ALLOWING")
    toggle(False)
    open_proxies()
    measure("group", "latency", "CONNECT")


def report_lan_startup(root, save):
    """Report only bounded and redacted startup details from the synthetic app."""
    interesting = re.compile(
        r"error|failed|missing|not ready|not installed|waiting|terminated|unsupported|invalid|denied", re.I
    )
    private = re.compile(r"secret|token|password|authorization|cookie|bearer", re.I)
    permitted = (
        ("application", save.parent / "logs/latest.log"),
        ("sidecar", save.parent / "logs/sidecar/sidecar_latest.log"),
        ("webdriver", root / "lan-webdriver.log"),
    )
    for label, file in permitted:
        if not file.is_file():
            print(f"Allow LAN synthetic {label} log absent", flush=True)
            continue
        with file.open("rb") as log:
            log.seek(max(0, os.fstat(log.fileno()).st_size - 32768))
            tail = log.read(32768).decode("utf-8", errors="replace")
        chosen = [line for line in tail.splitlines() if interesting.search(line)]
        for message in chosen[-12:]:
            if private.search(message):
                continue
            print(f"Allow LAN synthetic {label}: {message.replace(chr(27), '')[:420]}", flush=True)


def exercise_lan(driver, root, mode, service, events, peer_input):
    # This fixture is loaded only by the isolated wrapper. Our peer lives in
    # a separate netns: a loopback-only bind cannot satisfy its TCP receipt.
    mixed_port = 27889
    save = root / "data/io.github.bryanheby.meow-verge-rev/config.yaml"
    link = "[...document.querySelectorAll('.MuiListItemButton-root')].find(e=>e.innerText.replace(/\\s/g,'')==='设置')"
    selector = "document.querySelector('[data-setting-target=\"settings.sections.clash.form.fields.allowLan\"] select[aria-label]')"
    with Path("/usr/bin/verge-meow").open("rb") as executable:
        approved = hashlib.file_digest(executable, "sha256").hexdigest()

    def worker():
        if mode == "sidecar":
            assert service is None and not ColdBoot.SERVICE.exists()
            candidates = ColdBoot.process_ids("verge-meow")
        else:
            assert service is not None and service.poll() is None
            candidates = ColdBoot.approved_worker_ids(service.pid)
        if len(candidates) != 1:
            return None
        pid, start = candidates[0]
        try:
            with Path(f"/proc/{pid}/exe").open("rb") as executable:
                assert hashlib.file_digest(executable, "sha256").hexdigest() == approved
        except FileNotFoundError:
            return None
        return pid, start

    def loopback_ready(port=mixed_port):
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.3):
                return True
        except OSError:
            return False

    def probe_peer(expect):
        peer_input.write(f"LAN {mixed_port}\n")
        peer_input.flush()
        try:
            result = events.get(timeout=5)
        except queue.Empty:
            raise AssertionError("missing synthetic namespace peer TCP probe") from None
        assert result == ("LAN_ACCEPTED" if expect else "LAN_REFUSED"), result

    def persisted(choice):
        current = save.read_text()
        match = re.search(r"(?m)^allow-lan: (true|false)\s*$", current)
        return (match is None if choice == "inherit" else
                bool(match) and match[1] == ("true" if choice == "on" else "false"))

    def change(choice, exposed, previous):
        driver.element("enabled native Allow LAN select", f"({selector})?.disabled === false && ({selector})")
        driver.request("POST", driver.session + "/execute/sync", {
            "script": f"""const element = {selector};
                element.value = arguments[0];
                element.dispatchEvent(new Event('change', {{bubbles: true}}));""",
            "args": [choice],
        })
        def ready():
            current = worker()
            return current if (
                current and current != previous and loopback_ready() and persisted(choice)
                and driver.read(f"({selector})?.value === {json.dumps(choice)} && !({selector}).disabled")
            ) else None
        current = eventually(f"{mode}: {choice}: owned worker replaced and choice persisted", ready, seconds=40)
        assert not Path(f"/proc/{previous[0]}").exists(), "previous worker was not retired"
        probe_peer(exposed)
        print(f"VERIFIED Allow LAN {mode} {choice}: same owner, new approved worker, peer {'reachable' if exposed else 'refused'}", flush=True)
        return current

    row = "document.querySelector('[data-setting-target=\"settings.sections.clash.form.fields.allowLan\"]')"
    try:
        # WebKit can send a pointer release outside the intended button during
        # the first layout. Use the same keyboard route as the TUN fixture;
        # verify actual routing before inspecting the targeted setting.
        if driver.read("location.pathname !== '/settings'"):
            driver.press("sidebar Settings", link, "\uE007")
        eventually("Settings route reached", lambda: driver.read("location.pathname === '/settings'"))
        driver.element("visible native Allow LAN select", f"({selector})?.getClientRects().length && ({selector})")
    except AssertionError:
        snapshot = driver.read(f"""({{
            settingsPath: location.pathname === '/settings',
            navFound: Boolean({link}),
            allowLanRow: Boolean({row}),
            rowRects: ({row})?.getClientRects().length ?? 0,
            localSelectCount: ({row})?.querySelectorAll('select').length ?? 0,
            localLabelledSelect: Boolean({selector}),
            controlRects: ({selector})?.getClientRects().length ?? 0,
            documentReady: document.readyState === 'complete'
        }})""")
        print("Allow LAN fixture structural DOM:", json.dumps(snapshot, sort_keys=True), flush=True)
        try:
            state = driver.request("POST", driver.session + "/execute/async", {
                "script": """const done = arguments[arguments.length - 1];
                    setTimeout(() => done({unavailable: true}), 2000);
                    window.__TAURI_INTERNALS__.invoke('get_runtime_state', {}).then(state => done({
                        mode: state.mode,
                        connected: state.coreConnectionGeneration != null,
                        busy: state.opInFlight
                    })).catch(() => done({unavailable: true}));""",
                "args": [],
            })
            print("Allow LAN fixture typed readiness:", json.dumps(state, sort_keys=True), flush=True)
        except (OSError, ValueError, AssertionError):
            print("Allow LAN fixture typed readiness unavailable", flush=True)
        raise
    try:
        original = eventually(f"{mode}: initial local-only listener", lambda: worker() if loopback_ready() else None, seconds=30)
    except AssertionError:
        diagnostic = {
            "expectedPortListening": loopback_ready(),
            "defaultPortListening": loopback_ready(7890),
            "savedFixturePath": save.is_file(),
            "savedExpectedPort": save.is_file() and bool(re.search(r"(?m)^mixed-port: 27889\s*$", save.read_text())),
            "sidecarWorkerCount": len(ColdBoot.process_ids("verge-meow")),
            "serviceWorkerCount": len(ColdBoot.approved_worker_ids(service.pid)) if service else 0,
            "runtimeMappingCreated": save.with_name("clash-verge.yaml").is_file(),
            "serviceSocket": ColdBoot.SERVICE.is_socket(),
        }
        print("Allow LAN fixture initial listener:", json.dumps(diagnostic, sort_keys=True), flush=True)
        try:
            state = driver.request("POST", driver.session + "/execute/async", {
                "script": """const done = arguments[arguments.length - 1];
                    setTimeout(() => done({unavailable: true}), 2000);
                    const invoke = window.__TAURI_INTERNALS__.invoke;
                    Promise.all([invoke('get_runtime_state', {}), invoke('get_clash_info', {})])
                        .then(([state, config]) => done({
                            mode: state.mode, connected: state.coreConnectionGeneration != null,
                            boot: state.bootCorePhase ?? null, tunCapable: state.tunCapable,
                            service: typeof state.service === 'string' ? state.service
                                : (state.service && Object.keys(state.service)[0]) || null,
                            mixedPort: config.mixed_port, effectiveLan: config.allow_lan_effective
                        })).catch(() => done({unavailable: true}));""",
                "args": [],
            })
            print("Allow LAN fixture initial typed state:", json.dumps(state, sort_keys=True), flush=True)
        except (OSError, ValueError, AssertionError):
            print("Allow LAN fixture initial typed state unavailable", flush=True)
        report_lan_startup(root, save)
        raise
    assert driver.read(f"({selector})?.value === 'off'")
    assert persisted("off")
    probe_peer(False)
    inherited = change("inherit", True, original)
    explicit_off = change("off", False, inherited)
    change("on", True, explicit_off)
    assert TUN_DEVICE not in links()
    assert not ip("-4", "route", "show", "default").strip()
    assert not ip("-6", "route", "show", "default").strip()


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--peer":
        peer(int(sys.argv[2]))
        return
    if len(sys.argv) == 3 and sys.argv[1] == "--verify-package-upgrade":
        mode = sys.argv[2]
        assert mode in {"arch", "deb"}
        if links() != {"lo"} or not Path("/run/mvr-upgrade-fixture").is_file():
            raise RuntimeError("package-upgrade verification requires its isolated fixture")
        ip("link", "set", "lo", "up")
        digest = Path("/run/mvr-upgrade-approved-sha256").read_text().strip()
        with tempfile.TemporaryDirectory(prefix="mvr-upgrade-gui-") as tmp:
            gui(Path(tmp), 9, None, None, digest, direct_window=mode == "arch")
        return
    cold_digest = None
    lan_mode = None
    if len(sys.argv) == 3 and sys.argv[1] == "--lan-mode":
        lan_mode = sys.argv[2]
        if lan_mode not in {"sidecar", "service"}:
            raise RuntimeError("exact LAN fixture owner mode is required")
    if len(sys.argv) == 3 and sys.argv[1] == "--cold-boot":
        cold_digest = sys.argv[2]
        if not re.fullmatch(r"[a-f0-9]{64}", cold_digest):
            raise RuntimeError("exact expected cold package digest is required")
    if (len(sys.argv) != (3 if cold_digest or lan_mode else 1) or os.getpid() != 1
            or os.geteuid() != 0 or links() != {"lo"}):
        raise RuntimeError("invoke smoke-meow-native-gui.sh; a fresh PID/net namespace is required")
    ip("link", "set", "lo", "up")
    inode = os.stat("/proc/self/ns/net").st_ino
    with tempfile.TemporaryDirectory(prefix="mvr-gui-") as tmp, \
            child("unshare", "--net", sys.executable, "-I", __file__, "--peer", str(inode),
                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as physical, \
            socketserver.UDPServer(("127.0.0.53", 53), DNS) as dns:
        assert physical.stdout.readline().strip() == "PEER"
        assert os.stat(f"/proc/{physical.pid}/ns/net").st_ino != inode
        ip("link", "add", "mvr-uplink", "type", "veth", "peer", "name", "mvr-peer", "netns", str(physical.pid))
        ip("address", "add", "192.0.2.2/24", "dev", "mvr-uplink")
        ip("link", "set", "mvr-uplink", "up")
        if not cold_digest and not lan_mode:
            ip("route", "add", "default", "via", PROXY_IP, "dev", "mvr-uplink")
        physical.stdin.write("CONFIGURE\n")
        physical.stdin.flush()
        label, port = physical.stdout.readline().split()
        assert label == "READY"
        events = queue.Queue()

        def collect():
            for line in physical.stdout:
                events.put(line.strip())

        threading.Thread(target=collect, daemon=True).start()
        serve(dns)
        try:
            gui(Path(tmp), int(port), events, physical.stdin, cold_digest=cold_digest, lan_mode=lan_mode)
        finally:
            dns.shutdown()


if __name__ == "__main__":
    main()
