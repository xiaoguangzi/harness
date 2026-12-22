#!/usr/bin/env python3
"""Render an Office or PDF file to page images for visual QA.

Usage:
    source "$HOME/.harness/office/env.sh"
    python "$OFFICE_HOME/scripts/render.py" INPUT [-o OUT_DIR] [--dpi 110]
        [--format jpeg|png] [--pages 1-3,5] [--pdf-out PATH] [--json]

Office files (.docx, .docx, .xlsx, .pptx, .odt, .ods, .odp, .rtf, ...) are
first converted to PDF with headless LibreOffice (through the sandbox-safe
soffice helper), then every selected page is rasterized with pypdfium2, so
Poppler is not required. PDF input skips the conversion step.

Output files are named <stem>-<page>.<jpg|png> inside OUT_DIR (default:
<INPUT parent>/<stem>-pages). Each path is printed, one per line; with
--json a single JSON object is printed instead. Rendered page JPEGs stay
well under the read tool's 3.75 MB image limit at the default 110 dpi.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

OFFICE_HOME = Path(os.environ.get("OFFICE_HOME", Path.home() / ".harness" / "office"))
# Works even when the caller did not source env.sh.
for entry in (OFFICE_HOME / "bin", Path("/opt/homebrew/bin"), Path("/usr/local/bin")):
    if entry.is_dir() and str(entry) not in os.environ.get("PATH", "").split(os.pathsep):
        os.environ["PATH"] = f"{entry}{os.pathsep}{os.environ.get('PATH', '')}"

# If invoked with the system Python instead of the managed venv, re-exec into
# the venv so pypdfium2 and the other Office packages are available.
_VENV = OFFICE_HOME / "venv"
_VENV_PYTHON = _VENV / "bin" / "python"
if _VENV_PYTHON.exists() and Path(sys.prefix).resolve() != _VENV.resolve():
    os.execv(str(_VENV_PYTHON), [str(_VENV_PYTHON), str(Path(__file__).resolve()), *sys.argv[1:]])

from soffice import run_soffice  # noqa: E402  (same directory as this script)

PASSTHROUGH = {".pdf"}


def parse_pages(spec: str | None, total: int) -> list[int]:
    if not spec:
        return list(range(1, total + 1))
    pages: list[int] = []
    for part in spec.split(","):
        part = part.strip()
        if not part:
            continue
        if "-" in part:
            start_text, end_text = part.split("-", 1)
            start, end = int(start_text), int(end_text)
            if start > end:
                raise ValueError(f"empty page range {part!r}")
            pages.extend(range(start, end + 1))
        else:
            pages.append(int(part))
    selected = sorted(set(pages))
    bad = [p for p in selected if p < 1 or p > total]
    if bad:
        raise ValueError(f"page(s) {bad} out of range; the file has {total} page(s)")
    return selected


def convert_to_pdf(input_path: Path, work_dir: Path, timeout: float) -> Path:
    out_dir = work_dir / "pdf"
    out_dir.mkdir(parents=True, exist_ok=True)
    result = run_soffice(
        ["--headless", "--convert-to", "pdf", "--outdir", str(out_dir), str(input_path)],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    candidates = sorted(out_dir.glob("*.pdf"))
    if result.returncode != 0 or not candidates:
        detail = ((result.stderr or "") + " " + (result.stdout or "")).strip()
        raise RuntimeError(
            "LibreOffice could not convert "
            f"{input_path} to PDF (exit {result.returncode}). {detail[-500:]}".strip()
        )
    return candidates[0]


def render_pdf(pdf_path: Path, out_dir: Path, stem: str, args: argparse.Namespace) -> tuple[list[Path], int]:
    import pypdfium2 as pdfium

    document = pdfium.PdfDocument(str(pdf_path))
    try:
        total = len(document)
        if total == 0:
            raise RuntimeError(f"{pdf_path} has no pages")
        selected = parse_pages(args.pages, total)
        out_dir.mkdir(parents=True, exist_ok=True)
        suffix = ".jpg" if args.format in ("jpeg", "jpg") else ".png"
        scale = args.dpi / 72.0
        paths: list[Path] = []
        for number in selected:
            page = document[number - 1]
            bitmap = page.render(scale=scale)
            image = bitmap.to_pil()
            destination = out_dir / f"{stem}-{number}{suffix}"
            if suffix == ".jpg":
                image.convert("RGB").save(destination, "JPEG", quality=args.quality, optimize=True)
            else:
                image.save(destination, "PNG", optimize=True)
            bitmap.close()
            page.close()
            paths.append(destination)
        return paths, total
    finally:
        document.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("input", help="Office document or PDF to render")
    parser.add_argument("-o", "--out-dir", help="directory for page images (default: <input>-pages beside the input)")
    parser.add_argument("--dpi", type=int, default=110, help="rasterization resolution (default 110)")
    parser.add_argument("--format", choices=["jpeg", "jpg", "png"], default="jpeg", help="image format (default jpeg)")
    parser.add_argument("--pages", help="1-based pages or ranges, e.g. 1-3,5 (default: all)")
    parser.add_argument("--pdf-out", help="also keep the intermediate PDF at this path")
    parser.add_argument("--quality", type=int, default=85, help="JPEG quality (default 85)")
    parser.add_argument("--timeout", type=float, default=180, help="LibreOffice timeout in seconds (default 180)")
    parser.add_argument("--json", action="store_true", help="print one JSON object")
    args = parser.parse_args()

    input_path = Path(args.input).expanduser().resolve()
    try:
        if not input_path.is_file():
            raise RuntimeError(f"input file not found: {input_path}")
        stem = input_path.stem or "document"
        out_dir = Path(args.out_dir).expanduser().resolve() if args.out_dir else input_path.parent / f"{stem}-pages"

        with tempfile.TemporaryDirectory(prefix="office_render_") as tmp:
            work = Path(tmp)
            if input_path.suffix.lower() in PASSTHROUGH:
                pdf_path = input_path
            else:
                pdf_path = convert_to_pdf(input_path, work, args.timeout)
            if args.pdf_out:
                pdf_out = Path(args.pdf_out).expanduser().resolve()
                pdf_out.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(pdf_path, pdf_out)
            images, pdf_pages = render_pdf(pdf_path, out_dir, stem, args)

        payload = {
            "ok": True,
            "input": str(input_path),
            "out_dir": str(out_dir),
            "pdf_pages": pdf_pages,
            "images": [str(p) for p in images],
        }
        if args.json:
            print(json.dumps(payload, ensure_ascii=False))
        else:
            for path in images:
                print(path)
            print(f"Rendered {len(images)} page(s) to {out_dir}")
        return 0
    except Exception as error:  # noqa: BLE001 - one clean error for the model
        if args.json:
            print(json.dumps({"ok": False, "error": str(error)}, ensure_ascii=False))
        else:
            print(f"render failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
