---
name: pdf
description: Use this skill whenever the user wants to do anything with PDF files. This includes reading or extracting text/tables from PDFs, combining or merging multiple PDFs into one, splitting PDFs apart, rotating pages, adding watermarks, creating new PDFs, filling PDF forms, encrypting/decrypting PDFs, extracting images, and OCR on scanned PDFs to make them searchable. If the user mentions a .pdf file or asks to produce one, use this skill.
license: Complete terms in LICENSE.txt
---

## Harness runtime

- **Environment:** each `bash` call is a fresh shell. Start every command that uses `python`, `node`, `soffice`, `pdftoppm` or `pandoc` with `source "$HOME/.harness/office/env.sh"`. It puts the preinstalled Python venv, Node modules, `soffice` and the helper scripts on `PATH` and sets `OFFICE_HOME`.
- **Dependencies are installed:** do not run `pip install` or `npm install` first. If an import or command fails, run `python "$OFFICE_HOME/scripts/doctor.py"` and report what is missing instead of installing packages.
- **Script paths:** `${CLAUDE_SKILL_DIR}` below is replaced by this skill's absolute directory when the skill loads. The shell starts in the user's workspace, so call helper scripts by absolute path (e.g. `python "${CLAUDE_SKILL_DIR}/scripts/check_fillable_fields.py" form.pdf`); `${CLAUDE_SKILL_DIR}` and `${CLAUDE_PROJECT_DIR}` are expanded in this text only. Files read later with `read` (FORMS.md, REFERENCE.md) do not expand it: the skill lives at `$HOME/.harness/skills/pdf`, so use `$HOME/.harness/skills/pdf/scripts/...` there.
- **Writing files:** create generator scripts with the `write` tool and run them with `python`/`node`. `bash` refuses inline file writes (heredocs, redirection, `sed -i`).
- **Quality gate + visual QA:** run `python "$OFFICE_HOME/scripts/qa.py" <file> --require-text 'a key phrase' --render-dir <out_dir> --json` after the final save. Fix errors, review warnings, then inspect the resulting page images with `read` (or a read-only reviewer) and fix every visible defect before delivery. For a PDF with intentionally image-only pages, review blank-text warnings against the rendered pages.
- **Deliver:** write the final file where the user asked (default: workspace root), report its absolute path, and remove intermediate render folders when finished.

# PDF Processing Guide

## Overview

This guide covers essential PDF processing operations using Python libraries and command-line tools. For advanced features, JavaScript libraries, and detailed examples, see REFERENCE.md. If you need to fill out a PDF form, read FORMS.md and follow its instructions.

## Quick Start

```python
from pypdf import PdfReader, PdfWriter

# Read a PDF
reader = PdfReader("document.pdf")
print(f"Pages: {len(reader.pages)}")

# Extract text
text = ""
for page in reader.pages:
    text += page.extract_text()
```

## Python Libraries

### pypdf - Basic Operations

#### Merge PDFs
```python
from pypdf import PdfWriter, PdfReader

writer = PdfWriter()
for pdf_file in ["doc1.pdf", "doc2.pdf", "doc3.pdf"]:
    reader = PdfReader(pdf_file)
    for page in reader.pages:
        writer.add_page(page)

with open("merged.pdf", "wb") as output:
    writer.write(output)
```

#### Split PDF
```python
reader = PdfReader("input.pdf")
for i, page in enumerate(reader.pages):
    writer = PdfWriter()
    writer.add_page(page)
    with open(f"page_{i+1}.pdf", "wb") as output:
        writer.write(output)
```

#### Extract Metadata
```python
reader = PdfReader("document.pdf")
meta = reader.metadata
print(f"Title: {meta.title}")
print(f"Author: {meta.author}")
print(f"Subject: {meta.subject}")
print(f"Creator: {meta.creator}")
```

#### Rotate Pages
```python
reader = PdfReader("input.pdf")
writer = PdfWriter()

page = reader.pages[0]
page.rotate(90)  # Rotate 90 degrees clockwise
writer.add_page(page)

with open("rotated.pdf", "wb") as output:
    writer.write(output)
```

### pdfplumber - Text and Table Extraction

#### Extract Text with Layout
```python
import pdfplumber

with pdfplumber.open("document.pdf") as pdf:
    for page in pdf.pages:
        text = page.extract_text()
        print(text)
```

