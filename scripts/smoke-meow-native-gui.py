#!/usr/bin/env python3
"""Driver for smoke-meow-native-gui.sh; never run outside that isolation."""
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import pwd
import queue
import re
import resource
import shlex
import shutil
import signal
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
TUN_SWITCH = "[data-setting-target='settings.sections.system.toggles.tunMode'] input[role='switch']"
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


# Output classification only: never emit raw output, environment, local paths,
# the test configuration, or arbitrary dynamic text from any child process.
_GUI_DIAGNOSTIC_TOKENS = {
    "loader-library": (b"error while loading shared libraries", b"cannot open shared object file"),
    "sandbox-userns": (b"bwrap", b"failed to unshare", b"creating new namespace failed",
                       b"no permissions to create a new namespace"),
    "webkit-initialization": (b"webkitwebprocess", b"web process crashed", b"webkitwebview"),
    "display-initialization": (b"cannot open display", b"failed to open display", b"failed to initialize gtk"),
    "graphics-initialization": (b"egl_bad", b"failed to load driver", b"failed to create gbm"),
    "dbus-unavailable": (b"d-bus", b"dbus"),
    "app-panic": (b"panicked at", b"fatal runtime error"),
}


def gui_diagnostic_labels(output):
    output = output.lower()
    return [label for label, tokens in _GUI_DIAGNOSTIC_TOKENS.items()
            if any(token in output for token in tokens)]


# Execute inside GDB, emitting no addresses, paths, symbols, source, or locals.
# Keep debugger subprocess output discarded and report only internal enum values.
_GDB_FAULT_SCRIPT = r"""
import gdb
import os

families = (
    ("webkit", ("libwebkit", "libjavascriptcore", "libwpe")),
    ("display", ("libgtk", "libgdk", "libx11", "libxcb")),
    ("graphics", ("libegl", "libgl", "libgbm", "libdrm", "_dri.so", "libswrast")),
    ("desktop-runtime", ("libgio", "libglib", "libgobject", "libdbus")),
    ("libc-loader", ("libc.so", "ld-linux", "libpthread")),
)

def family(frame):
    pc = frame.pc()
    module = os.path.basename(gdb.solib_name(pc) or "").lower()
    if module:
        return next((label for label, prefixes in families
                     if any(prefix in module for prefix in prefixes)), "other-library")
    symbol = gdb.block_for_pc(pc)
    while symbol is not None and symbol.function is None:
        symbol = symbol.superblock
    if symbol is not None:
        symtab = symbol.function.symtab
        if symtab and os.path.basename(symtab.objfile.filename) == "meow-verge-rev":
            return "app"
    return "unknown-module"

def stopped(event):
    if not isinstance(event, gdb.SignalEvent) or event.stop_signal != "SIGSEGV":
        return
    frames = []
    frame = gdb.newest_frame()
    while frame is not None and len(frames) < 10:
        try:
            frames.append(family(frame))
            frame = frame.older()
        except (gdb.error, RuntimeError):
            frames.append("unknown-module")
            break
    with open(os.environ["MVR_GDB_RECEIPT"], "x", encoding="ascii") as output:
        output.write(",".join(frames))

gdb.events.stop.connect(stopped)
gdb.execute("run")
"""
_GUI_FAULT_FAMILIES = {
    "webkit", "display", "graphics", "desktop-runtime", "libc-loader",
    "other-library", "app", "unknown-module",
}


