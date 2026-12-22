---
name: docx
description: "Use this skill whenever the user wants to create, read, edit, or manipulate Word documents (.docx files) or Word templates (.dotx files). Triggers include: any mention of 'Word doc', 'word document', '.docx', '.dotx', or requests to produce professional documents with formatting like tables of contents, headings, page numbers, or letterheads. Also use when extracting or reorganizing content from .docx or .dotx files, inserting or replacing images in documents, performing find-and-replace in Word files, working with tracked changes or comments, or converting content into a polished Word document. If the user asks for a 'report', 'memo', 'letter', 'template', or similar deliverable as a Word or .docx file, use this skill. Do NOT use for PDFs, spreadsheets, Google Docs, or general coding tasks unrelated to document generation."
license: Complete terms in LICENSE.txt
---

## Harness runtime

- **Environment:** each `bash` call is a fresh shell. Start every command that uses `python`, `node`, `soffice`, `pdftoppm` or `pandoc` with `source "$HOME/.harness/office/env.sh"`. It puts the preinstalled Python venv, Node modules, `soffice` and the helper scripts on `PATH` and sets `OFFICE_HOME`.
- **Dependencies are installed:** do not run `pip install` or `npm install` first. If an import or command fails, run `python "$OFFICE_HOME/scripts/doctor.py"` and report what is missing instead of installing packages.
- **Script paths:** `${CLAUDE_SKILL_DIR}` below is replaced by this skill's absolute directory when the skill loads. The shell starts in the user's workspace, so call helper scripts by absolute path (e.g. `python "${CLAUDE_SKILL_DIR}/scripts/office/validate.py" out.docx`); `${CLAUDE_SKILL_DIR}` and `${CLAUDE_PROJECT_DIR}` are expanded in this text only.
- **Writing files:** create generator scripts with the `write` tool and run them with `python`/`node`. `bash` refuses inline file writes (heredocs, redirection, `sed -i`).
- **Quality gate + visual QA:** after the final save, run `python "$OFFICE_HOME/scripts/qa.py" <file> --require-text 'a key phrase from the document' --render-dir <out_dir> --json`. Fix every `errors` item, review every `warnings` item, then inspect the reported page images; the QA report cannot certify aesthetics or meaning. During iteration, use `render.py --pages 1` for one representative page. Do not also run the separate LibreOffice→PDF→Poppler recipe below unless you need a standalone PDF.
- **Deliver:** write the final file where the user asked (default: workspace root), report its absolute path, and remove intermediate render folders when finished.

# DOCX creation, editing, and analysis

A `.docx` is a ZIP archive of XML files. Choose your approach by task:

| Task | Approach |
|---|---|
| **Create** a new document | Write a `docx` (npm) script — see gotchas below |
| **Edit** an existing document | unpack → edit `word/document.xml` → `zip` (docx-js cannot open existing files) |
| **Read** content | `pandoc -t markdown file.docx` |

> Script paths below use `${CLAUDE_SKILL_DIR}`, which this skill's loader replaces with the skill's absolute directory.

## Creating with docx-js — gotchas

`docx` is preinstalled in the harness Office runtime — after `source "$HOME/.harness/office/env.sh"`, do not run `npm install`; write the script and `require('docx')` directly. If that require fails, run `python "$OFFICE_HOME/scripts/doctor.py"` and report it. The model knows the API; these are the footguns:

- **Keep generation simple and fast:** define shared styles and small reusable paragraph/table helpers; do not hand-style every run or build layout from nested tables. Prefer semantic headings, paragraphs, and real lists. Avoid manual page breaks unless a section truly needs one. Build the document once and await `Packer.toBuffer`/`Packer.toBlob` before reporting completion.
- **Render efficiently:** make one targeted render while fixing a visible issue, then one final render when stable. For ordinary text-only documents, QA the first page and structurally different pages; inspect all pages for high-stakes or table/image-heavy documents.

- **Page size defaults to A4.** For US Letter set `page: { size: { width: 12240, height: 15840 } }` (DXA; 1440 = 1″).
- **Landscape:** pass portrait dimensions and `orientation: PageOrientation.LANDSCAPE` — docx-js swaps width/height internally.
- **Tables need dual widths:** set `columnWidths` on the table AND `width` on every cell, both in `WidthType.DXA` (PERCENTAGE breaks in Google Docs). Column widths must sum to the table width.
- **Table shading:** use `ShadingType.CLEAR`, never `SOLID` (renders black).
- **Lists:** never insert `•` literally; use a `numbering` config with `LevelFormat.BULLET`.
- **`ImageRun` requires `type:`** (`"png"`, `"jpg"`, …).
- **`PageBreak` must be inside a `Paragraph`.**
- **Never use `\n`** — use separate `Paragraph` elements.
- **Headings:** style every level you use (`title`, `heading1`, `heading2`…) in `styles.default`: `heading1: { run: { font: "Arial", size: 32, bold: true }, paragraph: { spacing: { before: 240, after: 120 }, keepNext: true } }`. Every level needs its own font (even with a document default), `before` and `after` (even if 0) and `keepNext`: the built-in styles set none of them.
- **TOC:** headings must use built-in `HeadingLevel.*`; custom heading styles need `outlineLevel` set or they won't appear.
- **Don't use a table as a horizontal rule** — use a paragraph bottom border instead.
- **Dot-leader / right-aligned-on-same-line:** use `PositionalTab` (`alignment: PositionalTabAlignment.RIGHT`, `leader: PositionalTabLeader.DOT`) inside a `TextRun`, not literal `.` or space padding.

