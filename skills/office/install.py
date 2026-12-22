#!/usr/bin/env python3
"""Install or update the harness Office skills and their runtime.

Run from anywhere (outside the harness sandbox, since it writes to $HOME):

    python3 skills/office/install.py            # install/update Python, Node and skills
    python3 skills/office/install.py --system   # also brew install poppler pandoc libreoffice

What it sets up:

    ~/.harness/office/venv/        Python 3.12 venv (requirements.lock.txt)
    ~/.harness/office/node/        Node modules (docx, pptxgenjs, react-icons, sharp, ...)
    ~/.harness/office/scripts/     doctor.py, qa.py, render.py, soffice.py, env.sh
    ~/.harness/office/bin/         python/python3 (and soffice when LibreOffice.app is present)
    ~/.harness/skills/{docx,xlsx,pptx,pdf}/   the adapted Anthropic document skills

The script is idempotent: rerun it after pulling changes to skills/office/.
Existing ~/.harness/skills/<name> directories that were not installed here are
left alone unless --force is given.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path

SOURCE = Path(__file__).resolve().parent
HOME = Path.home()
OFFICE_HOME = HOME / ".harness" / "office"
SKILLS_ROOT = HOME / ".harness" / "skills"
SKILL_NAMES = ["docx", "xlsx", "pptx", "pdf"]
MARKER = ".harness-office-installed"
SHARED_SCRIPTS = ["doctor.py", "qa.py", "render.py", "soffice.py", "env.sh"]


def say(message: str) -> None:
    print(f"[office] {message}", flush=True)


def run(command: list[str], cwd: Path | None = None, check: bool = True) -> int:
    say("run: " + " ".join(str(part) for part in command))
    result = subprocess.run(command, cwd=str(cwd) if cwd else None)
    if check and result.returncode != 0:
        raise SystemExit(f"[office] command failed ({result.returncode}): {' '.join(command)}")
    return result.returncode


def install_system() -> None:
    brew = shutil.which("brew")
    if not brew:
        say("Homebrew not found; install poppler, pandoc and LibreOffice yourself, then rerun without --system")
        return
    run([brew, "install", "poppler", "pandoc"])
    run([brew, "install", "--cask", "libreoffice"])


def install_python() -> Path:
    venv = OFFICE_HOME / "venv"
    python = venv / "bin" / "python"
    uv = shutil.which("uv")
    if not uv:
        raise SystemExit("[office] `uv` is required to manage the Python runtime: https://docs.astral.sh/uv/")
    if not python.exists():
        venv.parent.mkdir(parents=True, exist_ok=True)
        run([uv, "venv", "--python", "3.12", str(venv)])
    requirements = SOURCE / "requirements.lock.txt"
    if not requirements.is_file():
        requirements = SOURCE / "requirements.txt"
    run([uv, "pip", "install", "--python", str(python), "-r", str(requirements)])
    return python


def install_node() -> None:
    node_dir = OFFICE_HOME / "node"
    node_dir.mkdir(parents=True, exist_ok=True)
    for name in ("package.json", "package-lock.json"):
        source = SOURCE / name
        if source.is_file():
            shutil.copy2(source, node_dir / name)
    if not shutil.which("npm"):
        raise SystemExit("[office] `npm` (Node.js 18+) is required for docx/pptxgenjs")
    run(["npm", "ci", "--no-audit", "--no-fund", "--silent"], cwd=node_dir)


def install_scripts() -> None:
    scripts_dir = OFFICE_HOME / "scripts"
    scripts_dir.mkdir(parents=True, exist_ok=True)
    for name in SHARED_SCRIPTS:
        source = SOURCE / "scripts" / name
        if not source.is_file():
            raise SystemExit(f"[office] missing helper script: {source}")
        shutil.copy2(source, scripts_dir / name)
    # Stable entry point named in every skill: source "$HOME/.harness/office/env.sh"
    shutil.copy2(SOURCE / "scripts" / "env.sh", OFFICE_HOME / "env.sh")
    for name in ("render.py", "doctor.py", "qa.py"):
        (scripts_dir / name).chmod(0o755)


def install_bin(python: Path) -> None:
    bin_dir = OFFICE_HOME / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    # Wrapper scripts, not symlinks: Python finds pyvenv.cfg beside the real
    # executable, so a symlink outside venv/bin loses the venv's site-packages.
    wrapper = f'#!/bin/sh\nexec "{python}" "$@"\n'
    for name in ("python", "python3"):
        link = bin_dir / name
        if link.is_symlink() or link.exists():
            link.unlink()
        link.write_text(wrapper, encoding="utf-8")
        link.chmod(0o755)
    soffice_link = bin_dir / "soffice"
    app_soffice = Path("/Applications/LibreOffice.app/Contents/MacOS/soffice")
    if not shutil.which("soffice") and app_soffice.is_file():
        if soffice_link.exists() or soffice_link.is_symlink():
            soffice_link.unlink()
        soffice_link.symlink_to(app_soffice)


def deploy_skills(force: bool) -> None:
    SKILLS_ROOT.mkdir(parents=True, exist_ok=True)
    for name in SKILL_NAMES:
        source = SOURCE / name
        if not (source / "SKILL.md").is_file():
            raise SystemExit(f"[office] missing skill source: {source / 'SKILL.md'}")
        destination = SKILLS_ROOT / name
        if destination.exists() and not (destination / MARKER).is_file() and not force:
            raise SystemExit(
                f"[office] {destination} exists and was not installed by this script; "
                "move it away or rerun with --force"
            )
        staging = SKILLS_ROOT / f".{name}.installing-{os.getpid()}"
        if staging.exists():
            shutil.rmtree(staging)
        shutil.copytree(source, staging)
        (staging / MARKER).write_text("Installed by harness skills/office/install.py\n", encoding="utf-8")
        if destination.exists():
            if destination.is_symlink() or destination.is_file():
                destination.unlink()
            else:
                shutil.rmtree(destination)
        staging.rename(destination)
        say(f"installed skill {name} -> {destination}")


def run_doctor(python: Path) -> int:
    env = os.environ.copy()
    paths = [str(OFFICE_HOME / "bin"), "/opt/homebrew/bin", "/usr/local/bin", env.get("PATH", "")]
    env["PATH"] = os.pathsep.join(paths)
    env["OFFICE_HOME"] = str(OFFICE_HOME)
    env["NODE_PATH"] = str(OFFICE_HOME / "node" / "node_modules")
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return subprocess.run([str(python), str(OFFICE_HOME / "scripts" / "doctor.py")], env=env).returncode


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--system", action="store_true", help="brew install poppler, pandoc and LibreOffice first")
    parser.add_argument("--force", action="store_true", help="replace existing ~/.harness/skills/{docx,xlsx,pptx,pdf}")
    args = parser.parse_args()

    if args.system:
        install_system()
    python = install_python()
    install_node()
    install_scripts()
    install_bin(python)
    deploy_skills(args.force)
    code = run_doctor(python)
    if code == 0:
        say("done. Start a new harness conversation (or /reload-plugins) to use the Office skills.")
    else:
        say("skills installed, but some dependencies are missing (see doctor output above).")
    return code


if __name__ == "__main__":
    sys.exit(main())
