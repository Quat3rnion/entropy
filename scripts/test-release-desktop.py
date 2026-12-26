#!/usr/bin/env python3
"""Smoke-check the Linux desktop client. Run under Xvfb with python-xlib."""
import argparse
import http.server
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, build_opener

from Xlib import X, display, protocol


def check_runtime(process):
    """Check actual mappings, including children started after the window opens."""
    found = set()
    for proc in Path("/proc").glob("[0-9]*"):
        try:
            if os.getsid(int(proc.name)) != process.pid:
                continue
            maps = (proc / "maps").read_text().splitlines()
        except (ProcessLookupError, FileNotFoundError, PermissionError):
            continue
        paths = {Path(line.split(None, 5)[5]) for line in maps if "/" in line}
        for path in paths:
            name = path.name.removesuffix(".real")
            if name not in {"entropy-desktop", "entropy-server", "WebKitWebProcess", "WebKitNetworkProcess"}:
                continue
            lib = next(parent for parent in path.parents if parent.name == "usr") / "lib"
            for soname in ("libc.so.6", "ld-linux-x86-64.so.2"):
                loaded = {p for p in paths if p.name == soname}
                assert loaded == {lib / soname}, (name, soname, loaded)
            found.add(name)
    return found == {"entropy-desktop", "entropy-server", "WebKitWebProcess", "WebKitNetworkProcess"}


def check_worker(command, env=None, lib=None):
    """The worker has no --help; without arguments it must start and exit 64."""
    env = dict(os.environ if env is None else env)
    if lib:
        env["LD_DEBUG"] = "libs"
    result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=60)
    assert result.returncode == 64, (result.returncode, result.stderr)
    assert "entropy-experiment-worker: --transport is required" in result.stderr, result.stderr
    if lib:
        assert f"calling init: {lib}/libc.so.6" in result.stderr, result.stderr