def gui_fault_receipt(env):
    if env.get("MVR_ARCH_FAULT_DIAGNOSTIC") != "1":
        return
    # Reattempt only after the direct launch independently observed SIGSEGV.
    # Preserve ASLR, namespace and GX variables; opt out of debugger scripts,
    # remote symbol retrieval, shell startup and crash dumps.
    with tempfile.TemporaryDirectory(prefix="mvr-gdb-", dir=env["XDG_RUNTIME_DIR"]) as tmp:
        script = Path(tmp) / "fault.py"
        receipt = Path(tmp) / "receipt"
        script.write_text(_GDB_FAULT_SCRIPT)
        local = dict(env, MVR_GDB_RECEIPT=str(receipt), DEBUGINFOD_URLS="")
        args = ["/usr/bin/gdb", "-nx", "-nh", "-batch",
                "-iex", "set auto-load off", "-iex", "set debuginfod enabled off",
                "-ex", "set startup-with-shell off", "-ex", "set disable-randomization off",
                "-x", str(script), "--args", "/usr/bin/meow-verge-rev"]
        try:
            app = subprocess.Popen(args, env=local, stdin=subprocess.DEVNULL,
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                   start_new_session=True)
            try:
                app.wait(timeout=12)
            except subprocess.TimeoutExpired:
                print("Arch GUI debugger: time budget exceeded", file=sys.stderr)
            finally:
                # Also reap any hanging inferior descendants in the fresh group.
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(app.pid, signal.SIGKILL)
                app.wait(timeout=3)
        except (OSError, subprocess.TimeoutExpired):
            print("Arch GUI debugger: unavailable", file=sys.stderr)
            return
        if not receipt.is_file():
            print("Arch GUI debugger: no SIGSEGV receipt", file=sys.stderr)
            return
        with receipt.open("rb") as content:
            raw = content.read(200).decode("ascii", errors="replace")
        frames = raw.split(",")
        if not (0 < len(frames) <= 10 and set(frames) <= _GUI_FAULT_FAMILIES):
            print("Arch GUI debugger: invalid receipt", file=sys.stderr)
            return
        print("Arch GUI debugger: SIGSEGV families=" + ",".join(frames), file=sys.stderr)


# Native Arch WebKitGTK control, with no Tauri code, service requests, network
# navigation or app configuration. Keep the same display, sandbox and uid.
_NATIVE_PHASE = r"""
#include <stdio.h>
#include <stdlib.h>

static void phase(const char *label) {
    const char *runtime = getenv("XDG_RUNTIME_DIR");
    char path[4096];
    if (runtime == NULL)
        return;
    int n = snprintf(path, sizeof path, "%s/mvr-native-phase", runtime);
    if (n < 0 || (size_t)n >= sizeof path)
        return;
    FILE *out = fopen(path, "a");
    if (out != NULL) {
        fprintf(out, "%s\n", label);
        fclose(out);
    }
}
"""

# Only GTK is a link-time dependency. This distinguishes WebKit shared library
# load/initialization from GUI object construction in a separate child.
_WEBKIT_DLOPEN = _NATIVE_PHASE + r"""
#include <dlfcn.h>
#include <gtk/gtk.h>
#include <string.h>

int main(int argc, char **argv) {
    phase("main");
    if (!gtk_init_check(&argc, &argv))
        return 20;
    phase("gtk-ready");
    if (argc == 2 && strcmp(argv[1], "--gtk-only") == 0)
        return 0;
    void *handle = dlopen("libwebkit2gtk-4.1.so.0", RTLD_NOW | RTLD_LOCAL);
    if (handle == NULL)
        return 25;
    phase("dlopen-returned");
    return 0;
}
"""

_JSC_CONTROL = _NATIVE_PHASE + r"""
#include <jsc/jsc.h>

int main(void) {
    phase("main");
    JSCContext *context = jsc_context_new();
    if (context == NULL)
        return 26;
    phase("jsc-context-created");
    JSCValue *result = jsc_context_evaluate(context, "6 * 7", -1);
    if (result == NULL || !jsc_value_is_number(result) || jsc_value_to_int32(result) != 42)
        return 27;
    phase("jsc-value-matched");
    g_object_unref(result);
    g_object_unref(context);
    return 0;
}
"""

_NATIVE_PHASES = {
    "main", "gtk-ready", "dlopen-returned", "window-created", "view-created",
    "show-returned", "load-returned", "committed", "finished", "fixture-title",
    "webkit-context-created", "jsc-context-created", "jsc-value-matched",
}