## Verify the output

For visual QA, use the single `render.py` path above. If a PDF deliverable is also needed, convert once with the provided LibreOffice wrapper; avoid rendering the same file through two pipelines. The optional `zip -d` compatibility workaround is only needed when a receiving cloud co-editing service rejects directory entries in the DOCX package.

## Editing existing documents

Legacy `.doc` files must be converted first: `python "${CLAUDE_SKILL_DIR}/scripts/office/soffice.py" --headless --convert-to docx file.doc`.

```bash
python3 -c "import sys,zipfile; zipfile.ZipFile(sys.argv[1]).extractall('unpacked')" doc.docx   # not unzip, which restores symlinks — docx from external parties is untrusted
python "${CLAUDE_SKILL_DIR}/scripts/merge_runs.py" unpacked/   # coalesce fragmented runs so text is findable
# edit unpacked/word/document.xml in place — do NOT reformat or pretty-print
(cd unpacked && rm -f ../out.docx && zip -XrDy ../out.docx .)
python "${CLAUDE_SKILL_DIR}/scripts/office/validate.py" out.docx --original doc.docx   # XSD checks; --auto-repair fixes common issues
# redlining? add --author "<the name you redlined under>" to check every edit is tracked
```

Word splits text across many `<w:r>` runs (revision ids, spell-check markers), so a phrase you can see in the document often doesn't exist as a contiguous string in the XML. `merge_runs.py` merges adjacent identically-formatted runs in `word/document.xml` without changing content or rendering; it also accepts a `.docx` directly (`python "${CLAUDE_SKILL_DIR}/scripts/merge_runs.py" doc.docx -o merged.docx`).

**Tracked changes:** when redlining, validate with `--author "<the name you redlined under>"` (needs `--original`) — it reports any text you changed without a `<w:ins>`/`<w:del>` around it, which is easy to do by accident and invisible in the accepted view. Wrap runs in `<w:ins>`/`<w:del>` with `w:id`, `w:author`, `w:date` attributes. Inside `<w:del>`, the text element is `<w:delText>`, not `<w:t>`. A deleted paragraph mark (`<w:pPr><w:rPr><w:del w:id=".." w:author=".." w:date=".."/></w:rPr></w:pPr>`) means "merge this paragraph into the next" — so deleting a paragraph outright is that plus a `<w:del>` around every run. The `<w:del/>` must come before the rPr's other children; their order is schema-enforced.

To produce a clean copy with all tracked changes accepted: `python "${CLAUDE_SKILL_DIR}/scripts/accept_changes.py" in.docx out.docx`.

Accepting a deleted paragraph mark should join that paragraph to the one below it, so a paragraph whose runs are *all* deleted vanishes. Word does this; `accept_changes.py` and `pandoc --track-changes=accept` don't always. Both fail the same way — they strip the deleted text but leave the emptied paragraph behind, which reads as a stray empty bullet when it was auto-numbered:

- `pandoc --track-changes=accept` never joins the paragraphs.
- `accept_changes.py` (LibreOffice) joins them correctly, except when the deleted paragraph is followed by an empty spacer paragraph.

An empty bullet in either view is an artifact of that view, not a defect in the document. Check paragraph deletions in the XML.

## Comments

Comments require six cross-linked files. Use the helper — directory mode when you'll also be editing `document.xml` (saves an unzip/rezip cycle), `.docx`-direct mode otherwise:

```bash
# Against an already-unpacked directory (preferred when also placing markers)
python "${CLAUDE_SKILL_DIR}/scripts/comment.py" unpacked/ "Fees & expenses cap is too low"
python "${CLAUDE_SKILL_DIR}/scripts/comment.py" unpacked/ "Agreed" --parent 0

# Against a .docx directly
python "${CLAUDE_SKILL_DIR}/scripts/comment.py" contract.docx "This cap is too low" -o annotated.docx
```

The script writes `comments.xml`, `commentsExtended.xml`, `commentsIds.xml`, `commentsExtensible.xml`, the relationships, and the content-type overrides. Comment IDs are auto-assigned. It then prints the `<w:commentRangeStart>`/`<w:commentRangeEnd>`/`<w:commentReference>` snippet to add to `word/document.xml` so the comment anchors to specific text — until you place those markers, the comment exists but is not visible.

## Chinese / CJK documents

- Set an East Asian font explicitly. In `docx`, pass a font object on styles and runs: `font: { ascii: "Arial", eastAsia: "PingFang SC", hAnsi: "Arial" }` on macOS, or `"Microsoft YaHei"` / `"SimSun"` when the file will mostly be opened on Windows. Never leave CJK text on the document default font, and set the font on every heading level you define.
- Chinese glyphs are wider and taller than Latin: widen table columns/cells (about 10–20%), allow more line spacing, and check that headings and table cells do not clip.
- After rendering, inspect every page for tofu (□), unexpected font substitution, clipped table cells, and text running past margins.

## Dependencies

`docx` (npm, preinstalled in `$HOME/.harness/office/node`) · `pandoc` · LibreOffice (`soffice`) · `pdftoppm` (Poppler) · Python packages in `$HOME/.harness/office/venv`
