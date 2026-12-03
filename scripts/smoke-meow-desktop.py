"""Launch the packaged desktop on a private display and verify its Meow child."""

import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time


APP_ID = "io.github.bryanheby.meow-verge-rev"


def sidecar_pid(parent_pid, executable):
    tasks = Path("/proc", str(parent_pid), "task")
    for children in tasks.glob("*/children"):
        try:
            pids = children.read_text().split()
        except FileNotFoundError:
            continue
        for pid in pids:
            try:
                if Path(os.readlink(Path("/proc", pid, "exe"))) == executable:
                    return pid
            except (FileNotFoundError, PermissionError):
                pass
    return None


def visible_window(pid, env):
    result = subprocess.run(
        ["xdotool", "search", "--all", "--onlyvisible", "--pid", str(pid), "--name", "^MeowZ Verge Reg$"],
        env=env,
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        timeout=3,
    )
    if result.returncode == 0 and result.stdout.strip():
        return result.stdout.splitlines()[0]
    return None


def tail(path):
    with path.open("rb") as stream:
        stream.seek(max(0, path.stat().st_size - 32 * 1024))
        return stream.read().decode("utf-8", errors="replace")


def run(app, core, root, display):
    env = {key: value for key, value in os.environ.items() if not key.lower().endswith("_proxy")}
    for key, folder in (
        ("HOME", "home"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_RUNTIME_DIR", "runtime"),
        ("XDG_STATE_HOME", "state"),
    ):
        path = root / folder
        path.mkdir(mode=0o700)
        env[key] = str(path)
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("XAUTHORITY", None)
    env["DISPLAY"] = display
    env["GDK_BACKEND"] = "x11"
    env["GSETTINGS_BACKEND"] = "memory"
    env["XDG_SESSION_TYPE"] = "x11"
    env["DBUS_SYSTEM_BUS_ADDRESS"] = f"unix:path={root}/runtime/no-system-bus"

    data = Path(env["XDG_DATA_HOME"]) / APP_ID
    data.mkdir()
    (data / "verge.yaml").write_text(
        "enable_system_proxy: false\n"
        "enable_proxy_guard: false\n"
        "enable_tun_mode: false\n"
        "enable_auto_launch: false\n"
        "enable_silent_start: false\n"
        "auto_check_update: false\n",
        encoding="utf-8",
    )
    output = root / "desktop-output.log"
    with output.open("wb") as log:
        process = subprocess.Popen([app], env=env, stdout=log, stderr=log, start_new_session=True)
        deadline = time.monotonic() + 35
        window = child = None
        try:
            while time.monotonic() < deadline:
                result = process.poll()
                if result is not None:
                    raise RuntimeError(f"desktop exited before opening its window (status {result})")
                window = visible_window(process.pid, env)
                child = sidecar_pid(process.pid, core)
                if window and child:
                    print(f"Packaged MeowZ Verge Reg window {window} is visible with bundled sidecar PID {child}")
                    return
                time.sleep(0.25)
            raise RuntimeError(f"desktop readiness timed out (visible window={window}, bundled sidecar PID={child})")
        except (RuntimeError, subprocess.TimeoutExpired):
            for path in (output, data / "logs/startup.log", data / "logs/latest.log"):
                if path.is_file():
                    print(f"--- {path.name} ---\n{tail(path)}", file=sys.stderr)
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    pass
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait(timeout=5)


def smoke(app, core, root):
    # The workflow gives Xvfb private network/IPC namespaces and a private /tmp
    # mount, so neither abstract nor filesystem X11 sockets reach the runner.
    ready = root / "xvfb-display"
    errors = root / "xvfb-errors"
    with ready.open("wb") as display_out, errors.open("wb") as error_out:
        server = subprocess.Popen(
            ["Xvfb", "-displayfd", "1", "-screen", "0", "1280x800x24", "-nolisten", "tcp", "-ac"],
            stdout=display_out,
            stderr=error_out,
        )
        try:
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline and server.poll() is None:
                display = ready.read_text().strip()
                if display.isdigit():
                    run(app, core, root, f":{display}")
                    return
                time.sleep(0.1)
            raise RuntimeError(f"Xvfb could not initialize (status {server.poll()}): {tail(errors)}")
        finally:
            if server.poll() is None:
                server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: smoke-meow-desktop.py PACKAGED_APP PACKAGED_MEOW")
    with tempfile.TemporaryDirectory(prefix="mvr-gui-smoke-") as directory:
        smoke(Path(sys.argv[1]).resolve(strict=True), Path(sys.argv[2]).resolve(strict=True), Path(directory))