def last_webkit_phase(desktop):
    path = Path(desktop["XDG_RUNTIME_DIR"]) / "mvr-native-phase"
    try:
        with path.open("rb") as stream:
            raw = stream.read(257)
    except FileNotFoundError:
        return "no-main-marker"
    labels = raw.decode("ascii", errors="replace").splitlines()
    if len(raw) > 256 or not labels or not set(labels) <= _NATIVE_PHASES:
        return "invalid-marker"
    return labels[-1]


_WEBKIT_CONTROL = _NATIVE_PHASE + r"""
#include <gtk/gtk.h>
#include <webkit2/webkit2.h>

enum load_event { STARTED, COMMITTED, FINISHED, FIXTURE_TITLE, FAILED, TERMINATED };
struct load_state { gboolean committed, finished, fixture_title; int outcome; };
static struct load_state state = { .outcome = 22 };

static void advance(struct load_state *current, enum load_event event) {
    if (current->outcome != 22)
        return;
    switch (event) {
    case STARTED:
        current->committed = current->finished = current->fixture_title = FALSE;
        break;
    case COMMITTED: current->committed = TRUE; break;
    case FINISHED: if (current->committed) current->finished = TRUE; break;
    case FIXTURE_TITLE: current->fixture_title = TRUE; break;
    case FAILED: current->outcome = 23; break;
    case TERMINATED: current->outcome = 21; break;
    }
    if (current->outcome == 22 && current->committed && current->finished && current->fixture_title)
        current->outcome = 0;
}

static gboolean check_transitions(void) {
    struct load_state good = { .outcome = 22 }, failed = { .outcome = 22 };
    struct load_state no_title = { .outcome = 22 }, no_commit = { .outcome = 22 };
    advance(&good, COMMITTED);
    advance(&good, FINISHED);
    advance(&good, FIXTURE_TITLE);
    advance(&failed, COMMITTED);
    advance(&failed, FAILED);
    advance(&failed, STARTED);
    advance(&failed, COMMITTED);
    advance(&failed, FIXTURE_TITLE);
    advance(&failed, FINISHED);
    advance(&no_title, COMMITTED);
    advance(&no_title, FINISHED);
    advance(&no_commit, FIXTURE_TITLE);
    advance(&no_commit, FINISHED);
    advance(&no_commit, COMMITTED);
    if (no_commit.outcome != 22)
        return FALSE;
    advance(&no_commit, FINISHED);
    advance(&no_title, STARTED);
    advance(&no_title, FIXTURE_TITLE);
    advance(&no_title, FINISHED);
    return good.outcome == 0 && failed.outcome == 23 &&
           no_title.outcome == 22 && no_commit.outcome == 0;
}

static void loaded(WebKitWebView *view, WebKitLoadEvent event, gpointer data) {
    (void)view;
    (void)data;
    if (event == WEBKIT_LOAD_STARTED)
        advance(&state, STARTED);
    if (event == WEBKIT_LOAD_COMMITTED) {
        phase("committed");
        advance(&state, COMMITTED);
    }
    if (event == WEBKIT_LOAD_FINISHED) {
        phase("finished");
        advance(&state, FINISHED);
        if (state.outcome == 0)
            gtk_main_quit();
    }
}

static void title_changed(WebKitWebView *view, GParamSpec *spec, gpointer data) {
    (void)spec;
    (void)data;
    if (g_strcmp0(webkit_web_view_get_title(view), "mvr-offline-control") == 0) {
        phase("fixture-title");
        advance(&state, FIXTURE_TITLE);
        if (state.outcome == 0)
            gtk_main_quit();
    }
}

static gboolean failed(WebKitWebView *view, WebKitLoadEvent event,
                       const char *uri, GError *error, gpointer data) {
    (void)view;
    (void)event;
    (void)uri;
    (void)error;
    (void)data;
    advance(&state, FAILED);
    gtk_main_quit();
    return TRUE;
}

static void terminated(WebKitWebView *view, WebKitWebProcessTerminationReason reason,
                       gpointer data) {
    (void)view;
    (void)reason;
    (void)data;
    advance(&state, TERMINATED);
    gtk_main_quit();
}

static gboolean expired(gpointer data) {
    (void)data;
    gtk_main_quit();
    return G_SOURCE_REMOVE;
}

int main(int argc, char **argv) {
    phase("main");
    if (!check_transitions())
        return 24;
    gboolean context_only = argc == 2 && g_strcmp0(argv[1], "--context-only") == 0;
    if (!gtk_init_check(NULL, NULL))
        return 20;
    phase("gtk-ready");
    if (context_only) {
        WebKitWebContext *context = webkit_web_context_get_default();
        if (context == NULL)
            return 28;
        phase("webkit-context-created");
        return 0;
    }
    GtkWidget *window = gtk_window_new(GTK_WINDOW_TOPLEVEL);
    phase("window-created");
    GtkWidget *view = webkit_web_view_new();
    phase("view-created");
    g_signal_connect(view, "load-changed", G_CALLBACK(loaded), NULL);
    g_signal_connect(view, "notify::title", G_CALLBACK(title_changed), NULL);
    g_signal_connect(view, "load-failed", G_CALLBACK(failed), NULL);
    g_signal_connect(view, "web-process-terminated", G_CALLBACK(terminated), NULL);
    gtk_container_add(GTK_CONTAINER(window), view);
    gtk_widget_show_all(window);
    phase("show-returned");
    g_timeout_add_seconds(5, expired, NULL);
    webkit_web_view_load_html(WEBKIT_WEB_VIEW(view), "<title>mvr-offline-control</title><p>offline fixture</p>", NULL);
    phase("load-returned");
    gtk_main();
    return state.outcome;
}
"""


