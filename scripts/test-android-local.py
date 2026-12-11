#!/usr/bin/env python3
"""Exercise the debug APK on a disposable Android emulator with real inference."""
import base64
import concurrent.futures
import atexit
import json
import os
import pathlib
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET


PKG = "software.lumina.entropy"
NOTICE = "Not available on this phone. Connect to a controller for this tool."
GIT = "https://github.com/Quat3rnion/entropy-publish-test.git"
ADB = pathlib.Path(os.environ["ANDROID_HOME"]) / "platform-tools/adb"
# The same empty local catalog that Controller::seed_fixture_catalog seeds for
# Rust tests, so the on-device controller never refreshes prices from
# models.dev. base64 keeps the JSON out of the device shell's quoting.
PRICING_CATALOG = base64.b64encode(b'{"fixture":{"models":{}}}')


def seed_pricing_catalog():
    """Seed the catalog into the state directory PhoneController.kt uses."""
    adb("shell", f"run-as {PKG} sh -c "
                 f"'mkdir -p files/controller && echo {PRICING_CATALOG.decode()}"
                 " | base64 -d > files/controller/models-dev.json'")


def adb(*args, fail=True):
    return subprocess.run([ADB, *args], text=True, capture_output=True, check=fail).stdout.strip()


def until(probe, seconds=30):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        try:
            if result := probe():
                return result
        except (OSError, ValueError, subprocess.CalledProcessError):
            pass
        time.sleep(0.3)
    raise RuntimeError("Timed out waiting for " + probe.__name__)


