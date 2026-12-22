#!/usr/bin/env python3
"""End-to-end evaluation of the repository Office skills and runtime.

By default this evaluates the skills in this checkout. Use `--installed` to
check the deployed ~/.harness/skills copies, or `--skills-dir DIR` to choose a
custom root. Run after `python3 skills/office/install.py`:

    python3 skills/office/eval.py [--keep DIR] [--installed] [--json]

Creates one real artifact per format with the same libraries the skills tell
the model to use (docx-js, openpyxl, pptxgenjs, reportlab), then runs the
skills' validation/recalculation/rendering steps and checks the results:
schema validation, zero formula errors with cached values, text extraction,
rendered page images within the read tool's 3.75 MB limit, and no blank
pages. Exits non-zero on the first failed check.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent
HOME = Path.home()
OFFICE_HOME = Path(os.environ.get("OFFICE_HOME", HOME / ".harness" / "office"))
VENV_PYTHON = OFFICE_HOME / "venv" / "bin" / "python"
MAX_IMAGE_BYTES = 3_932_160  # read tool's 3.75 MB image limit

DOCX_JS = r"""
const fs = require("fs");
const { Document, Packer, Paragraph, TextRun, HeadingLevel, Table, TableRow, TableCell,
        WidthType, AlignmentType } = require("docx");
const font = { ascii: "Arial", eastAsia: "PingFang SC", hAnsi: "Arial" };
const cell = (text, width, bold = false) => new TableCell({
  width: { size: width, type: WidthType.DXA },
  children: [new Paragraph({ children: [new TextRun({ text, font, bold, size: 22 })] })],
});
const rows = [new TableRow({ tableHeader: true, tableHeaderRepeat: true, cantSplit: true, children: [cell("项目", 3000, true), cell("金额（万元）", 2500, true), cell("说明", 3500, true)] })];
const facts = [
  ["营业收入", "1,280", "同比增长 25%"], ["营业成本", "760", "包含人力与云服务"],
  ["毛利润", "520", "收入减去成本"], ["毛利率", "40.6%", "毛利润 / 收入"],
];
for (let i = 0; i < 42; i++) {
  const [label, value, note] = facts[i % facts.length];
  rows.push(new TableRow({ children: [cell(`${label} · 渠道 ${String(i + 1).padStart(2, "0")}`, 3000), cell(value, 2500), cell(`${note}；数据口径已复核。`, 3500)] }));
}
const doc = new Document({
  styles: {
    default: {
      document: { run: { font, size: 22 } },
      heading1: { run: { font, size: 34, bold: true, color: "1E2761" }, paragraph: { spacing: { before: 220, after: 120 }, keepNext: true } },
      heading2: { run: { font, size: 26, bold: true, color: "2E86AB" }, paragraph: { spacing: { before: 180, after: 80 }, keepNext: true } },
    },
  },
  sections: [{
    properties: { page: { margin: { top: 1080, right: 1080, bottom: 1080, left: 1080 } } },
    children: [
      new Paragraph({ heading: HeadingLevel.HEADING_1, children: [new TextRun({ text: "季度业务报告", font })] }),
      new Paragraph({ children: [new TextRun({ text: "执行摘要：营收同比增长 25%，毛利率提升至 40.6%。本报告按渠道列出收入、成本与利润指标，包含 English 与数字 12345。", font })] }),
      new Paragraph({ heading: HeadingLevel.HEADING_2, children: [new TextRun({ text: "渠道经营明细", font })] }),
      new Table({
        columnWidths: [3000, 2500, 3500], width: { size: 9000, type: WidthType.DXA },
        rows,
      }),
      new Paragraph({ children: [new TextRun({ text: "口径说明：金额以万元计；渠道行仅用于测试跨页表格的标题重复和分页稳定性。", font, italics: true })] }),
    ],
  }],
});
Packer.toBuffer(doc).then((buffer) => { fs.writeFileSync(process.argv[2], buffer); });
"""

XLSX_PY = r"""
import sys
from openpyxl import Workbook
from openpyxl.chart import BarChart, Reference
from openpyxl.formatting.rule import CellIsRule, ColorScaleRule
from openpyxl.styles import Alignment, Border, Font, PatternFill, Side

