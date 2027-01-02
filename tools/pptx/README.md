# Harness PPTX

The CLI and Office tool embed a pinned GenOffice subset. No end-user npm install or network access is needed for the slide engine. Use Node 20+ for generation and canvas previews. The existing Office verification environment (Python, LibreOffice and Poppler) provides independent print previews.

## Rebuild the vendor bundle

Use a clean checkout of https://github.com/genspark-ai/genoffice at `690a9710a6edd97536476c8cb89598fdbc6caa80` with the packages directory and root licenses available. From this directory run:

```sh
npm ci --ignore-scripts
npm run build -- /absolute/path/to/genoffice
```

Review the changes to genoffice.cjs and genoffice.NOTICE together. Only the JS entry points listed in build.mjs and their transitive dependencies are bundled. There is no GenOffice desktop shell, agent service, or ee distribution. The handwritten adapter is slides.cjs. Rebuild Harness after editing it.

## Try it

From the repository root run `cargo build -p harness` and `pnpm build:ui`. Save a UTF-8 deck.json:

```json
{"pages":[{"background":"#132F38","elements":[{"type":"text","x":72,"y":210,"w":1080,"h":110,"paragraphs":[{"runs":[{"text":"延时开放试点","font":"PingFang SC","sizePt":48,"bold":true,"color":"#FFFFFF"}]}]}]}]}
```

```sh
target/debug/harness office slides deck.json new.pptx
target/debug/harness office verify new.pptx
node --test --test-concurrency=1 --test-name-pattern='PPTX|GenOffice' tests/pptx-canvas.test.mjs tests/office-rich-edit.test.mjs
cargo test -p harness-workspace pptx_
```

The CLI creates a new file exclusively. For images, use the Office tool's Node runtime with an explicit Map of allowed assets as described in skills/office/pptx/SKILL.md. The helper accepts GenOffice page specs, not arbitrary remote image downloads. Use editDeck only on unopened copies. It returns bytes after an atomic transaction and audit. With an active document, use doc_read and doc_apply with block.slide (the slide part number), shape_id and bounds_emu instead. Display order may differ from slide part order.

The React canvas consumes a limited subset of the upstream render tree, using SVG and approximate font metrics. Complex pages fall back to print or text. Charts and tables display without data editing. The editor commits semantic text and geometry operations through Rust, so draft recovery reuses the existing replay path. Undo and redo are local to the canvas session. Render subprocesses are short-lived, concurrency-limited and read a copy of the requested revision. They are not an OS sandbox. Review in a target Office app before relying on exact layout.
