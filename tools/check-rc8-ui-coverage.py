#!/usr/bin/env python3
"""Static RC8 control inventory and host API boundary check, not console parity."""
from html.parser import HTMLParser
from pathlib import Path
import argparse
import json
import re
from local_ui import REFERENCE, shell, translate, decode_response

ROOT = Path(__file__).resolve().parents[1]
HOST = ROOT / "tools/rc8_host_ui.js"

# Every static RC8 control with an ID must be explicitly classified.
HOST_IDS = set("""
rescan search format-filter bn-enabled bn-host bn-port bn-root
bn-browse bn-up bn-test bn-search dialog-close
""".split())
STATUS_ONLY = {"check-home-journal"}
CONSOLE_IDS = set("""
bn-home-title bn-scan_depth bn-timeout_sec bn-cache_limit_mib bn-debug
bn-logging bn-notifications bn-playgo bn-workers bn-ram_mib bn-prefetch
bn-reconnect bn-installed-refresh bn-repair bn-preview-cache bn-clear-old-cache
bn-logs launch-active unmount recover
""".split())
VIEWS = {"library", "drive", "advanced", "modules", "system", "about"}

class Inventory(HTMLParser):
    def __init__(self):
        super().__init__()
        self.controls = {}
        self.views = set()
        self.anonymous = []
        self.scripts = []
    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if tag == "script":
            self.scripts.append(a.get("src"))
        if tag not in {"button", "input", "select", "textarea"}:
            return
        if a.get("data-view"):
            self.views.add(a["data-view"])
        if a.get("id"):
            ident = a["id"]
            if ident in self.controls:
                raise ValueError("duplicate control ID: " + ident)
            self.controls[ident] = tag
        elif not a.get("data-view"):
            self.anonymous.append((tag, a.get("type")))

def require(condition, label):
    if not condition:
        raise SystemExit("FAIL: " + label)

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--require-console-parity", action="store_true")
    args = parser.parse_args()
    reference = Inventory()
    reference.feed(REFERENCE.read_text(encoding="utf-8").split("<script>", 1)[0])
    actual = Inventory()
    actual.feed(shell())
    classified = HOST_IDS | STATUS_ONLY | CONSOLE_IDS
    require(len(classified) == len(HOST_IDS)+len(STATUS_ONLY)+len(CONSOLE_IDS),
            "overlapping categories")
    require(set(reference.controls) == classified,
            "unclassified/missing controls: " + repr(sorted(set(reference.controls)^classified)))
    require(actual.controls == reference.controls, "static controls changed")
    require(reference.views == actual.views == VIEWS, "navigation changed")
    require(actual.anonymous == reference.anonymous, "anonymous controls changed")
    require(actual.scripts == ["/rc8-host-ui.js"], "unexpected script in host shell")
    js = HOST.read_text(encoding="utf-8")
    require("document.querySelectorAll('button,input,select,textarea').forEach(e=>e.disabled=true)" in js,
            "default-disabled boundary changed; review actual handlers")
    for ident in HOST_IDS | STATUS_ONLY:
        require(re.search(r"['\"]" + re.escape(ident) + r"['\"]", js) is not None,
                "missing host control reference: " + ident)
    require("Platform adapter unavailable" in js and "launch.disabled=true" in js,
            "native capability disclosure changed")
    # These are unsupported names, not an exhaustive security proof.
    for action in ("mount", "unmount", "launch", "home-register", "home-unregister",
                   "home-launch", "repair-mounts"):
        try:
            translate({"action": action})
        except ValueError:
            pass
        else:
            raise SystemExit("FAIL: unexpected portable API action " + action)
    require(translate({"action":"home-status"}) == "home-status", "home status API")
    require(decode_response("home-status", "OK home unavailable none 0")["state"] == "unavailable",
            "home unavailable state")
    result = {
        "scope": "static controls and selected host contracts only",
        "host_controls": sorted(HOST_IDS),
        "status_only": sorted(STATUS_ONLY),
        "console_controls_unverified": sorted(CONSOLE_IDS),
        "navigation": sorted(VIEWS),
        "anonymous_controls": reference.anonymous,
        "dynamic_native_features_unverified": [
            "Home registration/removal", "Mount/Unmount/Launch", "SourceGuard native ownership",
            "NativeGuard event provider", "persistent Home journal", "AMPR/PlayGo/FakeLib/Backport",
            "runtime modules", "gamepad", "safe USB eject", "shutdown",
            "supported application packaging"
        ],
        "console_parity": False,
    }
    if args.json:
        print(json.dumps(result, indent=2))
    else:
        for name in ("host_controls", "status_only", "console_controls_unverified",
                     "dynamic_native_features_unverified"):
            print(name + ":")
            for item in result[name]:
                print("  " + item)
        print("RC8 STATIC UI COVERAGE PASS; CONSOLE PARITY NOT ESTABLISHED")
    if args.require_console_parity:
        raise SystemExit("BLOCKED: supported platform integration and execution evidence required")

if __name__ == "__main__":
    main()
