"""PowerPoint (.pptx) inspection, template editing, and CJK font safety helpers."""

from __future__ import annotations

import os
from pathlib import Path
from typing import Any, Dict, List, Optional
from zipfile import ZIP_DEFLATED, ZipFile

from lxml import etree as ET

from . import contains_cjk, resolve_fonts


def summarize_deck(path: str | Path) -> Dict[str, Any]:
    """Summarize slide dimensions, layouts, and text inventory of an existing .pptx."""
    from pptx import Presentation

    prs = Presentation(str(path))
    slides: List[Dict[str, Any]] = []
    for idx, slide in enumerate(prs.slides, 1):
        title = slide.shapes.title.text.strip() if slide.shapes.title else ""
        texts: List[str] = []
        for shape in slide.shapes:
            if shape.has_text_frame:
                txt = shape.text_frame.text.strip()
                if txt and txt != title:
                    texts.append(txt[:120])
        slides.append({
            "slide": idx,
            "layout": slide.slide_layout.name if slide.slide_layout else "",
            "title": title,
            "shapes": len(slide.shapes),
            "text_preview": texts[:5],
        })
    return {
        "path": str(path),
        "width_in": round(prs.slide_width / 914400.0, 3),
        "height_in": round(prs.slide_height / 914400.0, 3),
        "layouts": [layout.name for layout in prs.slide_layouts],
        "slide_count": len(slides),
        "slides": slides,
    }


def set_run_font(run, latin_font: Optional[str] = None, cjk_font: Optional[str] = None, size_pt: Optional[float] = None) -> None:
    """Set both Latin and East Asian (a:ea) fonts on a python-pptx run."""
    from pptx.oxml.ns import qn
    from pptx.util import Pt
    from lxml import etree

    def_latin, def_cjk, _ = resolve_fonts()
    latin = latin_font or def_latin
    cjk = cjk_font or def_cjk
    run.font.name = latin
    if size_pt is not None:
        run.font.size = Pt(size_pt)
    rpr = run._r.get_or_add_rPr()
    ea = rpr.find(qn("a:ea"))
    if ea is None:
        ea = etree.SubElement(rpr, qn("a:ea"))
    ea.set("typeface", cjk)


def ensure_pptx_cjk_fonts(path: str | Path, cjk_font: Optional[str] = None) -> int:
    """Inject <a:ea typeface='...'> into PPTX slide/theme runs that carry CJK text."""
    src = Path(path)
    _, def_cjk, _ = resolve_fonts()
    ea_face = cjk_font or def_cjk
    a_ns = "http://schemas.openxmlformats.org/drawingml/2006/main"
    updated = 0

    with ZipFile(src, "r") as zin:
        entries = [(info, zin.read(info.filename)) for info in zin.infolist()]

    out_entries = []
    for info, data in entries:
        name = info.filename.replace("\\", "/")
        if name.startswith("ppt/slides/slide") and name.endswith(".xml"):
            try:
                root = ET.fromstring(data)
                changed = False
                for r in root.iter(f"{{{a_ns}}}r"):
                    t_el = r.find(f"{{{a_ns}}}t")
                    if t_el is None or not contains_cjk(t_el.text or ""):
                        continue
                    rpr = r.find(f"{{{a_ns}}}rPr")
                    if rpr is None:
                        rpr = ET.Element(f"{{{a_ns}}}rPr")
                        r.insert(0, rpr)
                    ea = rpr.find(f"{{{a_ns}}}ea")
                    if ea is None:
                        ea = ET.SubElement(rpr, f"{{{a_ns}}}ea")
                    if ea.attrib.get("typeface") != ea_face:
                        ea.set("typeface", ea_face)
                        changed = True
                        updated += 1
                if changed:
                    data = ET.tostring(root, encoding="utf-8", xml_declaration=True, standalone=True)
            except Exception:
                pass
        out_entries.append((info, data))

    if updated > 0:
        tmp = src.with_suffix(".pptx.tmp")
        with ZipFile(tmp, "w", compression=ZIP_DEFLATED) as zout:
            for info, data in out_entries:
                zout.writestr(info.filename, data)
        os.replace(tmp, src)
    return updated
