//! Standard JSON-RPC 2.0 MCP stdio server (`harness office-mcp`).
//!
//! Exposes Harness's Office authoring, recalculation, validation, and visual QA
//! engine over MCP so Harness, Claude Code, Codex, or any MCP client can plug in
//! via `{"command": "harness", "args": ["office-mcp"]}`.

use std::io::{self, BufRead, Write};

use anyhow::Result;
use harness_core::tools::office_author::OfficeTool;
use harness_core::tools::{FileTracker, Tool};
use serde_json::{Value, json};

fn tool_definitions() -> Value {
    json!([
        {
            "name": "office_guide",
            "description": "Load the expert authoring, typography, CJK-font, formula, and QA playbook for docx, pptx, xlsx, or pdf.",
            "inputSchema": {
                "type": "object",
                "required": ["format"],
                "properties": {
                    "format": {"type": "string", "enum": ["docx", "pptx", "xlsx", "pdf"]}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "office_status",
            "description": "Inspect the managed Office Python/Node runtime, installed packages, LibreOffice, Poppler, and Chrome availability.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "office_setup",
            "description": "Provision the isolated ~/.harness/office Python venv and Node packages (python-docx, python-pptx, openpyxl, reportlab, pypdf, pptxgenjs, docx, exceljs).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "install_python": {"type": "boolean"},
                    "install_node": {"type": "boolean"}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "office_run",
            "description": "Run a Python or Node ESM Office authoring script in the managed runtime with harness_office helpers preconfigured.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "runtime": {"type": "string", "enum": ["python", "node"]},
                    "code": {"type": "string"},
                    "script_path": {"type": "string"},
                    "output_path": {"type": "string"},
                    "timeout_ms": {"type": "integer"}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "office_verify",
            "description": "Validate OOXML integrity, recalculate Excel formulas via LibreOffice (zero-error scan), audit PPTX/DOCX/PDF layout & CJK fonts, and optionally return previews with render=true or explicit pages.",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": {"type": "string"},
                    "recalc": {"type": "boolean"},
                    "render": {"type": "boolean"},
                    "dpi": {"type": "integer"},
                    "pages": {"type": "array", "items": {"type": "integer"}}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "office_render",
            "description": "Render specific pages or slides of a docx/pptx/xlsx/pdf to images for visual inspection.",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": {"type": "string"},
                    "dpi": {"type": "integer"},
                    "pages": {"type": "array", "items": {"type": "integer"}}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "office_unpack",
            "description": "Unpack an OOXML document (.docx/.pptx/.xlsx) into pretty-printed XML files for surgical edits, comments, or tracked changes.",
            "inputSchema": {
                "type": "object",
                "required": ["path", "output_dir"],
                "properties": {
                    "path": {"type": "string"},
                    "output_dir": {"type": "string"}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "office_pack",
            "description": "Validate XML well-formedness and repack an unpacked OOXML directory into .docx/.pptx/.xlsx.",
            "inputSchema": {
                "type": "object",
                "required": ["input_dir", "output_path"],
                "properties": {
                    "input_dir": {"type": "string"},
                    "output_path": {"type": "string"}
                },
                "additionalProperties": false
            }
        }
    ])
}

fn map_mcp_call(name: &str, mut args: Value) -> Option<Value> {
    let action = match name {
        "office_guide" => "guide",
        "office_status" => "status",
        "office_setup" => "setup",
        "office_run" => "run",
        "office_verify" => "verify",
        "office_render" => "render",
        "office_unpack" => "unpack",
        "office_pack" => "pack",
        _ => return None,
    };
    let obj = args.as_object_mut()?;
    obj.insert("action".into(), Value::String(action.into()));
    Some(args)
}

pub async fn serve_stdio() -> Result<()> {
    let tool = OfficeTool::new(FileTracker::default(), true);
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":format!("parse error: {e}")}});
                writeln!(stdout, "{err}")?;
                stdout.flush()?;
                continue;
            }
        };
        let id = msg.get("id").cloned();
        let method = msg["method"].as_str().unwrap_or("");

        // Notifications have no `id` and expect no reply.
        if id.is_none() {
            continue;
        }
        let id = id.unwrap();

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2024-11-05"),
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "harness-office", "version": env!("CARGO_PKG_VERSION")}
                }
            }),
            "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {"tools": tool_definitions()}
            }),
            "tools/call" => {
                let name = msg["params"]["name"].as_str().unwrap_or("");
                let args = msg["params"]
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match map_mcp_call(name, args) {
                    Some(mapped) => {
                        let out = tool.run(mapped).await;
                        let mut content = vec![json!({"type": "text", "text": out.content})];
                        for img in out.images {
                            if img["type"] == "image"
                                && let (Some(data), Some(mime)) = (
                                    img["source"]["data"].as_str(),
                                    img["source"]["media_type"].as_str(),
                                )
                            {
                                content.push(json!({
                                    "type": "image",
                                    "data": data,
                                    "mimeType": mime
                                }));
                            }
                        }
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": content,
                                "isError": out.is_error
                            }
                        })
                    }
                    None => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32601, "message": format!("Unknown tool: {name}")}
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("Method not found: {method}")}
            }),
        };

        writeln!(stdout, "{response}")?;
        stdout.flush()?;
    }
    Ok(())
}
