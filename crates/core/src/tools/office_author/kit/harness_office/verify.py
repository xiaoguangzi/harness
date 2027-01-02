"""Unified Office verification, LibreOffice formula recalc, visual rendering, and contact-sheet CLI."""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple
from zipfile import ZipFile

from . import contains_cjk, display_width, find_binary, normalize_macos_tmpdir
from .ooxml import pack, unpack, validate_package

EXCEL_ERRORS = ("#REF!", "#DIV/0!", "#VALUE!", "#NAME?", "#N/A", "#NUM!", "#NULL!")
PLACEHOLDER_RE = re.compile(r"\b(TODO|TBD|FIXME|Lorem ipsum|Click to add)\b", re.IGNORECASE)


def _clean_lo_error(stdout: str, stderr: str) -> str:
    lines = [
        ln.strip()
        for ln in f"{stdout}\n{stderr}".splitlines()
        if ln.strip() and not ln.strip().startswith("Fontconfig warning:")
    ]
    return " | ".join(lines[-4:])[:350]


def _run_soffice(args: List[str], timeout_sec: int = 120) -> Tuple[int, str, str]:
    normalize_macos_tmpdir()
    soffice = find_binary("soffice")
    if not soffice:
        raise FileNotFoundError(
            "LibreOffice `soffice` not found on PATH (macOS: `brew install --cask libreoffice`)"
        )
    with tempfile.TemporaryDirectory(prefix="harness-lo-profile-") as profile_dir:
        profile_url = Path(profile_dir).resolve().as_uri()
        cmd = [soffice, f"-env:UserInstallation={profile_url}", "--headless", *args]
        env = os.environ.copy()
        if sys.platform.startswith("linux"):
            env.setdefault("SAL_USE_VCLPLUGIN", "svp")
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout_sec, env=env)
        return proc.returncode, proc.stdout, proc.stderr


def recalc_xlsx(path: Path) -> Dict[str, Any]:
    """Recalculate all Excel formulas in place using headless LibreOffice."""
    with tempfile.TemporaryDirectory(prefix="harness-recalc-") as tmpdir:
        rc, stdout, stderr = _run_soffice(
            ["--convert-to", "xlsx", "--outdir", tmpdir, str(path.resolve())],
            timeout_sec=120,
        )
        out_file = Path(tmpdir) / f"{path.stem}.xlsx"
        if rc != 0 or not out_file.is_file():
            detail = _clean_lo_error(stdout, stderr)
            return {"recalculated": False, "error": f"LibreOffice recalc failed (rc={rc}): {detail}"}
        pkg = validate_package(out_file)
        if not pkg["ok"]:
            return {"recalculated": False, "error": f"Recalculated file failed OOXML validation: {pkg['errors'][:3]}"}
        tmp_dst = path.with_suffix(".xlsx.recalc.tmp")
        shutil.copy2(out_file, tmp_dst)
        os.replace(tmp_dst, path)
        return {"recalculated": True}