def native_arch_versions(env):
    packages = ("gtk3", "webkit2gtk-4.1", "glibc")
    try:
        raw = subprocess.check_output(["/usr/bin/pacman", "-Q", *packages],
                                      env=env, stderr=subprocess.DEVNULL, timeout=4).decode("ascii")
        versions = dict(line.split() for line in raw.splitlines())
        if set(versions) != set(packages) or not all(
                re.fullmatch(r"[A-Za-z0-9.+:_-]{1,64}", value) for value in versions.values()):
            raise ValueError("unexpected version receipt")
    except (OSError, ValueError, subprocess.TimeoutExpired, subprocess.CalledProcessError):
        print("Arch native WebKit versions: unavailable", file=sys.stderr)
        return
    if os.uname().machine == "aarch64":
        version_line = " ".join(f"{name}={versions[name]}" for name in packages)
        print(f"Arch native WebKit versions: arch=aarch64 page-size={os.sysconf('SC_PAGE_SIZE')} "
              f"{version_line}", file=sys.stderr)


def webkit_control_receipt(env):
    if env.get("MVR_ARCH_FAULT_DIAGNOSTIC") != "1":
        return
    native_arch_versions(env)
    with tempfile.TemporaryDirectory(prefix="mvr-webkit-control-", dir="/tmp") as tmp:
        source = Path(tmp) / "control.c"
        binary = Path(tmp) / "control"
        source.write_text(_WEBKIT_CONTROL)
        try:
            flags = subprocess.check_output(
                ["/usr/bin/pkg-config", "--cflags", "--libs", "webkit2gtk-4.1"],
                env=env, stderr=subprocess.DEVNULL, text=True, timeout=4)
            built = subprocess.run(
                ["/usr/bin/cc", str(source), "-o", str(binary), *shlex.split(flags)],
                env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
            if built.returncode != 0:
                print("Arch native WebKitGTK control: compile unavailable", file=sys.stderr)
                return
        except (OSError, subprocess.TimeoutExpired, subprocess.CalledProcessError):
            print("Arch native WebKitGTK control: prerequisites unavailable", file=sys.stderr)
            return
        loader_source = Path(tmp) / "loader.c"
        loader_binary = Path(tmp) / "loader"
        loader_source.write_text(_WEBKIT_DLOPEN)
        try:
            gtk = subprocess.check_output(
                ["/usr/bin/pkg-config", "--cflags", "--libs", "gtk+-3.0"],
                env=env, stderr=subprocess.DEVNULL, text=True, timeout=4)
            subprocess.run(
                ["/usr/bin/cc", str(loader_source), "-o", str(loader_binary),
                 *shlex.split(gtk), "-ldl"], env=env, stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL, timeout=10, check=True)
            for variant, args in (("gtk-only", ("--gtk-only",)), ("webkit-dlopen", ())):
                status, phase = run_webkit_control(loader_binary, env, None, False, *args)
                result = {0: "passed", 20: "gtk-unavailable", 25: "dlopen-rejected",
                          -signal.SIGSEGV: "sigsegv"}.get(status, "unavailable-or-other-exit")
                print(f"Arch loader control: variant={variant}; outcome={result}; phase={phase}",
                      file=sys.stderr)
        except (OSError, subprocess.TimeoutExpired, subprocess.CalledProcessError):
            print("Arch GTK-only WebKit dlopen control: prerequisites unavailable", file=sys.stderr)
        status, phase = run_webkit_control(binary, env, None, False, "--context-only")
        outcome = {0: "passed", 20: "gtk-unavailable", 28: "no-context",
                   -signal.SIGSEGV: "sigsegv"}.get(status, "unavailable-or-other-exit")
        print(f"Arch WebKit context control: outcome={outcome}; phase={phase}", file=sys.stderr)
        jsc_source = Path(tmp) / "jsc.c"
        jsc_binary = Path(tmp) / "jsc"
        jsc_source.write_text(_JSC_CONTROL)
        try:
            jsc = subprocess.check_output(
                ["/usr/bin/pkg-config", "--cflags", "--libs", "javascriptcoregtk-4.1"],
                env=env, stderr=subprocess.DEVNULL, text=True, timeout=4)
            subprocess.run(
                ["/usr/bin/cc", str(jsc_source), "-o", str(jsc_binary), *shlex.split(jsc)],
                env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10, check=True)
            status, phase = run_webkit_control(jsc_binary, env, None, False)
            outcome = {0: "passed", 26: "no-context", 27: "wrong-value",
                       -signal.SIGSEGV: "sigsegv"}.get(status, "unavailable-or-other-exit")
            print(f"Arch standalone JavaScriptCore control: outcome={outcome}; phase={phase}",
                  file=sys.stderr)
        except (OSError, subprocess.TimeoutExpired, subprocess.CalledProcessError):
            print("Arch standalone JavaScriptCore control: prerequisites unavailable", file=sys.stderr)
        try:
            account = pwd.getpwnam("builder")
        except KeyError:
            print("Arch native WebKitGTK control: synthetic builder unavailable", file=sys.stderr)
            return
        if account.pw_uid == 0 or account.pw_gid == 0:
            print("Arch native WebKitGTK control: invalid synthetic builder", file=sys.stderr)
            return
        for user, session_bus in ((False, False), (False, True), (True, False), (True, True)):
            identity = account if user else None
            status, phase = run_webkit_control(binary, env, identity, session_bus)
            mode = f"uid={'builder' if user else 'root'}; session={'private' if session_bus else 'absent'}"
            outcome = {0: "offline-page-loaded", 20: "gtk-display-unavailable",
                       21: "web-process-terminated", 22: "web-load-timeout",
                       23: "web-load-failed", 24: "invalid-control-transitions",
                       -signal.SIGSEGV: "sigsegv"}.get(status, "unavailable-or-other-exit")
            print(f"Arch native WebKitGTK control: {mode}; outcome={outcome}; phase={phase}", file=sys.stderr)
            if user and session_bus and status == 0:
                package_window_control(env, account)


@contextlib.contextmanager
def private_desktop_case(base, identity, session_bus):
    # Exactly the same X/graphics configuration; separate fresh writable
    # application paths. Neither uid reads its real home nor system/session bus.
    with tempfile.TemporaryDirectory(prefix="mvr-webkit-case-", dir="/tmp") as tmp:
        root = Path(tmp)
        uid = 0 if identity is None else identity.pw_uid
        gid = 0 if identity is None else identity.pw_gid
        desktop = {key: base[key] for key in (
            "PATH", "DISPLAY", "GDK_BACKEND", "GSETTINGS_BACKEND", "XDG_SESSION_TYPE",
            "WEBKIT_DISABLE_COMPOSITING_MODE", "LIBGL_ALWAYS_SOFTWARE", "LANG", "LC_ALL")}
        for key in ("HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME",
                    "XDG_RUNTIME_DIR", "XDG_STATE_HOME"):
            directory = root / key.lower()
            directory.mkdir(mode=0o700)
            os.chown(directory, uid, gid)
            desktop[key] = str(directory)
        desktop["DBUS_SYSTEM_BUS_ADDRESS"] = f"unix:path={root}/no-system-bus"
        if not session_bus:
            desktop["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={root}/no-session-bus"
        launch = [] if identity is None else ["/usr/bin/runuser", "-u", "builder", "--"]
        launch += ["/usr/bin/env", "-i", *(f"{k}={v}" for k, v in desktop.items())]
        if session_bus:
            launch += ["/usr/bin/dbus-run-session", "--"]
        local_binary = root / "control"
        yield root, launch, desktop, local_binary


@contextlib.contextmanager
def diagnostic_session(args):
    process = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, start_new_session=True)
    try:
        yield process
    finally:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=3)