def until(check, seconds=30):
    timeout = time.monotonic() + seconds
    while time.monotonic() < timeout:
        if value := check():
            return value
        time.sleep(0.1)
    raise AssertionError("Timed out waiting for " + check.__name__)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("appimage", nargs="?", type=Path)
    parser.add_argument("--flatpak", action="store_true")
    parser.add_argument("--native", type=Path, metavar="BINARY", help="check remote mode only")
    args = parser.parse_args()
    if sum((args.appimage is not None, args.flatpak, args.native is not None)) != 1:
        parser.error("pass the AppImage path, --flatpak, or --native BINARY")
    x = display.Display()
    root = x.screen().root

    def find_window(title):
        for w in root.query_tree().children:
            try:
                if w.get_wm_name() == title and w.get_attributes().map_state == X.IsViewable:
                    # The temporary startup dialog has the same title as the panel.
                    if title == "Entropy" and w.get_geometry().height < 300:
                        continue
                    return w
            except Exception:
                # An unrelated window can close between inspection and retrieval.
                continue
        return None

    def close_window(window):
        window.send_event(protocol.event.ClientMessage(
            window=window, client_type=x.intern_atom("WM_PROTOCOLS"),
            data=(32, [x.intern_atom("WM_DELETE_WINDOW"), X.CurrentTime, 0, 0, 0]),
        ))
        x.flush()

    opener = build_opener(ProxyHandler({}))
    with tempfile.TemporaryDirectory(prefix="entropy-desktop-test-") as scratch:
        data_env = {
            "XDG_CONFIG_HOME": scratch + "/config",
            "XDG_DATA_HOME": scratch + "/data",
            "XDG_CACHE_HOME": scratch + "/cache",
            "APPIMAGE_EXTRACT_AND_RUN": "1",
            # check_runtime reads the mappings of the controller, which the
            # controller does not allow to other processes by default.
            "ENTROPY_ALLOW_PROCESS_READ": "1",
        }
        # The bundled controller must never refresh prices from models.dev.
        # Seed the same empty local catalog that Controller::seed_fixture_catalog
        # writes for Rust tests into the app data directory the desktop uses
        # (XDG_DATA_HOME/<identifier>/controller, see crates/desktop/src/main.rs),
        # and keep any stale refresh on a dead loopback unless the caller
        # already set a URL (the offline pricing tripwire sets one).
        catalog = Path(data_env["XDG_DATA_HOME"]) / "software.lumina.entropy" / "controller"
        catalog.mkdir(parents=True, exist_ok=True)
        (catalog / "models-dev.json").write_text('{"fixture":{"models":{}}}')
        data_env["ENTROPY_MODELS_DEV_URL"] = os.environ.get("ENTROPY_MODELS_DEV_URL") or "http://127.0.0.1:0"
        if args.flatpak:
            command = ["flatpak", "run", "--user", "--nosocket=wayland", "--socket=x11",
                       "--env=GDK_BACKEND=x11",
                       f"--filesystem={scratch}",
                       *(f"--env={k}={v}" for k, v in data_env.items()),
                       "software.lumina.Entropy"]
            env = os.environ
        else:
            command = [str((args.native or args.appimage).resolve())]
            env = {**os.environ, **data_env}
            env["ENTROPY_BWRAP"] = scratch + "/missing-bwrap"
        log = Path(scratch) / "desktop.log"
        if args.flatpak:
            check_worker(["flatpak", "run", "--user", "--command=entropy-experiment-worker",
                          "software.lumina.Entropy"])
            print("The Flatpak experiment worker starts.")
        elif args.appimage:
            subprocess.run([command[0], "--appimage-extract"], cwd=scratch, check=True,
                           stdout=subprocess.DEVNULL, timeout=120)
            usr = Path(scratch).resolve() / "squashfs-root" / "usr"
            check_worker([str(usr / "bin" / "entropy-experiment-worker")], lib=usr / "lib")
            print("The AppImage experiment worker starts with the bundled loader and libc.")

        def start(options):
            with log.open("w") as out:
                return subprocess.Popen(command + options, env=env, stdout=out,
                                        stderr=subprocess.STDOUT, start_new_session=True)

        def stop(process):
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGTERM)
                process.wait(timeout=10)

        def local_url():
            match = re.search(r"Bundled controller: (http://127\.0\.0\.1:\d+/)", log.read_text())
            return match.group(1) if match else None

        def check_remote():
            geometry = None

            class Remote(http.server.BaseHTTPRequestHandler):
                def do_GET(self):
                    nonlocal geometry
                    if self.path == "/":
                        media = "text/html"
                        body = "<!doctype html><title>Entropy layout probe</title><script src='/size.js'></script>"
                    elif self.path == "/size.js":
                        media = "text/javascript"
                        body = """
                            function report() {
                                fetch(`/size/${innerWidth}/${innerHeight}/${devicePixelRatio}`);
                            }
                            addEventListener("resize", report);
                            report();
                        """
                    else:
                        media, body = "application/json", "[]"
                        if self.path.startswith("/size/"):
                            geometry = tuple(map(float, self.path.split("/")[2:]))
                    self.send_response(200)
                    self.send_header("Content-Type", media)
                    self.end_headers()
                    self.wfile.write(body.encode())

            with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Remote) as server:
                threading.Thread(target=server.serve_forever, daemon=True).start()
                process = start(["--controller", f"http://127.0.0.1:{server.server_port}/"])
                try:
                    window = until(lambda: find_window("Entropy"))

                    def check_viewport(current):
                        native = window.get_geometry()
                        width, height, scale = current
                        print(f"Window: {native.width}x{native.height}; WebView: {width:g}x{height:g} at {scale:g}x.")
                        # Allow for the native update strip and client-side decorations.
                        assert 0 <= native.width / scale - width <= 64, (native, current)
                        assert 0 <= native.height / scale - height <= 100, (native, current)
                        return height, scale

                    initial_height, scale = check_viewport(until(lambda: geometry))
                    before = window.get_geometry()
                    window.configure(height=before.height - round(200 * scale))
                    x.flush()

                    def resized_viewport():
                        current = geometry
                        return current if current[1] != initial_height else None

                    resized = check_viewport(until(resized_viewport))
                    assert resized == (initial_height - 200, scale), (initial_height, resized)
                    assert not local_url()
                    print("Remote panel fills the native window below the update strip before and after resize.")
                except BaseException:
                    print(log.read_text())
                    raise
                finally:
                    stop(process)
                    server.shutdown()

        if args.native:
            check_remote()
            return

        def read(path):
            with opener.open(url + path, timeout=1) as response:
                return response.read()

        process = start([])
        try:
            window = until(lambda: find_window("Set up Entropy"))
            assert not local_url(), "First run started a controller without a choice"
            close_window(window)
            assert process.wait(timeout=10) == 0
            print("First run opens the connection choice before starting a controller.")
        except BaseException:
            print(log.read_text())
            raise
        finally:
            stop(process)

        process = start(["--local"])
        try:
            url = until(local_url)
            window = until(lambda: find_window("Entropy"))
            health = json.loads(read("api/health"))
            assert health["status"] == "ok", health
            assert health["storage"]["backend"] == "sqlite", health
            assert health["sandbox_warmup"] in {"preparing", "ready", "failed", "not_required"}, health
            assert re.search(rb"<title>Entropy(?: operator)?</title>", read(""))
            if args.flatpak:
                def api(path, body=None, token=None):
                    from urllib.request import Request
                    headers = {"Content-Type": "application/json"}
                    if token:
                        headers["Authorization"] = f"Bearer {token}"
                    request = Request(url + path, json.dumps(body).encode() if body else None, headers)
                    return json.load(opener.open(request, timeout=5))

                import secrets
                setup = {"name": "smoke", "password": secrets.token_urlsafe(24)}
                token = api("api/auth/setup", setup)["token"]
                status = api("api/sandbox", token=token)
                assert not status["available"]
                assert "Connect to a remote controller" in status["reason"]
                project = api("api/projects", {"name": "smoke"}, token)["id"]
                card = api(f"api/projects/{project}/cards", {"title": "smoke"}, token)["id"]
                try:
                    api(f"api/cards/{card}/auto-run", {"max_attempts": 1}, token)
                except HTTPError as error:
                    assert error.code == 400 and json.load(error)["error"] == status["reason"]
                else:
                    raise AssertionError("The Flatpak accepted a worker run")
                print(status["reason"])
            else:
                until(lambda: check_runtime(process))
                print("Desktop, controller and WebKit use the bundled loader and libc.")
                assert "Sandboxed runs are unavailable: bwrap unavailable" in log.read_text()
                print("The AppImage reported missing Bubblewrap without stopping the panel.")
            close_window(window)
            assert process.wait(timeout=10) == 0
            try:
                read("api/health")
            except URLError:
                pass
            else:
                raise AssertionError("The bundled controller survived window close")
            print("Local panel and /api/health answered on loopback; closing the window stopped the controller.")
        except BaseException:
            print(log.read_text())
            raise
        finally:
            stop(process)

        check_remote()


if __name__ == "__main__":
    main()