def audit_xlsx(path: Path, recalc: bool = True) -> Dict[str, Any]:
    import openpyxl

    errors: List[str] = []
    warnings: List[str] = []
    stats: Dict[str, Any] = {}

    pkg = validate_package(path)
    errors.extend(pkg["errors"])
    warnings.extend(pkg["warnings"])
    if not pkg["ok"]:
        return {"ok": False, "errors": errors, "warnings": warnings, "stats": stats}

    recalc_info: Dict[str, Any] = {"recalculated": False}
    if recalc:
        try:
            recalc_info = recalc_xlsx(path)
            if not recalc_info.get("recalculated") and recalc_info.get("error"):
                warnings.append(recalc_info["error"])
        except FileNotFoundError as exc:
            warnings.append(str(exc))
        except Exception as exc:
            warnings.append(f"Formula recalculation skipped: {exc}")

    wb_formulas = openpyxl.load_workbook(path, data_only=False)
    wb_values = openpyxl.load_workbook(path, data_only=True)

    formula_count = 0
    formula_errors: List[str] = []
    uncached_formulas = 0
    narrow_columns: List[str] = []
    sheet_summaries: List[Dict[str, Any]] = []

    for name in wb_formulas.sheetnames:
        ws_f = wb_formulas[name]
        ws_v = wb_values[name]
        s_formulas = 0
        s_errors = 0
        for row in ws_f.iter_rows():
            for cell_f in row:
                val_f = cell_f.value
                val_v = ws_v[cell_f.coordinate].value
                is_formula = isinstance(val_f, str) and val_f.startswith("=")
                if is_formula:
                    formula_count += 1
                    s_formulas += 1
                    if recalc_info.get("recalculated") and val_v is None:
                        uncached_formulas += 1
                for candidate in (val_f, val_v):
                    if isinstance(candidate, str):
                        upper = candidate.strip()
                        if any(tok in upper for tok in EXCEL_ERRORS) or upper.startswith("Err:"):
                            formula_errors.append(f"{name}!{cell_f.coordinate}: {upper}")
                            s_errors += 1
                            break
                        if PLACEHOLDER_RE.search(candidate):
                            warnings.append(f"{name}!{cell_f.coordinate}: placeholder text found ({candidate[:40]})")

        # Check column widths vs content length for ### truncation risk
        for col_idx in range(1, ws_f.max_column + 1):
            col_letter = openpyxl.utils.get_column_letter(col_idx)
            dim = ws_f.column_dimensions.get(col_letter)
            width = dim.width if dim and dim.width is not None else None
            if width is None:
                for d in ws_f.column_dimensions.values():
                    if d.width is not None and d.min is not None and d.max is not None and d.min <= col_idx <= d.max:
                        width = d.width
                        break
            if width is None:
                width = 8.43
            max_needed = 0.0
            for r_idx in range(3, min(ws_f.max_row + 1, 200)):
                v = ws_v.cell(r_idx, col_idx).value
                if isinstance(v, (int, float)):
                    max_needed = max(max_needed, len(f"{v:,.2f}") + 1.5)
            if max_needed > 0 and width < max_needed - 1.5:
                narrow_columns.append(f"{name}!{col_letter} (width={width:.1f}, need~{max_needed:.0f})")

        sheet_summaries.append({
            "name": name,
            "rows": ws_f.max_row,
            "cols": ws_f.max_column,
            "formulas": s_formulas,
            "errors": s_errors,
            "charts": len(getattr(ws_f, "_charts", [])),
        })

    wb_formulas.close()
    wb_values.close()

    if formula_errors:
        errors.extend([f"Formula error at {e}" for e in formula_errors[:25]])
        if len(formula_errors) > 25:
            errors.append(f"... and {len(formula_errors) - 25} more formula errors")
    if uncached_formulas > 0:
        warnings.append(f"{uncached_formulas} formula cells still had empty cached values after recalc")
    if narrow_columns:
        warnings.append("Potential ### truncation in narrow columns: " + ", ".join(narrow_columns[:8]))

    stats = {
        "sheets": sheet_summaries,
        "formula_count": formula_count,
        "formula_errors": len(formula_errors),
        "recalculated": bool(recalc_info.get("recalculated")),
    }
    return {"ok": len(errors) == 0, "errors": errors, "warnings": warnings, "stats": stats}


