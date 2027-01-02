"""High-craft Word (.docx) authoring & format-preserving editing helpers."""

from __future__ import annotations

from datetime import datetime, timezone
from pathlib import Path
from typing import Iterable, Optional, Sequence, Set
from zipfile import ZIP_DEFLATED, ZipFile

from lxml import etree as ET

from docx import Document
from docx.enum.table import WD_ALIGN_VERTICAL, WD_TABLE_ALIGNMENT
from docx.enum.text import WD_ALIGN_PARAGRAPH
from docx.oxml import OxmlElement, parse_xml
from docx.oxml.ns import nsdecls, qn
from docx.shared import Inches, Mm, Pt, RGBColor

from . import Palette, get_palette, resolve_fonts


def _rgb(hex_color: str) -> RGBColor:
    clean = hex_color.lstrip("#")
    return RGBColor(int(clean[0:2], 16), int(clean[2:4], 16), int(clean[4:6], 16))


def set_element_fonts(rpr: OxmlElement, latin: str, east_asia: str) -> None:
    rfonts = rpr.find(qn("w:rFonts"))
    if rfonts is None:
        rfonts = OxmlElement("w:rFonts")
        rpr.insert(0, rfonts)
    for attr in ("w:asciiTheme", "w:hAnsiTheme", "w:eastAsiaTheme", "w:cstheme"):
        if qn(attr) in rfonts.attrib:
            del rfonts.attrib[qn(attr)]
    rfonts.set(qn("w:ascii"), latin)
    rfonts.set(qn("w:hAnsi"), latin)
    rfonts.set(qn("w:eastAsia"), east_asia)
    rfonts.set(qn("w:cs"), latin)


def set_style_font(style, latin: str, east_asia: str, size_pt: Optional[float] = None, color_hex: Optional[str] = None, bold: Optional[bool] = None) -> None:
    style.font.name = latin
    if size_pt is not None:
        style.font.size = Pt(size_pt)
    if color_hex is not None:
        style.font.color.rgb = _rgb(color_hex)
    if bold is not None:
        style.font.bold = bold
    rpr = style.element.get_or_add_rPr()
    set_element_fonts(rpr, latin, east_asia)


def create_document(
    page: str = "a4",
    margin_mm: float = 22.0,
    palette: Optional[Palette] = None,
    latin_font: Optional[str] = None,
    cjk_font: Optional[str] = None,
) -> Document:
    """Create a Word document with clean CJK + Latin typography and page geometry."""
    pal = palette or get_palette("editorial")
    default_latin, default_cjk, _ = resolve_fonts()
    latin = latin_font or default_latin
    cjk = cjk_font or default_cjk

    doc = Document()
    section = doc.sections[0]
    if page.lower() == "letter":
        section.page_width = Inches(8.5)
        section.page_height = Inches(11.0)
        section.top_margin = Inches(0.95)
        section.bottom_margin = Inches(0.95)
        section.left_margin = Inches(0.95)
        section.right_margin = Inches(0.95)
    else:
        section.page_width = Mm(210)
        section.page_height = Mm(297)
        section.top_margin = Mm(margin_mm)
        section.bottom_margin = Mm(margin_mm)
        section.left_margin = Mm(margin_mm)
        section.right_margin = Mm(margin_mm)

    normal = doc.styles["Normal"]
    set_style_font(normal, latin, cjk, size_pt=10.5, color_hex=pal.ink, bold=False)
    normal.paragraph_format.line_spacing = 1.25
    normal.paragraph_format.space_before = Pt(0)
    normal.paragraph_format.space_after = Pt(6)

    if "Title" in doc.styles:
        title_style = doc.styles["Title"]
        set_style_font(title_style, latin, cjk, size_pt=20, color_hex=pal.primary, bold=True)
        for border in title_style.element.xpath("./w:pPr/w:pBdr/w:bottom"):
            border.set(qn("w:val"), "nil")

    heading_specs = [
        ("Heading 1", 14.5, pal.primary, 14, 5),
        ("Heading 2", 12.0, pal.primary, 11, 4),
        ("Heading 3", 10.8, pal.accent, 8, 3),
    ]
    for name, size, color, before, after in heading_specs:
        if name in doc.styles:
            st = doc.styles[name]
            set_style_font(st, latin, cjk, size_pt=size, color_hex=color, bold=True)
            st.paragraph_format.space_before = Pt(before)
            st.paragraph_format.space_after = Pt(after)
            st.paragraph_format.keep_with_next = True

    return doc


