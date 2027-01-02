//! Office authoring, verification, formula recalculation, and visual QA tool.
//!
//! Replaces pure-Rust fixed-schema document generation with a Claude/Codex-grade
//! workflow:
//! 1. Embedded zero-drift domain skills (`docx`, `pptx`, `xlsx`, `pdf`).
//! 2. Managed Python (`python-docx`, `python-pptx`, `openpyxl`, `reportlab`,
//!    `pypdf`, `matplotlib`) and Node (`pptxgenjs`, `docx`, `exceljs`) runtime
//!    with reusable `harness_office` design & OOXML helpers.
//! 3. One-call `verify` / `render` gate (OOXML integrity, LibreOffice formula
//!    recalculation + error scan, PPTX/DOCX/PDF layout checks, and rendered
//!    contact-sheet PNGs returned directly as multimodal images).

pub mod runtime;

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, bail};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{FileChange, FileTracker, Tool, ToolOutput, parse_input, scheduling, workdir};

pub const NAME: &str = "office";
const MAX_ATTACHED_IMAGES: usize = 6;
const DEFAULT_TIMEOUT_MS: u64 = 180_000;
const MAX_TIMEOUT_MS: u64 = 600_000;

const DESCRIPTION: &str = "\
Create, edit, recalculate, audit, and visually verify Office documents (.docx, .pptx, .xlsx) and PDFs (.pdf). \
Workflow (target 3-5 rounds): \
(1) Call `action: \"guide\"` with `format` (`docx`|`pptx`|`xlsx`|`pdf`) to load typography, design, CJK-font, formula, and Python helper signatures. Use office(action=\"run\", runtime=\"python\") even for import checks and introspection. Shell Python may lack Kit dependencies. \
(2) If packages are missing, call `action: \"setup\"` once to provision the isolated Python/Node Office runtime. \
(3) For new PPTX prefer `pptxgenjs` via `office(action=\"run\", runtime=\"node\", code=..., output_path=...)` (rich layout freedom, native charts/tables; call `harness_office.pptx_helpers` / `pptx_helpers.js` `finalizePptxCjk` if available) OR the built-in `harness_office/slides.cjs` createDeck helper — for createDeck you MUST call `action=\"guide\", format=\"pptx\"` first for the exact element schema (types are ONLY `text|shape|table|chart|image|row|column`, never `rect` as type), because invalid types are dropped by the parser. Editing an existing file happens on its current objects (never by replaying the old deck spec). Author or edit the file with `action: \"run\"` (`runtime: \"python\"` or `\"node\"`, passing `code` or `script_path`, plus `output_path` for tracking); diagnose an existing PPTX with `harness office diagnose <file.pptx>`. \
(4) Call `action: \"verify\"` on the output file (set `recalc: true` for `.xlsx`) to validate structure without images. Before delivery visually inspect the final layout with render:true on verify or use render separately. In scripts use showMedia(\"office\", {action:\"verify\",path,render:true}) to see previews; pass output_dir to keep rendered PNGs, otherwise temporary preview files are removed after the call. After a change inspect affected pages with `action: \"render\"` (`pages: [2, 4]`). \
(5) Apply at most 1-2 targeted fix passes before delivering. When available, use `artifact_publish` once per verified final workspace file. Include each final workspace-relative path in backticks in the reply. \
Also supports `unpack` / `pack` for surgical OOXML template/comment/redline edits, `status` for runtime diagnostics, and `install_skills` to install `/docx`, `/pptx`, `/xlsx`, `/pdf` skills. \
If the target file is already open in a document session, writing it with `run`/`pack` is refused; use the `doc_*` tools (doc_read/doc_apply/doc_save) instead. `verify`/`render`/`unpack` stay available for read-only inspection.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    action: String,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    runtime: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    script_path: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    output_path: Option<String>,
    #[serde(default)]
    input_dir: Option<String>,
    #[serde(default)]
    output_dir: Option<String>,
    #[serde(default)]
    recalc: Option<bool>,
    #[serde(default)]
    render: Option<bool>,
    #[serde(default)]
    dpi: Option<u32>,
    #[serde(default)]
    pages: Option<Vec<u32>>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    install_python: Option<bool>,
    #[serde(default)]
    install_node: Option<bool>,
    #[serde(default)]
    project: Option<bool>,
}

