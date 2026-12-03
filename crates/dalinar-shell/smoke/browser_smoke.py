#!/usr/bin/env python3
"""Ticket 20, criterion 6: one browser smoke test against the service with
fakes. The web UI loads, and the UI itself starts an Instance to `ready`
and stops it.

Run from the repo root (needs `cargo build -p dalinar-testkit --bin
dalinar-dev`, Node-free, and `pip install playwright` + `playwright install
chromium`):

    python3 crates/dalinar-shell/smoke/browser_smoke.py

Uses an ephemeral port (8410) and a throwaway data dir; never touches the
user's dalinar.service on 8400.
"""

import json
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

PORT = 8410
BASE = f"http://127.0.0.1:{PORT}"


def api(method, path, body=None):
    req = urllib.request.Request(
        BASE + path,
        method=method,
        data=json.dumps(body).encode() if body is not None else None,
        headers={"content-type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req) as r:
            return json.loads(r.read())
    except urllib.error.HTTPError as e:
        raise SystemExit(f"API {method} {path} -> {e.code}: {e.read().decode()}")


def wait_api(method, path, pred, body=None, timeout=120):
    t0 = time.time()
    last = None
    while time.time() - t0 < timeout:
        try:
            d = api(method, path, body)
            if pred(d):
                return d
            last = d
        except Exception as e:
            last = e
        time.sleep(0.5)
    raise SystemExit(f"timeout waiting on {method} {path}: {last}")


def main():
    repo = subprocess.run(
        ["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True
    ).stdout.strip()
    dev = subprocess.Popen(
        [
            "cargo",
            "run",
            "-q",
            "-p",
            "dalinar-testkit",
            "--bin",
            "dalinar-dev",
            "--",
            "--port",
            str(PORT),
            "--ready-to-launch",
        ],
        cwd=repo,
    )
    try:
        wait_api("GET", "/api/service", lambda d: d.get("version"))
        # --ready-to-launch installs the fake Engine and downloads a Model;
        # the first-run wizard is finished at startup on the throwaway root.
        library = wait_api("GET", "/api/library", lambda d: d.get("families"))
        model_id = library["families"][0]["models"][0]["id"]
        # The fake Engine's pull takes a few seconds; the Profile needs it.
        wait_api(
            "GET",
            "/api/engines/fake-engine",
            lambda d: d.get("installed"),
            timeout=120,
        )
        host = api("GET", "/api/host")
        profile = api(
            "POST",
            "/api/launch-profiles",
            {
                "name": "smoke",
                "engine_id": "fake-engine",
                "build_id": "vulkan",
                "model_id": model_id,
                "devices": [host["devices"][0]["id"]],
                "context_length": 4096,
            },
        )
        pid = profile["id"]

        from playwright.sync_api import sync_playwright

        with sync_playwright() as p:
            browser = p.chromium.launch()
            page = browser.new_page()
            page.goto(BASE + "/")
            page.wait_for_selector("#nav", timeout=15000)
            assert "Dalinar" in page.title(), page.title()

            page.goto(BASE + "/#/launch-profiles")
            start = f'tr[data-profile-id="{pid}"] button[data-action="start"]'
            page.wait_for_selector(start, timeout=15000)
            page.click(start)

            page.goto(BASE + "/#/instances")
            page.wait_for_selector("tr[data-state='ready']", timeout=60000)
            page.click("tr[data-state='ready'] button[data-action='stop']")
            page.wait_for_selector("tr[data-state='stopped']", timeout=60000)

            print(
                "PASS: the web UI loaded and started and stopped an Instance "
                "against the service with fakes"
            )
            browser.close()
    finally:
        dev.terminate()
        dev.wait(timeout=30)


if __name__ == "__main__":
    sys.exit(main())
