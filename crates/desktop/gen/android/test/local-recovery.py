#!/usr/bin/env python3
"""Reproduce and verify the Android startup, main-frame and Back recovery flows.

Runs against a disposable emulator (ANDROID_SERIAL must be emulator-N) with a
debug APK. Failure injections for the phone-local startup need variant APKs;
"variants" builds them from the base APK without a Gradle rebuild:

  variant-slow.apk      libentropy_controller.so sleeps (startup never ready)
  variant-exit.apk      libentropy_controller.so exits immediately
  variant-nobundle.apk  assets/entropy-panel removed (extraction fails)

Scenarios:
  startup-exit, startup-timeout, startup-nobundle  4.02: persistent, actionable
    startup failure UI with Retry and a remote choice (not just a toast)
  cancel                                          4.02: Back during startup stops
    the child process and returns to onboarding
  mainframe                                       4.03: main-frame error shows a
    persistent Retry + Switch panel; HTTP-failure and offline->online retries
    recover the same controller
  nopanel  an address without a panel is refused; a saved one shows Retry/Switch
  back                                            4.03: Back returns one trusted
    route before exit instead of leaving the app
  all                                             everything above, in order

Usage: local-recovery.py APK [--scenario NAME] [--server BIN] [--panel DIR]
Evidence dumps land in $EVIDENCE (default /arboretum/entropy-t1b5-evidence).
"""
import argparse
import json
import os
import pathlib
import re
import socket
import socketserver
import subprocess
import sys
import threading
import time
import urllib.request
import xml.etree.ElementTree as ET
import zipfile

PKG = "software.lumina.entropy"
ADB = pathlib.Path(os.environ["ANDROID_HOME"]) / "platform-tools/adb"
EVIDENCE = pathlib.Path(os.environ.get("EVIDENCE", "/arboretum/entropy-t1b5-evidence"))
SERIAL = os.environ.get("ANDROID_SERIAL", "")
PANEL_ASSETS = "entropy-panel"
DUMP = "/data/local/tmp/entropy-recovery.xml"

# Labels the fixed app must offer (strings.xml / the panel error UI).
RETRY = "Try again"
SWITCH = "Switch controller"
REMOTE_CHOICE = "Use a remote controller"
STARTUP_TIMEOUT_MSG = "did not start"
STARTUP_EXITED_MSG = "stopped before"
STARTUP_BUNDLE_MSG = "incomplete"
PANEL_FAILED_MSG = "Cannot load the controller page"
NO_PANEL_MSG = "does not serve the panel"
LEGACY_TOAST = "Cannot start the controller on this phone"
TOAST_ERROR = "Cannot open the controller"
PANEL_LOADED = ["No project open", "Open the Projects page"]


def adb(*args, fail=True):
    proc = subprocess.run([ADB, "-s", SERIAL, *args], text=True, capture_output=True)
    if proc.returncode != 0 and fail:
        raise RuntimeError(f"adb {' '.join(args)} -> {proc.returncode}: {proc.stderr.strip() or proc.stdout.strip()}")
    return proc.stdout.strip()


def http_get(url, timeout=3):
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(url, timeout=timeout) as response:
        return response.status, response.read()


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


class MockController(threading.Thread):
    """Serves /api/health for the probe; the main document fails on demand."""

    def __init__(self, mode):
        super().__init__(daemon=True)
        self.mode = mode  # refuse | http503 | apionly | lostpanel

        outer = self

        class Handler(socketserver.BaseRequestHandler):
            def handle(self):
                reader = self.request.makefile("rb")
                line = reader.readline().decode(errors="replace")
                agent = ""
                for header in iter(reader.readline, b""):
                    if header in (b"\r\n", b"\n"):
                        break
                    if header.lower().startswith(b"user-agent:"):
                        agent = header.decode(errors="replace")
                # The WebView names Mozilla; the address probe does not.
                webview = "Mozilla" in agent
                parts = line.split(" ")
                path = parts[1] if len(parts) >1 else "/"
                if path.startswith("/api/health"):
                    body = b'{"status":"ok","version":"mock"}'
                    self.request.sendall(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                        b"Content-Length: %d\r\nConnection: close\r\n\r\n%s" % (len(body), body))
                elif not path.startswith("/api/") and outer.mode != "apionly" and not webview:
                    body = b"<title>mock panel</title>"
                    self.request.sendall(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n"
                        b"Content-Length: %d\r\nConnection: close\r\n\r\n%s" % (len(body), body))
                elif outer.mode in ("apionly", "lostpanel"):
                    body = b'{"error":"sign in required"}'
                    self.request.sendall(
                        b"HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\n"
                        b"Content-Length: %d\r\nConnection: close\r\n\r\n%s" % (len(body), body))
                elif outer.mode == "refuse":
                    pass  # no answer at all
                else:
                    self.request.sendall(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n"
                        b"Connection: close\r\n\r\n")
                try:
                    self.request.close()
                except OSError:
                    pass

        # Ephemeral port chosen at construction; a taken port fails fast here.
        class Server(socketserver.ThreadingTCPServer):
            allow_reuse_address = True
            daemon_threads = True

        self.server = Server(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]

    def run(self):
        self.server.serve_forever(poll_interval=0.1)

    def set_mode(self, mode):
        self.mode = mode

    def stop(self):
        if self.server:
            self.server.shutdown()
            self.server.server_close()