def audit_pptx(path: Path) -> Dict[str, Any]:
    from pptx import Presentation

    errors: List[str] = []
    warnings: List[str] = []
    pkg = validate_package(path)
    errors.extend(pkg["errors"])
    warnings.extend(pkg["warnings"])
    if not pkg["ok"]:
        return {"ok": False, "errors": errors, "warnings": warnings, "stats": {}}

    prs = Presentation(str(path))
    slide_w = prs.slide_width / 914400.0
    slide_h = prs.slide_height / 914400.0
    slide_issues: List[Dict[str, Any]] = []
    a_ns = "http://schemas.openxmlformats.org/drawingml/2006/main"

    layout = None
    try:
        worker = Path(__file__).with_name("slides.cjs")
        proc = subprocess.run([os.environ.get("HARNESS_OFFICE_NODE", "node"), str(worker), "audit", str(path.resolve())],
                              capture_output=True, timeout=30, check=True)
        layout = json.loads(proc.stdout)
        for page in layout:
            for finding in page["findings"]:
                target = errors if finding["code"] == "off_slide" else warnings
                target.append(f"Slide {page['slide'] + 1} [{finding['code']}] {finding['message']}")
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        warnings.append(f"GenOffice layout audit unavailable: {exc}")

    # Check CJK <a:ea> presence in raw slide XML
    missing_ea_slides: List[int] = []
    with ZipFile(path, "r") as zf:
        for idx in range(1, len(prs.slides) + 1):
            member = f"ppt/slides/slide{idx}.xml"
            if member not in zf.namelist():
                continue
            root = ET.fromstring(zf.read(member))
            missing_here = False
            for r in root.iter(f"{{{a_ns}}}r"):
                t_el = r.find(f"{{{a_ns}}}t")
                if t_el is None or not contains_cjk(t_el.text or ""):
                    continue
                rpr = r.find(f"{{{a_ns}}}rPr")
                ea = rpr.find(f"{{{a_ns}}}ea") if rpr is not None else None
                if ea is None or not ea.attrib.get("typeface"):
                    missing_here = True
                    break
            if missing_here:
                missing_ea_slides.append(idx)

    if missing_ea_slides:
        warnings.append(
            f"Slides {missing_ea_slides} have CJK text without explicit <a:ea> font; call saveDeck()/ensure_pptx_cjk_fonts()"
        )

    for s_idx, slide in enumerate(prs.slides, 1):
        issues_here: List[str] = []
        text_boxes: List[Tuple[float, float, float, float, str]] = []
        has_content = False

        for shape in slide.shapes:
            left = (shape.left or 0) / 914400.0
            top = (shape.top or 0) / 914400.0
            width = (shape.width or 0) / 914400.0
            height = (shape.height or 0) / 914400.0
            right = left + width
            bottom = top + height

            if right > slide_w + 0.12 or bottom > slide_h + 0.12 or left < -0.12 or top < -0.12:
                issues_here.append(
                    f"Shape '{shape.name}' extends outside slide bounds ({left:.2f},{top:.2f})-({right:.2f},{bottom:.2f} in)"
                )

            if not shape.has_text_frame:
                if getattr(shape, "has_table", False) or getattr(shape, "has_chart", False) or shape.shape_type == 13:
                    has_content = True
                continue

            text = shape.text_frame.text.strip()
            if not text:
                continue
            has_content = True

            if PLACEHOLDER_RE.search(text):
                issues_here.append(f"Placeholder text found: '{text[:40]}'")

            # Estimate font size and overflow
            sizes: List[float] = []
            for p in shape.text_frame.paragraphs:
                if p.font.size:
                    sizes.append(p.font.size.pt)
                for run in p.runs:
                    if run.font.size:
                        sizes.append(run.font.size.pt)
            font_pt = max(sizes) if sizes else 14.0
            min_pt = min(sizes) if sizes else 14.0

            # Title trailing period check (top band, large font)
            if top < 1.35 and font_pt >= 19.0 and re.search(r"[.。]$", text):
                issues_here.append(f"Title ends with a period: '{text[:50]}'")

            if min_pt < 8.0 and top < slide_h - 0.7:
                issues_here.append(f"Very small text ({min_pt:.1f}pt) in '{text[:30]}'")

            # CJK-aware line-count overflow estimate
            usable_w = max(0.3, width - 0.12)
            chars_per_line = max(4.0, (usable_w * 72.0) / (font_pt * 0.56))
            est_lines = 0
            for raw_line in text.splitlines():
                dw = display_width(raw_line)
                est_lines += max(1, math.ceil(dw / chars_per_line))
            est_h = (est_lines * font_pt * 1.28) / 72.0
            if height > 0.2 and est_h > height * 1.28 + 0.18:
                issues_here.append(
                    f"Potential text overflow in '{text[:32]}' (est {est_h:.2f}in > box {height:.2f}in)"
                )

            # Track substantive text boxes for overlap check (skip full-bleed backgrounds & thin rules)
            if width < slide_w * 0.96 and height < slide_h * 0.90 and width > 0.35 and height > 0.22:
                text_boxes.append((left, top, right, bottom, text[:28]))

        if not has_content:
            issues_here.append("Slide appears empty")

        # Pairwise text-box overlap detection
        for i in range(len(text_boxes)):
            l1, t1, r1, b1, name1 = text_boxes[i]
            for j in range(i + 1, len(text_boxes)):
                l2, t2, r2, b2, name2 = text_boxes[j]
                ox = min(r1, r2) - max(l1, l2)
                oy = min(b1, b2) - max(t1, t2)
                if ox > 0.12 and oy > 0.10:
                    area_overlap = ox * oy
                    min_area = min((r1 - l1) * (b1 - t1), (r2 - l2) * (b2 - t2))
                    if min_area > 0 and (area_overlap / min_area) > 0.18:
                        issues_here.append(f"Text overlap between '{name1}' and '{name2}'")

        if issues_here:
            slide_issues.append({"slide": s_idx, "issues": issues_here})
            for msg in issues_here:
                warnings.append(f"Slide {s_idx}: {msg}")

    stats = {
        "slides": len(prs.slides),
        "genoffice": layout,
        "width_in": round(slide_w, 3),
        "height_in": round(slide_h, 3),
        "flagged_slides": [s["slide"] for s in slide_issues],
    }
    return {"ok": len(errors) == 0, "errors": errors, "warnings": warnings, "stats": stats}