def usable_width_inches(doc: Document) -> float:
    section = doc.sections[0]
    return (section.page_width - section.left_margin - section.right_margin) / 914400.0


def add_header_footer(
    doc: Document,
    header_left: str = "",
    header_right: str = "",
    footer_left: str = "",
    page_numbers: bool = True,
    different_first_page: bool = False,
    palette: Optional[Palette] = None,
) -> None:
    pal = palette or get_palette("editorial")
    latin, cjk, _ = resolve_fonts()
    section = doc.sections[0]
    section.different_first_page_header_footer = different_first_page

    def _fill_bar(para, left: str, right: str, add_page: bool) -> None:
        para.alignment = WD_ALIGN_PARAGRAPH.LEFT
        para.paragraph_format.space_before = Pt(0)
        para.paragraph_format.space_after = Pt(0)
        if left:
            run = para.add_run(left)
            run.font.size = Pt(8.5)
            run.font.color.rgb = _rgb(pal.muted)
            set_element_fonts(run._r.get_or_add_rPr(), latin, cjk)
        if right or add_page:
            tab_run = para.add_run()
            ptab = OxmlElement("w:ptab")
            ptab.set(qn("w:alignment"), "right")
            ptab.set(qn("w:relativeTo"), "margin")
            ptab.set(qn("w:leader"), "none")
            tab_run._r.append(ptab)
        if right:
            run = para.add_run(right)
            run.font.size = Pt(8.5)
            run.font.color.rgb = _rgb(pal.muted)
            set_element_fonts(run._r.get_or_add_rPr(), latin, cjk)
        if add_page:
            if right:
                sep = para.add_run("   ")
                sep.font.size = Pt(8.5)
            for instr, suffix in (("PAGE", " / "), ("NUMPAGES", "")):
                fld = OxmlElement("w:fldSimple")
                fld.set(qn("w:instr"), instr)
                r = OxmlElement("w:r")
                rpr = OxmlElement("w:rPr")
                sz = OxmlElement("w:sz")
                sz.set(qn("w:val"), "17")
                color = OxmlElement("w:color")
                color.set(qn("w:val"), pal.muted)
                rpr.append(sz)
                rpr.append(color)
                set_element_fonts(rpr, latin, cjk)
                r.append(rpr)
                t = OxmlElement("w:t")
                t.text = "1"
                r.append(t)
                fld.append(r)
                para._p.append(fld)
                if suffix:
                    s = para.add_run(suffix)
                    s.font.size = Pt(8.5)
                    s.font.color.rgb = _rgb(pal.muted)
                    set_element_fonts(s._r.get_or_add_rPr(), latin, cjk)

    if header_left or header_right:
        _fill_bar(section.header.paragraphs[0], header_left, header_right, False)
    if footer_left or page_numbers:
        _fill_bar(section.footer.paragraphs[0], footer_left, "", page_numbers)


def add_title_block(
    doc: Document,
    title: str,
    subtitle: Optional[str] = None,
    meta: Optional[str] = None,
    kicker: Optional[str] = None,
    palette: Optional[Palette] = None,
) -> None:
    pal = palette or get_palette("editorial")
    latin, cjk, _ = resolve_fonts()
    if kicker:
        p = doc.add_paragraph()
        p.paragraph_format.space_before = Pt(0)
        p.paragraph_format.space_after = Pt(2)
        r = p.add_run(kicker.upper())
        r.bold = True
        r.font.size = Pt(8.5)
        r.font.color.rgb = _rgb(pal.accent)
        set_element_fonts(r._r.get_or_add_rPr(), latin, cjk)

    tp = doc.add_paragraph()
    tp.paragraph_format.space_before = Pt(0)
    tp.paragraph_format.space_after = Pt(4 if subtitle else 6)
    tp.paragraph_format.keep_with_next = True
    tr = tp.add_run(title)
    tr.bold = True
    tr.font.size = Pt(20)
    tr.font.color.rgb = _rgb(pal.primary)
    set_element_fonts(tr._r.get_or_add_rPr(), latin, cjk)

    if subtitle:
        sp = doc.add_paragraph()
        sp.paragraph_format.space_before = Pt(0)
        sp.paragraph_format.space_after = Pt(4)
        sr = sp.add_run(subtitle)
        sr.font.size = Pt(11.5)
        sr.font.color.rgb = _rgb(pal.muted)
        set_element_fonts(sr._r.get_or_add_rPr(), latin, cjk)

    if meta:
        mp = doc.add_paragraph()
        mp.paragraph_format.space_before = Pt(0)
        mp.paragraph_format.space_after = Pt(10)
        mr = mp.add_run(meta)
        mr.font.size = Pt(9.2)
        mr.font.color.rgb = _rgb(pal.muted)
        set_element_fonts(mr._r.get_or_add_rPr(), latin, cjk)

    target = doc.paragraphs[-1]
    ppr = target._p.get_or_add_pPr()
    ppr.append(
        parse_xml(
            f'<w:pBdr {nsdecls("w")}><w:bottom w:val="single" w:sz="10" w:space="6" w:color="{pal.accent}"/></w:pBdr>'
        )
    )


