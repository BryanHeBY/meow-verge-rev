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
import signal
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


def tun_links():
    return {
        item["ifname"]
        for item in json.loads(ip("-j", "-details", "link", "show", "type", "tun"))
        if item["linkinfo"]["info_data"]["type"] == "tun"
    }


def eventually(description, condition, seconds=8):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = condition()
        if result:
            return result
        time.sleep(0.1)
    raise AssertionError(f"not observed: {description}")



def bind_readonly_for_fault(path, cleanup):
    target = str(path)
    subprocess.run(["mount", "--bind", target, target], check=True, timeout=4)

    def unmount():
        subprocess.run(["umount", "--", target], check=True, timeout=4)
        # util-linux mountpoint distinguishes "not a mountpoint" (32) from errors (1).
        outcome = subprocess.run(["mountpoint", "-q", "--", target], check=False, timeout=4)
        if outcome.returncode != 32:
            raise RuntimeError(f"fault-injected bind cleanup not confirmed (mountpoint={outcome.returncode})")

    # Register before remount or verification can fail. The caller keeps the
    # scope open through the complete daemon and desktop restart exercise.
    cleanup.callback(unmount)
    subprocess.run(["mount", "-o", "remount,bind,ro", target], check=True, timeout=4)
    opts = subprocess.check_output(
        ["findmnt", "--mountpoint", target, "-nro", "VFS-OPTIONS"], text=True, timeout=4,
    ).strip().split(",")
    assert "ro" in opts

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


