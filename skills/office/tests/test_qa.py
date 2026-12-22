from __future__ import annotations

import importlib.util
import json
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

from PIL import Image

from docx import Document
from openpyxl import Workbook
from pptx import Presentation
from pptx.util import Inches, Pt
from pypdf import PdfWriter

QA_PATH = Path(__file__).resolve().parents[1] / "scripts" / "qa.py"
SPEC = importlib.util.spec_from_file_location("office_qa", QA_PATH)
assert SPEC and SPEC.loader
qa = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(qa)


class OfficeQATests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="office-qa-test-")
        self.root = Path(self.temp.name)

    def tearDown(self) -> None:
        self.temp.cleanup()

    def test_docx_content_and_required_text(self) -> None:
        path = self.root / "report.docx"
        document = Document()
        document.add_heading("Quarterly report", level=1)
        document.add_paragraph("Revenue rose 25 percent.")
        document.sections[0].header.paragraphs[0].text = "Confidential"
        footer = document.sections[0].footer.add_table(rows=1, cols=1, width=1)
        footer.cell(0, 0).text = "Page footer"
        table = document.add_table(rows=1, cols=2)
        table.cell(0, 0).text = "Revenue"
        table.cell(0, 1).text = "1,280"
        document.save(path)

        result = qa.run_quality_gate(path, ["Revenue", "1,280", "Confidential", "Page footer"], None, True, 180, None)
        self.assertTrue(result.payload()["ok"], result.payload())
        self.assertEqual(result.metrics["tables"], 1)
        self.assertGreater(result.metrics["paragraphs"], 0)

    def test_empty_docx_and_missing_text_are_errors(self) -> None:
        path = self.root / "empty.docx"
        Document().save(path)
        result = qa.run_quality_gate(path, [], None, True, 180, None)
        self.assertFalse(result.payload()["ok"])
        self.assertTrue(any("no readable text" in message for message in result.errors))

        populated = self.root / "populated.docx"
        document = Document()
        document.add_paragraph("Present text")
        document.save(populated)
        missing = qa.run_quality_gate(populated, ["not present"], None, True, 180, None)
        self.assertFalse(missing.payload()["ok"])
        self.assertTrue(any("required text" in message for message in missing.errors))

    def test_xlsx_detects_formula_errors_and_missing_cached_values(self) -> None:
        path = self.root / "model.xlsx"
        workbook = Workbook()
        sheet = workbook.active
        sheet["A1"] = "Revenue"
        sheet["B1"] = "=1/0"
        sheet["C1"] = "#DIV/0!"
        workbook.save(path)

        result = qa.run_quality_gate(path, ["Revenue"], None, True, 180, None)
        self.assertFalse(result.payload()["ok"])
        self.assertEqual(result.metrics["formulas"], 1)
        self.assertEqual(result.metrics["formula_cache_missing"], 1)
        self.assertEqual(result.metrics["formula_errors"], 1)
        self.assertTrue(any("formula result" in message for message in result.warnings))
        self.assertTrue(any("formula/error cell" in message for message in result.errors))

    def test_pptx_detects_overlap_and_tiny_text(self) -> None:
        path = self.root / "overlap.pptx"
        presentation = Presentation()
        slide = presentation.slides.add_slide(presentation.slide_layouts[6])
        first = slide.shapes.add_textbox(Inches(1), Inches(1), Inches(3), Inches(1))
        first.text = "Revenue grew"
        second = slide.shapes.add_textbox(Inches(2), Inches(1.1), Inches(3), Inches(1))
        second.text = "Margin improved"
        second.text_frame.paragraphs[0].runs[0].font.size = Pt(7)
        presentation.save(path)

        result = qa.run_quality_gate(path, [], None, True, 180, None)
        self.assertTrue(result.payload()["ok"], result.payload())
        self.assertGreaterEqual(result.metrics["text_shape_overlaps"], 1)
        self.assertEqual(result.metrics["small_text_runs_below_9pt"], 1)
        self.assertTrue(any("overlap" in warning for warning in result.warnings))
        self.assertTrue(any("below 9 pt" in warning for warning in result.warnings))

    def test_pptx_detects_out_of_bounds_and_placeholder_text(self) -> None:
        path = self.root / "deck.pptx"
        presentation = Presentation()
        slide = presentation.slides.add_slide(presentation.slide_layouts[6])
        box = slide.shapes.add_textbox(Inches(12), Inches(1), Inches(2), Inches(1))
        box.text = "TODO"
        box.text_frame.paragraphs[0].runs[0].font.size = Pt(12)
        presentation.save(path)

        result = qa.run_quality_gate(path, [], None, True, 180, None)
        report = result.payload()
        self.assertTrue(report["ok"], report)
        self.assertEqual(report["metrics"]["shapes_outside_slide"], 1)
        self.assertTrue(any("placeholder" in warning for warning in report["warnings"]))

    def test_render_path_records_pages_and_detects_blank_page(self) -> None:
        path = self.root / "rendered.pdf"
        writer = PdfWriter()
        writer.add_blank_page(width=612, height=792)
        with path.open("wb") as stream:
            writer.write(stream)
        image = self.root / "page.jpg"
        Image.new("RGB", (800, 1000), "white").save(image)
        renderer = {"ok": True, "pdf_pages": 1, "images": [str(image)]}
        completed = subprocess.CompletedProcess([], 0, json.dumps(renderer), "")

        with patch.object(qa.subprocess, "run", return_value=completed):
            result = qa.run_quality_gate(path, [], self.root / "pages", False, 180, None)

        self.assertTrue(result.payload()["ok"], result.payload())
        self.assertEqual(result.render["pages"], 1)
        self.assertTrue(any("nearly blank" in warning for warning in result.warnings))

    def test_render_path_pdf_output_cannot_replace_input(self) -> None:
        path = self.root / "report.docx"
        document = Document()
        document.add_paragraph("A report")
        document.save(path)
        result = qa.run_quality_gate(path, [], self.root / "pages", False, 180, path)
        self.assertFalse(result.payload()["ok"])
        self.assertTrue(any("must not overwrite" in message for message in result.errors))

    def test_render_path_fails_when_renderer_returns_no_pages(self) -> None:
        path = self.root / "rendered.pdf"
        writer = PdfWriter()
        writer.add_blank_page(width=612, height=792)
        with path.open("wb") as stream:
            writer.write(stream)
        completed = subprocess.CompletedProcess([], 0, json.dumps({"ok": True, "pdf_pages": 0, "images": []}), "")

        with patch.object(qa.subprocess, "run", return_value=completed):
            result = qa.run_quality_gate(path, [], self.root / "pages", False, 180, None)

        self.assertFalse(result.payload()["ok"])
        self.assertTrue(any("no page images" in message for message in result.errors))

    def test_render_path_reports_renderer_failure(self) -> None:
        path = self.root / "rendered.pdf"
        writer = PdfWriter()
        writer.add_blank_page(width=612, height=792)
        with path.open("wb") as stream:
            writer.write(stream)
        failed = subprocess.CompletedProcess([], 1, json.dumps({"ok": False, "error": "LibreOffice unavailable"}), "")

        with patch.object(qa.subprocess, "run", return_value=failed):
            result = qa.run_quality_gate(path, [], self.root / "pages", False, 180, None)

        self.assertFalse(result.payload()["ok"])
        self.assertTrue(any("LibreOffice unavailable" in message for message in result.errors))

    def test_strict_mode_promotes_heuristic_warnings(self) -> None:
        path = self.root / "warnings.docx"
        Document().save(path)
        audit = qa.Audit(path)
        audit.warn("inspect this layout")
        self.assertTrue(audit.payload()["ok"])
        self.assertFalse(audit.payload(strict=True)["ok"])

    def test_pdf_reports_extractable_text(self) -> None:
        path = self.root / "report.pdf"
        writer = PdfWriter()
        writer.add_blank_page(width=612, height=792)
        with path.open("wb") as stream:
            writer.write(stream)

        result = qa.run_quality_gate(path, [], None, True, 180, None)
        self.assertTrue(result.payload()["ok"], result.payload())
        self.assertEqual(result.metrics["pages"], 1)
        self.assertTrue(any("no extractable text" in warning for warning in result.warnings))

    def test_corrupt_zip_payload_fails_crc_check(self) -> None:
        path = self.root / "broken-part.docx"
        with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_STORED) as package:
            package.writestr("[Content_Types].xml", "<Types/>")
            package.writestr("word/document.xml", "<document/>")
        raw = bytearray(path.read_bytes())
        payload = raw.find(b"<document/>")
        self.assertGreaterEqual(payload, 0)
        raw[payload] ^= 1
        path.write_bytes(raw)

        result = qa.run_quality_gate(path, [], None, True, 180, None)
        self.assertFalse(result.payload()["ok"])
        self.assertTrue(any("CRC" in message for message in result.errors), result.errors)

    def test_package_size_limit_fails_closed(self) -> None:
        path = self.root / "oversized.docx"
        path.write_bytes(b"x" * (qa.MAX_PACKAGE_BYTES + 1))
        result = qa.run_quality_gate(path, [], None, True, 180, None)
        self.assertFalse(result.payload()["ok"])
        self.assertTrue(any("QA limit" in message for message in result.errors))

    def test_corrupt_package_fails_closed(self) -> None:
        path = self.root / "corrupt.docx"
        path.write_bytes(b"not a zip")
        result = qa.run_quality_gate(path, [], None, True, 180, None)
        self.assertFalse(result.payload()["ok"])
        self.assertTrue(any("not a valid Office ZIP" in message for message in result.errors))

    def test_unsupported_extension_fails_closed(self) -> None:
        path = self.root / "notes.txt"
        path.write_text("not office", encoding="utf-8")
        result = qa.run_quality_gate(path, [], None, True, 180, None)
        self.assertFalse(result.payload()["ok"])
        self.assertTrue(any("unsupported format" in message for message in result.errors))


if __name__ == "__main__":
    unittest.main()
