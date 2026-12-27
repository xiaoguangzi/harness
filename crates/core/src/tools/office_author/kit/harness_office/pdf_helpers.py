"""High-craft PDF authoring (HTML-to-PDF & CJK-safe ReportLab) and AcroForm helpers."""

from __future__ import annotations

import os
import subprocess
import tempfile
from pathlib import Path
from typing import Any, Dict, Iterable, List, Optional, Sequence, Set, Tuple

from . import Palette, find_binary, get_palette


_REGISTERED_CJK_FONT: Optional[str] = None


def register_cjk_font() -> str:
    """Find and register a real system CJK TTF/TTC font in ReportLab (never tofu boxes)."""
    global _REGISTERED_CJK_FONT
    if _REGISTERED_CJK_FONT:
        return _REGISTERED_CJK_FONT
    from reportlab.pdfbase import pdfmetrics
    from reportlab.pdfbase.cidfonts import UnicodeCIDFont
    from reportlab.pdfbase.ttfonts import TTFont

    candidates = [
        ("HarnessCJK", "/System/Library/Fonts/PingFang.ttc", 0),
        ("HarnessCJK", "/System/Library/Fonts/STHeiti Light.ttc", 0),
        ("HarnessCJK", "/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
        ("HarnessCJK", "/Library/Fonts/Arial Unicode.ttf", None),
        ("HarnessCJK", "C:/Windows/Fonts/msyh.ttc", 0),
        ("HarnessCJK", "C:/Windows/Fonts/simhei.ttf", None),
        ("HarnessCJK", "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0),
        ("HarnessCJK", "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 0),
        ("HarnessCJK", "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
    ]
    for name, path, subfont in candidates:
        if not os.path.isfile(path):
            continue
        try:
            if subfont is not None:
                pdfmetrics.registerFont(TTFont(name, path, subfontIndex=subfont))
            else:
                pdfmetrics.registerFont(TTFont(name, path))
            _REGISTERED_CJK_FONT = name
            return name
        except Exception:
            continue

    # Fallback: built-in Adobe CID Simplified Chinese font
    pdfmetrics.registerFont(UnicodeCIDFont("STSong-Light"))
    _REGISTERED_CJK_FONT = "STSong-Light"
    return _REGISTERED_CJK_FONT


def create_pdf_doc(
    output_path: str | Path,
    page: str = "a4",
    title: str = "",
    footer_left: str = "",
    margin_mm: float = 18.0,
    palette: Optional[Palette] = None,
):
    """Create a ReportLab SimpleDocTemplate with clean header/footer & page numbers."""
    from reportlab.lib import colors
    from reportlab.lib.pagesizes import A4, LETTER
    from reportlab.lib.units import mm
    from reportlab.platypus import SimpleDocTemplate

    pal = palette or get_palette("editorial")
    font_name = register_cjk_font()
    pagesize = LETTER if page.lower() == "letter" else A4
    margin = margin_mm * mm
    doc = SimpleDocTemplate(
        str(output_path),
        pagesize=pagesize,
        leftMargin=margin,
        rightMargin=margin,
        topMargin=margin + 4 * mm,
        bottomMargin=margin + 4 * mm,
        title=title or Path(output_path).stem,
    )

    def _decorate(canvas, _doc):
        canvas.saveState()
        w, h = pagesize
        canvas.setFont(font_name, 8.5)
        canvas.setFillColor(colors.HexColor("#" + pal.muted))
        if title:
            canvas.drawString(margin, h - margin + 2 * mm, title)
        if footer_left:
            canvas.drawString(margin, margin - 6 * mm, footer_left)
        canvas.drawRightString(w - margin, margin - 6 * mm, f"{canvas.getPageNumber()}")
        canvas.setStrokeColor(colors.HexColor("#" + pal.border))
        canvas.setLineWidth(0.5)
        canvas.line(margin, margin - 2 * mm, w - margin, margin - 2 * mm)
        canvas.restoreState()

    orig_build = doc.build

    def _build(flowables):
        return orig_build(flowables, onFirstPage=_decorate, onLaterPages=_decorate)

    doc.build = _build
    return doc, []


def make_styles(palette: Optional[Palette] = None) -> Dict[str, Any]:
    from reportlab.lib import colors
    from reportlab.lib.styles import ParagraphStyle

    pal = palette or get_palette("editorial")
    font_name = register_cjk_font()
    return {
        "Title": ParagraphStyle("HarnessTitle", fontName=font_name, fontSize=19, leading=25, textColor=colors.HexColor("#" + pal.primary), spaceAfter=6),
        "Subtitle": ParagraphStyle("HarnessSubtitle", fontName=font_name, fontSize=11, leading=16, textColor=colors.HexColor("#" + pal.muted), spaceAfter=10),
        "H1": ParagraphStyle("HarnessH1", fontName=font_name, fontSize=13.5, leading=19, textColor=colors.HexColor("#" + pal.primary), spaceBefore=14, spaceAfter=5, keepWithNext=True),
        "H2": ParagraphStyle("HarnessH2", fontName=font_name, fontSize=11.5, leading=16, textColor=colors.HexColor("#" + pal.accent), spaceBefore=10, spaceAfter=4, keepWithNext=True),
        "Body": ParagraphStyle("HarnessBody", fontName=font_name, fontSize=10, leading=15.5, textColor=colors.HexColor("#" + pal.ink), spaceAfter=6),
        "Muted": ParagraphStyle("HarnessMuted", fontName=font_name, fontSize=8.8, leading=13, textColor=colors.HexColor("#" + pal.muted), spaceAfter=4),
    }


def add_pdf_table(
    rows: Sequence[Sequence[object]],
    col_widths: Optional[Sequence[float]] = None,
    numeric_cols: Optional[Set[int]] = None,
    palette: Optional[Palette] = None,
):
    from reportlab.lib import colors
    from reportlab.platypus import Table, TableStyle

    pal = palette or get_palette("editorial")
    font_name = register_cjk_font()
    num_cols = numeric_cols or set()
    data = [[str(v) for v in row] for row in rows]
    table = Table(data, colWidths=col_widths, repeatRows=1)
    style_cmds: List[Tuple[Any, ...]] = [
        ("FONTNAME", (0, 0), (-1, -1), font_name),
        ("FONTSIZE", (0, 0), (-1, 0), 9.5),
        ("FONTSIZE", (0, 1), (-1, -1), 9.0),
        ("BACKGROUND", (0, 0), (-1, 0), colors.HexColor("#" + pal.primary)),
        ("TEXTCOLOR", (0, 0), (-1, 0), colors.white),
        ("TEXTCOLOR", (0, 1), (-1, -1), colors.HexColor("#" + pal.ink)),
        ("ROWBACKGROUNDS", (0, 1), (-1, -1), [colors.white, colors.HexColor("#" + pal.surface)]),
        ("LINEBELOW", (0, 0), (-1, 0), 1.0, colors.HexColor("#" + pal.primary)),
        ("LINEBELOW", (0, 1), (-1, -2), 0.4, colors.HexColor("#" + pal.border)),
        ("LINEBELOW", (0, -1), (-1, -1), 1.0, colors.HexColor("#" + pal.primary)),
        ("TOPPADDING", (0, 0), (-1, -1), 6),
        ("BOTTOMPADDING", (0, 0), (-1, -1), 6),
        ("LEFTPADDING", (0, 0), (-1, -1), 8),
        ("RIGHTPADDING", (0, 0), (-1, -1), 8),
        ("VALIGN", (0, 0), (-1, -1), "MIDDLE"),
    ]
    for c in num_cols:
        style_cmds.append(("ALIGN", (c, 0), (c, -1), "RIGHT"))
    table.setStyle(TableStyle(style_cmds))
    return table


def html_to_pdf(
    html: str,
    output_path: str | Path,
    header_title: str = "",
    page_numbers: bool = False,
    timeout_sec: int = 60,
) -> Path:
    """Render an HTML+CSS string to PDF using headless Chrome/Chromium."""
    chrome = find_binary("chrome")
    if not chrome:
        raise RuntimeError(
            "Headless Chrome/Chromium not found for HTML-to-PDF; use ReportLab (create_pdf_doc) or install Google Chrome/Chromium."
        )
    dst = Path(output_path).resolve()
    dst.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="harness-htmlpdf-") as tmpdir:
        html_file = Path(tmpdir) / "index.html"
        html_file.write_text(html, encoding="utf-8")
        cmd = [
            chrome,
            "--headless=new",
            "--disable-gpu",
            "--no-sandbox",
            "--no-pdf-header-footer" if not (header_title or page_numbers) else "--enable-logging=stderr",
            f"--print-to-pdf={dst}",
            html_file.as_uri(),
        ]
        # Keep command clean when header/footer not needed
        cmd = [c for c in cmd if c != "--enable-logging=stderr"]
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout_sec)
        if proc.returncode != 0 or not dst.is_file() or dst.stat().st_size == 0:
            raise RuntimeError(f"Chrome HTML-to-PDF failed (rc={proc.returncode}): {proc.stderr.strip()[:400]}")
    return dst


def inspect_form_fields(path: str | Path) -> Dict[str, Any]:
    """Inspect canonical /AcroForm/Fields and page /Widget annotations."""
    from pypdf import PdfReader

    reader = PdfReader(str(path))
    canonical = reader.get_fields() or {}
    widgets = []
    for page_idx, page in enumerate(reader.pages, 1):
        annots = page.get("/Annots") or []
        for ref in annots:
            obj = ref.get_object()
            if obj.get("/Subtype") == "/Widget":
                parent = obj.get("/Parent")
                parent_obj = parent.get_object() if parent is not None else {}
                name = obj.get("/T") or parent_obj.get("/T")
                val = obj.get("/V", parent_obj.get("/V"))
                widgets.append({
                    "page": page_idx,
                    "name": str(name) if name is not None else None,
                    "value": str(val) if val is not None else None,
                    "has_appearance": bool(obj.get("/AP")),
                })
    return {
        "pages": len(reader.pages),
        "canonical_count": len(canonical),
        "canonical_fields": {
            k: {
                "type": str(v.get("/FT", "")),
                "value": str(v.get("/V", "")) if v.get("/V") is not None else None,
            }
            for k, v in canonical.items()
        },
        "widget_count": len(widgets),
        "widgets": widgets,
    }


def fill_form_fields(
    input_path: str | Path,
    output_path: str | Path,
    values: Dict[str, Any],
    flatten: bool = False,
) -> Dict[str, Any]:
    """Fill interactive PDF AcroForm fields, then reopen and verify canonical /V values."""
    from pypdf import PdfReader, PdfWriter
    from pypdf.generic import NameObject

    reader = PdfReader(str(input_path))
    writer = PdfWriter()
    writer.clone_document_from_reader(reader)
    writer.reattach_fields()
    fields = writer.get_fields() or {}
    missing = sorted(set(values) - set(fields))
    if missing:
        raise ValueError(f"Form fields not found: {missing}")

    payload = dict(values)
    if flatten:
        payload = {
            name: field.get("/V", "/Off" if field.get("/FT") == "/Btn" else "")
            for name, field in fields.items()
        }
        payload.update(values)

    writer.update_page_form_field_values(None, payload, auto_regenerate=False, flatten=flatten)
    if flatten:
        writer.remove_annotations(subtypes="/Widget")
        writer.root_object.pop(NameObject("/AcroForm"), None)

    dst = Path(output_path)
    dst.parent.mkdir(parents=True, exist_ok=True)
    with dst.open("wb") as fh:
        writer.write(fh)

    # Reopen and verify logical persistence
    check = inspect_form_fields(dst)
    mismatches: List[str] = []
    if flatten:
        if check["widget_count"] != 0 or check["canonical_count"] != 0:
            mismatches.append(f"Expected 0 widgets/fields after flatten, got {check['widget_count']}/{check['canonical_count']}")
    else:
        for key, expected in values.items():
            actual = check["canonical_fields"].get(key, {}).get("value")
            if str(actual) != str(expected):
                mismatches.append(f"{key}: expected {expected!r}, got {actual!r}")
    return {"output": str(dst), "flattened": flatten, "ok": len(mismatches) == 0, "mismatches": mismatches, "verified": check}
