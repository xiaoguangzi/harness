"""Shared typography, palettes, font resolution, and tool discovery for Harness Office."""

from __future__ import annotations

import os
import platform
import shutil
import sys
import tempfile
from dataclasses import dataclass
from typing import Dict, Optional, Tuple


@dataclass(frozen=True)
class Palette:
    name: str
    primary: str      # deep brand/header color (hex without #)
    accent: str       # highlight/CTA/chart primary
    secondary: str    # secondary accent / chart 2
    ink: str          # primary body text
    muted: str        # secondary captions/subtitles
    border: str       # subtle hairline borders
    surface: str      # soft card/zebra fill
    paper: str        # page/slide background
    series: Tuple[str, ...]


PALETTES: Dict[str, Palette] = {
    "editorial": Palette(
        name="editorial",
        primary="1F2937",
        accent="C25934",
        secondary="3B6E8C",
        ink="27272A",
        muted="6B7280",
        border="D9D9D9",
        surface="F6F5F1",
        paper="FFFFFF",
        series=("C25934", "3B6E8C", "5B8A72", "D49B54", "7C6F9F", "8D99AE"),
    ),
    "executive": Palette(
        name="executive",
        primary="1B365D",
        accent="2563EB",
        secondary="0D9488",
        ink="1F2937",
        muted="64748B",
        border="CBD5E1",
        surface="F1F5F9",
        paper="FFFFFF",
        series=("1B365D", "2563EB", "0D9488", "D97706", "7C3AED", "64748B"),
    ),
    "slate": Palette(
        name="slate",
        primary="1E293B",
        accent="0F766E",
        secondary="B45309",
        ink="334155",
        muted="64748B",
        border="D1D5DB",
        surface="F8FAFC",
        paper="FFFFFF",
        series=("0F766E", "334155", "B45309", "2563EB", "6D28D9", "94A3B8"),
    ),
    "forest": Palette(
        name="forest",
        primary="14362B",
        accent="1E7A5C",
        secondary="B8860B",
        ink="1F2E28",
        muted="5F716A",
        border="D4DFDA",
        surface="F2F7F5",
        paper="FFFFFF",
        series=("1E7A5C", "B8860B", "2E6F95", "C05621", "6B5B95", "7A8B83"),
    ),
    "warm": Palette(
        name="warm",
        primary="2B2118",
        accent="C85A32",
        secondary="2D6A7B",
        ink="382E26",
        muted="786D63",
        border="E2DCD3",
        surface="FAF7F2",
        paper="FFFFFF",
        series=("C85A32", "2D6A7B", "6C8A5C", "D49A3A", "8B6D8E", "9C948A"),
    ),
}


def get_palette(name: str = "executive") -> Palette:
    return PALETTES.get((name or "executive").lower(), PALETTES["executive"])


def resolve_fonts() -> Tuple[str, str, str]:
    """Return (latin_sans, cjk_sans, mono) appropriate for the current OS."""
    system = platform.system()
    if system == "Darwin":
        return ("Helvetica Neue", "PingFang SC", "Menlo")
    if system == "Windows":
        return ("Segoe UI", "Microsoft YaHei", "Consolas")
    return ("DejaVu Sans", "Noto Sans CJK SC", "DejaVu Sans Mono")


def contains_cjk(text: str) -> bool:
    for ch in text or "":
        code = ord(ch)
        if (
            0x4E00 <= code <= 0x9FFF
            or 0x3400 <= code <= 0x4DBF
            or 0x3000 <= code <= 0x303F
            or 0xFF00 <= code <= 0xFFEF
            or 0x3040 <= code <= 0x30FF
            or 0xAC00 <= code <= 0xD7AF
        ):
            return True
    return False


def display_width(text: str) -> float:
    """Estimate visual width accounting for wide CJK characters."""
    width = 0.0
    for ch in text or "":
        code = ord(ch)
        if code > 0x7F and (
            0x1100 <= code <= 0x11FF
            or 0x2E80 <= code <= 0xA4CF
            or 0xAC00 <= code <= 0xD7AF
            or 0xF900 <= code <= 0xFAFF
            or 0xFE10 <= code <= 0xFE6F
            or 0xFF00 <= code <= 0xFF60
        ):
            width += 1.9
        else:
            width += 1.0
    return width


def normalize_macos_tmpdir() -> None:
    """Avoid LibreOffice headless aborts caused by restricted per-app macOS TMPDIR."""
    if sys.platform != "darwin" or not os.path.isdir("/private/tmp"):
        return
    tmpdir = os.environ.get("TMPDIR", "")
    if os.path.realpath(tmpdir.rstrip(os.sep) or tmpdir) != "/private/tmp":
        os.environ["TMPDIR"] = "/private/tmp"
        os.environ["TEMP"] = "/private/tmp"
        os.environ["TMP"] = "/private/tmp"
        tempfile.tempdir = "/private/tmp"


def find_binary(name: str, extra_paths: Optional[Tuple[str, ...]] = None) -> Optional[str]:
    found = shutil.which(name)
    if found:
        return found
    candidates = list(extra_paths or ())
    if sys.platform == "darwin":
        candidates.extend([
            f"/opt/homebrew/bin/{name}",
            f"/usr/local/bin/{name}",
        ])
        if name == "soffice":
            candidates.extend([
                "/Applications/LibreOffice.app/Contents/MacOS/soffice",
                "/Applications/LibreOfficeDev.app/Contents/MacOS/soffice",
            ])
        if name == "chrome":
            candidates.extend([
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                "/Applications/Chromium.app/Contents/MacOS/Chromium",
                "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            ])
    elif sys.platform.startswith("linux") and name == "chrome":
        candidates.extend([
            "/usr/bin/google-chrome",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
        ])
    for candidate in candidates:
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return None


def configure_matplotlib_cjk() -> None:
    """Configure matplotlib to render Chinese/CJK text crisply without missing glyphs."""
    import matplotlib

    matplotlib.use("Agg")
    import matplotlib.pyplot as plt

    plt.rcParams["font.sans-serif"] = [
        "PingFang SC",
        "Hiragino Sans GB",
        "STHeiti",
        "Microsoft YaHei",
        "SimHei",
        "Noto Sans CJK SC",
        "WenQuanYi Micro Hei",
        "DejaVu Sans",
    ]
    plt.rcParams["axes.unicode_minus"] = False
    plt.rcParams["figure.dpi"] = 220
    plt.rcParams["savefig.dpi"] = 220
    plt.rcParams["savefig.bbox"] = "tight"