def run_webkit_control(binary, env, identity, session_bus, *args):
    with private_desktop_case(env, identity, session_bus) as (root, launch, desktop, local_binary):
        shutil.copy2(binary, local_binary)
        if identity:
            os.chown(local_binary, identity.pw_uid, identity.pw_gid)
            os.chown(root, identity.pw_uid, identity.pw_gid)
        try:
            with diagnostic_session([*launch, str(local_binary), *args]) as process:
                status = process.wait(timeout=9)
                # runuser/dbus-run-session return shell-form status for some
                # inferior signals; preserve the comparator's fixed receipt.
                if status == 128 + signal.SIGSEGV:
                    status = -signal.SIGSEGV
        except (OSError, subprocess.TimeoutExpired):
            status = None
        return status, last_webkit_phase(desktop)


def package_window_control(env, account):
    # Check desktop mapping only. A new user does not own the existing root
    # service session and must not publish the main upgrade's approval receipt.
    with private_desktop_case(env, account, True) as (root, launch, desktop, _):
        data = Path(desktop["XDG_DATA_HOME"])
        for source in Path(env["XDG_DATA_HOME"]).iterdir():
            if source.name not in {
                    "io.github.bryanheby.meow-verge-rev", "io.github.bryanheby.meow-verge-rev.dev"}:
                continue
            for relative in ("verge.yaml", "profiles.yaml", "profiles/local.yaml"):
                output = data / source.name / relative
                output.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
                shutil.copyfile(source / relative, output)
        for path in data.rglob("*"):
            os.chown(path, account.pw_uid, account.pw_gid)
        os.chown(root, account.pw_uid, account.pw_gid)
        try:
            with diagnostic_session([*launch, "/usr/bin/meow-verge-rev"]) as process:
                # Match the packaged app class, not the wrapper PID. No
                # other MVR process is launched on this disposable Xvfb.
                def package_visible():
                    if process.poll() is not None:
                        raise AssertionError("diagnostic package exited")
                    windows = subprocess.run(
                        ["/usr/bin/xdotool", "search", "--onlyvisible", "--class", "meow-verge"],
                        env=desktop, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                        timeout=3)
                    return windows.returncode == 0
                eventually("diagnostic package window", package_visible, seconds=8)
            outcome = "window-visible"
        except (OSError, AssertionError, subprocess.TimeoutExpired):
            outcome = "window-not-observed"
        print(f"Arch package window control: uid=builder; session=private; outcome={outcome}",
              file=sys.stderr)


