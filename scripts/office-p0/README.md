# Office P0 scripts

Reproducible generation, probing, benchmarking and verification for the Office P0 baseline.
See `docs/office-p0/acceptance.md` and `docs/office-p0/README.md`. All scripts are offline
(they read local files and talk only to the local `harness --desktop` loopback API).

| Script | Purpose | Output |
|---|---|---|
| `generate_fixtures.py` | Regenerate deterministic blank/edge/invalid fixtures (fixed ZIP timestamp 2026-01-01; never touches `baseline/` or `supplemental/`). Requires Python 3.9+ standard library. | `tests/fixtures/office-p0/{blank,edge,invalid}/` |
| `build-fixtures-manifest.mjs` | Recompute sha256/size/category/provenance/expected behavior for every fixture and assert baseline pins. | `tests/fixtures/office-p0/manifest.json` |
| `build-manifest.mjs` | Collect GenOffice pin/bundle/NOTICE digests, lockfiles, runtime packages/licenses, per-channel (slides/sheets/docs) build records. | `docs/office-p0/generated/build-and-dependencies.json` |
| `probe-behavior.mjs` | Start `target/debug/harness --desktop` and record live HTTP behavior (open/text/slides/default/inspect) for all fixtures. | `docs/office-p0/generated/fixture-behavior.json` |
| `bench-office.mjs` | Targeted latency baseline: open, first paint, one edit, save, close, reopen, text (default 5 iterations, first cold iteration recorded separately). Never runs the full test suite or Electron. | `docs/office-p0/generated/performance-baseline.json` |
| `capability-check.mjs` | Validate `docs/office-p0/capabilities.json`: schema, UI copy text at cited file/line, source refs inside files. `--strict-lines` makes moved lines errors. | stdout / exit code |
| `verify.mjs` | Offline verification of fixtures, capabilities, build manifest, generated evidence and docs. `--quiet` for summary only. | stdout / exit code |

`probe-behavior.mjs` and `bench-office.mjs` delete `HARNESS_DESKTOP_PARENT_PID` / `HARNESS_SETTINGS` /
`HARNESS_WORKSPACE` from the child environment: a standalone `harness --desktop` exits as soon as its
parent-pid differs from `HARNESS_DESKTOP_PARENT_PID` (`crates/server/src/web/mod.rs:62`), which a
desktop-launched shell may inherit.

Typical cycle after changing Rust or fixtures:

```sh
cargo build -p harness
node scripts/office-p0/probe-behavior.mjs
node scripts/office-p0/bench-office.mjs --iterations 5
node scripts/office-p0/verify.mjs
node --test tests/office-p0.test.mjs
```