pub struct OfficeTool {
    files: FileTracker,
    multimodal: bool,
    documents: Option<std::sync::Arc<harness_workspace::documents::DocumentStore>>,
}

impl OfficeTool {
    pub fn new(files: FileTracker, multimodal: bool) -> Self {
        Self {
            files,
            multimodal,
            documents: None,
        }
    }

    pub fn with_optional_documents(
        files: FileTracker,
        multimodal: bool,
        documents: Option<std::sync::Arc<harness_workspace::documents::DocumentStore>>,
    ) -> Self {
        Self {
            files,
            multimodal,
            documents,
        }
    }
}

fn check_write_allowed(path: &Path) -> Result<(), String> {
    crate::subagent::worktree::check_write(path)?;
    if let Some(sandbox) = crate::security::sandbox::active() {
        sandbox.check_write(path)?;
    }
    Ok(())
}

fn check_read_allowed(path: &Path) -> Result<(), String> {
    if let Some(sandbox) = crate::security::sandbox::active() {
        sandbox.check_read(path)?;
    }
    Ok(())
}

impl Input {
    fn wants_preview(&self) -> bool {
        self.action == "render"
            || self
                .render
                .unwrap_or_else(|| self.pages.as_ref().is_some_and(|pages| !pages.is_empty()))
    }
}

// Preserve attachment indices, especially when a requested page is missing.
// Stop at the first omission and tell the caller which previews to request.
async fn attach_pngs(paths: &[String], multimodal: bool, zoomed: bool) -> Vec<Value> {
    if !multimodal {
        return Vec::new();
    }
    let mut blocks = Vec::new();
    for raw in paths.iter().take(MAX_ATTACHED_IMAGES) {
        let path = Path::new(raw);
        let Ok(meta) = std::fs::metadata(path) else {
            break;
        };
        if meta.len() > crate::mentions::MAX_IMAGE_BYTES {
            let Some(block) = super::media::oversized_preview(path.to_owned(), !zoomed).await
            else {
                break;
            };
            blocks.push(block);
        } else if let Some(Ok((_, block))) = crate::mentions::media_block(path, raw, meta.len()) {
            blocks.push(block);
        } else {
            break;
        }
    }
    super::media::prepare(&mut blocks, !zoomed).await;
    blocks
}

/// Temporary render files are removed when the call ends. Replace their
/// paths with a note: the previews themselves still travel as attachments,
/// and only a caller-chosen output_dir keeps files the model can read later.
fn scrub_ephemeral_previews(parsed: &mut Value, action: &str, images: usize, rendered: usize) {
    if !parsed.is_object() {
        return;
    }
    let target = if action == "render" {
        &mut *parsed
    } else {
        &mut parsed["render"]
    };
    if let Some(object) = target.as_object_mut() {
        object.remove("page_images");
        object.remove("contact_sheets");
        object.insert("previews".into(), json!(images));
    }
    parsed["preview_count"] = json!(images);
    parsed["preview_generated"] = json!(rendered);
    parsed["preview_ephemeral"] = json!(true);
    let detail = if images < rendered {
        format!("{images} of {rendered} preview(s)")
    } else {
        format!("{images} preview(s)")
    };
    parsed["preview_notice"] = json!(format!(
        "{detail} returned as attachments of this result. Temporary render files were removed after this call: in code mode use showMedia(\"office\", ...) instead of reading paths, or pass `output_dir` to keep the PNGs."
    ));
}

fn extract_string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

#[async_trait]
impl Tool for OfficeTool {
    fn name(&self) -> &str {
        NAME
    }

