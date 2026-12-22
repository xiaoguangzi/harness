# Harness Office skills

User-level agent skills for creating, reading and editing Word (`.docx`),
Excel (`.xlsx`), PowerPoint (`.pptx`) and PDF files, adapted from
[anthropics/skills](https://github.com/anthropics/skills) (Apache-2.0, see each
skill's `LICENSE.txt`).

## Install / update

Run once outside the harness sandbox, and rerun after pulling changes here:

```bash
python3 skills/office/install.py
# or, to also `brew install poppler pandoc` and `brew install --cask libreoffice`:
python3 skills/office/install.py --system
```

Requirements for the installer itself: `uv` (Python) and Node.js with `npm`.
The installer is idempotent and writes:

| Location | Contents |
|---|---|
| `~/.harness/office/venv/` | Python 3.12 environment from `requirements.lock.txt` |
| `~/.harness/office/node/` | `docx`, `pptxgenjs`, `react-icons`, `sharp` (from `package.json`) |
| `~/.harness/office/scripts/` | `qa.py`, `render.py`, `doctor.py`, `soffice.py`, `env.sh` (also at `~/.harness/office/env.sh`) |
| `~/.harness/office/bin/` | `python`, `python3` (and `soffice` when needed) |
| `~/.harness/skills/{docx,xlsx,pptx,pdf}/` | the four skills, discovered by harness in every project |

`~/.harness/skills/<name>` directories are marked with
`.harness-office-installed`; the installer refuses to overwrite a
same-named skill it did not install unless `--force` is passed.

## Runtime model

- Each harness `bash` call is a fresh shell. Skills start commands with
  `source "$HOME/.harness/office/env.sh"`, which puts the venv, Node modules
  (`NODE_PATH`), `soffice`, `pdftoppm`, `pandoc` and `$OFFICE_HOME/scripts` on
  `PATH`. Nothing needs to be installed at run time, so it also works inside
  the harness sandbox (writes only to the workspace and temp directories).
- `render.py` converts any Office file or PDF to page JPEGs for the model's
  `read` tool via LibreOffice + pypdfium2, so Poppler is optional for QA.
- `qa.py` applies shared structural and rendered-output checks to each final
  deliverable. It is intentionally conservative: warnings require human review.
- `doctor.py` checks every dependency and prints exact install hints.
- `${CLAUDE_SKILL_DIR}` in the skill bodies is expanded by harness to the
  skill's absolute directory, so helper scripts work from any workspace.

## Evaluation

After installing, run the end-to-end evaluation:

```bash
python3 skills/office/eval.py                   # evaluate this checkout; temp artifacts removed afterwards
python3 skills/office/eval.py --keep DIR        # keep generated files and page renders
python3 skills/office/eval.py --installed       # separately evaluate ~/.harness/skills
python3 skills/office/eval.py --skills-dir DIR  # evaluate a custom skill root
```

It generates realistic regression fixtures with the same libraries the skills
use: a three-page DOCX with repeated table headers, a formula-driven XLSX
dashboard with source sheet/chart/conditional formatting, a two-slide PPTX with
native bullets and notes, and a CJK PDF report. It checks format validation,
formula recalculation and cached values, the shared `qa.py` quality gate,
content assertions and rendered pages under the read tool's 3.75 MB limit. It
is the regression suite to rerun whenever a skill or runtime changes.

`qa.py` is also the shared final quality gate. It checks document text and
tables, spreadsheet formulas/cached values/errors, presentation bounds and
common placeholder/overlap warnings, PDF text geometry, and rendered page
sizes/blank-page heuristics. Example:

```bash
source "$HOME/.harness/office/env.sh"
python "$OFFICE_HOME/scripts/qa.py" output.docx --require-text 'key phrase' --render-dir /tmp/output-pages --json
```

The report fails on missing expected content, invalid/empty packages and
formula errors, and warns about likely layout/readability problems. Warnings
are heuristics—not defects by themselves. **Always inspect the rendered images**
for clipping, overlaps, font substitution, chart labels, page breaks and visual
hierarchy; no static checker can certify design quality or business correctness.
Use `--no-render` only for structural checks or automated tests.

## Reading Office files in harness

Harness itself reads Office files without this runtime: `src/tools/office.rs`
extracts `.docx`, `.xlsx` and `.pptx` natively (ZIP + XML via `zip` and
`roxmltree`), and converts legacy/OpenDocument files through LibreOffice when
it is on the machine and the sandbox is off (under the sandbox, convert via
the sandboxed `bash` first). `read` and `@path` page the extracted text with the
normal line numbers; binary documents are not marked editable by `edit` or
`write`. PDFs above 20 MB, or read on a model with `multimodal` off, fall
back to `pdftotext` text. The Office skills and this runtime are what create
and edit files, render pages for visual QA, and fill PDF forms.

## OfficeCLI assessment (not bundled)

`iOfficeAI/OfficeCLI` is a single Apache-2.0 binary (~34 MB on macOS arm64)
with a path-based document DOM, built-in HTML/PNG rendering, a formula
engine, validation and an MCP server. That makes it a plausible fallback for
hosts where LibreOffice cannot be installed. It is not added here because:
the skills' validators and `recalc.py`/`render.py` are tuned around
LibreOffice and OOXML; bundling a second external binary (and trusting its
updates) is a larger security and maintenance surface; and LibreOffice is
already installed by `install.py --system` with an idempotent setup. Revisit
it if a no-LibreOffice host is a requirement, using it behind `render.py`
and `recalc.py` rather than forking the skill instructions.

## Upstream and local changes

The four skill folders come from `anthropics/skills` (`skills/docx`,
`skills/xlsx`, `skills/pptx`, `skills/pdf`) at commit `c82f95bc9d46` (main,
2026-12-04) and keep their Apache-2.0 licenses. Local changes are limited to:

- a "Harness runtime" preamble (environment, dependencies, script paths,
  writing files with `write` instead of heredocs, visual QA with `qa.py` + `render.py`);
- replacing relative `scripts/...` invocations with `${CLAUDE_SKILL_DIR}/scripts/...`;
- updating dependency notes to match `$HOME/.harness/office`;
- adding Chinese/CJK guidance per format;
- pointing PDF `FORMS.md` at the user-level skill directory, and making
  `convert_pdf_to_images.py` create a missing output directory.

Shared helpers live in `scripts/` (`doctor.py`, `qa.py`, `render.py`, `soffice.py`,
`env.sh`); `install.py` deploys them to `~/.harness/office/`. Node dependencies
use `npm ci` with the checked-in lockfile; skill evaluation defaults to the
repository tree, with explicit `--installed` mode for deployed copies.
`eval.py` is the end-to-end evaluation described above and is run from this
directory (it is not copied to the runtime).

## Gotchas added after evaluation

- `reportlab` raises `postscript outlines are not supported` for some `.ttc`
  fonts (Hiragino Sans GB); the CJK snippet now tries Arial Unicode,
  Songti and STHeiti and skips failures.
- `pdf/scripts/convert_pdf_to_images.py` now creates a missing output
  directory instead of failing with `FileNotFoundError`.
- `render.py` re-execs into the managed venv when called with system Python,
  closes its PDFium objects cleanly, and works under the harness sandbox
  (LibreOffice profile and temporary files in `$TMPDIR`).