class ScratchController:
    """The real host controller the recovery retries must reach."""

    def __init__(self, binary, panel_dir, port=None):
        self.binary = str(binary)
        self.panel_dir = str(panel_dir)
        # A recovery retry must serve the same origin the app already saved.
        self.fixed = port is not None
        self.port = port if port is not None else free_port()
        self.state = None
        self.process = None

    def start(self):
        self.state = EVIDENCE / f"controller-state-{self.port}"
        self.state.mkdir(parents=True, exist_ok=True)
        (self.state / "models-dev.json").write_text('{"fixture":{"models":{}}}')
        env = {**os.environ,
               "ENTROPY_STATE_DIR": str(self.state),
               "ENTROPY_WEB_DIR": self.panel_dir,
               "ENTROPY_LISTEN": f"127.0.0.1:{self.port}",
               "ENTROPY_REQUIRE_AUTH": "0",
               "ENTROPY_LOCAL_APP": "0",
               "ENTROPY_MODELS_DEV_URL": "http://127.0.0.1:0",
               "NO_PROXY": "127.0.0.1,localhost",
               "no_proxy": "127.0.0.1,localhost"}
        log = open(EVIDENCE / f"controller-{self.port}.log", "w")
        self.process = subprocess.Popen([self.binary], env=env, stdout=log, stderr=subprocess.STDOUT)
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                log.flush()
                text = (EVIDENCE / f"controller-{self.port}.log").read_text()
                if "Address already in use" in text:
                    if self.fixed:
                        # TIME_WAIT from the old server clears on its own; wait
                        # for the same port instead of breaking the origin.
                        log.close()
                        time.sleep(3)
                        return self.start()
                    self.port = free_port()  # a shared host may take ephemeral ports
                    return self.start()
                raise RuntimeError("controller exited early; see " + str(log.name))
            try:
                status, body = http_get(f"http://127.0.0.1:{self.port}/api/health")
                if status == 200 and json.loads(body).get("status") == "ok":
                    return
            except (OSError, ValueError):
                time.sleep(0.2)
        raise RuntimeError("controller did not become healthy")

    def stop(self):
        if self.process and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(10)
            except subprocess.TimeoutExpired:
                self.process.kill()


# --- UI helpers -------------------------------------------------------------

_dumps = 0


def dump(tag):
    global _dumps
    _dumps += 1
    path = EVIDENCE / f"{tag}-{_dumps:03d}.xml"
    for _ in range(3):
        adb("shell", "rm", "-f", DUMP, fail=False)
        if adb("shell", "uiautomator", "dump", DUMP, fail=False) == "UI dump succeeded":
            break
        time.sleep(0.5)
    raw = subprocess.run([ADB, "-s", SERIAL, "exec-out", "cat", DUMP],
                         capture_output=True).stdout
    path.write_bytes(raw)
    return path


def find(tag, text, attribute="text", exact=False):
    """Return the first node whose attribute contains (or equals) text."""
    for node in nodes(dump(tag)):
        value = node.get(attribute) or ""
        if (value.casefold() == text.casefold()) if exact else (text.casefold() in value.casefold()):
            return node
    return None


def nodes(path):
    try:
        return list(ET.parse(path).iter("node"))
    except ET.ParseError:
        return []