    fn returns(&self) -> &str {
        "string | object"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["action"],
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["guide", "status", "manifest", "setup", "run", "verify", "render", "unpack", "pack", "install_skills"],
                    "description": "Operation to perform."
                },
                "format": {
                    "type": "string",
                    "enum": ["docx", "pptx", "xlsx", "pdf"],
                    "description": "Format for action='guide'."
                },
                "runtime": {
                    "type": "string",
                    "enum": ["python", "node"],
                    "description": "Execution runtime for action='run' (default 'python')."
                },
                "code": {
                    "type": "string",
                    "description": "Inline Python or Node ESM authoring script for action='run'."
                },
                "script_path": {
                    "type": "string",
                    "description": "Path to a Python or Node script file for action='run'."
                },
                "path": {
                    "type": "string",
                    "description": "Target Office/PDF file path for verify, render, or unpack."
                },
                "output_path": {
                    "type": "string",
                    "description": "Output document path created/updated by action='run' or 'pack' (enables checkpoint & change tracking)."
                },
                "input_dir": {
                    "type": "string",
                    "description": "Unpacked OOXML directory for action='pack'."
                },
                "output_dir": {
                    "type": "string",
                    "description": "Destination directory for action='unpack', 'verify', or 'render'."
                },
                "recalc": {
                    "type": "boolean",
                    "description": "For .xlsx verify: recalculate all formulas in place via LibreOffice (defaults to true for .xlsx)."
                },
                "render": {
                    "type": "boolean",
                    "description": "For verify: render pages/slides to PNGs + contact sheet (default false, enabled by explicit pages)."
                },
                "dpi": {
                    "type": "integer",
                    "description": "Render DPI (default 140 for verify, 150 for render)."
                },
                "pages": {
                    "type": "array",
                    "items": {"type": "integer"},
                    "description": "Specific 1-based page/slide numbers to render at full zoom."
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "Execution timeout in milliseconds (default 180000, max 600000)."
                },
                "install_python": {
                    "type": "boolean",
                    "description": "For action='setup': install Python Office packages (default true)."
                },
                "install_node": {
                    "type": "boolean",
                    "description": "For action='setup': install Node Office packages (default true)."
                },
                "project": {
                    "type": "boolean",
                    "description": "For action='install_skills': install into project .harness/skills instead of ~/.harness/skills."
                }
            }
        })
    }

    fn access(&self, input: &Value) -> scheduling::Access {
        match input["action"].as_str() {
            Some("guide" | "status") => scheduling::Access::Concurrent,
            Some("verify" | "render") => {
                if input["recalc"].as_bool() == Some(true)
                    || input["path"]
                        .as_str()
                        .is_some_and(|p| p.to_ascii_lowercase().ends_with(".xlsx"))
                {
                    scheduling::file_access(&json!({"path": input["path"]}))
                } else {
                    scheduling::Access::Concurrent
                }
            }
            Some("setup" | "install_skills") => scheduling::Access::Startup,
            _ => scheduling::Access::Workspace,
        }
    }

    /// `run` and `pack` write `output_path` while holding the exclusive
    /// workspace claim; name that file so edits declared before or after them
    /// keep their order instead of racing their hooks.
    fn file_writes(&self, input: &Value) -> Vec<String> {
        let path = match input["action"].as_str() {
            Some("run" | "pack") => input["output_path"].as_str(),
            _ => None,
        };
        if let Some(path) = path
            && let scheduling::Access::File(key) = scheduling::file_access(&json!({"path": path}))
        {
            return vec![key];
        }
        match self.access(input) {
            scheduling::Access::File(key) => vec![key],
            _ => Vec::new(),
        }
    }

    fn read_only(&self) -> bool {
        false
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: Input = parse_input!(input);
        let cwd = workdir::get();
        let timeout = Duration::from_millis(
            input
                .timeout_ms
                .unwrap_or(DEFAULT_TIMEOUT_MS)
                .clamp(5_000, MAX_TIMEOUT_MS),
        );
        // P5 per-format rollout switches also gate the authoring tool (not
        // just UI buttons): create/edit for run/pack, audit/preview for
        // verify/render. Safe default keeps the existing behavior unless an
        // admin disables the capability for the format.
        if let Some(reason) = office_switch_block(
            input.action.as_str(),
            input.output_path.as_deref().or(input.path.as_deref()),
            input.format.as_deref(),
        ) {
            return ToolOutput::error(reason);
        }

        match input.action.as_str() {
            "guide" => {
                let Some(fmt) = input.format.as_deref() else {
                    return ToolOutput::error(
                        "action `guide` requires `format` (`docx`, `pptx`, `xlsx`, or `pdf`)",
                    );
                };
                match runtime::skill_guide(fmt) {
                    Ok(text) => {
                        let kit = runtime::ensure_kit().ok();
                        let prefix = kit
                            .map(|d| format!("Harness Office Kit: {}\n\n", d.display()))
                            .unwrap_or_default();
                        ToolOutput::ok(format!("{prefix}{text}"))
                    }
                    Err(e) => ToolOutput::error(format!("{e:#}")),
                }
            }
            "status" => match runtime::probe_status().await {
                Ok(val) => ToolOutput::ok(serde_json::to_string_pretty(&val).unwrap_or_default())
                    .with_value(val),
                Err(e) => ToolOutput::error(format!("office status failed: {e:#}")),
            },
            "manifest" => {
                // P5 offline deployment manifest: embedded kit files + digests
                // + NOTICE + no runtime npm fetch. No network access.
                let val = runtime::kit_manifest();
                let verified = runtime::verify_kit().ok();
                let mut out = val.clone();
                if let Some(v) = verified
                    && let Some(obj) = out.as_object_mut()
                {
                    obj.insert("materialized".into(), v);
                }
                ToolOutput::ok(serde_json::to_string_pretty(&out).unwrap_or_default())
                    .with_value(out)
            }
            "setup" => {
                let py = input.install_python.unwrap_or(true);
                let node = input.install_node.unwrap_or(true);
                match runtime::setup_runtime(py, node).await {
                    Ok(val) => {
                        ToolOutput::ok(serde_json::to_string_pretty(&val).unwrap_or_default())
                            .with_value(val)
                    }
                    Err(e) => ToolOutput::error(format!("office setup failed: {e:#}")),
                }
            }
            "install_skills" => match runtime::install_skills(input.project.unwrap_or(false)) {
                Ok(paths) => {
                    let list: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                    ToolOutput::ok(format!(
                        "Installed Office skills (docx, pptx, xlsx, pdf):\n- {}",
                        list.join("\n- ")
                    ))
                }
                Err(e) => ToolOutput::error(format!("install_skills failed: {e:#}")),
            },
            "run" => {
                let rt = input.runtime.as_deref().unwrap_or("python");
                let script_path = input
                    .script_path
                    .as_deref()
                    .map(|p| PathBuf::from(workdir::resolve(p)));
                if let Some(sp) = &script_path
                    && let Err(e) = check_read_allowed(sp)
                {
                    return ToolOutput::error(e);
                }
                let tracked_output = input
                    .output_path
                    .as_deref()
                    .map(|p| PathBuf::from(workdir::resolve(p)));
                if let Some(out) = &tracked_output
                    && let Some(documents) = &self.documents
                    && let Err(e) = documents.check_direct_write(out)
                {
                    return ToolOutput::error(e);
                }
                let mut existed = false;
                let _guard = if let Some(out) = &tracked_output {
                    if let Err(e) = check_write_allowed(out) {
                        return ToolOutput::error(e);
                    }
                    let guard = self.files.changing(out).await;
                    existed = out.exists();
                    crate::session::checkpoint::before_change(out).await;
                    Some(guard)
                } else {
                    None
                };

                let res = match runtime::run_script(
                    rt,
                    script_path.as_deref(),
                    input.code.as_deref(),
                    &cwd,
                    timeout,
                )
                .await
                {
                    Ok(r) => r,
                    Err(e) => return ToolOutput::error(format!("office run failed: {e:#}")),
                };

                let mut body = String::new();
                if !res.stdout.trim().is_empty() {
                    body.push_str(res.stdout.trim_end());
                }
                if !res.stderr.trim().is_empty() {
                    if !body.is_empty() {
                        body.push_str("\n\n[stderr]\n");
                    }
                    body.push_str(res.stderr.trim_end());
                }
                if res.exit_code != 0 {
                    let hint = if res.stderr.contains("ModuleNotFoundError")
                        || res.stderr.contains("ERR_MODULE_NOT_FOUND")
                        || res.stderr.contains("Cannot find package")
                    {
                        "\nHint: call `office(action=\"setup\")` once to install missing Python/Node Office packages."
                    } else {
                        ""
                    };
                    return ToolOutput::error(format!(
                        "Script exited with status {}:\n{}{hint}",
                        res.exit_code,
                        if body.is_empty() {
                            "(no output)"
                        } else {
                            &body
                        }
                    ));
                }

                let mut output = ToolOutput::ok(if body.is_empty() {
                    match &tracked_output {
                        Some(p) => format!("Script succeeded. Output: {}", p.display()),
                        None => "Script succeeded.".into(),
                    }
                } else {
                    body
                });

                if let Some(out) = &tracked_output
                    && let Ok(bytes) = std::fs::read(out)
                {
                    crate::session::checkpoint::after_change(out, &bytes);
                    self.files.record(out);
                    let disp = out.display().to_string();
                    output = output.with_change(FileChange {
                        before: existed.then(|| format!("[existing binary file: {disp}]")),
                        after: "[Office/PDF document updated]".into(),
                        path: disp,
                    });
                }
                output
            }
            "verify" | "render" => {
                let Some(raw_path) = input.path.as_deref() else {
                    return ToolOutput::error(format!("action `{}` requires `path`", input.action));
                };
                let target = PathBuf::from(workdir::resolve(raw_path));
                if let Err(e) = check_read_allowed(&target) {
                    return ToolOutput::error(e);
                }
                let is_xlsx = target
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("xlsx"));
                let do_recalc = input.action == "verify" && input.recalc.unwrap_or(is_xlsx);
                if do_recalc && let Err(e) = check_write_allowed(&target) {
                    return ToolOutput::error(e);
                }

                let mut cli_args = vec![input.action.clone(), target.display().to_string()];
                if input.action == "verify" {
                    if do_recalc {
                        cli_args.push("--recalc".into());
                    }
                    if !input.wants_preview() {
                        cli_args.push("--no-render".into());
                    }
                }
                if let Some(dpi) = input.dpi {
                    cli_args.push("--dpi".into());
                    cli_args.push(dpi.clamp(72, 300).to_string());
                }
                if let Some(pages) = &input.pages
                    && !pages.is_empty()
                {
                    cli_args.push("--pages".into());
                    cli_args.push(
                        pages
                            .iter()
                            .map(u32::to_string)
                            .collect::<Vec<_>>()
                            .join(","),
                    );
                }
                let temp_render_dir = if let Some(dir) = input.output_dir.as_deref() {
                    let resolved = PathBuf::from(workdir::resolve(dir));
                    if let Err(e) = check_write_allowed(&resolved) {
                        return ToolOutput::error(e);
                    }
                    cli_args.push("--out-dir".into());
                    cli_args.push(resolved.display().to_string());
                    None
                } else {
                    match tempfile::Builder::new()
                        .prefix("harness-office-qa-")
                        .tempdir()
                    {
                        Ok(td) => {
                            cli_args.push("--out-dir".into());
                            cli_args.push(td.path().display().to_string());
                            Some(td)
                        }
                        Err(e) => {
                            return ToolOutput::error(format!(
                                "create temp render dir failed: {e}"
                            ));
                        }
                    }
                };

                let res = match runtime::run_verify_cli(&cli_args, &cwd, timeout).await {
                    Ok(r) => r,
                    Err(e) => {
                        return ToolOutput::error(format!("office {} failed: {e:#}", input.action));
                    }
                };

                let mut parsed: Value =
                    serde_json::from_str(res.stdout.trim()).unwrap_or_else(|_| {
                        json!({
                            "ok": res.exit_code == 0,
                            "stdout": res.stdout.trim(),
                            "stderr": res.stderr.trim(),
                        })
                    });

                // Prefer contact sheets when rendering whole document; attach zoomed pages when `pages` specified.
                let render_obj = if input.action == "render" {
                    &parsed
                } else {
                    &parsed["render"]
                };
                let requested_specific = input.pages.as_ref().is_some_and(|p| !p.is_empty());
                let image_paths = if requested_specific {
                    extract_string_array(render_obj.get("page_images"))
                } else {
                    let sheets = extract_string_array(render_obj.get("contact_sheets"));
                    if sheets.is_empty() {
                        extract_string_array(render_obj.get("page_images"))
                    } else {
                        sheets
                    }
                };
                let images = attach_pngs(&image_paths, self.multimodal, requested_specific).await;
                if !image_paths.is_empty() && parsed.is_object() {
                    if temp_render_dir.is_some() {
                        // The temporary PNGs are about to be removed; keep the
                        // previews as attachments and never advertise dead paths.
                        scrub_ephemeral_previews(
                            &mut parsed,
                            &input.action,
                            images.len(),
                            image_paths.len(),
                        );
                    } else {
                        parsed["preview_count"] = json!(images.len());
                        parsed["preview_generated"] = json!(image_paths.len());
                        if images.len() < image_paths.len() {
                            parsed["preview_notice"] = json!(format!(
                                "Attached {} of {} previews. Use render with specific pages in smaller batches or lower dpi if needed.",
                                images.len(),
                                image_paths.len()
                            ));
                        }
                    }
                }
                drop(temp_render_dir);

                let ok = if input.action == "render" {
                    parsed["rendered"].as_bool().unwrap_or(res.exit_code == 0)
                } else {
                    parsed["ok"].as_bool().unwrap_or(res.exit_code == 0)
                };
                let pretty = serde_json::to_string_pretty(&parsed).unwrap_or_else(|_| res.stdout);
                let mut out = if ok {
                    ToolOutput::ok(pretty)
                } else {
                    ToolOutput::error(pretty)
                };
                out.images = images;
                out.value = Some(Box::new(parsed));
                out
            }
            "unpack" => {
                let (Some(src), Some(dst)) = (input.path.as_deref(), input.output_dir.as_deref())
                else {
                    return ToolOutput::error("action `unpack` requires `path` and `output_dir`");
                };
                let src_path = PathBuf::from(workdir::resolve(src));
                let dst_path = PathBuf::from(workdir::resolve(dst));
                if let Err(e) =
                    check_read_allowed(&src_path).and_then(|()| check_write_allowed(&dst_path))
                {
                    return ToolOutput::error(e);
                }
                let cli_args = vec![
                    "unpack".into(),
                    src_path.display().to_string(),
                    dst_path.display().to_string(),
                ];
                match runtime::run_verify_cli(&cli_args, &cwd, timeout).await {
                    Ok(r) if r.exit_code == 0 => ToolOutput::ok(r.stdout.trim()),
                    Ok(r) => ToolOutput::error(format!("unpack failed: {}", r.stderr.trim())),
                    Err(e) => ToolOutput::error(format!("unpack failed: {e:#}")),
                }
            }
            "pack" => {
                let (Some(src), Some(dst)) =
                    (input.input_dir.as_deref(), input.output_path.as_deref())
                else {
                    return ToolOutput::error(
                        "action `pack` requires `input_dir` and `output_path`",
                    );
                };
                let src_dir = PathBuf::from(workdir::resolve(src));
                let dst_path = PathBuf::from(workdir::resolve(dst));
                if let Some(documents) = &self.documents
                    && let Err(e) = documents.check_direct_write(&dst_path)
                {
                    return ToolOutput::error(e);
                }
                if let Err(e) =
                    check_read_allowed(&src_dir).and_then(|()| check_write_allowed(&dst_path))
                {
                    return ToolOutput::error(e);
                }
                let _guard = self.files.changing(&dst_path).await;
                let existed = dst_path.exists();
                crate::session::checkpoint::before_change(&dst_path).await;
                let cli_args = vec![
                    "pack".into(),
                    src_dir.display().to_string(),
                    dst_path.display().to_string(),
                ];
                match runtime::run_verify_cli(&cli_args, &cwd, timeout).await {
                    Ok(r) if r.exit_code == 0 => {
                        let mut out = ToolOutput::ok(r.stdout.trim());
                        if let Ok(bytes) = std::fs::read(&dst_path) {
                            crate::session::checkpoint::after_change(&dst_path, &bytes);
                            self.files.record(&dst_path);
                            let disp = dst_path.display().to_string();
                            out = out.with_change(FileChange {
                                before: existed.then(|| format!("[existing binary file: {disp}]")),
                                after: "[OOXML document repacked]".into(),
                                path: disp,
                            });
                        }
                        out
                    }
                    Ok(r) => ToolOutput::error(format!("pack failed: {}", r.stderr.trim())),
                    Err(e) => ToolOutput::error(format!("pack failed: {e:#}")),
                }
            }
            other => ToolOutput::error(format!("unknown office action `{other}`")),
        }
    }
}

