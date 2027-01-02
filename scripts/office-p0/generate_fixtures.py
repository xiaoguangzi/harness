#!/usr/bin/env python3
"""Generate deterministic supplemental Office P0 fixtures.

Only writes into tests/fixtures/office-p0/{blank,edge,invalid}/*. baseline/
and supplemental/ are copied from original sources and are never modified here.
Every ZIP entry uses a fixed timestamp (2026-01-01T00:00:00Z) so repeated runs
produce byte-identical fixtures (sha256 verified by tests/fixtures/office-p0/manifest.json).
Requires Python 3.9+ (standard library only); the managed 3.12 venv also works.
"""
from __future__ import annotations

import io
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FIX = ROOT / "tests" / "fixtures" / "office-p0"
FIXED_DT = (2026, 1, 1, 0, 0, 0)


def write_zip(path: Path, entries: dict[str, bytes | str]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for name in sorted(entries):
            data = entries[name]
            if isinstance(data, str):
                data = data.encode("utf-8")
            info = zipfile.ZipInfo(name, date_time=FIXED_DT)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            zf.writestr(info, data)
    path.write_bytes(buf.getvalue())


def docx_min(body: str, *, with_sect: bool = True) -> str:
    sect = '<w:sectPr/>' if with_sect else ''
    return (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" '
        'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
        f'<w:body>{body}{sect}</w:body></w:document>'
    )


def docx_pkg(document_xml: str, extra: dict[str, str] | None = None) -> dict[str, str]:
    entries = {
        "[Content_Types].xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
            '</Types>'
        ),
        "_rels/.rels": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>'
            '</Relationships>'
        ),
        "word/document.xml": document_xml,
    }
    if extra:
        entries.update(extra)
    return entries


def xlsx_pkg(sheets: list[tuple[str, str]], *, shared: str | None = None, extra: dict[str, str] | None = None) -> dict[str, str]:
    sheet_xmls = "".join(
        f'<Override PartName="/xl/worksheets/sheet{i}.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
        for i, _ in enumerate(sheets, 1)
    )
    entries = {
        "[Content_Types].xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
            f'{sheet_xmls}</Types>'
        ),
        "_rels/.rels": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>'
            '</Relationships>'
        ),
        "xl/workbook.xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" '
            'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
            '<sheets>'
            + "".join(
                f'<sheet name="{name}" sheetId="{i}" r:id="rId{i}"/>'
                for i, (name, _) in enumerate(sheets, 1)
            )
            + '</sheets><calcPr calcId="191029" fullCalcOnLoad="1"/></workbook>'
        ),
        "xl/_rels/workbook.xml.rels": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            + "".join(
                f'<Relationship Id="rId{i}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet{i}.xml"/>'
                for i, _ in enumerate(sheets, 1)
            )
            + '</Relationships>'
        ),
    }
    for i, (_, xml) in enumerate(sheets, 1):
        entries[f"xl/worksheets/sheet{i}.xml"] = xml
    if shared:
        entries["xl/sharedStrings.xml"] = shared
    if extra:
        entries.update(extra)
    return entries


def pptx_min(slides: list[str], *, size=(12192000, 6858000), notes: list[str] | None = None, extra: dict[str, str] | None = None) -> dict[str, str]:
    slide_xmls = "".join(
        f'<Override PartName="/ppt/slides/slide{i}.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>'
        for i in range(1, len(slides) + 1)
    )
    entries = {
        "[Content_Types].xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>'
            f'{slide_xmls}</Types>'
        ),
        "_rels/.rels": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>'
            '</Relationships>'
        ),
        "ppt/presentation.xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" '
            'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" '
            'xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">'
            '<p:sldIdLst>'
            + "".join(f'<p:sldId id="{255 + i}" r:id="rId{i}"/>' for i in range(1, len(slides) + 1))
            + f'</p:sldIdLst><p:sldSz cx="{size[0]}" cy="{size[1]}"/></p:presentation>'
        ),
        "ppt/_rels/presentation.xml.rels": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            + "".join(
                f'<Relationship Id="rId{i}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide{i}.xml"/>'
                for i in range(1, len(slides) + 1)
            )
            + '</Relationships>'
        ),
    }
    for i, xml in enumerate(slides, 1):
        entries[f"ppt/slides/slide{i}.xml"] = xml
    if notes:
        for i, text in enumerate(notes, 1):
            entries[f"ppt/notesSlides/notesSlide{i}.xml"] = text
    if extra:
        entries.update(extra)
    return entries