def add_heading(doc: Document, text: str, level: int = 1, palette: Optional[Palette] = None):
    pal = palette or get_palette("editorial")
    latin, cjk, _ = resolve_fonts()
    level = max(1, min(3, level))
    p = doc.add_heading(text, level=level)
    p.paragraph_format.keep_with_next = True
    for run in p.runs:
        set_element_fonts(run._r.get_or_add_rPr(), latin, cjk)
        run.font.color.rgb = _rgb(pal.primary if level < 3 else pal.accent)
    return p


def add_body(doc: Document, text: str, bold_prefix: Optional[str] = None, space_after: float = 6.0, *, palette: Optional[Palette] = None):
    latin, cjk, _ = resolve_fonts()
    p = doc.add_paragraph()
    p.paragraph_format.space_after = Pt(space_after)
    if bold_prefix:
        b = p.add_run(bold_prefix)
        b.bold = True
        if palette:
            b.font.color.rgb = _rgb(palette.ink)
        set_element_fonts(b._r.get_or_add_rPr(), latin, cjk)
    r = p.add_run(text)
    if palette:
        r.font.color.rgb = _rgb(palette.ink)
    set_element_fonts(r._r.get_or_add_rPr(), latin, cjk)
    return p


def add_bullets(doc: Document, items: Iterable[str], numbered: bool = False, *, palette: Optional[Palette] = None) -> None:
    latin, cjk, _ = resolve_fonts()
    style_name = "List Number" if numbered else "List Bullet"
    for item in items:
        p = doc.add_paragraph(style=style_name)
        p.paragraph_format.space_before = Pt(0)
        p.paragraph_format.space_after = Pt(3)
        p.paragraph_format.line_spacing = 1.2
        r = p.add_run(str(item))
        if palette:
            r.font.color.rgb = _rgb(palette.ink)
        set_element_fonts(r._r.get_or_add_rPr(), latin, cjk)


def _set_cell_shading(cell, fill_hex: str) -> None:
    tcpr = cell._tc.get_or_add_tcPr()
    tcpr.append(parse_xml(f'<w:shd {nsdecls("w")} w:fill="{fill_hex.lstrip("#")}"/>'))


def _set_cell_margins(cell, top: int = 90, bottom: int = 90, left: int = 130, right: int = 130) -> None:
    tcpr = cell._tc.get_or_add_tcPr()
    tcpr.append(
        parse_xml(
            f'<w:tcMar {nsdecls("w")}>'
            f'<w:top w:w="{top}" w:type="dxa"/>'
            f'<w:bottom w:w="{bottom}" w:type="dxa"/>'
            f'<w:left w:w="{left}" w:type="dxa"/>'
            f'<w:right w:w="{right}" w:type="dxa"/>'
            f"</w:tcMar>"
        )
    )