/// Map an Office extension (or explicit format name) to a rollout format.
fn rollout_format(
    path: Option<&str>,
    explicit: Option<&str>,
) -> Option<harness_workspace::documents::DocumentFormat> {
    use harness_workspace::documents::DocumentFormat;
    let name = explicit
        .map(str::to_ascii_lowercase)
        .or_else(|| path.and_then(|path| path.rsplit('.').next().map(str::to_ascii_lowercase)))?;
    match name.as_str() {
        "pptx" | "ppt" | "slides" => Some(DocumentFormat::Pptx),
        "xlsx" | "xls" | "sheets" => Some(DocumentFormat::Xlsx),
        "docx" | "doc" | "word" => Some(DocumentFormat::Docx),
        _ => None,
    }
}

/// P5 rollout gate for the authoring tool. Returns an error message when the
/// switch disables the requested capability for the target format.
fn office_switch_block(action: &str, path: Option<&str>, format: Option<&str>) -> Option<String> {
    use harness_workspace::documents::rollout::{Capability, OfficeSwitches, SwitchState};
    let capability = match action {
        "run" | "pack" => Capability::Edit,
        "verify" => Capability::Audit,
        "render" => Capability::Preview,
        "unpack" | "guide" | "status" | "setup" | "install_skills" | "manifest" => return None,
        _ => return None,
    };
    let format = rollout_format(path, format)?;
    let switches = OfficeSwitches::from_env();
    // Create is separately gated for new-file outputs.
    if matches!(action, "run" | "pack") {
        let create = switches.state(format, Capability::Create);
        // Only refuse create when the output path does not yet exist and the
        // format's create switch is disabled.
        if matches!(create.state, SwitchState::Disabled)
            && path.is_some_and(|p| !PathBuf::from(workdir::resolve(p)).exists())
        {
            return Some(format!(
                "office {action} 被开关停用：{} 新建/生成未启用（{}）",
                create.format, create.reason
            ));
        }
    }
    let switch = switches.state(format, capability);
    match switch.state {
        SwitchState::Disabled => Some(format!(
            "office {action} 被开关停用：{} {} 已停用（{}）",
            switch.format, switch.capability, switch.reason
        )),
        _ => None,
    }
}