NS_P = 'xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"'
NS_A = 'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"'
NS_S = 'xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"'


def slide(shapes: str, *, bg: str = "") -> str:
    return (
        f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<p:sld {NS_P}><p:cSld>{bg}<p:spTree>'
        '<p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>'
        '<p:grpSpPr/>'
        f'{shapes}</p:spTree></p:cSld></p:sld>'
    )


def tshape(shape_id: int, name: str, text: str, x=600000, y=600000, w=3000000, h=800000, *, runs: int = 1) -> str:
    if runs == 2:
        half = max(1, len(text) // 2)
        body = (
            '<a:p><a:r><a:rPr lang="zh-CN" sz="2400" b="1"/><a:t>' + text[:half] + '</a:t></a:r>'
            '<a:r><a:rPr lang="zh-CN" sz="1400" i="1"/><a:t>' + text[half:] + '</a:t></a:r></a:p>'
        )
    elif runs == 3:
        body = (
            '<a:p><a:r><a:rPr lang="en-US" sz="2000"/><a:t>' + text + '</a:t></a:r></a:p>'
        )
    else:
        body = (
            '<a:p><a:r><a:rPr lang="zh-CN" sz="2400"><a:solidFill><a:srgbClr val="202124"/></a:solidFill>'
            '<a:latin typeface="PingFang SC"/><a:ea typeface="PingFang SC"/></a:rPr>'
            '<a:t xml:space="preserve">' + text + '</a:t></a:r></a:p>'
        )
    return (
        f'<p:sp><p:nvSpPr><p:cNvPr id="{shape_id}" name="{name}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr>'
        f'<p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{w}" cy="{h}"/></a:xfrm>'
        '<a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr>'
        f'<p:txBody><a:bodyPr wrap="square"/><a:lstStyle/>{body}</p:txBody></p:sp>'
    )


def main() -> int:
    # ---------- blank ----------
    write_zip(FIX / "blank/pptx/blank.pptx", pptx_min([slide("")]))
    write_zip(FIX / "blank/pptx/no-text-shapes.pptx", pptx_min([slide(
        '<p:sp><p:nvSpPr><p:cNvPr id="2" name="Rectangle 1"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>'
        '<p:spPr><a:xfrm><a:off x="600000" y="600000"/><a:ext cx="2000000" cy="1000000"/></a:xfrm>'
        '<a:prstGeom prst="rect"><a:avLst/></a:prstGeom>'
        '<a:solidFill><a:srgbClr val="3366CC"/></a:solidFill></p:spPr></p:sp>'
    )]))

    write_zip(FIX / "blank/xlsx/blank.xlsx", xlsx_pkg([
        ("Sheet1", f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet {NS_S}><sheetData/></worksheet>'),
    ]))
    write_zip(FIX / "blank/xlsx/blank-two-sheets.xlsx", xlsx_pkg([
        ("Sheet1", f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet {NS_S}><sheetData/></worksheet>'),
        ("空表二", f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet {NS_S}><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>首格</t></is></c></row></sheetData></worksheet>'),
    ]))

    write_zip(FIX / "blank/docx/blank.docx", docx_pkg(docx_min("")))
    write_zip(FIX / "blank/docx/single-empty-paragraph.docx", docx_pkg(docx_min('<w:p/>')))

    # ---------- edge ----------
    # PPTX: complex text (multi-run), marked chart, off-slide shape, notes part.
    chart_xml = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" '
        'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" '
        'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
        '<c:chart><c:plotArea><c:layout/><c:barChart><c:barDir val="col"/><c:grouping val="clustered"/>'
        '<c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>客流</c:v></c:tx>'
        '<c:cat><c:strRef><c:f>Sheet1!$A$1:$A$2</c:f><c:strCache><c:ptCount val="2"/>'
        '<c:pt idx="0"><c:v>第一周</c:v></c:pt><c:pt idx="1"><c:v>第二周</c:v></c:pt></c:strCache></c:strRef></c:cat>'
        '<c:val><c:numRef><c:f>Sheet1!$B$1:$B$2</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="2"/>'
        '<c:pt idx="0"><c:v>32</c:v></c:pt><c:pt idx="1"><c:v>40</c:v></c:pt></c:numCache></c:numRef></c:val>'
        '<c:barShape val="box"/></c:ser><c:axId val="1"/><c:axId val="2"/></c:barChart>'
        '<c:catAx><c:axId val="1"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:axPos val="b"/><c:crossAx val="2"/></c:catAx>'
        '<c:valAx><c:axId val="2"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:axPos val="l"/><c:crossAx val="1"/></c:valAx>'
        '</c:plotArea></c:chart></c:chartSpace>'
    )
    chart_frame = (
        '<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="7" name="Chart 1"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr>'
        '<p:xfrm><a:off x="600000" y="1800000"/><a:ext cx="5000000" cy="3000000"/></p:xfrm>'
        ' xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"></p:graphicFrame>'
    )
    write_zip(FIX / "edge/pptx/complex-text.pptx", pptx_min([
        slide(
            tshape(2, "Title 1", "混合格式标题", runs=2)
            + tshape(3, "Body 2", "组文本一", x=600000, y=1600000, w=4000000)
            + tshape(4, "OffSlide 4", "超出页面的文本框", x=13000000, y=600000, w=3000000)
        )
    ]))
    write_zip(FIX / "edge/pptx/chart-and-offslide.pptx", pptx_min([
        slide(
            tshape(2, "Title 1", "客流与越界对象")
            + chart_frame
            + tshape(4, "OffSlide 4", "页面外的对象", x=12500000, y=6200000, w=2000000, h=900000)
        )
    ], extra={"ppt/charts/chart1.xml": chart_xml}))
    write_zip(FIX / "edge/pptx/missing-xml-part.pptx", pptx_min([
        slide(tshape(2, "Title 1", "引用缺失的图片") + '<p:pic><p:nvPicPr><p:cNvPr id="3" name="Picture 1"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="rId5"/></p:blipFill><p:spPr/></p:pic>'),
        slide(tshape(4, "Title 2", "第二张")),
    ]))
    # XLSX: unicode sheet names, share formulas, merged, protected sheet, shared strings, date1904, shared formula.
    shared = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<sst {NS_S} count="4" uniqueCount="4">'
        '<si><t>名称</t></si><si><t>值</t></si><si><t>前导零</t></si><si><t>团队与“排名”</t></si></sst>'
    )
    sheet1 = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<worksheet {NS_S}><dimension ref="A1:D6"/><sheetData>'
        '<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="C1" t="s"><v>2</v></c><c r="D1" t="s"><v>3</v></c></row>'
        '<row r="2"><c r="A2" t="inlineStr"><is><t>项目A</t></is></c><c r="B2"><v>12.5</v></c><c r="C2" t="inlineStr"><is><t>00123</t></is></c><c r="D2"><f>SUM(B2:B5)</f><v></v></c></row>'
        '<row r="3"><c r="A3" t="inlineStr"><is><t>项目B</t></is></c><c r="B3"><v>7</v></c><c r="C3" t="b"><v>1</v></c></row>'
        '<row r="4"><c r="A4" t="inlineStr"><is><t>项目C</t></is></c><c r="B4"><v>0</v></c><c r="C4" t="inlineStr"><is><t>#N/A</t></is></c></row>'
        '<row r="5"><c r="A5" t="inlineStr"><is><t>合计</t></is></c><c r="B5"><f t="shared" ref="B5:B5" si="0">SUM(B2:B4)</f><v></v></c></row>'
        '<row r="6"><c r="A6" t="inlineStr"><is><t>公式错误</t></is></c><c r="B6" t="e"><f>1/0</f><v>#DIV/0!</v></c></row>'
        '</sheetData><mergeCells count="1"><mergeCell ref="A5:A5"/></mergeCells></worksheet>'
    )
    protected_sheet = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<worksheet {NS_S}><sheetProtection sheet="1" objects="1" scenarios="1"/><sheetData>'
        '<row r="1"><c r="A1" t="inlineStr"><is><t>受保护内容</t></is></c><c r="B1"><v>2</v></c></row>'
        '</sheetData></worksheet>'
    )
    write_zip(FIX / "edge/xlsx/unicode-protected-formulas.xlsx", xlsx_pkg([
        ("数据 表", sheet1), ("Protected", protected_sheet),
    ], shared=shared))
    write_zip(FIX / "edge/xlsx/shared-string-missing.xlsx", xlsx_pkg([
        ("Sheet1", f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet {NS_S}><sheetData><row r="1"><c r="A1" t="s"><v>9</v></c></row></sheetData></worksheet>'),
    ]))
    write_zip(FIX / "edge/xlsx/date1904.xlsx", xlsx_pkg([
        ("历史日期", f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet {NS_S}><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="B1"><v>45291</v></c></row></sheetData></worksheet>'),
    ], extra={"xl/workbook.xml": (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<workbook {NS_S} xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
        '<workbookPr date1904="1"/><sheets><sheet name="历史日期" sheetId="1" r:id="rId1"/></sheets>'
        '<calcPr calcId="191029"/></workbook>'
    )}))

    # DOCX: hyperlink, page break, header/footer (needs rels entries), table, duplicate paragraphs.
    write_zip(FIX / "edge/docx/hyperlink-and-breaks.docx", docx_pkg(docx_min(
        '<w:p><w:r><w:t>前文</w:t></w:r><w:hyperlink r:id="rIdH"><w:r><w:t>链接</w:t></w:r></w:hyperlink></w:p>'
        '<w:p><w:r><w:t>分页前</w:t><w:br w:type="page"/><w:t>分页后</w:t></w:r></w:p>'
        '<w:p><w:r><w:t>重复段落</w:t></w:r></w:p><w:p><w:r><w:t>重复段落</w:t></w:r></w:p>'
        '<w:tbl><w:tblGrid><w:gridCol/><w:gridCol/></w:tblGrid><w:tr><w:tc><w:p><w:r><w:t>单元格A</w:t></w:r></w:p></w:tc>'
        '<w:tc><w:p><w:r><w:t>单元格B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>',
    ), extra={
        "word/_rels/document.xml.rels": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rIdH" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/" TargetMode="External"/>'
            '</Relationships>'
        ),
    }))
    write_zip(FIX / "edge/docx/deep-inline-and-sdt.docx", docx_pkg(docx_min(
        '<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>正文一</w:t></w:r></w:p>'
        '<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>标题一</w:t></w:r></w:p>'
        '<w:sdt><w:sdtContent><w:p><w:r><w:t>内容控件段落</w:t></w:r></w:p></w:sdtContent></w:sdt>'
        '<w:p><w:r><w:t>尾部段落</w:t></w:r></w:p>',
    ), extra={
        "word/styles.xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
            '<w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style>'
            '<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/></w:style>'
            '</w:styles>'
        ),
    }))
    write_zip(FIX / "edge/docx/corrupt-part.docx", docx_pkg(docx_min('<w:p><w:r><w:t>正文</w:t></w:r></w:p>'), extra={
        "word/styles.xml": '<w:styles><broken>',
    }))

    # ---------- invalid ----------
    (FIX / "invalid/pptx/not-a-zip.pptx").write_bytes(b"this is not a zip package\n")
    write_zip(FIX / "invalid/pptx/broken-slide-xml.pptx", pptx_min([slide(tshape(2, "Title 1", "ok"))]) | {
        "ppt/slides/slide1.xml": '<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree>',
    })
    write_zip(FIX / "invalid/pptx/missing-content-types.pptx", {
        k: v for k, v in pptx_min([slide(tshape(2, "Title 1", "ok"))]).items() if k != "[Content_Types].xml"
    })

    (FIX / "invalid/xlsx/not-a-zip.xlsx").write_bytes(b"GIF89a not a zip\n")
    write_zip(FIX / "invalid/xlsx/missing-workbook.xlsx", {
        k: v for k, v in xlsx_pkg([("Sheet1", f'<?xml version="1.0"?><worksheet {NS_S}><sheetData/></worksheet>')]).items()
        if k not in ("xl/workbook.xml", "xl/_rels/workbook.xml.rels")
    })
    write_zip(FIX / "invalid/xlsx/truncated-sheet.xlsx", xlsx_pkg([
        ("Sheet1", f'<?xml version="1.0"?><worksheet {NS_S}><sheetData><row r="1"><c r="A1"><v>1</v>'),
    ]))

    (FIX / "invalid/docx/not-a-zip.docx").write_bytes(b"not a docx\n")
    write_zip(FIX / "invalid/docx/missing-document.docx", {
        k: v for k, v in docx_pkg(docx_min('')).items() if k != "word/document.xml"
    })
    write_zip(FIX / "invalid/docx/missing-body-close.docx", docx_pkg(
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>x</w:t></w:r></w:p>'
    ))

    # ---------- report ----------
    count = sum(1 for p in FIX.rglob("*") if p.is_file() and p.suffix in {".pptx", ".xlsx", ".docx"})
    print(f"generated fixtures: {count} office files under {FIX}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
