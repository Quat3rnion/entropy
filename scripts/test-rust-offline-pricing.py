#!/usr/bin/env python3
"""Fail if a Rust test attempts the default models.dev pricing fetch."""

import http.server
import os
import subprocess
import sys
import threading


def main():
    calls = []

    class Tripwire(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            calls.append(self.path)
            self.send_response(503)
            self.end_headers()

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Tripwire) as server:
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        env = dict(
            os.environ,
            ENTROPY_MODELS_DEV_URL=f"http://127.0.0.1:{server.server_port}/unexpected-pricing",
            NO_PROXY="127.0.0.1,localhost",
            no_proxy="127.0.0.1,localhost",
        )
        try:
            command = sys.argv[1:] or ["cargo", "test", "--workspace", "--no-fail-fast"]
            outcome = subprocess.run(command, env=env, check=False).returncode
        finally:
            server.shutdown()
            thread.join()
    print(f"Unexpected default pricing requests: {len(calls)}")
    return outcome or int(bool(calls))


if __name__ == "__main__":
    sys.exit(main())