/// CLI subcommand: `harness office <status|setup|install-skills|verify <file>>`
pub async fn manage(args: &[String]) -> Result<Vec<String>> {
    let sub = args.first().map(String::as_str).unwrap_or("help");
    match sub {
        "status" => {
            let val = runtime::probe_status().await?;
            Ok(vec![serde_json::to_string_pretty(&val)?])
        }
        "manifest" => {
            let val = runtime::kit_manifest();
            Ok(vec![serde_json::to_string_pretty(&val)?])
        }
        "setup" => {
            let val = runtime::setup_runtime(true, true).await?;
            Ok(vec![serde_json::to_string_pretty(&val)?])
        }
        "install-skills" => {
            let project = args.iter().any(|a| a == "--project");
            let paths = runtime::install_skills(project)?;
            let mut lines = vec!["Installed Office skills:".to_string()];
            lines.extend(paths.into_iter().map(|p| format!("  {}", p.display())));
            Ok(lines)
        }
        "slides" => {
            if args.len() != 3 || !args[2].to_ascii_lowercase().ends_with(".pptx") {
                bail!("usage: harness office slides <deck.json> <new.pptx>");
            }
            let kit = runtime::ensure_kit()?;
            let worker = kit.join("harness_office/slides.cjs");
            let result = runtime::exec_with_timeout(
                &runtime::resolve_node()?,
                [worker.as_os_str(), std::ffi::OsStr::new("create"), args[1].as_ref(), args[2].as_ref()],
                None, &[], Duration::from_secs(90),
            ).await?;
            if result.exit_code != 0 { bail!("{}", result.stderr.trim()); }
            Ok(vec![result.stdout])
        }
        "diagnose" => {
            let Some(file) = args.get(1) else {
                bail!("usage: harness office diagnose <file.pptx> [--revision <sha256>]");
            };
            let bytes = std::fs::read(file)?;
            let revision = args
                .iter()
                .position(|a| a == "--revision")
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_else(|| {
                    use sha2::Digest;
                    format!("{:x}", sha2::Sha256::digest(&bytes))
                });
            let report = runtime::diagnose_slides(
                bytes,
                serde_json::json!({ "revision": revision }),
                None,
            )
            .await?;
            Ok(vec![serde_json::to_string_pretty(&report)?])
        }
        "verify" => {
            let Some(file) = args.get(1) else {
                bail!("usage: harness office verify <file> [--no-recalc] [--no-render]");
            };
            let cwd = std::env::current_dir()?;
            let mut cli_args = vec!["verify".to_string(), file.clone()];
            let is_xlsx = file.to_ascii_lowercase().ends_with(".xlsx");
            if is_xlsx && !args.iter().any(|a| a == "--no-recalc") {
                cli_args.push("--recalc".into());
            }
            if args.iter().any(|a| a == "--no-render") {
                cli_args.push("--no-render".into());
            }
            let r = runtime::run_verify_cli(&cli_args, &cwd, Duration::from_secs(180)).await?;
            if r.exit_code != 0 && r.stdout.trim().is_empty() {
                bail!("office verify failed: {}", r.stderr.trim());
            }
            Ok(vec![r.stdout.trim().to_string()])
        }
        "help" | "-h" | "--help" => Ok(vec![
            "Usage: harness office <command>".into(),
            "".into(),
            "Commands:".into(),
            "  status                Inspect Python/Node Office packages and LibreOffice/Poppler".into(),
            "  setup                 Provision isolated ~/.harness/office Python venv & Node packages".into(),
            "  install-skills        Install docx/pptx/xlsx/pdf SKILL.md into ~/.harness/skills (--project for ./.harness/skills)".into(),
            "  slides <deck.json> <new.pptx>  Build and audit a native GenOffice deck (outline/stage checks + review repairs)".into(),
            "  diagnose <file.pptx>  Version-bound slide diagnosis (findings, structure, font status)".into(),
            "  verify <file>         Validate OOXML/formulas/geometry and render QA contact sheets".into(),
            "".into(),
            "MCP server:".into(),
            "  harness office-mcp    Run the stdio MCP server exposing all Office authoring & QA tools".into(),
        ]),
        other => bail!("unknown `harness office` subcommand `{other}` (run `harness office help`)"),
    }
}