#### Extract Tables
```python
with pdfplumber.open("document.pdf") as pdf:
    for i, page in enumerate(pdf.pages):
        tables = page.extract_tables()
        for j, table in enumerate(tables):
            print(f"Table {j+1} on page {i+1}:")
            for row in table:
                print(row)
```

#### Advanced Table Extraction
```python
import pandas as pd

with pdfplumber.open("document.pdf") as pdf:
    all_tables = []
    for page in pdf.pages:
        tables = page.extract_tables()
        for table in tables:
            if table:  # Check if table is not empty
                df = pd.DataFrame(table[1:], columns=table[0])
                all_tables.append(df)

# Combine all tables
if all_tables:
    combined_df = pd.concat(all_tables, ignore_index=True)
    combined_df.to_excel("extracted_tables.xlsx", index=False)
```

### reportlab - Create PDFs

#### Basic PDF Creation
```python
from reportlab.lib.pagesizes import letter
from reportlab.pdfgen import canvas

c = canvas.Canvas("hello.pdf", pagesize=letter)
width, height = letter

# Add text
c.drawString(100, height - 100, "Hello World!")
c.drawString(100, height - 120, "This is a PDF created with reportlab")

# Add a line
c.line(100, height - 140, 400, height - 140)

# Save
c.save()
```

#### Create PDF with Multiple Pages
```python
from reportlab.lib.pagesizes import letter
from reportlab.platypus import SimpleDocTemplate, Paragraph, Spacer, PageBreak
from reportlab.lib.styles import getSampleStyleSheet

doc = SimpleDocTemplate("report.pdf", pagesize=letter)
styles = getSampleStyleSheet()
story = []

# Add content
title = Paragraph("Report Title", styles['Title'])
story.append(title)
story.append(Spacer(1, 12))

body = Paragraph("This is the body of the report. " * 20, styles['Normal'])
story.append(body)
story.append(PageBreak())

# Page 2
story.append(Paragraph("Page 2", styles['Heading1']))
story.append(Paragraph("Content for page 2", styles['Normal']))

# Build PDF
doc.build(story)
```

#### Subscripts and Superscripts

**IMPORTANT**: Never use Unicode subscript/superscript characters (₀₁₂₃₄₅₆₇₈₉, ⁰¹²³⁴⁵⁶⁷⁸⁹) in ReportLab PDFs. The built-in fonts do not include these glyphs, causing them to render as solid black boxes.

Instead, use ReportLab's XML markup tags in Paragraph objects:
```python
from reportlab.platypus import Paragraph
from reportlab.lib.styles import getSampleStyleSheet

styles = getSampleStyleSheet()

# Subscripts: use <sub> tag
chemical = Paragraph("H<sub>2</sub>O", styles['Normal'])

# Superscripts: use <super> tag
squared = Paragraph("x<super>2</super> + y<super>2</super>", styles['Normal'])
```

For canvas-drawn text (not Paragraph objects), manually adjust font the size and position rather than using Unicode subscripts/superscripts.

## Command-Line Tools

### pdftotext (poppler-utils)
```bash
# Extract text
pdftotext input.pdf output.txt

# Extract text preserving layout
pdftotext -layout input.pdf output.txt

# Extract specific pages
pdftotext -f 1 -l 5 input.pdf output.txt  # Pages 1-5
```

### qpdf
```bash
# Merge PDFs
qpdf --empty --pages file1.pdf file2.pdf -- merged.pdf

# Split pages
qpdf input.pdf --pages . 1-5 -- pages1-5.pdf
qpdf input.pdf --pages . 6-10 -- pages6-10.pdf

# Rotate pages
qpdf input.pdf output.pdf --rotate=+90:1  # Rotate page 1 by 90 degrees

# Remove password
qpdf --password=mypassword --decrypt encrypted.pdf decrypted.pdf
```

### pdftk (if available)
```bash
# Merge
pdftk file1.pdf file2.pdf cat output merged.pdf

# Split
pdftk input.pdf burst

# Rotate
pdftk input.pdf rotate 1east output rotated.pdf
```

## Common Tasks

### Extract Text from Scanned PDFs
```python
# Requires: pip install pytesseract pdf2image
import pytesseract
from pdf2image import convert_from_path

# Convert PDF to images
images = convert_from_path('scanned.pdf')

# OCR each page
text = ""
for i, image in enumerate(images):
    text += f"Page {i+1}:\n"
    text += pytesseract.image_to_string(image)
    text += "\n\n"

print(text)
```