out = sys.argv[1]
wb = Workbook()
ws = wb.active
ws.title = "预算"
font = Font(name="PingFang SC", size=11)
bold = Font(name="PingFang SC", size=11, bold=True)
header_fill = PatternFill("solid", fgColor="FFF2CC")
rows = [
    ("营业收入", "='数据'!B5", "季度实际值：1,280"),
    ("营业成本", "='数据'!B6", "季度实际值：760"),
    ("毛利润", "=B9-B10", "收入减去成本"),
    ("毛利率", "=B11/B9", "毛利润 / 收入"),
]
source = wb.create_sheet("数据")
source.merge_cells("A1:C1")
source["A1"] = "关键假设｜季度实际值"
source.merge_cells("A2:C2")
source["A2"] = "浅蓝底为输入项；所有汇总指标通过公式引用本表"
for column, value in zip("ABC", ("假设", "数值", "来源说明")):
    source[f"{column}4"] = value
for row_number, row in enumerate([("营业收入", 1280, "季度经营数据"), ("营业成本", 760, "季度经营数据")], start=5):
    for column, value in zip("ABC", row):
        source[f"{column}{row_number}"] = value
source.freeze_panes = "A5"
source.auto_filter.ref = "A4:C6"
source.column_dimensions["A"].width = 22
source.column_dimensions["B"].width = 18
source.column_dimensions["C"].width = 32
source.print_area = "A1:C6"
source.sheet_view.showGridLines = False
source.sheet_properties.pageSetUpPr.fitToPage = True
source.page_setup.fitToWidth = 1
source.page_setup.fitToHeight = 1
source.sheet_properties.pageSetUpPr.autoPageBreaks = False
source.page_setup.orientation = "landscape"
source.page_margins.left = 0.5
source.page_margins.right = 0.5
source.row_dimensions[1].height = 34
source.row_dimensions[2].height = 26
source.row_dimensions[3].height = 12
source.row_dimensions[4].height = 26
for row_number in (5, 6):
    source.row_dimensions[row_number].height = 30
for cell in source[1]:
    cell.fill = PatternFill("solid", fgColor="1E2761")
    cell.font = Font(name="PingFang SC", size=15, bold=True, color="FFFFFF")
    cell.alignment = Alignment(vertical="center")
for cell in source[2]:
    cell.font = Font(name="PingFang SC", size=10, color="64748B")
for cell in source[4]:
    cell.font = bold
    cell.fill = header_fill
    cell.alignment = Alignment(vertical="center")
for row in source.iter_rows(min_row=5, max_row=6):
    for cell in row:
        cell.font = font
        cell.alignment = Alignment(vertical="center")
    row[1].font = Font(name="PingFang SC", size=12, bold=True, color="1D4ED8")
    row[1].fill = PatternFill("solid", fgColor="DBEAFE")
    row[1].number_format = "#,##0"
    if row[0].row % 2 == 0:
        for cell in (row[0], row[2]):
            cell.fill = PatternFill("solid", fgColor="F8FAFC")

# A boxed, presentation-style dashboard with the operational detail table beneath.
data_start = 9
for column, label, formula, fmt in [
    ("A", "营业收入（万元）", f"=B{data_start}", "#,##0"),
    ("C", "营业成本（万元）", f"=B{data_start + 1}", "#,##0"),
    ("E", "毛利润（万元）", f"=B{data_start + 2}", "#,##0"),
    ("G", "毛利率", f"=B{data_start + 3}", "0.0%"),
]:
    left, right = column, chr(ord(column) + 1)
    ws.merge_cells(f"{left}3:{right}3")
    ws.merge_cells(f"{left}4:{right}4")
    ws[f"{left}3"] = label
    ws[f"{left}3"].font = Font(name="PingFang SC", size=10, color="64748B")
    ws[f"{left}3"].alignment = Alignment(horizontal="center", vertical="center", wrap_text=True)
    ws[f"{left}4"] = formula
    ws[f"{left}4"].font = Font(name="PingFang SC", size=18, bold=True, color="1E2761")
    ws[f"{left}4"].number_format = fmt
    ws[f"{left}4"].alignment = Alignment(horizontal="center", vertical="center")
    for row_number in (3, 4):
        for c in (left, right):
            ws[f"{c}{row_number}"].fill = PatternFill("solid", fgColor="F1F5F9")