def add_styled_table(
    doc: Document,
    headers: Sequence[str],
    rows: Sequence[Sequence[object]],
    col_ratios: Optional[Sequence[float]] = None,
    numeric_cols: Optional[Set[int]] = None,
    palette: Optional[Palette] = None,
    repeat_header: bool = True,
    caption: Optional[str] = None,
):
    pal = palette or get_palette("editorial")
    latin, cjk, _ = resolve_fonts()
    ncols = len(headers)
    if ncols == 0:
        raise ValueError("Table headers cannot be empty")
    total_w = usable_width_inches(doc)
    if col_ratios and len(col_ratios) == ncols:
        scale = sum(col_ratios) or 1.0
        widths = [total_w * (r / scale) for r in col_ratios]
    else:
        widths = [total_w / ncols] * ncols
    num_cols = numeric_cols or set()

    if caption:
        cp = doc.add_paragraph()
        cp.paragraph_format.space_before = Pt(6)
        cp.paragraph_format.space_after = Pt(3)
        cp.paragraph_format.keep_with_next = True
        cr = cp.add_run(caption)
        cr.bold = True
        cr.font.size = Pt(9.5)
        cr.font.color.rgb = _rgb(pal.muted)
        set_element_fonts(cr._r.get_or_add_rPr(), latin, cjk)

    table = doc.add_table(rows=1 + len(rows), cols=ncols)
    table.alignment = WD_TABLE_ALIGNMENT.CENTER
    table.autofit = False

    tblpr = table._tbl.tblPr
    tblpr.append(
        parse_xml(
            f'<w:tblBorders {nsdecls("w")}>'
            f'<w:top w:val="single" w:sz="6" w:space="0" w:color="{pal.primary}"/>'
            f'<w:bottom w:val="single" w:sz="8" w:space="0" w:color="{pal.primary}"/>'
            f'<w:insideH w:val="single" w:sz="4" w:space="0" w:color="{pal.border}"/>'
            f'<w:left w:val="none"/><w:right w:val="none"/><w:insideV w:val="none"/>'
            f"</w:tblBorders>"
        )
    )

    hdr_row = table.rows[0]
    trpr = hdr_row._tr.get_or_add_trPr()
    trpr.append(parse_xml(f'<w:cantSplit {nsdecls("w")}/>'))
    if repeat_header:
        trpr.append(parse_xml(f'<w:tblHeader {nsdecls("w")}/>'))

    for idx, text in enumerate(headers):
        cell = hdr_row.cells[idx]
        cell.width = Inches(widths[idx])
        cell.vertical_alignment = WD_ALIGN_VERTICAL.CENTER
        _set_cell_shading(cell, pal.primary)
        _set_cell_margins(cell, top=100, bottom=100, left=130, right=130)
        p = cell.paragraphs[0]
        p.alignment = WD_ALIGN_PARAGRAPH.RIGHT if idx in num_cols else WD_ALIGN_PARAGRAPH.LEFT
        p.paragraph_format.space_before = Pt(0)
        p.paragraph_format.space_after = Pt(0)
        p.paragraph_format.keep_with_next = True
        r = p.add_run(str(text))
        r.bold = True
        r.font.size = Pt(9.5)
        r.font.color.rgb = _rgb("FFFFFF")
        set_element_fonts(r._r.get_or_add_rPr(), latin, cjk)

    for r_idx, row_vals in enumerate(rows):
        row = table.rows[r_idx + 1]
        row._tr.get_or_add_trPr().append(parse_xml(f'<w:cantSplit {nsdecls("w")}/>'))
        is_zebra = (r_idx % 2 == 1)
        for c_idx in range(ncols):
            val = row_vals[c_idx] if c_idx < len(row_vals) else ""
            cell = row.cells[c_idx]
            cell.width = Inches(widths[c_idx])
            cell.vertical_alignment = WD_ALIGN_VERTICAL.TOP
            if is_zebra:
                _set_cell_shading(cell, pal.surface)
            _set_cell_margins(cell, top=80, bottom=80, left=130, right=130)
            p = cell.paragraphs[0]
            p.alignment = WD_ALIGN_PARAGRAPH.RIGHT if c_idx in num_cols else WD_ALIGN_PARAGRAPH.LEFT
            p.paragraph_format.space_before = Pt(0)
            p.paragraph_format.space_after = Pt(0)
            p.paragraph_format.line_spacing = 1.15
            r = p.add_run(str(val))
            r.font.size = Pt(9.3)
            r.font.color.rgb = _rgb(pal.ink)
            set_element_fonts(r._r.get_or_add_rPr(), latin, cjk)

    spacer = doc.add_paragraph()
    spacer.paragraph_format.space_before = Pt(0)
    spacer.paragraph_format.space_after = Pt(4)
    return table