def audit_docx(path: Path) -> Dict[str, Any]:
    from docx import Document

    errors: List[str] = []
    warnings: List[str] = []
    pkg = validate_package(path)
    errors.extend(pkg["errors"])
    warnings.extend(pkg["warnings"])
    if not pkg["ok"]:
        return {"ok": False, "errors": errors, "warnings": warnings, "stats": {}}

    doc = Document(str(path))
    all_text_parts: List[str] = []
    headings = 0
    manual_breaks = 0
    empty_streak = 0
    max_empty_streak = 0

    for p in doc.paragraphs:
        txt = p.text.strip()
        if txt:
            all_text_parts.append(txt)
            empty_streak = 0
            if PLACEHOLDER_RE.search(txt):
                warnings.append(f"Placeholder text found: '{txt[:45]}'")
        else:
            empty_streak += 1
            max_empty_streak = max(max_empty_streak, empty_streak)
        if p.style and p.style.name and p.style.name.lower().startswith("heading"):
            headings += 1
        xml_str = p._p.xml
        if 'w:type="page"' in xml_str:
            manual_breaks += 1

    for table in doc.tables:
        for row in table.rows:
            for cell in row.cells:
                txt = cell.text.strip()
                if txt:
                    all_text_parts.append(txt)
                    if PLACEHOLDER_RE.search(txt):
                        warnings.append(f"Placeholder text in table: '{txt[:45]}'")

    joined = "\n".join(all_text_parts)
    if not joined.strip():
        errors.append("Document contains no readable text")
    if max_empty_streak >= 3:
        warnings.append(f"Found {max_empty_streak} consecutive empty paragraphs; use paragraph spacing instead of blank lines")
    if manual_breaks >= 4:
        warnings.append(f"Document has {manual_breaks} manual page breaks; check for unintended half-empty pages")

    # Check CJK eastAsia font declaration when document contains CJK text
    if contains_cjk(joined):
        with ZipFile(path, "r") as zf:
            combined_xml = b""
            for candidate in ("word/styles.xml", "word/document.xml"):
                if candidate in zf.namelist():
                    combined_xml += zf.read(candidate)
            if b"eastAsia=" not in combined_xml:
                warnings.append("Document contains CJK text but no explicit w:eastAsia font attribute was found")

    stats = {
        "paragraphs": len(doc.paragraphs),
        "headings": headings,
        "tables": len(doc.tables),
        "manual_page_breaks": manual_breaks,
        "chars": len(joined),
    }
    return {"ok": len(errors) == 0, "errors": errors, "warnings": warnings, "stats": stats}


def audit_pdf(path: Path) -> Dict[str, Any]:
    from pypdf import PdfReader

    errors: List[str] = []
    warnings: List[str] = []
    if not path.is_file():
        return {"ok": False, "errors": [f"File not found: {path}"], "warnings": [], "stats": {}}
    try:
        reader = PdfReader(str(path))
    except Exception as exc:
        return {"ok": False, "errors": [f"Cannot open PDF: {exc}"], "warnings": [], "stats": {}}

    pages = len(reader.pages)
    if pages == 0:
        errors.append("PDF has 0 pages")

    blank_pages: List[int] = []
    total_chars = 0
    for idx, page in enumerate(reader.pages, 1):
        txt = (page.extract_text() or "").strip()
        total_chars += len(txt)
        if not txt:
            blank_pages.append(idx)
        elif PLACEHOLDER_RE.search(txt):
            warnings.append(f"Page {idx}: placeholder text detected")

    if blank_pages and len(blank_pages) < pages:
        warnings.append(f"Pages with no extractable text (possibly blank or image-only): {blank_pages}")

    fields = reader.get_fields() or {}
    stats = {
        "pages": pages,
        "chars": total_chars,
        "blank_text_pages": blank_pages,
        "form_fields": len(fields),
    }
    return {"ok": len(errors) == 0, "errors": errors, "warnings": warnings, "stats": stats}


