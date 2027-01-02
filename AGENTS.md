# Repository Guidelines

## Project Structure & Module Organization

- `crates/core` contains the Rust agent runtime, model integrations, and tools. Look in `crates/server` for CLI and HTTP entry points and `crates/workspace` for workspace logic.
- `apps/web/src` contains the React UI. `apps/desktop/main` contains the Electron main process. The macOS icon lives at `apps/desktop/AppIcon.icns`.
- `packages/sdk` provides shared TypeScript types and client code. Check it when changing server responses.
- `tests/` holds integration suites and `tests/fixtures/` holds sample inputs. Build and packaging scripts live in `scripts/`.

## Build, Test, and Development Commands

Use Rust, Node.js 24, and pnpm 10. Run commands from the repository root.

- `pnpm install --frozen-lockfile` installs workspace dependencies using the committed lockfile.
- `pnpm build` builds the Rust binary, web UI, and Electron main process.
- `pnpm desktop` builds and launches Harness. Use `HARNESS_WORKSPACE="$PWD" pnpm desktop` to open this checkout.
- `cargo test --workspace` runs Rust tests across all crates.
- `pnpm test:desktop` rebuilds the app and runs desktop integration suites serially.
- `pnpm test:office` builds the server and runs the Office integration suite.

## Coding Style & Naming Conventions

Use four-space indentation in Rust, `snake_case` for functions and modules, and `PascalCase` for types. Check formatting with `cargo fmt --all -- --check`.

In TypeScript and TSX, follow the surrounding two-space indentation, double quotes, and omitted trailing semicolons. Use `camelCase` for functions and `PascalCase` for React components and their files, such as `WorkspacePicker.tsx`.

## Testing Guidelines

Add regression tests for changed behavior. Keep Rust unit tests near the implementation. Name Node test files `tests/<feature>.test.mjs` and use Playwright for Electron interactions. After building, run a focused suite with `node --test tests/runtime-protocol.test.mjs`. Add new desktop suites to the explicit `test:desktop` list in `package.json`.

Leave `HARNESS_TEST_LIVE_MODEL` unset for routine tests. Enabling it consumes provider credits.

## Commit & Pull Request Guidelines

Follow recent commits with short, imperative subjects such as `Fix integrated terminal environment and input handling`. Keep each commit focused on one change.

In pull requests, describe the behavior change, link relevant issues, and list the checks you ran. Include screenshots for visible UI changes.
