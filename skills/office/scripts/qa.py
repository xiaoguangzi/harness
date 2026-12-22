#!/usr/bin/env python3
"""Run structural and rendered-page quality checks on an Office deliverable.

Usage:
    python "$OFFICE_HOME/scripts/qa.py" report.docx --render-dir /tmp/report-pages
    python "$OFFICE_HOME/scripts/qa.py" model.xlsx --require-text '毛利率' --json

The checks are intentionally conservative: fatal package/content defects fail;
layout heuristics are reported as warnings for a human to inspect in the page
images. This is a quality gate, not a substitute for opening the file in Office.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import zipfile
import zlib
from pathlib import Path
from typing import Iterable

SUPPORTED = {
    **dict.fromkeys((".docx", ".docm", ".dotx", ".dotm"), "docx"),
    **dict.fromkeys((".xlsx", ".xlsm", ".xltx", ".xltm"), "xlsx"),
    **dict.fromkeys((".pptx", ".pptm", ".potx", ".potm", ".ppsx", ".ppsm"), "pptx"),
    ".pdf": "pdf",
}
EXCEL_ERRORS = {"#VALUE!", "#DIV/0!", "#REF!", "#NAME?", "#NULL!", "#NUM!", "#N/A"}
MAX_WORKBOOK_CELLS = 250_000
MAX_WORKBOOK_ROWS_PER_SHEET = 10_000
MAX_WORKBOOK_COLUMNS = 200
MAX_PACKAGE_BYTES = 256 * 1024 * 1024
MAX_PACKAGE_PART_BYTES = 64 * 1024 * 1024
MAX_PACKAGE_TOTAL_BYTES = 256 * 1024 * 1024
MAX_PACKAGE_ENTRIES = 20_000


class Audit:
    def __init__(self, path: Path):
        self.path = path
        self.kind = SUPPORTED.get(path.suffix.lower(), "unknown")
        self.errors: list[str] = []
        self.warnings: list[str] = []
        self.metrics: dict[str, int | float | str | bool] = {
            "bytes": path.stat().st_size if path.is_file() else 0
        }
        self.text = ""
        self.render: dict = {"pages": 0, "images": [], "directory": None}

    def error(self, message: str) -> None:
        self.errors.append(message)

    def warn(self, message: str) -> None:
        self.warnings.append(message)

    def payload(self, strict: bool = False) -> dict:
        return {
            "ok": not self.errors and (not strict or not self.warnings),
            "file": str(self.path),
            "format": self.kind,
            "metrics": self.metrics,
            "errors": self.errors,
            "warnings": self.warnings,
            "render": self.render,
        }


def _docx_table_text(table) -> Iterable[str]:
    for row in table.rows:
        for cell in row.cells:
            yield cell.text
            for nested in cell.tables:
                yield from _docx_table_text(nested)


def audit_docx(path: Path, audit: Audit) -> str:
    from docx import Document

    document = Document(str(path))
    chunks: list[str] = []
    paragraphs = 0
    tables = 0
    for paragraph in document.paragraphs:
        if paragraph.text.strip():
            paragraphs += 1
            chunks.append(paragraph.text)
    for table in document.tables:
        tables += 1
        chunks.extend(_docx_table_text(table))
    for section in document.sections:
        for story in (section.header, section.footer):
            for paragraph in story.paragraphs:
                if paragraph.text.strip():
                    chunks.append(paragraph.text)
            for table in story.tables:
                chunks.extend(_docx_table_text(table))
    text = "\n".join(chunks)
    audit.metrics.update({"paragraphs": paragraphs, "tables": tables, "characters": len(text)})
    if not text.strip():
        audit.error("document has no readable text in its body, tables, headers, or footers")
    return text


def audit_xlsx(path: Path, audit: Audit) -> str:
    from openpyxl import load_workbook

    formulas_wb = load_workbook(path, read_only=True, data_only=False, keep_links=False)
    values_wb = load_workbook(path, read_only=True, data_only=True, keep_links=False)
    chunks: list[str] = []
    chunks.append("\n".join(formulas_wb.sheetnames))
    formula_count = 0
    cached_missing = 0
    formula_errors = 0
    has_values = False
    cells_scanned = 0
    try:
        for formulas_sheet in formulas_wb.worksheets:
            if formulas_sheet.title not in values_wb.sheetnames:
                audit.warn(f"worksheet {formulas_sheet.title!r} has no cached-value counterpart")
                continue
            values_sheet = values_wb[formulas_sheet.title]
            max_row = min(formulas_sheet.max_row or 1, MAX_WORKBOOK_ROWS_PER_SHEET)
            max_col = min(formulas_sheet.max_column or 1, MAX_WORKBOOK_COLUMNS)
            if (formulas_sheet.max_row or 0) > max_row or (formulas_sheet.max_column or 0) > max_col:
                audit.warn(f"worksheet {formulas_sheet.title!r} exceeds the QA scan cap; only its first {max_row}x{max_col} cells were checked")
            rows = zip(
                formulas_sheet.iter_rows(max_row=max_row, max_col=max_col),
                values_sheet.iter_rows(max_row=max_row, max_col=max_col),
            )
            for formula_row, value_row in rows:
                for formula_cell, cached_cell in zip(formula_row, value_row):
                    cells_scanned += 1
                    formula_value = formula_cell.value
                    cached_value = cached_cell.value
                    is_formula = formula_cell.data_type == "f" or (
                        isinstance(formula_value, str) and formula_value.startswith("=")
                    )
                    for value in (formula_value, cached_value):
                        if value is not None:
                            has_values = True
                            chunks.append(str(value))
                    if is_formula:
                        formula_count += 1
                        if cached_value is None:
                            cached_missing += 1
                        if cached_cell.data_type == "e" or (
                            isinstance(cached_value, str) and cached_value.upper() in EXCEL_ERRORS
                        ):
                            formula_errors += 1
                    elif formula_cell.data_type == "e":
                        formula_errors += 1
                    if cells_scanned >= MAX_WORKBOOK_CELLS:
                        audit.warn(f"workbook scan stopped at {MAX_WORKBOOK_CELLS:,} cells")
                        break
                if cells_scanned >= MAX_WORKBOOK_CELLS:
                    break
            if cells_scanned >= MAX_WORKBOOK_CELLS:
                break
    finally:
        formulas_wb.close()
        values_wb.close()

    audit.metrics.update({
        "worksheets": len(formulas_wb.sheetnames),
        "cells_scanned": cells_scanned,
        "formulas": formula_count,
        "formula_cache_missing": cached_missing,
        "formula_errors": formula_errors,
    })
    if not has_values:
        audit.error("workbook has no readable cell values or formulas")
    if formula_errors:
        audit.error(f"workbook contains {formula_errors} formula/error cell(s)")
    if cached_missing:
        audit.warn(f"{cached_missing} formula result(s) have no cached value; recalculate before delivery")
    return "\n".join(chunks)


def _walk_shapes(shapes):
    for shape in shapes:
        yield shape
        if getattr(shape, "shape_type", None) == 6 and hasattr(shape, "shapes"):
            yield from _walk_shapes(shape.shapes)


def _contains(a, b) -> bool:
    return a[0] <= b[0] and a[1] <= b[1] and a[2] >= b[2] and a[3] >= b[3]


def _overlap_fraction(a, b) -> float:
    width = max(0, min(a[2], b[2]) - max(a[0], b[0]))
    height = max(0, min(a[3], b[3]) - max(a[1], b[1]))
    smaller = min(max(0, (a[2] - a[0]) * (a[3] - a[1])), max(0, (b[2] - b[0]) * (b[3] - b[1])))
    return (width * height / smaller) if smaller else 0.0


def audit_pptx(path: Path, audit: Audit) -> str:
    from pptx import Presentation

    presentation = Presentation(str(path))
    if not presentation.slides:
        audit.error("presentation has no slides")
    slide_width = presentation.slide_width
    slide_height = presentation.slide_height
    all_text: list[str] = []
    overlaps = 0
    outside = 0
    empty_slides = 0
    small_text_runs = 0
    literal_bullets = 0
    placeholder_hits = 0
    placeholder_re = re.compile(r"\b(?:lorem(?: ipsum)?|todo|tbd|xxx{3,}|insert (?:text|title|image) here|this .* layout)\b", re.IGNORECASE)

    for slide_number, slide in enumerate(presentation.slides, start=1):
        text_shapes: list[tuple[str, tuple[int, int, int, int]]] = []
        slide_text: list[str] = []
        shape_count = 0
        for shape in _walk_shapes(slide.shapes):
            shape_count += 1
            try:
                bounds = (shape.left, shape.top, shape.left + shape.width, shape.top + shape.height)
                tolerance = 45_720  # 0.05 inch; permit tiny rounding beyond the edge.
                if bounds[0] < -tolerance or bounds[1] < -tolerance or bounds[2] > slide_width + tolerance or bounds[3] > slide_height + tolerance:
                    outside += 1
            except (AttributeError, TypeError):
                bounds = None

            text = shape.text.strip() if getattr(shape, "has_text_frame", False) else ""
            if getattr(shape, "has_table", False):
                text = "\n".join(cell.text for row in shape.table.rows for cell in row.cells)
            if text:
                slide_text.append(text)
                all_text.append(text)
                if bounds and getattr(shape, "has_text_frame", False):
                    text_shapes.append((getattr(shape, "name", "text shape"), bounds))
                if "•" in text:
                    literal_bullets += text.count("•")
                placeholder_hits += len(placeholder_re.findall(text))
                if getattr(shape, "has_text_frame", False):
                    for paragraph in shape.text_frame.paragraphs:
                        for run in paragraph.runs:
                            if run.font.size is not None and run.font.size.pt < 9:
                                small_text_runs += 1

        if shape_count == 0:
            empty_slides += 1
        elif not slide_text:
            audit.warn(f"slide {slide_number} has no selectable text; verify its visual content is intentional")

        for i, (name_a, bounds_a) in enumerate(text_shapes):
            for name_b, bounds_b in text_shapes[i + 1:]:
                if _contains(bounds_a, bounds_b) or _contains(bounds_b, bounds_a):
                    continue
                if _overlap_fraction(bounds_a, bounds_b) >= 0.18:
                    overlaps += 1
                    if overlaps <= 20:
                        audit.warn(f"slide {slide_number}: text shapes {name_a!r} and {name_b!r} overlap")

    if empty_slides:
        audit.error(f"presentation contains {empty_slides} completely empty slide(s)")
    if outside:
        audit.warn(f"{outside} shape(s) extend beyond slide bounds; inspect rendered edges")
    if literal_bullets:
        audit.warn(f"{literal_bullets} literal bullet glyph(s) found; use native bullet formatting where these are list items")
    if placeholder_hits:
        audit.warn(f"{placeholder_hits} likely placeholder string(s) remain")
    if small_text_runs:
        audit.warn(f"{small_text_runs} text run(s) are below 9 pt and may be hard to read")
    audit.metrics.update({
        "slides": len(presentation.slides),
        "shapes_outside_slide": outside,
        "text_shape_overlaps": overlaps,
        "literal_bullets": literal_bullets,
        "small_text_runs_below_9pt": small_text_runs,
        "characters": sum(len(text) for text in all_text),
    })
    if not all_text and not any(slide.shapes for slide in presentation.slides):
        audit.error("presentation has no visible content")
    return "\n".join(all_text)


def audit_pdf(path: Path, audit: Audit) -> str:
    from pypdf import PdfReader

    reader = PdfReader(str(path), strict=False)
    if reader.is_encrypted:
        audit.error("PDF is encrypted; QA cannot inspect its text or page layout")
        return ""
    if not reader.pages:
        audit.error("PDF has no pages")
        return ""
    pages: list[str] = []
    blank_pages = 0
    for page in reader.pages:
        text = page.extract_text() or ""
        pages.append(text)
        if not text.strip():
            blank_pages += 1
    if blank_pages:
        audit.warn(f"{blank_pages} PDF page(s) have no extractable text; this is normal for image-only pages but verify visually")
    audit.metrics["pages"] = len(reader.pages)
    audit.metrics["characters"] = sum(len(text) for text in pages)
    try:
        import pdfplumber

        outside = 0
        with pdfplumber.open(str(path)) as pdf:
            for page in pdf.pages:
                for char in page.chars:
                    if char["x0"] < -1 or char["top"] < -1 or char["x1"] > page.width + 1 or char["bottom"] > page.height + 1:
                        outside += 1
        audit.metrics["characters_outside_page"] = outside
        if outside:
            audit.warn(f"{outside} PDF character(s) extend beyond the page boundary; likely clipping")
    except Exception as error:  # noqa: BLE001 - geometry inspection is supplemental
        audit.warn(f"could not inspect PDF text geometry: {type(error).__name__}: {error}")
    return "\n".join(pages)


def _audit_package(path: Path, audit: Audit) -> None:
    if audit.kind == "pdf":
        return
    if path.stat().st_size > MAX_PACKAGE_BYTES:
        audit.error(f"Office package is larger than the {MAX_PACKAGE_BYTES}-byte QA limit")
        return
    required_parts = {
        "docx": {"[Content_Types].xml", "word/document.xml"},
        "xlsx": {"[Content_Types].xml", "xl/workbook.xml"},
        "pptx": {"[Content_Types].xml", "ppt/presentation.xml"},
    }[audit.kind]
    try:
        with zipfile.ZipFile(path) as package:
            names = set(package.namelist())
            if len(names) > MAX_PACKAGE_ENTRIES:
                audit.error(f"Office package contains more than {MAX_PACKAGE_ENTRIES:,} ZIP entries")
            if len(names) != len(package.infolist()):
                audit.error("Office package contains duplicate ZIP entry names")
            missing = required_parts - names
            if missing:
                audit.error(f"Office package is missing required part(s): {', '.join(sorted(missing))}")
            if not missing and len(names) <= MAX_PACKAGE_ENTRIES:
                consumed = 0
                corrupt_part = None
                for part in package.infolist():
                    if part.file_size > MAX_PACKAGE_PART_BYTES:
                        audit.error(f"Office package part {part.filename!r} exceeds the {MAX_PACKAGE_PART_BYTES}-byte QA limit")
                        continue
                    remaining = MAX_PACKAGE_TOTAL_BYTES - consumed
                    if part.file_size > remaining:
                        audit.error(f"Office package expands beyond the {MAX_PACKAGE_TOTAL_BYTES}-byte QA limit")
                        break
                    actual = 0
                    crc = 0
                    with package.open(part) as stream:
                        while chunk := stream.read(min(1024 * 1024, remaining - actual + 1)):
                            actual += len(chunk)
                            crc = zlib.crc32(chunk, crc)
                            if actual > MAX_PACKAGE_PART_BYTES or actual > remaining:
                                audit.error(f"Office package expansion exceeded its size limit while reading {part.filename!r}")
                                break
                    consumed += actual
                    if actual != part.file_size:
                        audit.error(f"Office package size mismatch for {part.filename!r} ({part.file_size} declared, {actual} read)")
                    elif (crc & 0xFFFFFFFF) != part.CRC:
                        corrupt_part = part.filename
                        break
                if corrupt_part:
                    audit.error(f"Office package CRC check failed for {corrupt_part}")
    except (OSError, zipfile.BadZipFile) as error:
        audit.error(f"not a valid Office ZIP package: {error}")


def _check_rendered_images(images: list[str], audit: Audit) -> None:
    from PIL import Image, ImageStat

    rendered: list[dict] = []
    for name in images:
        path = Path(name)
        if not path.is_file():
            audit.error(f"renderer reported a missing image: {path}")
            continue
        try:
            with Image.open(path) as image:
                image.load()
                gray = image.convert("L")
                stat = ImageStat.Stat(gray)
                thumbnail = gray.copy()
                thumbnail.thumbnail((128, 128))
                pixels = thumbnail.get_flattened_data() if hasattr(thumbnail, "get_flattened_data") else thumbnail.getdata()
                ink_ratio = sum(pixel < 248 for pixel in pixels) / max(1, thumbnail.width * thumbnail.height)
                item = {"path": str(path), "width": image.width, "height": image.height, "bytes": path.stat().st_size,
                        "grayscale_stddev": round(stat.stddev[0], 2), "ink_ratio": round(ink_ratio, 5)}
                rendered.append(item)
                if image.width < 400 or image.height < 300:
                    audit.warn(f"rendered page {path.name} is unusually small ({image.width}x{image.height})")
                if stat.stddev[0] < 1.2 or ink_ratio < 0.001:
                    audit.warn(f"rendered page {path.name} appears blank or nearly blank; inspect it manually")
        except Exception as error:  # noqa: BLE001 - one bad page should be reported clearly
            audit.error(f"cannot inspect rendered page {path}: {type(error).__name__}: {error}")
    audit.render["images"] = rendered
    audit.render["pages"] = len(rendered)


def run_quality_gate(path: Path, require_text: list[str], render_dir: Path | None, no_render: bool, timeout: int, pdf_out: Path | None) -> Audit:
    audit = Audit(path)
    if not path.is_file():
        audit.error("file does not exist or is not a regular file")
        return audit
    if audit.kind == "unknown":
        audit.error(f"unsupported format {path.suffix!r}; supported: .docx, .xlsx, .pptx, .pdf")
        return audit
    if path.stat().st_size == 0:
        audit.error("file is empty")
        return audit

    if audit.kind == "pdf" and path.stat().st_size > MAX_PACKAGE_BYTES:
        audit.error(f"PDF is larger than the {MAX_PACKAGE_BYTES}-byte QA limit")
        return audit

    _audit_package(path, audit)
    if audit.errors:
        return audit
    try:
        if audit.kind == "docx":
            audit.text = audit_docx(path, audit)
        elif audit.kind == "xlsx":
            audit.text = audit_xlsx(path, audit)
        elif audit.kind == "pptx":
            audit.text = audit_pptx(path, audit)
        else:
            audit.text = audit_pdf(path, audit)
    except Exception as error:  # noqa: BLE001 - return actionable parse failures
        audit.error(f"could not inspect {audit.kind} content: {type(error).__name__}: {error}")
        return audit

    rendered_text = audit.text
    if not no_render and not audit.errors:
        render_script = Path(__file__).with_name("render.py")
        if pdf_out and audit.kind == "pdf":
            audit.error("--pdf-out is only valid when rendering an Office document")
            return audit
        if pdf_out and pdf_out.resolve() == path.resolve():
            audit.error("--pdf-out must not overwrite the input document")
            return audit
        destination = render_dir or Path(tempfile.mkdtemp(prefix=f"{path.stem}-qa-", dir=path.parent))
        if destination.resolve() == path.parent and not render_dir:
            audit.error("could not allocate a separate render directory")
            return audit
        try:
            destination.mkdir(parents=True, exist_ok=True)
        except OSError as error:
            audit.error(f"could not create render directory {destination}: {error}")
            return audit
        audit.render["directory"] = str(destination)
        if pdf_out:
            try:
                pdf_out.parent.mkdir(parents=True, exist_ok=True)
            except OSError as error:
                audit.error(f"could not create rendered PDF directory {pdf_out.parent}: {error}")
                return audit
        with tempfile.TemporaryDirectory(prefix="office-qa-pdf-") as temp:
            rendered_pdf = pdf_out or (None if audit.kind == "pdf" else Path(temp) / "rendered.pdf")
            command = [sys.executable, str(render_script), str(path), "--out-dir", str(destination), "--timeout", str(timeout), "--json"]
            if rendered_pdf is not None:
                command.extend(["--pdf-out", str(rendered_pdf)])
            try:
                result = subprocess.run(command, capture_output=True, text=True, timeout=timeout + 30, env=os.environ.copy())
                payload = json.loads(result.stdout) if result.stdout.strip() else {}
                if result.returncode != 0 or not payload.get("ok"):
                    detail = payload.get("error") or result.stderr.strip() or result.stdout.strip()
                    audit.error(f"render failed: {detail}")
                else:
                    image_paths = payload.get("images", [])
                    audit.render["pdf_pages"] = payload.get("pdf_pages", len(image_paths))
                    if not image_paths:
                        audit.error("renderer returned no page images")
                    else:
                        _check_rendered_images(image_paths, audit)
            except (OSError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
                audit.error(f"could not run the Office renderer: {type(error).__name__}: {error}")
            else:
                if pdf_out and pdf_out.is_file():
                    rendered_pdf = pdf_out
                if audit.kind != "pdf" and rendered_pdf and Path(rendered_pdf).is_file():
                    pdf_audit = Audit(Path(rendered_pdf))
                    rendered_text = audit_pdf(Path(rendered_pdf), pdf_audit)
                    for warning in pdf_audit.warnings:
                        audit.warn(warning)
                    for error in pdf_audit.errors:
                        audit.error(error)
                    audit.metrics["rendered_pdf_pages"] = pdf_audit.metrics.get("pages", 0)

    if audit.kind == "pdf":
        try:
            import pdfplumber

            with pdfplumber.open(str(path)) as pdf:
                outside = sum(
                    1
                    for page in pdf.pages
                    for char in page.chars
                    if char["x0"] < -1 or char["top"] < -1 or char["x1"] > page.width + 1 or char["bottom"] > page.height + 1
                )
            audit.metrics["characters_outside_page"] = outside
            if outside:
                audit.warn(f"{outside} PDF character(s) extend beyond the page boundary; likely clipping")
        except Exception as error:  # noqa: BLE001 - supplemental geometry check
            audit.warn(f"could not inspect PDF text geometry: {type(error).__name__}: {error}")

    if audit.kind != "pdf" and audit.errors and not no_render and not audit.render["images"]:
        audit.render["render_skipped"] = "content/package QA failed"

    combined_text = "\n".join((audit.text, rendered_text))
    normalized = re.sub(r"\s+", " ", combined_text).casefold()
    for expected in require_text:
        needle = re.sub(r"\s+", " ", expected).strip().casefold()
        if needle and needle not in normalized:
            audit.error(f"required text not found: {expected!r}")

    return audit


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("file", help=".docx, .xlsx, .pptx, or .pdf file")
    parser.add_argument("--require-text", action="append", default=[], help="fail if this text is not extractable (repeatable)")
    parser.add_argument("--render-dir", help="keep page images in this directory (default: create a unique sibling directory)")
    parser.add_argument("--pdf-out", help="also keep the rendered PDF at this path (Office files only)")
    parser.add_argument("--no-render", action="store_true", help="run structural checks only")
    parser.add_argument("--timeout", type=int, default=180, help="LibreOffice render timeout in seconds")
    parser.add_argument("--strict", action="store_true", help="treat any warning as a failure")
    parser.add_argument("--json", action="store_true", help="print a JSON report")
    args = parser.parse_args()

    path = Path(args.file).expanduser().resolve()
    render_dir = Path(args.render_dir).expanduser().resolve() if args.render_dir else None
    pdf_out = Path(args.pdf_out).expanduser().resolve() if args.pdf_out else None
    audit = run_quality_gate(path, args.require_text, render_dir, args.no_render, args.timeout, pdf_out)
    payload = audit.payload(args.strict)
    if args.json:
        print(json.dumps(payload, ensure_ascii=False, indent=2))
    else:
        mark = "PASS" if payload["ok"] else "FAIL"
        print(f"{mark}: {path} ({audit.kind})")
        for key, value in audit.metrics.items():
            print(f"  {key}: {value}")
        for message in audit.errors:
            print(f"  ERROR: {message}")
        for message in audit.warnings:
            print(f"  WARN: {message}")
        if audit.render["directory"]:
            print(f"  Page images: {audit.render['directory']} (inspect before delivery)")
        elif args.no_render:
            print("  Rendering skipped (--no-render)")
    return 0 if payload["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