def _make_contact_sheets(page_pngs: List[Path], out_dir: Path, per_sheet: int = 6) -> List[Path]:
    """Stitch page/slide PNGs into crisp numbered contact-sheet montage PNG(s)."""
    from PIL import Image, ImageDraw

    if not page_pngs:
        return []
    sheets: List[Path] = []
    for chunk_idx in range(0, len(page_pngs), per_sheet):
        chunk = page_pngs[chunk_idx : chunk_idx + per_sheet]
        n = len(chunk)
        imgs = [Image.open(p).convert("RGB") for p in chunk]
        try:
            aspect = imgs[0].width / max(1, imgs[0].height)
            cols = 1 if n == 1 else (2 if n <= 4 else 3)
            rows = math.ceil(n / cols)
            cell_w = 900 if cols == 1 else (760 if cols == 2 else 580)
            cell_h = int(round(cell_w / max(0.45, min(2.4, aspect))))
            pad = 22
            label_h = 28
            sheet_w = pad + cols * (cell_w + pad)
            sheet_h = pad + rows * (cell_h + label_h + pad)
            canvas = Image.new("RGB", (sheet_w, sheet_h), (244, 246, 249))
            draw = ImageDraw.Draw(canvas)

            for i, img in enumerate(imgs):
                page_num = chunk_idx + i + 1
                r = i // cols
                c = i % cols
                x = pad + c * (cell_w + pad)
                y = pad + r * (cell_h + label_h + pad)
                draw.text((x + 2, y + 4), f"Page / Slide {page_num}", fill=(31, 41, 55))
                resized = img.copy()
                resized.thumbnail((cell_w, cell_h), Image.Resampling.LANCZOS)
                bx = x + (cell_w - resized.width) // 2
                by = y + label_h + (cell_h - resized.height) // 2
                draw.rectangle([bx - 1, by - 1, bx + resized.width, by + resized.height], outline=(203, 213, 225), width=1)
                canvas.paste(resized, (bx, by))

            sheet_path = out_dir / f"contact_sheet_{(chunk_idx // per_sheet) + 1:02d}.png"
            canvas.save(sheet_path, format="PNG", optimize=True)
            sheets.append(sheet_path)
        finally:
            for img in imgs:
                img.close()
    return sheets


def render_document(
    path: Path,
    out_dir: Path,
    dpi: int = 150,
    pages: Optional[List[int]] = None,
    make_montage: bool = True,
) -> Dict[str, Any]:
    """Render DOCX/PPTX/XLSX/PDF to PNGs + labeled contact sheet(s)."""
    out_dir.mkdir(parents=True, exist_ok=True)
    ext = path.suffix.lower()
    pdf_path = path
    temp_pdf_dir: Optional[tempfile.TemporaryDirectory[str]] = None
    warnings: List[str] = []

    try:
        if ext != ".pdf":
            temp_pdf_dir = tempfile.TemporaryDirectory(prefix="harness-render-pdf-")
            rc, stdout, stderr = _run_soffice(
                ["--convert-to", "pdf", "--outdir", temp_pdf_dir.name, str(path.resolve())],
                timeout_sec=120,
            )
            candidate = Path(temp_pdf_dir.name) / f"{path.stem}.pdf"
            if rc != 0 or not candidate.is_file():
                detail = _clean_lo_error(stdout, stderr)
                return {"rendered": False, "error": f"LibreOffice PDF conversion failed: {detail}"}
            pdf_path = candidate

        pdftoppm = find_binary("pdftoppm")
        if not pdftoppm:
            return {
                "rendered": False,
                "error": "Poppler `pdftoppm` not found on PATH (macOS: `brew install poppler`)",
            }

        # Only collect files produced by this invocation. A persistent output
        # directory may contain other documents or earlier page selections.
        with tempfile.TemporaryDirectory(dir=out_dir, prefix=".render-") as tmp:
            stage = Path(tmp)
            prefix = stage / "page"
            if pages:
                for pno in sorted(set(pages)):
                    cmd = [pdftoppm, "-png", "-r", str(dpi), "-f", str(pno), "-l", str(pno), str(pdf_path), str(prefix)]
                    subprocess.run(cmd, capture_output=True, text=True, timeout=90, check=True)
            else:
                cmd = [pdftoppm, "-png", "-r", str(dpi), str(pdf_path), str(prefix)]
                subprocess.run(cmd, capture_output=True, text=True, timeout=120, check=True)

            def _page_sort_key(p: Path) -> Tuple[int, str]:
                m = re.search(r"-(\d+)\.png$", p.name)
                return (int(m.group(1)) if m else 0, p.name)

            page_pngs = sorted(stage.glob("page-*.png"), key=_page_sort_key)
            page_pngs = [page.replace(out_dir / page.name) for page in page_pngs]
        contact_sheets = _make_contact_sheets(page_pngs, out_dir) if (make_montage and not pages) else []
        return {
            "rendered": True,
            "page_count": len(page_pngs),
            "page_images": [str(p) for p in page_pngs],
            "contact_sheets": [str(p) for p in contact_sheets],
            "warnings": warnings,
        }
    except Exception as exc:
        return {"rendered": False, "error": str(exc)}
    finally:
        if temp_pdf_dir is not None:
            temp_pdf_dir.cleanup()