ws.row_dimensions[3].height = 30
ws.row_dimensions[4].height = 38
ws.merge_cells("A6:H6")
ws["A6"] = "收入 · 成本 · 利润  |  金额单位：万元"
ws["A6"].font = Font(name="PingFang SC", size=13, bold=True, color="1E2761")
ws["A6"].alignment = Alignment(vertical="center")
for column, value in zip("ABC", ("项目", "金额（万元）", "说明")):
    ws[f"{column}8"] = value
    ws[f"{column}8"].font = bold
    ws[f"{column}8"].fill = header_fill
    ws[f"{column}8"].alignment = Alignment(vertical="center")
for row_number, row in enumerate(rows, start=data_start):
    for column, value in zip("ABC", row):
        cell = ws[f"{column}{row_number}"]
        cell.value = value
        cell.font = font
        cell.alignment = Alignment(vertical="center", wrap_text=True)
        if row_number % 2 == 1:
            cell.fill = PatternFill("solid", fgColor="F8FAFC")
for row_number in range(data_start, data_start + len(rows)):
    ws.row_dimensions[row_number].height = 28
ws["B9"].number_format = "#,##0"
ws["B10"].number_format = "#,##0"
ws["B11"].number_format = "#,##0"
ws["B12"].number_format = "0.0%"
ws.conditional_formatting.add("B10:B11", ColorScaleRule(start_type="min", start_color="FEE2E2", mid_type="percentile", mid_value=50, mid_color="FEF3C7", end_type="max", end_color="DCFCE7"))
ws.conditional_formatting.add("B12", CellIsRule(operator="greaterThanOrEqual", formula=["0.4"], fill=PatternFill("solid", fgColor="DCFCE7")))
ws.sheet_properties.tabColor = "1E2761"
ws.print_title_rows = "1:8"
ws.auto_filter.ref = "A8:C12"
for row_number, height in {1: 34, 2: 10, 5: 10, 6: 30, 7: 12}.items():
    ws.row_dimensions[row_number].height = height
ws.column_dimensions["A"].width = 19
ws.column_dimensions["B"].width = 20
ws.column_dimensions["C"].width = 30
for column in "DEFGH":
    ws.column_dimensions[column].width = 12
ws.sheet_view.showGridLines = False
ws.freeze_panes = "A9"
ws.sheet_properties.pageSetUpPr.fitToPage = True
ws.page_setup.fitToWidth = 1
ws.page_setup.fitToHeight = 1
ws.print_area = "A1:H20"
ws.page_setup.orientation = "landscape"
ws.page_margins.left = 0.25
ws.page_margins.right = 0.25
chart = BarChart()
chart.title = "收入与利润（万元）"
chart.add_data(Reference(ws, min_col=2, min_row=data_start, max_row=data_start + 2), titles_from_data=False)
chart.set_categories(Reference(ws, min_col=1, min_row=data_start, max_row=data_start + 2))
chart.dataLabels = None
chart.legend = None
chart.height = 7.5
chart.width = 13.5
chart.roundedCorners = False
ws.add_chart(chart, "D7")
for column in "ABC":
    ws[f"{column}8"].border = Border(bottom=Side(style="thin", color="CBD5E1"))
