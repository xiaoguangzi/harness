"""Install the verified local macOS build and keep one rollback copy."""
import ctypes
import fcntl
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime
from pathlib import Path

APP = "Harness.app"
TARGET = Path(__file__).resolve().parents[1] / "target"
RENAME_SWAP = 0x2  # macOS sys/stdio.h


def is_harness(bundle):
    if bundle.is_symlink() or not bundle.is_dir():
        return False
    try:
        with (bundle / "Contents/Info.plist").open("rb") as f:
            return plistlib.load(f).get("CFBundleIdentifier") == "com.example.harness"
    except (OSError, plistlib.InvalidFileException):
        return False


def verify(bundle):
    if not is_harness(bundle):
        raise RuntimeError(f"Expected a Harness application at {bundle}")
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", "--deep", bundle], check=True)
    # The signed code directory covers the resource seal, including the UI and server.
    info = subprocess.check_output(["/usr/bin/codesign", "-dvvv", bundle], stderr=subprocess.STDOUT, text=True)
    return next(line for line in info.splitlines() if line.startswith("CDHash="))


def swap(left, right):
    # Both paths are inside Applications. Neither rename exposes a partial app.
    rename = ctypes.CDLL(None, use_errno=True).renamex_np
    if rename(os.fsencode(left), os.fsencode(right), RENAME_SWAP):
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))


def prune(backups, keep):
    # Include old second-resolution backups, but never remove sibling files or links.
    for folder in sorted(backups.iterdir(), reverse=True):
        if not re.fullmatch(r"[0-9]{8}-[0-9]{6}(-[0-9]{6})?", folder.name):
            continue
        if folder.is_symlink() or not is_harness(folder / APP):
            continue
        if keep is None:
            keep = folder
        elif folder != keep:
            shutil.rmtree(folder / APP)
            if not any(folder.iterdir()):
                folder.rmdir()
    if keep:
        print(f"Previous version: {keep / APP}")


def install(source, applications, backups):
    dest = applications / APP
    if backups.is_symlink():
        raise RuntimeError(f"Refusing to rotate backups through a symlink: {backups}")
    backups.mkdir(parents=True, exist_ok=True)
    with (backups / ".install.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        new = verify(source)
        old = verify(dest) if dest.exists() or dest.is_symlink() else None
        if old == new:
            print(f"Already up to date: {dest}")
            prune(backups, None)
            return

        keep = None
        with tempfile.TemporaryDirectory(dir=applications, prefix=".harness-install-") as stage, \
             tempfile.TemporaryDirectory(dir=backups, prefix=".pending-") as pending:
            incoming = Path(stage) / APP
            subprocess.run(["/usr/bin/ditto", source, incoming], check=True)
            if verify(incoming) != new:
                raise RuntimeError("Staged application does not match the build")
            if old:
                saved = Path(pending) / APP
                subprocess.run(["/usr/bin/ditto", dest, saved], check=True)
                if verify(saved) != old:
                    raise RuntimeError("Backup does not match the installed application")
                keep = backups / datetime.now().strftime("%Y%m%d-%H%M%S-%f")
                processes = subprocess.check_output(["/bin/ps", "-axo", "comm="], text=True)
                if str(dest / "Contents/MacOS/Harness") in processes.splitlines():
                    raise RuntimeError("Quit Harness with ⌘Q before installing. No changes made.")
                swap(incoming, dest)
            else:
                incoming.rename(dest)
            try:
                if verify(dest) != new:
                    raise RuntimeError("Installed application does not match the build")
                if old:
                    Path(pending).rename(keep)
            except BaseException:
                if old:
                    swap(incoming, dest)
                else:
                    dest.rename(incoming)
                raise
        print(f"Installed {dest}")
        prune(backups, keep)


if __name__ == "__main__":
    if sys.platform != "darwin":
        sys.exit("Harness installation requires macOS")
    try:
        install(TARGET / APP, Path("/Applications"), TARGET / "backups")
    except (OSError, RuntimeError, subprocess.CalledProcessError) as error:
        sys.exit(f"Harness installation failed: {error}")