def probe_status() -> Dict[str, Any]:
    py_mods = {}
    for mod in ("docx", "pptx", "openpyxl", "reportlab", "pypdf", "pdfplumber", "PIL", "lxml", "matplotlib"):
        try:
            __import__(mod)
            py_mods[mod] = True
        except Exception:
            py_mods[mod] = False
    return {
        "python": sys.executable,
        "python_version": sys.version.split()[0],
        "python_packages": py_mods,
        "binaries": {
            "soffice": find_binary("soffice"),
            "pdftoppm": find_binary("pdftoppm"),
            "pdftotext": find_binary("pdftotext"),
            "pdfinfo": find_binary("pdfinfo"),
            "chrome": find_binary("chrome"),
            "node": find_binary("node"),
            "npm": find_binary("npm"),
            "uv": find_binary("uv"),
        },
    }


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="harness-office-verify")
    sub = parser.add_subparsers(dest="cmd", required=True)

    sub.add_parser("status")

    p_ver = sub.add_parser("verify")
    p_ver.add_argument("path")
    p_ver.add_argument("--recalc", action="store_true", default=False)
    p_ver.add_argument("--no-render", action="store_true", default=False)
    p_ver.add_argument("--dpi", type=int, default=140)
    p_ver.add_argument("--pages", default="")
    p_ver.add_argument("--out-dir", default="")

    p_ren = sub.add_parser("render")
    p_ren.add_argument("path")
    p_ren.add_argument("--dpi", type=int, default=150)
    p_ren.add_argument("--pages", default="")
    p_ren.add_argument("--out-dir", default="")

    p_unp = sub.add_parser("unpack")
    p_unp.add_argument("path")
    p_unp.add_argument("out_dir")

    p_pck = sub.add_parser("pack")
    p_pck.add_argument("in_dir")
    p_pck.add_argument("out_path")

    args = parser.parse_args(argv)

    if args.cmd == "status":
        print(json.dumps(probe_status(), ensure_ascii=False, indent=2))
        return 0

    if args.cmd == "unpack":
        print(json.dumps(unpack(args.path, args.out_dir), ensure_ascii=False, indent=2))
        return 0

    if args.cmd == "pack":
        print(json.dumps(pack(args.in_dir, args.out_path), ensure_ascii=False, indent=2))
        return 0

    target = Path(args.path)
    if not target.is_file():
        print(json.dumps({"ok": False, "errors": [f"File not found: {target}"], "warnings": []}))
        return 1

    pages = [int(x.strip()) for x in args.pages.split(",") if x.strip().isdigit()] if getattr(args, "pages", "") else None
    out_dir = Path(args.out_dir) if args.out_dir else Path(tempfile.mkdtemp(prefix="harness-office-render-"))

    if args.cmd == "render":
        res = render_document(target, out_dir, dpi=args.dpi, pages=pages, make_montage=not bool(pages))
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return 0 if res.get("rendered") else 1

    # verify
    ext = target.suffix.lower()
    if ext == ".xlsx":
        result = audit_xlsx(target, recalc=args.recalc)
    elif ext == ".pptx":
        result = audit_pptx(target)
    elif ext == ".docx":
        result = audit_docx(target)
    elif ext == ".pdf":
        result = audit_pdf(target)
    else:
        result = {"ok": False, "errors": [f"Unsupported format: {ext}"], "warnings": [], "stats": {}}

    if not args.no_render and result.get("ok"):
        render_res = render_document(target, out_dir, dpi=args.dpi, pages=pages, make_montage=not bool(pages))
        result["render"] = render_res
        if not render_res.get("rendered") and render_res.get("error"):
            result.setdefault("warnings", []).append(f"Visual render skipped: {render_res['error']}")

    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0 if result.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