wb.save(out)
"""

PPTX_JS = r"""
const pptxgen = require("pptxgenjs");
const { applyTheme } = require(process.argv[3]);
const out = process.argv[2];
const THEME = {
  name: "Harness", headFontFace: "PingFang SC", bodyFontFace: "PingFang SC",
  colors: { dk1: "212121", lt1: "FFFFFF", dk2: "1E2761", lt2: "F7F5F0",
    accent1: "E4572E", accent2: "2E86AB", accent3: "A8C256", accent4: "6D2E46",
    accent5: "F3A712", accent6: "3D405B", hlink: "2E86AB", folHlink: "6D2E46" },
};
(async () => {
  const pres = new pptxgen();
  pres.layout = "LAYOUT_16x9";
  pres.theme = { headFontFace: THEME.headFontFace, bodyFontFace: THEME.bodyFontFace };
  const cover = pres.addSlide();
  cover.background = { color: "1E2761" };
  cover.addText("季度经营分析", { x: 0.7, y: 1.4, w: 8.8, h: 0.8, fontSize: 34, bold: true, color: "FFFFFF", fontFace: "PingFang SC", margin: 0, isTextBox: true });
  cover.addText("FY2026 · 管理层复盘", { x: 0.7, y: 2.45, w: 8.8, h: 0.5, fontSize: 18, color: "DCE6F1", fontFace: "PingFang SC", margin: 0, isTextBox: true });
  cover.addText("核心发现：增长提速，利润改善", { x: 0.7, y: 4.55, w: 8.8, h: 0.45, fontSize: 16, bold: true, color: "FFFFFF", fontFace: "PingFang SC", margin: 0, isTextBox: true });
  const slide = pres.addSlide();
  slide.background = { color: "F7F5F0" };
  slide.addText("季度业务回顾", { x: 0.6, y: 0.5, w: 8.8, h: 0.8, fontSize: 36, bold: true,
    color: "1E2761", fontFace: "PingFang SC", margin: 0, isTextBox: true });
  slide.addText("营收同比增长 25%，利润稳步提升", { x: 0.6, y: 1.5, w: 8.8, h: 0.6, fontSize: 18,
    color: "212121", fontFace: "PingFang SC", margin: 0, isTextBox: true });
  slide.addChart(pres.ChartType.bar, [{ name: "营收", labels: ["Q1", "Q2", "Q3", "Q4"], values: [120, 135, 150, 168] }], {
    x: 0.6, y: 2.3, w: 5.2, h: 2.6, showTitle: true, title: "季度营收（万元）", showValue: true,
    dataLabelPosition: "outEnd", chartColors: ["2E86AB"],
    titleFontFace: "+mj-lt", catAxisLabelFontFace: "+mn-lt", valAxisLabelFontFace: "+mn-lt", dataLabelFontFace: "+mn-lt",
    catAxisLabelColor: "212121", valAxisLabelColor: "212121", catGridLine: { style: "none" },
    valGridLine: { color: "E0E0E0", size: 1 }, showLegend: false,
  });
  slide.addText("关键结论", { x: 6.2, y: 2.4, w: 3.2, h: 0.35,
    fontSize: 16, bold: true, color: "1E2761", fontFace: "PingFang SC", margin: 0, isTextBox: true });
  slide.addText("新客户贡献 40% 增量", { x: 6.2, y: 3.0, w: 3.2, h: 0.55,
    fontSize: 14, color: "212121", fontFace: "PingFang SC", margin: 0, isTextBox: true, bullet: { indent: 15 } });
  slide.addText("毛利率提升 3 个百分点", { x: 6.2, y: 3.7, w: 3.2, h: 0.55,
    fontSize: 14, color: "212121", fontFace: "PingFang SC", margin: 0, isTextBox: true, bullet: { indent: 15 } });
  slide.addNotes("讲稿要点：先讲营收，再讲利润。");
  await pres.writeFile({ fileName: out });
  await applyTheme(out, THEME);
})();
"""

PDF_PY = r"""
import sys
from reportlab.lib import colors
from reportlab.lib.pagesizes import A4
from reportlab.lib.styles import ParagraphStyle, getSampleStyleSheet
from reportlab.lib.units import cm
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.ttfonts import TTFont
from reportlab.platypus import Paragraph, SimpleDocTemplate, Spacer, Table, TableStyle

out = sys.argv[1]
font_name = None
for index, path in enumerate([
    "/Library/Fonts/Arial Unicode.ttf",
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    "/System/Library/Fonts/Supplemental/Songti.ttc",
    "/System/Library/Fonts/STHeiti Medium.ttc",
]):
    try:
        pdfmetrics.registerFont(TTFont("CJK", path, subfontIndex=0))
        font_name = "CJK"
        break
    except Exception:
        continue