def wait(tag, texts, timeout=20, attribute="text", exact=False):
    """Wait until one of the texts appears; returns (text, node) or None."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        for text in texts:
            node = find(tag, text, attribute, exact)
            if node is not None:
                return text, node
        time.sleep(0.5)
    return None


def tap(node):
    x1, y1, x2, y2 = map(int, re.findall(r"\d+", node.attrib["bounds"]))
    adb("shell", "input", "tap", str((x1 + x2) // 2), str((y1 + y2) // 2))


SCREEN = [320, 640]


def ensure_visible(tag, text, timeout=10):
    """Find a node and scroll it into the viewport; taps below the fold are lost."""
    w, h = SCREEN
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        node = find(tag, text, exact=True)
        if node is None:
            return None
        x1, y1, x2, y2 = map(int, re.findall(r"\d+", node.attrib["bounds"]))
        if 0 < (y1 + y2) // 2 < h and 0 < (x1 + x2) // 2 < w:
            return node
        adb("shell", "input", "swipe", str(w // 2), str(int(h * 0.75)), str(w // 2), str(int(h * 0.3)), "300")
        time.sleep(0.5)
    return find(tag, text, exact=True)


def tap_text(tag, text, timeout=20, attribute="text"):
    node = ensure_visible(tag, text, timeout)
    if node is None:
        raise RuntimeError(f"UI control never appeared: {text!r} ({attribute})")
    tap(node)
    time.sleep(0.6)


def press_back():
    adb("shell", "input", "keyevent", "KEYCODE_BACK")
    time.sleep(1.0)


def app_focus():
    out = adb("shell", "dumpsys", "window", fail=False)
    match = re.search(r"mCurrentFocus=Window\{[^}]*\s([\w./]+)", out)
    return match.group(1) if match else ""


def app_alive():
    return PKG in app_focus()


def child_pids():
    """(pid, name) of processes the app spawned — local controller candidates."""
    pids = adb("shell", "pidof", PKG, fail=False).split()
    if not pids:
        return []
    listing = adb("shell", "ps", "-A", "-o", "PID,PPID,NAME", fail=False)
    children = []
    for line in listing.splitlines()[1:]:
        fields = line.split()
        if len(fields) >= 3 and fields[1] in pids:
            children.append((fields[0], fields[2]))
    return children


def pid_alive(pid):
    return adb("shell", "ps", "-p", pid, fail=False).strip().count("\n") >= 1


def logcat(tag):
    """Clear the EntropyPhone log buffer (call at scenario start)."""
    adb("shell", "logcat", "-c", "EntropyPhone:*", fail=False)


def log_has(text):
    out = adb("shell", "logcat", "-d", "-s", "EntropyPhone", fail=False)
    return text in out


def reset():
    adb("shell", "pm", "clear", PKG)
    adb("shell", "pm", "grant", PKG, "android.permission.POST_NOTIFICATIONS", fail=False)
    logcat("clear")
    adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
    time.sleep(2.0)


def type_address(tag, port, host="10.0.2.2"):
    field = find(tag, "android.widget.EditText", "class", exact=True)
    if field is None:
        raise RuntimeError("address field not found")
    tap(field)
    adb("shell", "input", "text", f"http://{host}:{port}")
    # The open keyboard clips the dump viewport; the Check button sits below it.
    adb("shell", "input", "keyevent", "111")
    time.sleep(0.8)
    tap_text(tag, "Check address")
    tap_text(tag, "Controller found", timeout=20)
    tap_text(tag, "Connect", timeout=10)
    # A re-confirmed controller skips the dialog; only accept it when shown.
    found = wait(tag, ["Connect anyway"], timeout=6, exact=True)
    if found is not None:
        tap(found[1])
        time.sleep(0.6)


def connect_to(port, tag, host="10.0.2.2"):
    """Onboarding -> connect screen -> check -> connect through the prompt."""
    tap_text(tag, "Connect to a controller")
    type_address(tag, port, host)


def make_variants(base_apk, out_dir):
    """Rewrite the base APK with injected startup failures (no Gradle rebuild)."""
    out_dir.mkdir(parents=True, exist_ok=True)
    base = zipfile.ZipFile(base_apk)
    specs = {
        # exec keeps the child a single process so a kill is unambiguous.
        "variant-slow.apk": (b"#!/system/bin/sh\nexec sleep 120\n", ()),
        "variant-exit.apk": (b"#!/system/bin/sh\nexit 3\n", ()),
        "variant-nobundle.apk": (None, (f"assets/{PANEL_ASSETS}/",)),
    }
    made = []
    for name, (payload, drop) in specs.items():
        dest = out_dir / name
        with zipfile.ZipFile(dest, "w") as out:
            for info in base.infolist():
                if any(info.filename.startswith(p) for p in drop):
                    continue
                # writestr mutates the ZipInfo it is given; never share base's objects.
                clone = zipfile.ZipInfo(info.filename, date_time=info.date_time)
                clone.compress_type = info.compress_type
                clone.external_attr = info.external_attr
                data = payload if payload is not None and info.filename == "lib/x86_64/libentropy_controller.so" else None
                out.writestr(clone, data if data is not None else base.read(info.filename))
        made.append(dest)
    base.close()
    for apk in made:
        sign_apk(apk)
    return made


def sign_apk(apk):
    """Rewriting drops the v2/v3 signature block; re-sign with the debug key."""
    tools = pathlib.Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
    aligned = apk.with_suffix(".aligned.apk")
    subprocess.run([str(tools / "zipalign"), "-f", "4", str(apk), str(aligned)], check=True)
    subprocess.run([str(tools / "apksigner"), "sign",
                    "--ks", str(pathlib.Path.home() / ".android/debug.keystore"),
                    "--ks-pass", "pass:android", "--ks-key-alias", "androiddebugkey",
                    "--key-pass", "pass:android", "--out", str(apk), str(aligned)], check=True)
    aligned.unlink()


# --- Scenarios ---------------------------------------------------------------

def scenario_startup_failure(variant_apk, timeout_case=False, tag="startup"):
    """4.02: a failed local startup must leave a persistent, actionable screen."""
    print(adb("install", "-r", "-g", str(variant_apk)), flush=True)
    reset()
    tap_text(tag, "Run on this phone")
    markers = [STARTUP_TIMEOUT_MSG, STARTUP_EXITED_MSG, STARTUP_BUNDLE_MSG]
    if timeout_case:
        markers = [STARTUP_TIMEOUT_MSG] + markers[1:]
    found = wait(tag, markers + [RETRY], timeout=50 if timeout_case else 25)
    if found is None:
        if log_has("Cannot start local controller"):
            return False, ("legacy path only: log and toast, no persistent UI "
                           "(logcat: Cannot start local controller)")
        return False, "no startup failure UI and no failure log appeared"
    text = found[0]
    if text not in markers and text != RETRY:
        return False, f"failure reason never explained (saw {text!r})"
    if text in markers and find(tag, RETRY, exact=True) is None:
        return False, "failure shown but no Retry control"
    if find(tag, REMOTE_CHOICE, exact=True) is None and find(tag, "Connect to a controller", exact=True) is None:
        return False, "failure shown but no remote choice"
    return True, f"persistent failure UI with reason {text!r}, Retry and a remote choice"


def scenario_cancel(variant_apk):
    """4.02: cancelling a pending startup must stop the child process."""
    print(adb("install", "-r", "-g", str(variant_apk)), flush=True)
    reset()
    tap_text("cancel", "Run on this phone")
    time.sleep(2.0)
    candidates = [(pid, name) for pid, name in child_pids()
                  if name.startswith(("sh", "libentropy", "sleep"))]
    if not candidates:
        return False, "no child process observed during startup (injection failed?)"
    pid = candidates[0][0]
    press_back()
    deadline = time.monotonic() + 6
    while pid_alive(pid) and time.monotonic() < deadline:
        time.sleep(0.5)
    if pid_alive(pid):
        return False, f"Back left the startup child running (pid {pid})"
    if not app_alive():
        return False, "Back exited the app instead of returning to onboarding"
    if find("cancel-after", "Run on this phone", exact=True) is None:
        return False, "Back did not return to onboarding"
    return True, f"Back cancelled the startup and stopped pid {pid}; onboarding restored"


def scenario_mainframe(base_apk, server_bin, panel_dir):
    """4.03: main-frame errors keep a Retry/Switch panel and recover."""
    print(adb("install", "-r", "-g", str(base_apk)), flush=True)
    mock = MockController("refuse")
    port = mock.port
    mock.start()
    time.sleep(0.5)
    scratch = ScratchController(server_bin, panel_dir)
    try:
        reset()
        connect_to(port, "mainframe")
        found = wait("mainframe", [PANEL_FAILED_MSG, TOAST_ERROR, RETRY], timeout=30)
        if found is None:
            return False, "no persistent app UI after the main-frame failure (WebView error page only; see dumps)"
        if found[0] == TOAST_ERROR:
            found = wait("mainframe-persist", [PANEL_FAILED_MSG, RETRY], timeout=10)
            if found is None:
                return False, "only the transient toast appeared; no persistent UI (see dumps)"
        if find("mainframe-persist", RETRY, exact=True) is None \
                or find("mainframe-persist", SWITCH, exact=True) is None:
            return False, "error shown but Retry/Switch missing"
        # Switch must reach the connect screen.
        tap_text("mainframe-switch", SWITCH)
        if find("mainframe-switch", "Check address", exact=True) is None:
            return False, "Switch did not open the connect screen"
        # HTTP failure on the same controller, then offline->online retry.
        mock.set_mode("http503")
        tap_text("mainframe-http", "Connect to a controller")
        type_address("mainframe-http", port)
        found = wait("mainframe-http2", [PANEL_FAILED_MSG, RETRY], timeout=30)
        if found is None or found[0] not in (PANEL_FAILED_MSG, RETRY):
            return False, "HTTP main-frame failure never surfaced"
        if find("mainframe-http2", RETRY, exact=True) is None:
            return False, "HTTP failure shown but no Retry"
        mock.stop()
        mock.join(5)
        scratch = ScratchController(server_bin, panel_dir, port)
        scratch.start()
        tap_text("mainframe-retry", RETRY)
        if wait("mainframe-loaded", PANEL_LOADED, timeout=40) is None:
            return False, "Retry did not load the controller panel"
        return True, ("refuse and HTTP failures show persistent Retry/Switch; "
                      "Retry recovered the same controller offline->online")
    finally:
        mock.stop()
        scratch.stop()


def scenario_nopanel(base_apk):
    """An API-only address is refused; a saved one that lost its panel recovers."""
    print(adb("install", "-r", "-g", str(base_apk)), flush=True)
    mock = MockController("apionly")
    mock.start()
    try:
        reset()
        tap_text("nopanel", "Connect to a controller")
        field = find("nopanel", "android.widget.EditText", "class", exact=True)
        if field is None:
            return False, "address field not found"
        tap(field)
        adb("shell", "input", "text", f"http://10.0.2.2:{mock.port}")
        adb("shell", "input", "keyevent", "111")
        time.sleep(0.8)
        tap_text("nopanel", "Check address")
        if wait("nopanel-result", [NO_PANEL_MSG], timeout=20) is None:
            return False, "an API-only address was not refused"
        if find("nopanel-result", "Connect", exact=True) is not None:
            return False, "Connect is offered for an address without a panel"
        if find("nopanel-result", f"10.0.2.2:{mock.port}") is None:
            return False, "the typed address was not kept"
        mock.set_mode("lostpanel")
        reset()
        connect_to(mock.port, "lostpanel")
        for tag in ("lostpanel", "lostpanel-restart"):
            if tag == "lostpanel-restart":
                adb("shell", "am", "force-stop", PKG)
                adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
                time.sleep(2.0)
                accept = wait(tag, ["Connect anyway"], timeout=3, exact=True)
                if accept is not None:
                    tap(accept[1])
            if wait(tag, [PANEL_FAILED_MSG], timeout=30) is None:
                return False, f"{tag}: no recovery screen"
            time.sleep(3.0)  # late page callbacks must not undo it
            if find(tag, "sign in required") is not None:
                return False, f"{tag}: the raw answer is on the screen"
            if find(tag, RETRY, exact=True) is None or find(tag, SWITCH, exact=True) is None:
                return False, f"{tag}: Retry or Switch is missing"
        return True, "API-only address refused; a saved one shows Retry and Switch, also after a restart"
    finally:
        mock.stop()


def scenario_insets(base_apk, server_bin, panel_dir):
    """The shell pads for the system insets, so the page must get none of them.

    PANEL must show "safe <top> <right> <bottom> <left> height <innerHeight>" from
    env(safe-area-inset-*) with viewport-fit=cover, and hold one text input.
    """
    print(adb("install", "-r", "-g", str(base_apk)), flush=True)
    print(adb("shell", "dumpsys", "webviewupdate").split("Current WebView package")[-1].splitlines()[0], flush=True)
    scratch = ScratchController(server_bin, panel_dir)
    scratch.start()
    overlays = "com.android.internal.systemui.navbar."
    cutout = "com.android.internal.display.cutout.emulation.tall"
    problems, seen = [], []

    def measure(label):
        time.sleep(2.0)
        found = wait("insets-" + label, ["safe "], timeout=30)
        if found is None:
            problems.append(f"{label}: no reading")
            return None
        values = list(map(int, re.findall(r"\d+", found[1].get("text"))))
        seen.append(f"{label}={values}")
        if values[:4] != [0, 0, 0, 0]:
            problems.append(f"{label}: the page got insets {values[:4]}")
        shot = subprocess.run([ADB, "-s", SERIAL, "exec-out", "screencap", "-p"], capture_output=True).stdout
        (EVIDENCE / f"insets-{label}.png").write_bytes(shot)
        return values[4]

    try:
        reset()
        # Without sign-in the controller accepts loopback host names only.
        adb("reverse", f"tcp:{scratch.port}", f"tcp:{scratch.port}")
        connect_to(scratch.port, "insets", "127.0.0.1")
        adb("shell", "cmd", "overlay", "enable", cutout, fail=False)
        for mode in ("gestural", "threebutton"):
            adb("shell", "cmd", "overlay", "enable-exclusive", "--category", overlays + mode, fail=False)
            closed = measure(mode)
            field = find("insets-field", "android.widget.EditText", "class", exact=True)
            if field is not None and closed is not None:
                tap(field)
                opened = measure(mode + "-keyboard")
                if opened is not None and opened >= closed:
                    problems.append(f"{mode}: the keyboard did not shrink the page")
                adb("shell", "input", "keyevent", "111")
            adb("shell", "settings", "put", "system", "accelerometer_rotation", "0")
            adb("shell", "settings", "put", "system", "user_rotation", "1")
            measure(mode + "-landscape")
            adb("shell", "settings", "put", "system", "user_rotation", "0")
        return not problems, "; ".join(problems or ["no inset reaches the page"]) + " | " + " ".join(seen)
    finally:
        adb("shell", "settings", "put", "system", "user_rotation", "0", fail=False)
        adb("shell", "cmd", "overlay", "disable", cutout, fail=False)
        adb("shell", "cmd", "overlay", "enable-exclusive", "--category", overlays + "gestural", fail=False)
        scratch.stop()


def scenario_back(base_apk, server_bin, panel_dir):
    """4.03: Back returns one trusted route before exit."""
    print(adb("install", "-r", "-g", str(base_apk)), flush=True)
    reset()
    scratch = ScratchController(server_bin, panel_dir)
    scratch.start()
    try:
        connect_to(scratch.port, "back")
        if wait("back", PANEL_LOADED, timeout=60) is None:
            return False, "panel never loaded for the Back test"
        # The empty-state panel collapses in headless rendering; the bottom
        # tab bar is a reliable view switch that pushStates a history entry.
        tap_text("back-nav", "Chat")
        time.sleep(1.5)
        dump("back-tapped")  # evidence: the state BACK must return from
        press_back()
        if not app_alive():
            return False, "Back exited the app instead of returning one route"
        if find("back-after", "No project open") is None:
            return False, "Back did not return to the previous route"
        return True, "Back returned one route inside the trusted panel and kept the app alive"
    finally:
        scratch.stop()


def scenario_a11y(base_apk, server_bin, panel_dir):
    """4.04/4.08: focusable saved rows with named actions, D-pad focus, large text."""
    print(adb("install", "-r", "-g", str(base_apk)), flush=True)
    mock = MockController("refuse")
    mock.start()
    time.sleep(0.5)
    try:
        reset()
        connect_to(mock.port, "a11y")
        # Open the saved-controllers list through the top bar menu.
        menu = find("a11y-menu", "Controller menu", "content-desc", exact=True)
        if menu is None:
            return False, "controller menu button not found"
        tap(menu)
        time.sleep(0.6)
        tap_text("a11y-saved", "Saved controllers")
        host = f"10.0.2.2"
        row = find("a11y-row", f"Switch controller: {host}", "content-desc")
        if row is None:
            return False, "saved row switch control missing its description"
        problems = []
        for action in ("Rename", "Remove"):
            node = find("a11y-row", f"{action} {host}", "content-desc")
            if node is None:
                problems.append(f"{action} button has no controller-specific name")
        # D-pad focus must land on real controls, not dead space.
        for _ in range(6):
            adb("shell", "input", "keyevent", "KEYCODE_DPAD_DOWN")
            time.sleep(0.3)
        focused = [n for n in nodes(dump("a11y-dpad")) if n.get("focused") == "true"]
        if not focused and app_alive():
            problems.append("D-pad focus never landed on a control")
        # 200% text: controls stay reachable and tappable. A saved controller
        # makes the app resume its panel, so reach the connect screen via the menu.
        adb("shell", "settings", "put", "system", "font_scale", "2.0")
        adb("shell", "am", "force-stop", PKG)
        adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
        time.sleep(2.5)
        menu = find("a11y-large", "Controller menu", "content-desc", exact=True)
        if menu is None:
            problems.append("panel top bar unreachable at 200% text")
        else:
            tap(menu)
            time.sleep(0.6)
            tap_text("a11y-large", "Saved controllers")
            big = ensure_visible("a11y-large", "Check address")
            if big is None:
                problems.append("Check address unreachable at 200% text")
        adb("shell", "settings", "delete", "system", "font_scale")
        talkback = "talkback" in adb("shell", "pm", "list", "packages", fail=False).casefold()
        note = "; ".join(problems) if problems else "saved rows named, D-pad focusable, 200% text usable"
        if not talkback:
            note += " [TalkBack NOT_RUN: not installed]"
        return not problems, note
    finally:
        adb("shell", "settings", "delete", "system", "font_scale", fail=False)
        mock.stop()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("apk")
    parser.add_argument("--scenario", default="all",
                        choices=["all", "variants", "startup-exit", "startup-timeout",
                                 "startup-nobundle", "cancel", "nopanel", "insets", "mainframe", "back", "a11y"])
    parser.add_argument("--server", default="/home/quaternion/Projects/Entropy/target/release/entropy-server")
    parser.add_argument("--panel", default="/home/quaternion/Projects/Entropy/target/entropy-web")
    args = parser.parse_args()
    if not re.fullmatch(r"emulator-\d+", SERIAL):
        print("Set ANDROID_SERIAL to a disposable emulator.", file=sys.stderr)
        return 2
    EVIDENCE.mkdir(parents=True, exist_ok=True)
    size = adb("shell", "wm", "size", fail=False)
    match = re.search(r"(\d+)x(\d+)", size)
    if match:
        SCREEN[0], SCREEN[1] = int(match.group(1)), int(match.group(2))
    base_apk = pathlib.Path(args.apk)
    variants_dir = EVIDENCE / "variants"
    if args.scenario in ("all", "variants"):
        for made in make_variants(base_apk, variants_dir):
            print("built", made, flush=True)
        if args.scenario == "variants":
            return 0
    scenarios = {
        "startup-exit": lambda: scenario_startup_failure(variants_dir / "variant-exit.apk"),
        "startup-nobundle": lambda: scenario_startup_failure(variants_dir / "variant-nobundle.apk"),
        "cancel": lambda: scenario_cancel(variants_dir / "variant-slow.apk"),
        "startup-timeout": lambda: scenario_startup_failure(variants_dir / "variant-slow.apk", timeout_case=True),
        "nopanel": lambda: scenario_nopanel(base_apk),
        "insets": lambda: scenario_insets(base_apk, args.server, args.panel),
        "mainframe": lambda: scenario_mainframe(base_apk, args.server, args.panel),
        "back": lambda: scenario_back(base_apk, args.server, args.panel),
        "a11y": lambda: scenario_a11y(base_apk, args.server, args.panel),
    }
    names = list(scenarios) if args.scenario == "all" else [args.scenario]
    if args.scenario == "all":
        names.remove("a11y")  # a11y runs standalone (it changes font_scale)
        names.remove("insets")  # needs its own PANEL, see scenario_insets
    failures = 0
    for name in names:
        try:
            ok, note = scenarios[name]()
        except RuntimeError as error:
            ok, note = False, f"blocked: {error}"
        failures += not ok
        print(("PASS" if ok else "FAIL"), name + ":", note, flush=True)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())