def tap(text):
    def find():
        adb("shell", "uiautomator", "dump", "/data/local/tmp/entropy-m102.xml")
        nodes = ET.fromstring(adb("shell", "cat", "/data/local/tmp/entropy-m102.xml")).iter("node")
        return next((node for node in nodes if node.get("text") == text), None)

    # Element truth value refers to child nodes, not whether the node exists.
    node, = until(lambda: [found] if (found := find()) is not None else None)
    x1, y1, x2, y2 = map(int, re.findall(r"\d+", node.attrib["bounds"]))
    adb("shell", "input", "tap", str((x1 + x2) // 2), str((y1 + y2) // 2))


def main():
    assert re.fullmatch(r"emulator-\d+", os.environ["ANDROID_SERIAL"])
    atexit.register(adb, "shell", "rm", "-f", "/data/local/tmp/entropy-m102.xml", fail=False)
    atexit.register(adb, "shell", "pm", "clear", PKG, fail=False)
    print(adb("install", "-r", "-g", sys.argv[1]), flush=True)
    adb("shell", "pm", "clear", PKG)
    adb("shell", "pm", "grant", PKG, "android.permission.POST_NOTIFICATIONS")
    seed_pricing_catalog()
    adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
    tap("Run on this phone")
    def read_launch():
        return json.loads(adb("shell", "run-as", PKG, "cat", "cache/phone-smoke.json"))

    launch = until(read_launch)
    remote_port = urllib.parse.urlsplit(launch["url"]).port
    port = adb("forward", "tcp:0", f"tcp:{remote_port}")
    client = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    auth = None

    def req(path, method="GET", data=None, expected=200, native=True, raw=False):
        headers = {"Host": f"127.0.0.1:{remote_port}"}
        if native:
            headers["X-Entropy-Phone"] = launch["token"]
        if auth:
            headers["Authorization"] = "Bearer " + auth
        body = None
        if data is not None:
            headers["Content-Type"] = "application/json"
            body = json.dumps(data).encode()
        request = urllib.request.Request(f"http://127.0.0.1:{port}/api{path}", data=body, method=method, headers=headers)
        try:
            with client.open(request, timeout=240) as response:
                answer = (response.status, response.read())
        except urllib.error.HTTPError as error:
            answer = (error.code, error.read())
        assert answer[0] == expected, (path, answer[0], answer[1][:500])
        return answer[1] if raw else json.loads(answer[1])

    try:
        assert req("/health", native=False, expected=403, raw=True) == b""
        assert req("/health")["platform"] == "android_local"
        auth = req("/auth/setup", "POST", {"name": "smoke", "password": "entropy-m102-disposable"})["token"]
        names = {row["name"] for row in req("/tools")}
        assert {"attributed_edit", "read", "web_fetch", "web_search"}.issubset(names)
        assert not ({"managed_shell", "terminal", "tests", "browser", "diagnostics"} & names)

        repo = req("/projects", "POST", {"name": "Android local file clone"}, expected=201)
        app_home = str(pathlib.PurePosixPath(repo["directory"]).parents[2])
        bundled_git = app_home + "/git/bin/git"
        cloned = app_home + "/controller/scratch/file-clone"
        # A disposable file remote proves upload-pack and Git's child PATH.
        adb("shell", "run-as", PKG, "env", f"PATH={app_home}/git/bin", "GIT_CONFIG_NOSYSTEM=1",
            bundled_git, "clone", "--", f"file://{repo['directory']}", cloned)
        assert re.fullmatch(r"[0-9a-f]{40}", adb("shell", "run-as", PKG, bundled_git, "-C", cloned, "rev-parse", "HEAD"))
        print("Cloned a disposable file remote with the bundled Git.", flush=True)

        # A test credential is read only here, directly into an authenticated
        # request to the scratch controller. It is not an argument or log.
        credential = os.environ.get("ENTROPY_TEST_GIT_CREDENTIAL_FILE")
        if credential:
            with open(credential, encoding="utf-8") as source:
                req("/phone/git-credential", "PUT", {"url": GIT, "token": source.read().strip()})
            repo = req("/projects/clone", "POST", {"name": "Android HTTPS clone", "git_url": GIT}, expected=201)
            print("Cloned the authorized GitHub fixture over HTTPS.", flush=True)

        project = repo["id"]
        refused = req("/chat", "POST", {"project_id": project, "input": '@managed_shell {"command":"touch must-not-exist"}'})
        assert refused["text"] == NOTICE, refused["text"]
        print("The controller refused managed_shell with the specified message.", flush=True)

        req("/providers", "POST", {
            "name": "Halogen", "kind": "hosted", "protocol": "openai",
            "endpoint": os.environ.get("ENTROPY_HALOGEN_URL", "http://192.168.50.177:8731/v1"),
            "model": "halogen-v2-abliterated",
            "auth": {"type": "none"},
        }, expected=201)
        card = req(f"/projects/{project}/cards", "POST", {
            "title": "Write the Android smoke marker",
            "body": "Use attributed_edit exactly once to create entropy-android-smoke.txt with after set to 'Hello from Android.\\n'. Do not run shell or tests. Then report what you wrote.",
        }, expected=201)["id"]
        if credential:
            worktree = req(f"/cards/{card}/worktree")
            assert worktree["branch"] == f"entropy/{card}"
        with concurrent.futures.ThreadPoolExecutor(1) as executor:
            future = executor.submit(req, f"/cards/{card}/auto-run", "POST", {"max_attempts": 1})
            until(lambda: "Entropy is running a card" in adb("shell", "dumpsys", "notification", "--noredact"))
            print("Android posted the foreground-service notification.", flush=True)
            adb("shell", "input", "keyevent", "KEYCODE_HOME")
            assert req("/health")["status"] == "ok"
            outcome = future.result()
        assert outcome["status"] == "review", outcome
        checks = outcome["checks"]
        assert checks["regression"] == checks["base"] == "not_run", checks
        assert re.fullmatch(r"[0-9a-f]{40}", checks["candidate_revision"]), checks
        until(lambda: stopped(req))
        print("The controller exited after the background card became idle.", flush=True)

        adb("shell", "am", "start", "-W", "-n", f"{PKG}/.MainActivity")
        launch = until(lambda: fresh if (fresh := read_launch())["token"] != launch["token"] else None)
        adb("forward", "--remove", f"tcp:{port}")
        remote_port = urllib.parse.urlsplit(launch["url"]).port
        port = adb("forward", "tcp:0", f"tcp:{remote_port}")
        check = req(f"/fs/read?project={project}&path=entropy-android-smoke.txt")
        assert check["text"] == "Hello from Android.\n", check
        review = req(f"/cards/{card}/review/comments")
        patch = req(f"/cards/{card}/review/patch", raw=True)
        assert b"+Hello from Android." in patch
        assert req(f"/checkpoints?card={card}")
        print("Halogen edited the private workspace; the verifier sealed the Git candidate and exported its patch.", flush=True)

        if credential:
            decision = {"attempt_id": review["attempt_id"], "publish_policy": "patch_only"}
            req(f"/cards/{card}/review/approve", "POST", decision)
            print(f"Test push target: entropy/{card}-{checks['candidate_revision'][:12]}", flush=True)
            pushed = req(f"/cards/{card}/publish/branch", "POST", decision)
            assert pushed["message"] == "Branch pushed (no PR on this phone)"
            assert pushed["revision"] == checks["candidate_revision"]
            print(f"Published GitHub fixture branch {pushed['branch']} at {pushed['revision']}.", flush=True)
    finally:
        adb("forward", "--remove", f"tcp:{port}", fail=False)


def stopped(request):
    try:
        request("/health")
    except OSError:
        return True
    return False


if __name__ == "__main__":
    main()