def add_callout(doc: Document, title: str, text: str, palette: Optional[Palette] = None):
    pal = palette or get_palette("editorial")
    latin, cjk, _ = resolve_fonts()
    table = doc.add_table(rows=1, cols=1)
    table.alignment = WD_TABLE_ALIGNMENT.CENTER
    table.autofit = False
    cell = table.rows[0].cells[0]
    cell.width = Inches(usable_width_inches(doc))
    _set_cell_shading(cell, pal.surface)
    _set_cell_margins(cell, top=110, bottom=110, left=180, right=160)
    tcpr = cell._tc.get_or_add_tcPr()
    tcpr.append(
        parse_xml(
            f'<w:tcBorders {nsdecls("w")}>'
            f'<w:left w:val="single" w:sz="24" w:space="0" w:color="{pal.accent}"/>'
            f'<w:top w:val="none"/><w:right w:val="none"/><w:bottom w:val="none"/>'
            f"</w:tcBorders>"
        )
    )
    table.rows[0]._tr.get_or_add_trPr().append(parse_xml(f'<w:cantSplit {nsdecls("w")}/>'))
    p = cell.paragraphs[0]
    p.paragraph_format.space_before = Pt(0)
    p.paragraph_format.space_after = Pt(3)
    tr = p.add_run(title)
    tr.bold = True
    tr.font.size = Pt(10.0)
    tr.font.color.rgb = _rgb(pal.primary)
    set_element_fonts(tr._r.get_or_add_rPr(), latin, cjk)
    bp = cell.add_paragraph()
    bp.paragraph_format.space_before = Pt(0)
    bp.paragraph_format.space_after = Pt(0)
    bp.paragraph_format.line_spacing = 1.2
    br = bp.add_run(text)
    br.font.size = Pt(9.8)
    br.font.color.rgb = _rgb(pal.ink)
    set_element_fonts(br._r.get_or_add_rPr(), latin, cjk)
    after = doc.add_paragraph()
    after.paragraph_format.space_before = Pt(0)
    after.paragraph_format.space_after = Pt(4)
    return table


def add_figure(doc: Document, image_path: str | Path, caption: Optional[str] = None, width_ratio: float = 0.96, palette: Optional[Palette] = None):
    pal = palette or get_palette("editorial")
    latin, cjk, _ = resolve_fonts()
    p = doc.add_paragraph()
    p.alignment = WD_ALIGN_PARAGRAPH.CENTER
    p.paragraph_format.space_before = Pt(4)
    p.paragraph_format.space_after = Pt(3 if caption else 8)
    p.paragraph_format.keep_with_next = bool(caption)
    p.add_run().add_picture(str(image_path), width=Inches(usable_width_inches(doc) * width_ratio))
    if caption:
        cp = doc.add_paragraph()
        cp.alignment = WD_ALIGN_PARAGRAPH.CENTER
        cp.paragraph_format.space_before = Pt(0)
        cp.paragraph_format.space_after = Pt(8)
        cr = cp.add_run(caption)
        cr.italic = True
        cr.font.size = Pt(9.0)
        cr.font.color.rgb = _rgb(pal.muted)
        set_element_fonts(cr._r.get_or_add_rPr(), latin, cjk)


def add_hyperlink(paragraph, text: str, url: str, color_hex: str = "2563EB") -> None:
    latin, cjk, _ = resolve_fonts()
    part = paragraph.part
    r_id = part.relate_to(url, "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink", is_external=True)
    hyperlink = OxmlElement("w:hyperlink")
    hyperlink.set(qn("r:id"), r_id)
    run = OxmlElement("w:r")
    rpr = OxmlElement("w:rPr")
    color = OxmlElement("w:color")
    color.set(qn("w:val"), color_hex.lstrip("#"))
    underline = OxmlElement("w:u")
    underline.set(qn("w:val"), "single")
    rpr.append(color)
    rpr.append(underline)
    set_element_fonts(rpr, latin, cjk)
    run.append(rpr)
    t = OxmlElement("w:t")
    t.text = text
    run.append(t)
    hyperlink.append(run)
    paragraph._p.append(hyperlink)


def replace_plain_text(paragraph, old: str, new: str) -> bool:
    """Replace `old` with `new` inside a paragraph while preserving existing run formatting."""
    if not old:
        return False
    runs = paragraph.runs
    if not runs:
        return False
    full = "".join(r.text for r in runs)
    idx = full.find(old)
    if idx < 0:
        return False
    end = idx + len(old)
    pos = 0
    for run in runs:
        r_start = pos
        r_end = pos + len(run.text)
        pos = r_end
        if r_end <= idx or r_start >= end:
            continue
        local_start = max(0, idx - r_start)
        local_end = min(len(run.text), end - r_start)
        prefix = run.text[:local_start]
        suffix = run.text[local_end:]
        if r_start <= idx < r_end:
            run.text = prefix + new + suffix
        else:
            run.text = prefix + suffix
    return True