if font_name is None:
    raise SystemExit("no CJK font could be registered for reportlab")
styles = getSampleStyleSheet()
title = ParagraphStyle("CJKTitle", parent=styles["Title"], fontName=font_name, fontSize=20, leading=30, spaceAfter=12)
body = ParagraphStyle("CJKBody", parent=styles["Normal"], fontName=font_name, fontSize=11, leading=18, spaceAfter=8)
story = [
    Paragraph("中文 PDF 测试报告", title),
    Paragraph("验证字体内嵌、段落换行与渲染效果。包含 English words 与数字 12345，以及标点符号：，。；！？", body),
    Spacer(1, 12),
    Table([["项目", "金额（万元）"], ["营业收入", "1,280"], ["毛利润", "520"]],
          colWidths=[6 * cm, 6 * cm],
          style=TableStyle([("FONTNAME", (0, 0), (-1, -1), font_name), ("FONTSIZE", (0, 0), (-1, -1), 10),
                            ("BACKGROUND", (0, 0), (-1, 0), colors.HexColor("#FFF2CC")),
                            ("GRID", (0, 0), (-1, -1), 0.5, colors.HexColor("#999999")),
                            ("TOPPADDING", (0, 0), (-1, -1), 6), ("BOTTOMPADDING", (0, 0), (-1, -1), 6)])),
]
SimpleDocTemplate(out, pagesize=A4, leftMargin=2 * cm, rightMargin=2 * cm, topMargin=2 * cm, bottomMargin=2 * cm).build(story)
"""


class Eval:
    def __init__(self, work: Path, skills_root: Path, qa_script: Path):
        self.work = work
        self.skills = skills_root
        self.qa_script = qa_script
        self.results: list[dict] = []
        self.env = os.environ.copy()
        paths = [str(OFFICE_HOME / "bin"), "/opt/homebrew/bin", "/usr/local/bin", self.env.get("PATH", "")]
        self.env["PATH"] = os.pathsep.join(paths)
        self.env["OFFICE_HOME"] = str(OFFICE_HOME)
        self.env["NODE_PATH"] = str(OFFICE_HOME / "node" / "node_modules")
        self.env["PYTHONDONTWRITEBYTECODE"] = "1"
        self.env["SAL_USE_VCLPLUGIN"] = "svp"

    def check(self, name: str, condition: bool, detail: str = "") -> None:
        self.results.append({"name": name, "ok": bool(condition), "detail": detail})
        if not condition:
            raise AssertionError(f"{name}: {detail}" if detail else name)

    def check_qa(
        self,
        path: Path,
        expected_text: str,
        check_name: str,
        render_dir: Path,
        pdf_out: Path | None = None,
    ) -> dict:
        command = [
            str(VENV_PYTHON),
            str(self.qa_script),
            str(path),
            "--require-text",
            expected_text,
            "--render-dir",
            str(render_dir),
            "--json",
        ]
        if pdf_out:
            command.extend(["--pdf-out", str(pdf_out)])
        result = self.run(command)
        report = json.loads(result.stdout)
        passed = report.get("ok") is True
        self.check(check_name, passed, "; ".join(report.get("errors", [])))
        self.check(f"{check_name}: rendered pages", report.get("render", {}).get("pages", 0) > 0)
        return report

    def run(self, args: list[str], timeout: float = 180) -> subprocess.CompletedProcess:
        result = subprocess.run(args, cwd=self.work, env=self.env, capture_output=True, text=True, timeout=timeout)
        if result.returncode != 0:
            raise AssertionError(
                f"command failed ({result.returncode}): {' '.join(str(a) for a in args)}\n"
                f"{result.stdout[-1500:]}\n{result.stderr[-1500:]}"
            )
        return result

    def render(self, source: Path, label: str, pdf_out: Path | None = None) -> list[Path]:
        out = self.work / f"{label}-pages"
        cmd = [str(VENV_PYTHON), str(OFFICE_HOME / "scripts" / "render.py"), str(source), "-o", str(out), "--json"]
        if pdf_out is not None:
            cmd += ["--pdf-out", str(pdf_out)]
        result = self.run(cmd)
        payload = json.loads(result.stdout)
        images = [Path(p) for p in payload["images"]]
        self.check(f"{label}: rendered pages", len(images) >= 1, f"{len(images)} page(s)")
        for image in images:
            self.check(f"{label}: page image {image.name} is readable", image.is_file() and image.stat().st_size > 1000, str(image))
            self.check(f"{label}: page image {image.name} under 3.75 MB", image.stat().st_size <= MAX_IMAGE_BYTES, f"{image.stat().st_size} bytes")
        return images

    def pdf_text(self, pdf: Path) -> str:
        pdftotext = shutil.which("pdftotext", path=self.env["PATH"])
        if not pdftotext:
            return ""
        return self.run([pdftotext, "-layout", "-enc", "UTF-8", str(pdf), "-"]).stdout

    def _ink_ratio(self, image_path: Path) -> float:
        from PIL import Image

        with Image.open(image_path) as image:
            thumbnail = image.convert("L").resize((128, 128))
            pixels = thumbnail.get_flattened_data() if hasattr(thumbnail, "get_flattened_data") else thumbnail.getdata()
            return sum(pixel < 248 for pixel in pixels) / (128 * 128)

    def check_images_nonblank(self, images: list[Path], label: str) -> None:
        code = (
            "import sys\nfrom PIL import Image, ImageStat\n"
            "for p in sys.argv[1:]:\n"
            "    im = Image.open(p).convert('L')\n"
            "    stat = ImageStat.Stat(im)\n"
            "    assert im.size[0] > 400 and im.size[1] > 300, (p, im.size)\n"
            "    assert stat.stddev[0] > 1.5, (p, stat.stddev[0])\n"
        )
        self.run([str(VENV_PYTHON), "-c", code, *[str(i) for i in images]])

    def test_docx(self) -> None:
        script = self.work / "gen_docx.js"
        script.write_text(DOCX_JS, encoding="utf-8")
        docx = self.work / "report.docx"
        self.run(["node", str(script), str(docx)])
        self.run([str(VENV_PYTHON), str(self.skills / "docx" / "scripts" / "office" / "validate.py"), str(docx)])
        self.check("docx: validate.py passed", True)
        pdf = self.work / "report-docx.pdf"
        report = self.check_qa(docx, "渠道经营明细", "docx: shared QA found expected text", self.work / "docx-pages", pdf)
        images = [Path(item["path"]) for item in report["render"]["images"]]
        self.check("docx: multi-page table", len(images) >= 2, f"{len(images)} rendered page(s)")
        text = self.pdf_text(pdf)
        self.check("docx: Chinese text and repeated table header in PDF", "季度业务报告" in text and "渠道经营明细" in text and text.count("金额") >= 2, text[:200])
        self.check_images_nonblank(images, "docx")

    def test_xlsx(self) -> None:
        script = self.work / "gen_xlsx.py"
        script.write_text(XLSX_PY, encoding="utf-8")
        xlsx = self.work / "budget.xlsx"
        self.run([str(VENV_PYTHON), str(script), str(xlsx)])
        result = self.run([str(VENV_PYTHON), str(self.skills / "xlsx" / "scripts" / "recalc.py"), str(xlsx)])
        payload = json.loads(result.stdout)
        self.check("xlsx: recalculation succeeded", payload.get("status") == "success", json.dumps(payload)[:200])
        self.check("xlsx: zero formula errors", payload.get("total_errors") == 0, str(payload.get("error_summary")))
        verify = (
            "import sys\nfrom openpyxl import load_workbook\n"
            "wb = load_workbook(sys.argv[1], data_only=True)\n"
            "ws = wb['预算']\n"
            "assert ws['B11'].value == 520, ws['B11'].value\n"
            "assert abs(ws['B12'].value - 0.40625) < 1e-9, ws['B12'].value\n"
            "assert ws['A4'].value == 1280 and ws['C4'].value == 760, (ws['A4'].value, ws['C4'].value)\n"
            "assert ws['E4'].value == 520 and abs(ws['G4'].value - 0.40625) < 1e-9, (ws['E4'].value, ws['G4'].value)\n"
            "assert wb['数据'].sheet_state == 'visible', wb['数据'].sheet_state\n"
        )
        self.run([str(VENV_PYTHON), "-c", verify, str(xlsx)])
        self.check("xlsx: cached formula values present", True)
        formula_check = (
            "import sys\nfrom openpyxl import load_workbook\n"
            "ws = load_workbook(sys.argv[1], data_only=False)['预算']\n"
            "assert ws[\"B9\"].value == \"='数据'!B5\", ws[\"B9\"].value\n"
            "assert ws['B11'].value == '=B9-B10', ws['B11'].value\n"
            "assert ws['B12'].value == '=B11/B9', ws['B12'].value\n"
        )
        self.run([str(VENV_PYTHON), "-c", formula_check, str(xlsx)])
        self.check("xlsx: model formulas preserved", True)
        report = self.check_qa(xlsx, "预算", "xlsx: shared QA found formulas and expected text", self.work / "xlsx-pages")
        images = [Path(item["path"]) for item in report["render"]["images"]]
        self.check("xlsx: summary and source sheets render", len(images) == 2, f"{len(images)} rendered page(s)")
        self.check_images_nonblank(images, "xlsx")
        coverage = self._ink_ratio(images[0])
        self.check("xlsx: dashboard has useful page coverage", coverage > 0.08, f"content coverage {coverage:.1%}")

    def test_pptx(self) -> None:
        script = self.work / "gen_pptx.js"
        script.write_text(PPTX_JS, encoding="utf-8")
        pptx = self.work / "deck.pptx"
        self.run(["node", str(script), str(pptx), str(self.skills / "pptx" / "scripts" / "apply_theme.js")])
        self.run([str(VENV_PYTHON), str(self.skills / "pptx" / "scripts" / "office" / "validate.py"), str(pptx)])
        self.check("pptx: validate.py passed", True)
        verify_fonts = (
            "import sys, zipfile\n"
            "with zipfile.ZipFile(sys.argv[1]) as z:\n"
            "  slides = [z.read(n).decode() for n in z.namelist() if n.startswith('ppt/slides/slide') and n.endswith('.xml')]\n"
            "  all_slides = ''.join(slides)\n"
            "  theme = z.read('ppt/theme/theme1.xml').decode()\n"
            "  names = z.namelist()\n"
            "  assert 'ppt/slides/' in names and 'ppt/charts/' in names, 'explicit package directory entries were dropped'\n"
            "  assert '<a:ea typeface=\"PingFang SC\"' in all_slides, 'slide text has no explicit East Asian font'\n"
            "  assert '<a:font script=\"Hans\" typeface=\"PingFang SC\"' in theme, 'theme has no Simplified Chinese font mapping'\n"
            "  assert '<a:font script=\"Hant\" typeface=\"PingFang SC\"' in theme, 'theme has no Traditional Chinese font mapping'\n"
            "  assert '<a:buChar' in all_slides, 'list items should use native bullet semantics'\n"
        )
        self.run([str(VENV_PYTHON), "-c", verify_fonts, str(pptx)])
        self.check("pptx: explicit CJK font mappings", True)
        text_output = self.run([str(VENV_PYTHON), str(self.skills / "pptx" / "scripts" / "slide_text.py"), str(pptx)]).stdout
        self.check("pptx: slide text extracted", "季度业务回顾" in text_output and "关键结论" in text_output, text_output[:200])
        self.check("pptx: speaker notes extracted", "讲稿要点" in text_output, text_output[:300])
        pdf = self.work / "deck.pdf"
        report = self.check_qa(pptx, "季度业务回顾", "pptx: shared QA found expected text", self.work / "pptx-pages", pdf)
        images = [Path(item["path"]) for item in report["render"]["images"]]
        self.check("pptx: cover plus analysis slide", len(images) == 2, f"{len(images)} rendered slide(s)")
        self.check_images_nonblank(images, "pptx")
        text = self.pdf_text(pdf)
        self.check("pptx: cover narrative rendered", "季度经营分析" in text and "核心发现" in text, text[:160])
        self.check("pptx: Chinese text in PDF", "季度业务回顾" in text, text[:120])

    def test_pdf(self) -> None:
        script = self.work / "gen_pdf.py"
        script.write_text(PDF_PY, encoding="utf-8")
        pdf = self.work / "report.pdf"
        self.run([str(VENV_PYTHON), str(script), str(pdf)])
        verify = (
            "import sys\nfrom pypdf import PdfReader\n"
            "t = PdfReader(sys.argv[1]).pages[0].extract_text()\n"
            "assert '中文 PDF 测试报告' in t and '1,280' in t, t[:200]\n"
        )
        self.run([str(VENV_PYTHON), "-c", verify, str(pdf)])
        self.check("pdf: Chinese text extractable", True)
        report = self.check_qa(pdf, "中文 PDF 测试报告", "pdf: shared QA found expected text", self.work / "pdf-pages")
        images = [Path(item["path"]) for item in report["render"]["images"]]
        self.check_images_nonblank(images, "pdf")

    def run_all(self) -> bool:
        tests = [self.test_docx, self.test_xlsx, self.test_pptx, self.test_pdf]
        for test in tests:
            try:
                test()
            except Exception as error:  # noqa: BLE001 - report one failed check
                self.results.append({"name": test.__name__, "ok": False, "detail": str(error)})
        return all(r["ok"] for r in self.results)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--keep", help="keep artifacts in this directory instead of a temporary directory")
    parser.add_argument("--json", action="store_true", help="print one JSON object")
    parser.add_argument("--installed", action="store_true", help="test deployed ~/.harness/skills instead of this checkout")
    parser.add_argument("--skills-dir", help="custom skill root (overrides --installed)")
    args = parser.parse_args()

    if args.skills_dir:
        skills_root = Path(args.skills_dir).expanduser().resolve()
    elif args.installed:
        skills_root = Path(os.environ.get("OFFICE_SKILLS_DIR", HOME / ".harness" / "skills")).expanduser().resolve()
    else:
        skills_root = REPO.resolve()

    if not VENV_PYTHON.exists():
        print("Office runtime is not installed; run `python3 skills/office/install.py` first.", file=sys.stderr)
        return 2
    for name in ("docx", "xlsx", "pptx", "pdf"):
        if not (skills_root / name / "SKILL.md").is_file():
            print(f"missing skill {skills_root / name}; select the repository root or run `python3 skills/office/install.py` first.", file=sys.stderr)
            return 2
    qa_script = (
        skills_root / "scripts" / "qa.py"
        if skills_root.resolve() == REPO.resolve()
        else OFFICE_HOME / "scripts" / "qa.py"
    )
    if not qa_script.is_file():
        print(f"shared Office QA script is missing: {qa_script}; run `python3 skills/office/install.py` to update the runtime.", file=sys.stderr)
        return 2

    print(f"Evaluating Office skills from: {skills_root}", file=sys.stderr)

    work_dir = Path(args.keep).expanduser().resolve() if args.keep else None
    if work_dir:
        work_dir.mkdir(parents=True, exist_ok=True)
        work = tempfile.mkdtemp(dir=work_dir, prefix="office-eval-")
    else:
        work = tempfile.mkdtemp(prefix="office-eval-")
    evaluation = Eval(Path(work), skills_root, qa_script)
    try:
        ok = evaluation.run_all()
        if args.json:
            print(json.dumps({"ok": ok, "work_dir": work, "checks": evaluation.results}, ensure_ascii=False, indent=2))
        else:
            for item in evaluation.results:
                mark = "ok" if item["ok"] else "FAIL"
                detail = f": {item['detail'][:300]}" if not item["ok"] and item["detail"] else ""
                print(f"  [{mark}] {item['name']}{detail}")
            print("PASS" if ok else "FAIL", f"({len(evaluation.results)} checks, artifacts: {work})")
        return 0 if ok else 1
    finally:
        if not work_dir:
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
