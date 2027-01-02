#!/usr/bin/env python3
"""Generate deterministic P5 supplemental Office fixtures.

P0 fixtures (tests/fixtures/office-p0) are never touched. The P5 pool adds one
xlsx and one docx sample so every format reaches the >= 10 sample target
(pptx already has 10 in P0). Fixed ZIP timestamps (2026-01-01T00:00:00Z) make
repeated runs byte-identical; the manifest records sha256/size for release
preflight.

Standard library only.
"""
from __future__ import annotations

import hashlib
import io
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FIX = ROOT / "tests" / "fixtures" / "office-p5"
FIXED_DT = (2026, 1, 1, 0, 0, 0)


def write_zip(path: Path, entries: dict[str, str]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for name in sorted(entries):
            info = zipfile.ZipInfo(name, date_time=FIXED_DT)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            zf.writestr(info, entries[name].encode("utf-8"))
    path.write_bytes(buf.getvalue())


def p5_xlsx_mixed_units() -> dict[str, str]:
    """Chinese mixed-locale workbook: text/number/formula/percentage/date."""
    return {
        "[Content_Types].xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
            '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
            '<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>'
            '</Types>'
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
            '<sheets><sheet name="试点统计" sheetId="1" r:id="rId1"/></sheets>'
            '<calcPr calcId="191029"/></workbook>'
        ),
        "xl/_rels/workbook.xml.rels": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>'
            '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>'
            '</Relationships>'
        ),
        "xl/styles.xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">'
            '<fonts count="1"><font><sz val="11"/><name val="PingFang SC"/></font></fonts>'
            '<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>'
            '<borders count="1"><border/></borders>'
            '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
            '<cellXfs count="2"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>'
            '<xf numFmtId="10" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs>'
            '</styleSheet>'
        ),
        "xl/worksheets/sheet1.xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">'
            '<dimension ref="A1:D3"/>'
            '<sheetData>'
            '<row r="1"><c r="A1" t="inlineStr"><is><t>指标</t></is></c>'
            '<c r="B1" t="inlineStr"><is><t>数值</t></is></c>'
            '<c r="C1" t="inlineStr"><is><t>单位</t></is></c>'
            '<c r="D1" t="inlineStr"><is><t>说明</t></is></c></row>'
            '<row r="2"><c r="A2" t="inlineStr"><is><t>到馆人次</t></is></c>'
            '<c r="B2"><v>38</v></c><c r="C2" t="inlineStr"><is><t>千人次</t></is></c>'
            '<c r="D2" t="inlineStr"><is><t>周五延时</t></is></c></row>'
            '<row r="3"><c r="A3" t="inlineStr"><is><t>合计</t></is></c>'
            '<c r="B3"><f>SUM(B2:B2)</f><v>38</v></c>'
            '<c r="C3" t="inlineStr"><is><t>千人次</t></is></c>'
            '<c r="D3" t="inlineStr"><is><t>缓存值</t></is></c></row>'
            '</sheetData>'
            '<sheetProtection sheet="0" objects="0" scenarios="0"/>'
            '</worksheet>'
        ),
    }


def p5_docx_mixed_locale() -> dict[str, str]:
    """Chinese mixed-locale document with heading, paragraph, table."""
    return {
        "[Content_Types].xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
            '<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>'
            '</Types>'
        ),
        "_rels/.rels": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>'
            '</Relationships>'
        ),
        "word/document.xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" '
            'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
            '<w:body>'
            '<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>青禾图书馆延时开放试点（P5 混合样本）</w:t></w:r></w:p>'
            '<w:p><w:r><w:t>试点时间：周五 21:00 延长至 22:30，覆盖晚自习学生。</w:t></w:r></w:p>'
            '<w:p><w:r><w:t>评估指标：人力成本、到馆人次、满意度。</w:t></w:r></w:p>'
            '<w:tbl><w:tblGrid><w:gridCol/><w:gridCol/></w:tblGrid>'
            '<w:tr><w:tc><w:p><w:r><w:t>项目</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>数值</w:t></w:r></w:p></w:tc></w:tr>'
            '<w:tr><w:tc><w:p><w:r><w:t>周五值班人数</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr>'
            '</w:tbl>'
            '<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>'
            '</w:body></w:document>'
        ),
        "word/styles.xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
            '<w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style>'
            '<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/></w:style>'
            '</w:styles>'
        ),
    }


FILES = [
    ("xlsx/青禾试点-P5-混合单位.xlsx", p5_xlsx_mixed_units(), "xlsx"),
    ("docx/青禾试点-P5-混合文本.docx", p5_docx_mixed_locale(), "docx"),
]


def main() -> int:
    entries = []
    for rel, parts, fmt in FILES:
        target = FIX / rel
        write_zip(target, parts)
        raw = target.read_bytes()
        entries.append({
            "path": rel,
            "format": fmt,
            "category": "supplemental",
            "bytes": len(raw),
            "sha256": hashlib.sha256(raw).hexdigest(),
            "provenance": {
                "kind": "generated",
                "script": "scripts/office-p5/generate-fixtures.py",
                "deterministic": True,
                "note": "固定 ZIP 时间 2026-01-01；不修改 P0 基线",
            },
            "notes": "P5 样本池补充（混合中文/单位/公式/表格），用于发布前只读检查",
        })
    manifest = {
        "schema": "harness-office-p5-fixtures/1",
        "generated_by": "python3 scripts/office-p5/generate-fixtures.py",
        "fixture_root": "tests/fixtures/office-p5",
        "counts": {"total": len(entries)},
        "files": entries,
        "note": "P5 仅新增补充样本；docs/office-p0 基线结论与 tests/fixtures/office-p0 未改动。",
    }
    import json
    (FIX / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n")
    print(f"generated P5 fixtures: {len(entries)} files under {FIX}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