#[test]
fn ephemeral_preview_paths_are_not_advertised() {
    let mut parsed = json!({
        "ok": true,
        "render": {
            "rendered": true,
            "page_count": 2,
            "page_images": ["/tmp/harness-office-qa-x/page-1.png", "/tmp/harness-office-qa-x/page-2.png"],
            "contact_sheets": ["/tmp/harness-office-qa-x/contact_sheet_01.png"]
        }
    });
    scrub_ephemeral_previews(&mut parsed, "verify", 1, 1);
    assert!(parsed["render"].get("page_images").is_none());
    assert!(parsed["render"].get("contact_sheets").is_none());
    assert_eq!(parsed["render"]["previews"], json!(1));
    assert_eq!(parsed["preview_count"], json!(1));
    assert!(
        parsed["preview_notice"]
            .as_str()
            .unwrap()
            .contains("showMedia")
    );
    assert!(!parsed.to_string().contains("harness-office-qa-x"));
}

#[test]
fn office_previews_require_an_explicit_request() {
    for (v, expected) in [
        (json!({"action":"verify"}), false),
        (json!({"action":"verify","pages":[]}), false),
        (json!({"action":"verify","pages":[1]}), true),
        (json!({"action":"verify","pages":[1],"render":false}), false),
        (json!({"action":"verify","render":true}), true),
        (json!({"action":"render"}), true),
    ] {
        assert_eq!(
            serde_json::from_value::<Input>(v).unwrap().wants_preview(),
            expected
        );
    }
}
