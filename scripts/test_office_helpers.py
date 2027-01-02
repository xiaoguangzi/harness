"""Run with the managed Office Python against the source kit."""
import subprocess
import sys
import tempfile
from itertools import combinations
from pathlib import Path
from unittest import TestCase, main

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "crates/core/src/tools/office_author/kit"))

import matplotlib
matplotlib.use("Agg")
from matplotlib import pyplot as plt
from docx import Document
from harness_office import PALETTES, get_palette, label_points
from harness_office.docx_helpers import add_body, add_bullets


class OfficeHelpers(TestCase):
    def test_guides_match_source(self):
        subprocess.run([sys.executable, ROOT / "scripts/office-guides.py", "--check"], check=True)

    def test_render_reused_directory_only_returns_requested_pages(self):
        from harness_office.verify import render_document, find_binary
        from PIL import Image
        if not find_binary("pdftoppm"):
            self.skipTest("requires pdftoppm")
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            pdf = out / "sample.pdf"
            Image.new("RGB", (48, 48), "white").save(
                pdf, save_all=True, append_images=[Image.new("RGB", (48, 48), "red")])
            for page in (1, 2):
                result = render_document(pdf, out, pages=[page])
                self.assertTrue(result["rendered"], result)
                self.assertEqual(result["page_images"], [str(out / f"page-{page}.png")])
                self.assertEqual(result["page_count"], 1)
            self.assertTrue((out / "page-1.png").exists())
            self.assertTrue((out / "page-2.png").exists())

    def test_palette(self):
        for p in PALETTES.values():
            self.assertEqual(p.mpl.mpl, p.mpl)
            for rgb, color in zip(p.series, p.mpl.series):
                self.assertEqual(matplotlib.colors.to_hex(color), "#" + rgb.lower())
        self.assertEqual(get_palette("editorial").mpl.accent, "#C25934")

    def test_docx_recipe(self):
        guide = (ROOT / "skills/office/docx/SKILL.md").read_text()
        recipe = guide.split("```python\n", 1)[1].split("```", 1)[0]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "report.docx"
            exec(recipe.replace('doc.save("report.docx")', 'doc.save(path)'), {"path": path})
            doc = Document(path)
            p = get_palette("editorial")
            add_body(doc, "body", palette=p)
            add_bullets(doc, ["item"], True, palette=p)
            doc.save(path)
            for para in Document(path).paragraphs[-2:]:
                self.assertEqual(str(para.runs[0].font.color.rgb), p.ink)

    def test_log_labels(self):
        fig, ax = plt.subplots()
        self.addCleanup(plt.close, fig)
        ax.set_xscale("log")
        ax.set_xlim(.1, 10)
        ax.set_ylim(0, 100)
        points = [(1, 50, "Off peak"), (1.01, 50, "Peak"), (.95, 51, "Other")]
        ax.scatter(*zip(*[point[:2] for point in points]))
        labels = label_points(ax, points)
        fig.canvas.draw()
        self.assertEqual(len(labels), len(points))
        for a, b in combinations(labels, 2):
            self.assertFalse(a.get_window_extent().overlaps(b.get_window_extent()))


if __name__ == "__main__":
    main()