def add_comment(doc_path: str | Path, out_path: str | Path, target_text: str, comment_text: str, author: str = "Reviewer") -> bool:
    """Attach a real Word comment anchored to the first paragraph containing `target_text`."""
    src = Path(doc_path)
    dst = Path(out_path)
    w_ns = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
    ct_ns = "http://schemas.openxmlformats.org/package/2006/content-types"
    rel_ns = "http://schemas.openxmlformats.org/package/2006/relationships"

    with ZipFile(src, "r") as zin:
        items = {info.filename: zin.read(info.filename) for info in zin.infolist()}

    doc_root = ET.fromstring(items["word/document.xml"])
    comments_xml = items.get("word/comments.xml")
    if comments_xml:
        comments_root = ET.fromstring(comments_xml)
        existing_ids = [int(c.attrib.get(f"{{{w_ns}}}id", "0")) for c in comments_root.findall(f"{{{w_ns}}}comment")]
        cid = str(max(existing_ids, default=0) + 1)
    else:
        comments_root = ET.Element(f"{{{w_ns}}}comments", nsmap={"w": w_ns})
        cid = "1"

    anchored = False
    for p in doc_root.iter(f"{{{w_ns}}}p"):
        joined = "".join(t.text or "" for t in p.iter(f"{{{w_ns}}}t"))
        if target_text in joined:
            start = ET.Element(f"{{{w_ns}}}commentRangeStart", {f"{{{w_ns}}}id": cid})
            end = ET.Element(f"{{{w_ns}}}commentRangeEnd", {f"{{{w_ns}}}id": cid})
            ref_r = ET.Element(f"{{{w_ns}}}r")
            ET.SubElement(ref_r, f"{{{w_ns}}}commentReference", {f"{{{w_ns}}}id": cid})
            insert_at = 1 if len(p) and p[0].tag == f"{{{w_ns}}}pPr" else 0
            p.insert(insert_at, start)
            p.append(end)
            p.append(ref_r)
            anchored = True
            break
    if not anchored:
        return False

    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    c_el = ET.SubElement(
        comments_root,
        f"{{{w_ns}}}comment",
        {f"{{{w_ns}}}id": cid, f"{{{w_ns}}}author": author, f"{{{w_ns}}}date": now},
    )
    cp = ET.SubElement(c_el, f"{{{w_ns}}}p")
    cr = ET.SubElement(cp, f"{{{w_ns}}}r")
    ct = ET.SubElement(cr, f"{{{w_ns}}}t")
    ct.text = comment_text

    items["word/document.xml"] = ET.tostring(doc_root, encoding="utf-8", xml_declaration=True, standalone=True)
    items["word/comments.xml"] = ET.tostring(comments_root, encoding="utf-8", xml_declaration=True, standalone=True)

    rels_key = "word/_rels/document.xml.rels"
    rels_root = ET.fromstring(items[rels_key])
    comment_rel_type = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments"
    if not any(el.attrib.get("Type") == comment_rel_type for el in rels_root):
        used_ids = {el.attrib.get("Id", "") for el in rels_root}
        n = 1
        while f"rId{n}" in used_ids:
            n += 1
        ET.SubElement(rels_root, f"{{{rel_ns}}}Relationship", {"Id": f"rId{n}", "Type": comment_rel_type, "Target": "comments.xml"})
        items[rels_key] = ET.tostring(rels_root, encoding="utf-8", xml_declaration=True, standalone=True)

    ct_root = ET.fromstring(items["[Content_Types].xml"])
    if not any(el.attrib.get("PartName") == "/word/comments.xml" for el in ct_root):
        ET.SubElement(
            ct_root,
            f"{{{ct_ns}}}Override",
            {
                "PartName": "/word/comments.xml",
                "ContentType": "application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml",
            },
        )
        items["[Content_Types].xml"] = ET.tostring(ct_root, encoding="utf-8", xml_declaration=True, standalone=True)

    dst.parent.mkdir(parents=True, exist_ok=True)
    with ZipFile(dst, "w", compression=ZIP_DEFLATED) as zout:
        for name, data in items.items():
            zout.writestr(name, data)
    return True
