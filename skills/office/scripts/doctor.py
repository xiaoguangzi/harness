#!/usr/bin/env python3
"""Check the harness Office runtime: Python packages, Node modules, system tools.

Usage:
    source "$HOME/.harness/office/env.sh"
    python "$OFFICE_HOME/scripts/doctor.py" [--json]

Exits 0 when every required dependency is present, 1 otherwise (and prints
exact install commands for what is missing).
"""

from __future__ import annotations

import argparse
import importlib.metadata
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

OFFICE_HOME = Path(os.environ.get("OFFICE_HOME", Path.home() / ".harness" / "office"))

# Prefer the managed venv even when invoked as `python3 .../doctor.py` from the
# system Python: otherwise every package would look missing.
_VENV = OFFICE_HOME / "venv"
_VENV_PYTHON = _VENV / "bin" / "python"
if _VENV_PYTHON.exists() and Path(sys.prefix).resolve() != _VENV.resolve():
    os.execv(str(_VENV_PYTHON), [str(_VENV_PYTHON), str(Path(__file__).resolve()), *sys.argv[1:]])

PYTHON_PACKAGES = [
    ("docx", "python-docx"),
    ("openpyxl", "openpyxl"),
    ("pptx", "python-pptx"),
    ("lxml", "lxml"),
    ("defusedxml", "defusedxml"),
    ("PIL", "Pillow"),
    ("pypdf", "pypdf"),
    ("pdfplumber", "pdfplumber"),
    ("pdf2image", "pdf2image"),
    ("reportlab", "reportlab"),
    ("pypdfium2", "pypdfium2"),
    ("markitdown", "markitdown"),
    ("pandas", "pandas"),
]

NODE_PACKAGES = ["docx", "pptxgenjs", "jszip", "react", "react-dom", "react-icons", "sharp"]

CJK_FONT_CANDIDATES = [
    "/Library/Fonts/Arial Unicode.ttf",
    "/System/Library/Fonts/Supplemental/Songti.ttc",
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    "/System/Library/Fonts/STHeiti Medium.ttc",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
]


def run(cmd: list[str], timeout: float = 30, env: dict[str, str] | None = None) -> tuple[int, str]:
    try:
        result = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, env=env)
        text = (result.stdout or "").strip() or (result.stderr or "").strip()
        return result.returncode, text
    except FileNotFoundError:
        return 127, "not found"
    except subprocess.TimeoutExpired:
        return 124, "timed out"
    except OSError as error:
        return 1, str(error)


def check_python() -> list[dict]:
    checks = []
    for module, dist in PYTHON_PACKAGES:
        try:
            __import__(module)
            version = importlib.metadata.version(dist)
            checks.append({"name": dist, "ok": True, "detail": version})
        except Exception as error:  # noqa: BLE001 - report any import failure
            checks.append({"name": dist, "ok": False, "detail": f"{type(error).__name__}: {error}"})
    return checks


def check_node() -> list[dict]:
    node = shutil.which("node")
    if not node:
        return [{"name": "node", "ok": False, "detail": "not found on PATH"}]
    version = run([node, "--version"])[1]
    checks = [{"name": "node", "ok": True, "detail": version}]
    env = os.environ.copy()
    env["NODE_PATH"] = str(OFFICE_HOME / "node" / "node_modules")
    script = (
        "const names = process.argv.slice(1);"
        "const missing = [];"
        "for (const n of names) { try { require(n) } catch (e) { missing.push(n) } }"
        "console.log(JSON.stringify(missing))"
    )
    code, out = run([node, "-e", script, *NODE_PACKAGES], env=env)
    missing = set()
    if code == 0:
        try:
            missing = set(json.loads(out))
        except json.JSONDecodeError:
            pass
    for name in NODE_PACKAGES:
        checks.append({"name": f"node:{name}", "ok": name not in missing, "detail": "present" if name not in missing else "missing (run install.py)"})
    return checks


def check_tool(name: str, version_args: list[str], required: bool) -> dict:
    path = shutil.which(name)
    if not path:
        return {"name": name, "ok": not required, "detail": "not found", "required": required, "path": None}
    code, out = run([path, *version_args], timeout=60)
    version = out.splitlines()[0] if out else ""
    return {"name": name, "ok": code == 0, "detail": version or f"exit {code}", "required": required, "path": path}


def check_fonts() -> list[dict]:
    found = [path for path in CJK_FONT_CANDIDATES if Path(path).exists()]
    return [{"name": "cjk-font", "ok": bool(found), "detail": found[0] if found else "no common CJK font found (macOS/Windows built-ins may still work)"}]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()

    checks: list[dict] = []
    checks += check_python()
    checks += check_node()
    checks.append(check_tool("soffice", ["--version"], required=True))
    checks.append(check_tool("pdftoppm", ["-v"], required=False))
    checks.append(check_tool("pandoc", ["--version"], required=False))
    checks += check_fonts()

    problems = [c for c in checks if not c["ok"] and c.get("required", True)]
    if args.json:
        print(json.dumps({"ok": not problems, "office_home": str(OFFICE_HOME), "checks": checks}, ensure_ascii=False, indent=2))
    else:
        print(f"Office runtime: {OFFICE_HOME}")
        for check in checks:
            mark = "ok" if check["ok"] else ("MISSING" if check.get("required", True) else "optional, missing")
            print(f"  [{mark}] {check['name']}: {check['detail']}")
        if problems:
            print("\nMissing required pieces:")
            names = {p["name"] for p in problems}
            python_dists = {dist for _, dist in PYTHON_PACKAGES}
            if any(n.startswith("node:") for n in names) or "node" in names or names & python_dists:
                print("  Python/Node dependencies: run `python3 skills/office/install.py` in the harness repository.")
            if "soffice" in names:
                print("  LibreOffice: `brew install --cask libreoffice` (or run install.py --system).")
        else:
            print("\nAll required Office dependencies are available.")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
