#!/usr/bin/env python3
"""The Omasky settings widget's logic, checked against a fake `omasky`.

tests/qml/shell.qml drives the real Service.qml and Model.js; the fake binary
records fixed argv and takes keys only from stdin. Needs quickshell.
"""
import os, re, shutil, subprocess, sys, tempfile, threading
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

with tempfile.TemporaryDirectory(prefix="omasky-settings-qml-") as directory:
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
    (fake / "down").touch()
    env.update(
        XDG_RUNTIME_DIR=str(runtime),
        FAKE_DIR=str(fake),
        FAKE_SETTINGS=str(TESTS / "settings.json"),
        FAKE_CATALOG=str(TESTS / "catalog.json"),
        FAKE_OMASKY=str(TESTS / "fake-omasky.sh"),
    )
    shell = subprocess.Popen(
        ["quickshell", "-p", str(harness)],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        env=env,
    )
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
    argv = (
        [line for line in argv_log.read_text().split("\n") if line]
        if argv_log.exists()
        else []
    )
    key_stdin = (fake / "key.stdin").read_text().strip() if (fake / "key.stdin").exists() else ""

checks = re.findall(r"qml:\s+(ok|FAIL)\s+(.*?)\s*$", plain, re.MULTILINE)
failed = [name for state, name in checks if state == "FAIL"]
for state, name in checks:
    print(f"{state:4} {name}")

expected = [
    "settings set provider.openai.enabled true --yes",
    "settings set provider.ollama.enabled false",
    "settings set mouth.provider kokoro",
    "settings set-key openai",
    "reload",
]
print(("ok  " if argv == expected else "FAIL") + f" fixed argv in order: {expected}")
if argv != expected:
    failed.append(f"argv was {argv}")
if "SEGREDO_XYZ" in plain or any("SEGREDO_XYZ" in a for a in argv):
    failed.append("the key leaked to output or argv")
if key_stdin != "stdin-len=11":
    failed.append(f"the key did not go through stdin: {key_stdin!r}")
problems = [l for l in plain.splitlines() if re.match(r"\s*(ERROR|WARN)\b", l)]
if problems:
    failed += problems
print(("ok  " if not problems else "FAIL") + " no QML error or warning in the output")

assert checks, "the harness produced no checks:\n" + plain[-2000:]
assert not failed, "failed: " + "; ".join(failed)
assert "ALL OK" in plain, "harness did not finish:\n" + plain[-2000:]
print(f'{{"qml_logic_checks": {len(checks) + 3}, "failed": 0}}')