### Add Watermark
```python
from pypdf import PdfReader, PdfWriter

# Create watermark (or load existing)
watermark = PdfReader("watermark.pdf").pages[0]

# Apply to all pages
reader = PdfReader("document.pdf")
writer = PdfWriter()

for page in reader.pages:
    page.merge_page(watermark)
    writer.add_page(page)

with open("watermarked.pdf", "wb") as output:
    writer.write(output)
```

### Extract Images
```bash
# Using pdfimages (poppler-utils)
pdfimages -j input.pdf output_prefix

# This extracts all images as output_prefix-000.jpg, output_prefix-001.jpg, etc.
```

### Password Protection
```python
from pypdf import PdfReader, PdfWriter

reader = PdfReader("input.pdf")
writer = PdfWriter()

for page in reader.pages:
    writer.add_page(page)

# Add password
writer.encrypt("userpassword", "ownerpassword")

with open("encrypted.pdf", "wb") as output:
    writer.write(output)
```

## Chinese / CJK PDFs

- ReportLab's built-in fonts (Helvetica, Times, Courier, and CID fonts) do **not** contain Chinese glyphs: unregistered text renders as black boxes or blanks. Register a real CJK font before building the story/canvas:
  ```python
  from reportlab.pdfbase import pdfmetrics
  from reportlab.pdfbase.ttfonts import TTFont

  # Pick the first path that registers on this machine; Arial Unicode.ttf and
  # Songti.ttc cover CJK. reportlab rejects .ttc fonts with PostScript/CFF
  # outlines (e.g. Hiragino Sans GB: "postscript outlines are not supported"),
  # so keep the try/except and let it skip failures.
  candidates = [
      ("/Library/Fonts/Arial Unicode.ttf", 0),
      ("/System/Library/Fonts/Supplemental/Arial Unicode.ttf", 0),
      ("/System/Library/Fonts/Supplemental/Songti.ttc", 0),
      ("/System/Library/Fonts/STHeiti Medium.ttc", 0),
  ]
  for path, index in candidates:
      try:
          pdfmetrics.registerFont(TTFont("CJK", path, subfontIndex=index))
          break
      except Exception:
          continue
  ```
  Use `fontName="CJK"` in ParagraphStyles (including headings and titles) and in `canvas.setFont`. Do not use Unicode subscript/superscript characters; use `<sub>`/`<super>` tags in Paragraph markup instead.
- Chinese paragraphs need a wider leading (about 1.5–1.8× the font size) and enough table column width; avoid tiny 8–9 pt body text. Check page breaks and table cell clipping.
- Render every page with `"$OFFICE_HOME/scripts/render.py"` and inspect for tofu (□), missing glyphs, clipped text, and overlapping lines before delivering.

## Quick Reference

| Task | Best Tool | Command/Code |
|------|-----------|--------------|
| Merge PDFs | pypdf | `writer.add_page(page)` |
| Split PDFs | pypdf | One page per file |
| Extract text | pdfplumber | `page.extract_text()` |
| Extract tables | pdfplumber | `page.extract_tables()` |
| Create PDFs | reportlab | Canvas or Platypus |
| Command line merge | qpdf | `qpdf --empty --pages ...` |
| OCR scanned PDFs | pytesseract | Convert to image first |
| Fill PDF forms | pdf-lib or pypdf (see FORMS.md) | See FORMS.md |

## Dependencies

Python packages (preinstalled in `$HOME/.harness/office/venv`): `pypdf`, `pdfplumber`, `reportlab`, `pypdfium2`, `Pillow`, `pdf2image`, `lxml`, `defusedxml` · system tools: `pdftoppm` (Poppler), `pdftotext`, `pdfimages`, `qpdf` (optional), LibreOffice (`soffice`), `pandoc` · Node modules in `$HOME/.harness/office/node` for `pdf-lib` examples if installed (`pdf-lib` is not required; prefer the Python tools above). OCR (`pytesseract` + Tesseract) is optional and not installed by default — use `pdfplumber`/`pypdf` text extraction first and tell the user when OCR is needed.

## Next Steps

- For advanced pypdfium2 usage, see REFERENCE.md
- For JavaScript libraries (pdf-lib), see REFERENCE.md
- If you need to fill out a PDF form, follow the instructions in FORMS.md
- For troubleshooting guides, see REFERENCE.md