@contextlib.contextmanager
def diagnostic_gui_app(env):
    # Drain the pipe even if the application emits more than the sample limit.
    # Keep only the first 16 KiB; report categories (not snippets) on failure.
    sample = bytearray()
    if env.get("MVR_ARCH_FAULT_DIAGNOSTIC") == "1":
        resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    with child("/usr/bin/meow-verge-rev", env=env, stdout=subprocess.PIPE,
               stderr=subprocess.STDOUT) as app:
        def drain():
            while chunk := app.stdout.read1(4096):
                remaining = 16384 - len(sample)
                if remaining > 0:
                    sample.extend(chunk[:remaining])

        reader = threading.Thread(target=drain, daemon=True)
        reader.start()
        try:
            yield app
        except (AssertionError, OSError, subprocess.TimeoutExpired):
            # Process exit normally closes its pipe. A descendant retaining the
            # writer never keeps the fixture waiting for diagnostics.
            reader.join(timeout=0.25)
            labels = gui_diagnostic_labels(bytes(sample))
            status = app.poll()
            code = "running" if status is None else str(status)
            print(f"Arch direct GUI diagnostic: exit={code}; sampled={bool(sample)}; "
                  f"categories={','.join(labels) or 'unclassified'}", file=sys.stderr)
            if status == -signal.SIGSEGV:
                webkit_control_receipt(env)
                gui_fault_receipt(env)
            raise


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
        if line not in (b"GET /tunnel-proof HTTP/1.1", b"HEAD /tunnel-proof HTTP/1.1"):
            return
        if not self.read_headers():
            return
        # The core reports integer milliseconds; even on a fast runner a
        # successful probe must not be truncated to the UI's zero sentinel.
        time.sleep(0.020)
        self.wfile.write(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
        self.wfile.flush()
        print("CONNECT", flush=True)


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

    def hover(self, description, expression):
        element = self.element(description, expression)
        self.request("POST", self.session + "/actions", {"actions": [{
            "type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"},
            "actions": [{"type": "pointerMove", "duration": 100, "x": 0, "y": 0,
                         "origin": {DRIVER_ELEMENT: element}}]
        }]})


