#!/usr/bin/env python3
"""Smoke-check a packaged desktop client. Run under Xvfb with python-xlib."""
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
    args = parser.parse_args()
    if args.flatpak == (args.appimage is not None):
        parser.error("pass the AppImage path or --flatpak")
    x = display.Display()
    root = x.screen().root

    def find_window(title):
        for w in root.query_tree().children:
            try:
                if w.get_wm_name() == title and w.get_attributes().map_state == X.IsViewable:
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
        }
        if args.flatpak:
            command = ["flatpak", "run", "--user", "--nosocket=wayland", "--socket=x11",
                       "--env=GDK_BACKEND=x11",
                       f"--filesystem={scratch}",
                       *(f"--env={k}={v}" for k, v in data_env.items()),
                       "software.lumina.Entropy"]
            env = os.environ
        else:
            command = [str(args.appimage.resolve())]
            env = {**os.environ, **data_env}
            env["ENTROPY_BWRAP"] = scratch + "/missing-bwrap"
        log = Path(scratch) / "desktop.log"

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
            assert b"<title>Entropy operator</title>" in read("")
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

        got_index = threading.Event()

        class Remote(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                if self.path == "/":
                    self.send_header("Content-Type", "text/html")
                    self.end_headers()
                    self.wfile.write(b"<!doctype html><title>Entropy remote smoke</title>")
                    got_index.set()
                else:
                    self.end_headers()
                    self.wfile.write(b"[]")

        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Remote) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            process = start(["--controller", f"http://127.0.0.1:{server.server_port}/"])
            try:
                assert got_index.wait(20), log.read_text()
                assert not local_url()
                print("Remote mode loaded the supplied panel URL without starting a controller.")
            finally:
                stop(process)
                server.shutdown()


if __name__ == "__main__":
    main()
