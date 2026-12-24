#!/usr/bin/env python3
"""The Omasky widget's logic, checked against a fake `omasky` and no daemon.

tests/qml/shell.qml drives the real Service.qml and Model.js; the fake binary
(tests/fake-omasky.sh) plays events.jsonl, can "stop" the daemon (exit 1) and
records the argv of each action. Needs quickshell; a missing one fails.
"""
import os, re, shutil, stat, subprocess, sys, tempfile, threading
from pathlib import Path

PLUGIN = Path(__file__).resolve().parents[1]
TESTS = PLUGIN / "tests"

if shutil.which("quickshell") is None:
    raise SystemExit("quickshell is not installed; the widget's logic cannot be checked")
assert os.access(TESTS / "fake-omasky.sh", os.X_OK), "tests/fake-omasky.sh is not executable"

env = dict(os.environ, QT_QPA_PLATFORM="offscreen")
for name in ("WAYLAND_DISPLAY", "DISPLAY", "QT_QPA_PLATFORMTHEME"):
    env.pop(name, None)

ANSI = re.compile(r"\x1b\[[0-9;]*m")

with tempfile.TemporaryDirectory(prefix="omasky-qml-") as directory:
    root = Path(directory)
    harness = root / "config"
    fake = root / "fake"
    harness.mkdir()
    fake.mkdir()
    shutil.copy(TESTS / "qml/shell.qml", harness / "shell.qml")
    for name in ("Service.qml", "Model.js"):
        shutil.copy(PLUGIN / name, harness / name)
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    # Daemon starts "stopped"; the harness brings it back.
    (fake / "down").touch()
    env.update(XDG_RUNTIME_DIR=str(runtime), FAKE_DIR=str(fake),
               FAKE_FIXTURE=str(TESTS / "events.jsonl"),
               FAKE_OMASKY=str(TESTS / "fake-omasky.sh"))

    shell = subprocess.Popen(["quickshell", "-p", str(harness)], stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, text=True, env=env)
    timer = threading.Timer(60, shell.kill)
    timer.start()
    lines = []
    for line in shell.stdout:
        lines.append(line)
        if re.search(r"qml:\s+(ALL OK|\d+ FAILED)", ANSI.sub("", line)):
            break
    timer.cancel()
    shell.kill()
    shell.wait()
    plain = ANSI.sub("", "".join(lines))
    argv_log = fake / "argv.log"
    argv = argv_log.read_text().split("\n")[:-1] if argv_log.exists() else []

checks = re.findall(r"qml:\s+(ok|FAIL)\s+(.*?)\s*$", plain, re.MULTILINE)
failed = [name for state, name in checks if state == "FAIL"]
for state, name in checks:
    print(f"{state:4} {name}")

# (d) exactly the actions, in order, and nothing else (no listen, no shell).
# One click at a time, then the same actions back to back with no spacing.
expected = ["toggle", "confirm", "deny", "cancel", "overlay on", "overlay off"] * 2
print(("ok  " if argv == expected else "FAIL") + f" the fake received exactly {expected}")
if argv != expected:
    failed.append(f"argv was {argv}")
# (e) no QML error while the daemon is down: Quickshell logs ERROR/WARN lines.
# The one expected WARN: the bad-binary check starts 1 + 16 queued actions, each logs it.
problems = [l for l in plain.splitlines() if re.match(r"\s*(ERROR|WARN)\b", l)]
start_warns = [l for l in problems if "Process failed to start" in l]
problems = [l for l in problems if l not in start_warns]
if len(start_warns) != 17:
    problems.append(f"expected 17 start warnings (1 running + 16 queued), got {len(start_warns)}")
print(("ok  " if not problems else "FAIL") + " no QML error or warning in the output")
failed += problems

assert checks, "the harness produced no checks:\n" + plain[-2000:]
assert not failed, "failed: " + "; ".join(failed)
assert "ALL OK" in plain, "harness did not finish:\n" + plain[-2000:]
print(f'{{"qml_logic_checks": {len(checks) + 2}, "failed": 0}}')