def gui(root, proxy_port, events, peer_input, approval_digest=None, direct_window=False):
    profile = {
        "mode": "rule", "allow-lan": False, "log-level": "warning",
        "dns": {"enable": True, "proxy-server-nameserver": [f"udp://{PROXY_IP}:53"]},
        "proxies": [{"name": NODE, "type": "http", "server": PROXY_HOST, "port": proxy_port}],
        "proxy-groups": [{"name": GROUP, "type": "select", "proxies": [NODE]}],
        "rules": [f"MATCH,{GROUP}"],
    }
    preferences = (
        "language: zh\nenable_system_proxy: false\nenable_proxy_guard: false\n"
        "enable_tun_mode: false\nenable_auto_launch: false\nenable_silent_start: false\n"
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

    service_bin = ("/var/lib/meow-verge-service/install/meow-verge-service"
                   if approval_digest else "/usr/bin/meow-verge-service")
    with child("Xvfb", "-displayfd", "1", "-screen", "0", "1280x850x24", "-nolisten", "tcp", "-ac",
               env=env, stdout=subprocess.PIPE, text=True) as display:
        env["DISPLAY"] = ":" + display.stdout.readline().strip()
        with child("openbox", env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL), \
                child(service_bin, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as service:
            eventually("private native service socket", Path("/run/meow-verge-service/service.sock").is_socket)
            if direct_window:
                with diagnostic_gui_app(env) as app:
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
                    if approval_digest:
                        eventually("packaged app in service mode",
                                   lambda: driver.read("document.body.innerText.includes('服务模式')"))
                        verify_upgraded_launch(service.pid, approval_digest)
                    else:
                        exercise(driver, events, peer_input)
                finally:
                    driver.request("DELETE", driver.session)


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
    tun_switch = f"document.querySelector({json.dumps(TUN_SWITCH)})"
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
        driver.click("Home TUN tab", "[...document.querySelectorAll('[role=tab]')].find(x=>x.textContent.includes('虚拟网卡模式'))")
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
    if len(sys.argv) != 1 or os.getpid() != 1 or links() != {"lo"}:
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
            gui(Path(tmp), int(port), events, physical.stdin)
        finally:
            dns.shutdown()


if __name__ == "__main__":
    main()