def gui(root, proxy_port, events, peer_input, approval_digest=None, direct_window=False, cold_digest=None):
    profile = {
        "mode": "rule", "allow-lan": False, "log-level": "warning",
        "dns": {"enable": True, "proxy-server-nameserver": [f"udp://{PROXY_IP}:53"]},
        "proxies": [{"name": NODE, "type": "http", "server": PROXY_HOST, "port": proxy_port}],
        "proxy-groups": [{"name": GROUP, "type": "select", "proxies": [NODE]}],
        "rules": [f"MATCH,{GROUP}"],
    }
    regression = os.getenv("MVR_TEST_RECOVERED_SETTINGS")
    assert regression in {None, "on", "off"}
    if regression:
        assert cold_digest and os.getenv("MVR_TEST_RECOVERED_REATTACH") == "1"
    preferences = (
        f"language: zh\nenable_system_proxy: {'true' if regression == 'on' else 'false'}\n"
        "enable_proxy_guard: false\n"
        + ("proxy_auto_config: false\nproxy_host: 127.0.0.1\n" if regression else "")
        + f"enable_tun_mode: {'true' if cold_digest else 'false'}\n"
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
    if regression:
        assert env["XDG_CONFIG_HOME"].startswith(str(root) + "/")
        env.update(GSETTINGS_BACKEND="dconf", XDG_CURRENT_DESKTOP="GNOME")
        env["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={root}/settings-bus"
        env["DCONF_PROFILE"] = str(root / "dconf-profile")
        (root / "dconf-profile").write_text("user-db:user\n")

    def start_settings_bus(stack):
        if not regression:
            return
        with contextlib.ExitStack() as setup:
            address = env["DBUS_SESSION_BUS_ADDRESS"]
            daemon = setup.enter_context(child(
                "dbus-daemon", "--session", "--nofork", "--print-address=1",
                f"--address={address}", env=env, stdout=subprocess.PIPE, text=True))
            assert daemon.stdout.readline().strip().startswith(address)
            def setting(action, *args):
                return subprocess.check_output(
                    ["gsettings", action, "org.gnome.system.proxy", "mode", *args],
                    text=True, env=env, timeout=4).strip()
            # Prove cross-process writes really use private persistent dconf.
            setting("set", "'manual'")
            assert setting("get") == "'manual'"
            setting("set", "'none'")
            assert setting("get") == "'none'"
            stack.enter_context(setup.pop_all())

    service_bin = ("/var/lib/meow-verge-service/install/meow-verge-service"
                   if approval_digest else "/usr/bin/meow-verge-service")
    cold = ColdBoot(root, profile, env, cold_digest, events) if cold_digest else None
    with contextlib.ExitStack() as fault_cleanup:
        start_settings_bus(fault_cleanup)
        if cold:
            cold.seed()
        display = fault_cleanup.enter_context(
            child("Xvfb", "-displayfd", "1", "-screen", "0", "1280x850x24", "-nolisten", "tcp", "-ac",
                  env=env, stdout=subprocess.PIPE, text=True))
        env["DISPLAY"] = ":" + display.stdout.readline().strip()
        daemon = (contextlib.nullcontext() if cold else
                  child(service_bin, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        with child("openbox", env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL), daemon as service:
            if not cold:
                eventually("private native service socket", Path("/run/meow-verge-service/service.sock").is_socket)
            else:
                cold.assert_no_daemon_or_route()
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
            with child("WebKitWebDriver", f"--port={driver.port}", "--host=127.0.0.1", env=env,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL):
                def ready():
                    try:
                        return driver.request("GET", "/status")["ready"]
                    except OSError:
                        return False
                eventually("private WebKitWebDriver", ready)
                driver.start()
                try:
                    if cold:
                        cold.exercise(driver, fault_cleanup)
                    elif approval_digest:
                        eventually("packaged app in service mode",
                                   lambda: driver.read("document.body.innerText.includes('服务模式')"))
                        verify_upgraded_launch(service.pid, approval_digest)
                    else:
                        exercise(driver, events, peer_input)
                finally:
                    driver.request("DELETE", driver.session)
                if cold and cold.split_reopen_pending:
                    cold.exercise_authority_reopen(driver)


class ColdBoot:
    SERVICE = Path("/run/meow-verge-service/service.sock")
    CORE = Path("/usr/bin/verge-meow")
    CONTROLLER = Path("/run/meow-verge-service/users/0/verge-meow.sock")
    MAGIC = "A thing of beauty is a joy for ever. Its loveliness increases; it will never pass into nothingness."

    def __init__(self, root, profile, env, digest, events):
        self.root, self.digest, self.events = root, digest, events
        self.scoped_off = os.getenv("MVR_TEST_SCOPED_OFFLINE_TUN") == "1"
        self.service_exe = os.getenv("MVR_SCOPED_SERVICE_EXE", "/usr/bin/meow-verge-service")
        self.force_local_save_failure = self.scoped_off and bool(os.getenv("MVR_SCOPED_SERVICE_EXE"))
        self.split_reopen_pending = False
        self.reattach = self.scoped_off or os.getenv("MVR_TEST_RECOVERED_REATTACH") == "1"
        self.settings_regression = os.getenv("MVR_TEST_RECOVERED_SETTINGS")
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
        # Model the desktop proof that survives a package replacement on
        # disk. The service below still launches and attests the *real* new
        # packaged executable; only the old desktop cache field is stale.
        predecessor_digest = hashlib.sha256(b"previous installed Meow core").hexdigest()
        cached_digest = predecessor_digest if self.settings_regression == "on" else self.digest
        if self.settings_regression == "on":
            assert cached_digest != self.digest
        contents = {
            "identity": {"Unix": {"uid": os.getuid(), "gid": os.getgid()}},
            "exact_root": str(root),
            "proof": {"generation": self.seed_status["active_generation"], "token": self.token},
            "core_sha256": cached_digest,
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
        with child(self.service_exe, env=self.env, stdout=subprocess.DEVNULL,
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

    def exercise(self, driver, fault_cleanup):
        tun, row_visible = open_tun_panel(driver)
        assert driver.read(f"({tun}).disabled") and driver.read(f"({tun}).checked")
        self.assert_no_daemon_or_route()
        app = self.process_ids("meow-verge-rev")
        assert len(app) == 1, "need one exact packaged GUI process"
        print("VERIFIED native TUN row visible and disabled before daemon IPC and physical route", flush=True)

        log_path = self.root / "cold-daemon.log"
        with log_path.open("wb", buffering=0) as log, \
                child(self.service_exe, env=self.env, stdout=log, stderr=log) as daemon:
            daemon_key = self.process_identity(daemon.pid)
            eventually("late private daemon IPC", self.status, seconds=8)
            eventually("same GUI observes recovered owner waiting",
                       lambda: driver.read("document.body.innerText.includes('正在等待 Meow 内核就绪，无需手动重启。')"))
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
            if self.scoped_off:
                pending = eventually(
                    "same installed helper offers authenticated scoped OFF",
                    lambda: (value if (value := self.status()) and value.get("scoped_offline_tun_offer") else None),
                )
                assert pending["core_pid"] == pending_key[0]
                offered = pending["scoped_offline_tun_offer"]
                assert re.fullmatch(r"[a-f0-9]{64}", offered)
                service_proof = {"generation": pending["active_generation"], "token": self.token}
                denied = self.ipc("POST", "/clash/scoped-offline-tun-v10",
                                  {"offer": "0" * 64}, service_proof, protocol="2.10")
                assert denied["code"] != 0 and self.approved_worker_ids(daemon.pid) == [pending_key]
                denied = self.ipc("POST", "/clash/scoped-offline-tun-v10",
                                  {"offer": offered}, service_proof, protocol="2.9")
                assert denied["code"] != 0 and self.approved_worker_ids(daemon.pid) == [pending_key]
                eventually("pending desired ON switch offers OFF, without route",
                           lambda: driver.read(f"{row_visible} && !({tun}).disabled && ({tun}).checked"))
                def capture():
                    return ([ip(family, "route", "show", "table", "all") for family in ("-4", "-6")],
                            [ip(family, "rule", "show") for family in ("-4", "-6")],
                            links(), Path("/etc/resolv.conf").read_bytes())
                before = capture()
                if self.force_local_save_failure:
                    bind_readonly_for_fault(self.preferences, fault_cleanup)
                driver.press("turn off the exact qualified waiting child", tun, " ")
                def scoped_off_committed():
                    value = self.status()
                    return (value if value and value.get("scoped_offline_tun_disabled")
                            and not value["desired_core_should_be_running"]
                            and value["core_pid"] is None else None)
                after = eventually("typed scoped OFF committed for the same owner", scoped_off_committed)
                assert after["active_generation"] == pending["active_generation"]
                assert after["desired_generation"] == pending["desired_generation"] + 1
                assert not self.approved_worker_ids(daemon.pid)
                assert not self.CONTROLLER.exists() and capture() == before
                if self.force_local_save_failure:
                    eventually("desktop reports local save failure after service OFF", lambda: driver.read(
                        "document.body.innerText.includes('local preference has not saved')"))
                    assert re.search(r"(?m)^enable_tun_mode: true\s*$", self.preferences.read_text())
                    self.split_reopen_pending = True
                else:
                    eventually("desktop mirrors proven service OFF",
                               lambda: re.search(r"(?m)^enable_tun_mode: false\s*$", self.preferences.read_text()))
                replay = self.ipc("POST", "/clash/scoped-offline-tun-v10",
                                  {"offer": offered}, service_proof, protocol="2.10")
                assert replay["code"] != 0
                self.physical_route("add")
                for _ in range(8):
                    assert not self.approved_worker_ids(daemon.pid)
                    assert self.status().get("scoped_offline_tun_disabled")
                    assert not self.CONTROLLER.exists()
                    time.sleep(0.25)
                print("VERIFIED packaged desktop OFF reaped the scoped child, persisted same-owner OFF and did not relaunch", flush=True)
                return
            if self.settings_regression:
                # This path seeds genuine prior-owner proof. At this point
                # authenticated offline OFF is available even before a route;
                # the unowned baseline below must still stay disabled.
                pending = waiting_child()
                assert pending and pending.get("scoped_offline_tun_offer")
                eventually("authenticated pending UI offers OFF while route is absent",
                           lambda: driver.read(f"{row_visible} && !({tun}).disabled && ({tun}).checked"))
                assert self.proxy_setting("org.gnome.system.proxy", "mode") == "'none'"
            else:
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
                if self.settings_regression == "on":
                    print("VERIFIED reattachment with a pre-upgrade cached core digest", flush=True)
            else:
                eventually("same GUI represents service/owner state",
                           lambda: driver.read("document.body.innerText.includes('服务已恢复上次的会话')"))
                eventually("same GUI displays verified TUN without gaining write access",
                           lambda: driver.read(f"{row_visible} && ({tun}).disabled && ({tun}).checked"))
            assert re.search(r"(?m)^enable_tun_mode: true\s*$", self.preferences.read_text())
            print("VERIFIED same GUI/daemon, exact approved core, persisted TUN, and private captured HTTP 204", flush=True)
            print("VERIFIED same core PID forwards IPv4 after uplink loss and return", flush=True)

            if self.reattach:
                if self.settings_regression:
                    self.exercise_recovered_settings(driver)
                driver.press("turn off TUN through the reattached UI", tun, " ")
                eventually("reauthenticated GUI turns TUN off",
                           lambda: driver.read(f"!({tun})?.checked") and TUN_DEVICE not in links())
                print("VERIFIED reattached GUI can make an authorized TUN change", flush=True)
                return

            stop = self.ipc("DELETE", "/clash/stop", None,
                            {"generation": final["active_generation"], "token": self.token})
            assert stop["code"] == 0
            eventually("owned private TUN cleaned after Stop", lambda: TUN_DEVICE not in links())


    def proxy_setting(self, schema, key):
        return subprocess.check_output(["gsettings", "get", schema, key], env=self.env,
                                       text=True, timeout=4).strip()

    def exercise_recovered_settings(self, driver):
        schema = "org.gnome.system.proxy"
        enabled = self.settings_regression == "on"
        expected_mode = "'manual'" if enabled else "'none'"
        eventually("saved system proxy intent after reattachment",
                   lambda: self.proxy_setting(schema, "mode") == expected_mode)
        if enabled:
            def endpoint_applied():
                return (self.proxy_setting(schema + ".http", "host") == "'127.0.0.1'"
                        and self.proxy_setting(schema + ".http", "port") == "7890")
            eventually("private HTTP proxy host and default mixed port restored", endpoint_applied)
        else:
            # Let any erroneous late apply become observable.
            for _ in range(8):
                assert self.proxy_setting(schema, "mode") == "'none'"
                time.sleep(0.2)
        print("VERIFIED private dconf recovered proxy=" + self.settings_regression, flush=True)

        def lan_state():
            try:
                raw = subprocess.check_output(
                    ["curl", "--noproxy", "*", "--silent", "--fail", "--max-time", "2",
                     "--unix-socket", str(self.CONTROLLER), "http://localhost/configs"],
                    timeout=3)
            except (OSError, subprocess.SubprocessError):
                return None
            return json.loads(raw)["allow-lan"]

        sidebar = ("[...document.querySelectorAll(" + json.dumps(ROW) + ")]"
                   ".find(x=>x.innerText.replace(/\\s/g,'')==='设置')")
        driver.click("open Settings through the sidebar", sidebar)
        selector = '[data-setting-target="settings.sections.clash.form.fields.allowLan"] input[role="switch"]'
        toggle = f"document.querySelector({json.dumps(selector)})"
        for expected in (True, False):
            try:
                eventually("LAN switch editable with the confirmed inverse core state", lambda: driver.read(
                    f"Boolean(({toggle}) && !({toggle}).disabled && ({toggle}).checked === {str(not expected).lower()})"))
            except AssertionError:
                # Report only fixed-shape synthetic fixture observations.
                snap = driver.read(f"""({{
                    path: location.pathname,
                    target: Boolean(document.querySelector('[data-setting-target$=".allowLan"]')),
                    toggle: Boolean({toggle}),
                    disabled: ({toggle})?.disabled,
                    checked: ({toggle})?.checked,
                    settingsNav: Boolean({sidebar})
                }})""")
                snap["controllerAllowLan"] = lan_state()
                state = driver.request("POST", driver.session + "/execute/async", {
                    "script": """const done = arguments[arguments.length - 1];
                    setTimeout(() => done({unavailable: true}), 2000);
                    window.__TAURI_INTERNALS__.invoke('get_runtime_state', {}).then(state => done({
                        mode: state.mode, connected: state.coreConnectionGeneration != null
                    })).catch(() => done({unavailable: true}));""", "args": [],
                })
                snap["runtime"] = state
                snap["fullPluginConfig"] = driver.request("POST", driver.session + "/execute/async", {
                    "script": """const done = arguments[arguments.length - 1];
                    setTimeout(() => done({unavailable: true}), 2000);
                    window.__TAURI_INTERNALS__.invoke('plugin:mihomo|get_base_config', {}).then(config => done({
                        success: true, allowLan: typeof config.allowLan === 'boolean'
                    })).catch(error => {
                        const summary = typeof error === 'string' ? error : JSON.stringify(error);
                        done({success: false, decode: /decod|deserialize/i.test(summary),
                              expectedBool: /expected.*bool/i.test(summary),
                              globalAutoRoute: /global/i.test(summary)});
                    });""", "args": [],
                })
                print("LAN UI diagnostic " + json.dumps(snap, sort_keys=True), flush=True)
                raise
            assert lan_state() is (not expected)
            driver.press("toggle Allow LAN", toggle, " ")
            config = self.preferences.parent / "config.yaml"
            pattern = rf"(?m)^allow-lan: {str(expected).lower()}\s*$"
            eventually(f"LAN={expected} is live and durable", lambda:
                       lan_state() is expected and config.is_file()
                       and bool(re.search(pattern, config.read_text()))
                       and driver.read(f"Boolean(({toggle}) && !({toggle}).disabled && "
                                       f"({toggle}).checked === {str(expected).lower()})"))
        print("VERIFIED native Allow LAN toggled on/off with live and persisted values", flush=True)
        home = sidebar.replace("设置", "首页")
        driver.click("return to Home before changing TUN", home)
        open_tun_panel(driver)

    def exercise_authority_reopen(self, driver):
        # In this dedicated PID/net/mount namespace only, close any prior
        # tray-resident app before proving that a fresh app reads old ON.
        for pid, started in self.process_ids("meow-verge-rev"):
            if self.process_identity(pid) == (pid, started):
                os.kill(pid, signal.SIGTERM)
        eventually("previous GUI exits", lambda: not self.process_ids("meow-verge-rev"))
        assert re.search(r"(?m)^enable_tun_mode: true\s*$", self.preferences.read_text())
        log = self.preferences.parent / "logs/latest.log"
        marker = "Desktop startup settled with authoritative service TUN OFF; local preference sync pending"
        previous_marker_count = log.read_text(errors="replace").count(marker) if log.exists() else 0
        with child(self.service_exe, env=self.env, stdout=subprocess.DEVNULL,
                   stderr=subprocess.DEVNULL) as restarted:
            committed = eventually("fresh helper recovers same durable OFF authority", lambda:
                (state if (state := self.status()) and state.get("scoped_offline_tun_disabled") else None))
            assert committed["active_generation"] == self.seed_status["active_generation"]
            assert not committed["desired_core_should_be_running"]
            driver.start()
            try:
                eventually("fresh packaged desktop opens", lambda: driver.read("document.readyState === 'complete'"))
                eventually("fresh app completed its startup tasks and retained service OFF",
                           lambda: log.exists() and log.read_text(errors="replace").count(marker)
                           > previous_marker_count, seconds=25)
                assert len(self.process_ids("meow-verge-rev")) == 1
                for _ in range(12):
                    state = self.status()
                    assert state and state.get("scoped_offline_tun_disabled")
                    assert not state["desired_core_should_be_running"] and state["core_pid"] is None
                    assert not self.approved_worker_ids(restarted.pid)
                    assert not self.process_ids("verge-meow")
                    assert not self.CONTROLLER.exists() and TUN_DEVICE not in links()
                    time.sleep(0.25)
            finally:
                driver.request("DELETE", driver.session)
        print("VERIFIED packaged app and helper restart honor durable OFF despite a failed local ON preference write", flush=True)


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
        eventually(f"kernel TUN link count={int(enabled)}", lambda: len(tun_links()) == int(enabled))
        print(f"kernel TUN={enabled}, devices={sorted(tun_links())}", flush=True)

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
    if len(sys.argv) == 3 and sys.argv[1] == "--cold-boot":
        cold_digest = sys.argv[2]
        if not re.fullmatch(r"[a-f0-9]{64}", cold_digest):
            raise RuntimeError("exact expected cold package digest is required")
    if (len(sys.argv) != (3 if cold_digest else 1) or os.getpid() != 1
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
        if not cold_digest:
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
            gui(Path(tmp), int(port), events, physical.stdin, cold_digest=cold_digest)
        finally:
            dns.shutdown()


if __name__ == "__main__":
    main()
