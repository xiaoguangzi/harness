//! Per-format, per-backend capability table.
//!
//! One editing session uses exactly one write backend (`rust` = existing
//! in-process OOXML path, `node` = restricted GenOffice engine). The table is
//! shared by the web UI (`inspect`) and the agent tools so unsupported
//! actions are rejected explicitly instead of silently falling back to a
//! different writer.

use super::rollout::{self, Capability, EffectiveSwitch, OfficeSwitches, SwitchState};
use super::{DocumentFormat, DocumentId};
use serde::{Deserialize, Serialize};

/// P5 rollout summary attached to every capability table. The UI and admin
/// API read these flags directly so a switch change affects capability
/// negotiation (not just button visibility).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct EffectiveSwitches {
    /// Per-capability switch state + source + admin-readable reason.
    pub items: Vec<EffectiveSwitch>,
    pub read: bool,
    pub preview: bool,
    pub edit: bool,
    pub writeback: bool,
    pub audit: bool,
    pub create: bool,
    /// Backend a new session would default to under current switches.
    pub write_backend_default: WriteBackend,
    pub backend_reason: Option<String>,
    /// Whether the restricted Node write-back is usable for this session now
    /// (writeback enabled, or internal trial + session opted in).
    pub node_write_enabled: bool,
    /// Whether a caller may explicitly opt into the Node writer (enabled or
    /// internal trial). UI shows the opt-in control only when true.
    pub node_write_selectable: bool,
    /// Admin-readable reason for the Node write-back availability/selectability.
    pub node_write_reason: Option<String>,
    pub legacy_write_enabled: bool,
    /// True when a rollback path to the legacy Rust writer is allowed by switches.
    pub rollback_available: bool,
    pub rollback_reason: Option<String>,
    pub trial: bool,
    pub read_only_reason: Option<ReadOnlyReason>,
    pub notes: Vec<String>,
}

impl EffectiveSwitches {
    /// Build the effective rollout summary. `trial` means the caller explicitly
    /// opted into internal-trial capabilities (locked Node session).
    pub fn from_switches(format: DocumentFormat, trial: bool, switches: &OfficeSwitches) -> Self {
        Self::from_switches_with_runtime(format, trial, switches, true)
    }

    /// Like `from_switches`, but knows whether the restricted Node runtime is
    /// present on this machine. When `writeback=enabled` yet Node is missing,
    /// the default backend degrades safely to the legacy Rust path.
    pub fn from_switches_with_runtime(
        format: DocumentFormat,
        trial: bool,
        switches: &OfficeSwitches,
        node_runtime_available: bool,
    ) -> Self {
        let items: Vec<EffectiveSwitch> = Capability::ALL
            .iter()
            .map(|capability| switches.state(format, *capability))
            .collect();
        let edit = switches.legacy_write_allowed(format).0;
        let node = switches.node_write_allowed(format, trial);
        let node_selectable = switches.node_write_allowed(format, true);
        let legacy = switches.legacy_write_allowed(format);
        let read = switches.read_allowed(format);
        let preview = switches.preview_allowed(format);
        let audit = switches.audit_allowed(format);
        let create = switches.create_allowed(format);
        let (mut default_backend, mut backend_reason) = switches.default_backend(format, true);
        if default_backend == WriteBackend::Node && !node_runtime_available {
            default_backend = WriteBackend::Rust;
            backend_reason = Some(format!(
                "{} 写回已启用但受限 Node 运行时缺失，已安全降级为旧 Rust 路径",
                rollout::format_name(format)
            ));
        }
        let rollback_available = format.is_office() && legacy.0;
        let rollback_reason = if !format.is_office() {
            Some("非 Office 格式没有可回滚的写入后端".into())
        } else if !legacy.0 {
            Some("旧 Rust 写入后端已停用，无法回滚到旧路径".into())
        } else {
            Some("可回滚到旧 Rust 写入后端：切换前固化当前草稿、验证可读后重开会话；活跃会话（已有修改或待确认候选）中禁止切换".into())
        };
        let read_only_reason = switches.read_only_reason(format);
        let mut notes = Vec::new();
        if !legacy.0 {
            notes.push("编辑/写回已停用：只保留只读查看与只读导出".into());
        }
        if !read {
            notes.push("读取已被开关停用".into());
        }
        if matches!(
            switches.state(format, Capability::Writeback).state,
            SwitchState::Trial
        ) {
            notes.push("写回处于内部试用：需显式选择受限 Node 后端，默认保留旧 Rust 路径".into());
        }
        EffectiveSwitches {
            items,
            read,
            preview,
            edit,
            writeback: node.0,
            audit,
            create,
            write_backend_default: default_backend,
            backend_reason,
            node_write_enabled: node.0,
            node_write_selectable: node_selectable.0,
            node_write_reason: node.1.clone(),
            legacy_write_enabled: legacy.0,
            rollback_available,
            rollback_reason,
            trial,
            read_only_reason,
            notes,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum WriteBackend {
    /// Existing Rust OOXML path (default).
    #[default]
    Rust,
    /// Restricted Node/GenOffice engine (PPT allow-listed actions).
    Node,
}

impl WriteBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Node => "node",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnsupportedOp {
    pub op: String,
    pub backend: WriteBackend,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Capabilities {
    pub format: DocumentFormat,
    pub backend: WriteBackend,
    /// Operation names allowed through the transaction/selection protocol.
    pub allowed_ops: Vec<String>,
    /// Operation names known to the protocol but unsupported on this backend
    /// (or blocked by a P5 rollout switch; the reason says which).
    pub unsupported_ops: Vec<UnsupportedOp>,
    /// P5 rollout summary (defaults to the safe matrix when built without a
    /// switch store).
    #[serde(default)]
    pub switches: Option<EffectiveSwitches>,
}

/// All operation names known to the transaction protocol.
pub const ALL_OPS: &[&str] = &[
    "set_text",
    "set_shape_bounds",
    "set_cell",
    "set_formula",
    "apply_cells",
    "insert_paragraph",
    "delete_paragraph",
    "set_paragraph_style",
    "set_run_format",
    "set_table_cell",
    "replace_text_range",
    "format_text_range",
    "replace_paragraph_runs",
    "merge_paragraphs",
    "set_image_size",
    "split_paragraph",
    "replace_table_cell_runs",
    "table_edit",
    "table_insert_row",
    "table_insert_column",
    "table_delete_row",
    "table_delete_column",
    "replace_paragraph_list",
    "replace_text",
    "replace_office_blocks",
    "set_transform",
    "set_font",
    "reorder_element",
    "add_element",
    "duplicate_slide",
    "delete_slide",
    "add_blank_slide",
    "move_slide",
];

pub fn capabilities(format: DocumentFormat, backend: WriteBackend) -> Capabilities {
    capabilities_with(format, backend, None, false)
}

/// Capability table filtered by P5 rollout switches. When the format's edit
/// switch is disabled, or the selected backend is not allowed by switches,
/// no op is allowed and the switch reason is reported in unsupported_ops.
pub fn capabilities_with(
    format: DocumentFormat,
    backend: WriteBackend,
    switches: Option<&OfficeSwitches>,
    trial: bool,
) -> Capabilities {
    let mut allowed = Vec::new();
    let mut unsupported = Vec::new();
    let mut rollout = None;
    if let Some(switches) = switches {
        let effective = EffectiveSwitches::from_switches(format, trial, switches);
        let blocked = match backend {
            WriteBackend::Rust => !effective.legacy_write_enabled,
            WriteBackend::Node => !effective.node_write_enabled,
        };
        if format.is_office() {
            for op in ALL_OPS {
                let base = support(format, backend, op);
                let reason = if let Err(reason) = base {
                    Some(reason.to_string())
                } else if blocked {
                    Some(match backend {
                        WriteBackend::Rust => format!(
                            "{} 编辑/写回已被开关停用（{}）",
                            rollout::format_name(format),
                            effective.backend_reason.clone().unwrap_or_default()
                        ),
                        WriteBackend::Node => format!(
                            "{} 受限 Node 写回未启用（{}）",
                            rollout::format_name(format),
                            effective.backend_reason.clone().unwrap_or_default()
                        ),
                    })
                } else {
                    None
                };
                match reason {
                    None => allowed.push((*op).to_string()),
                    Some(reason) => unsupported.push(UnsupportedOp {
                        op: (*op).to_string(),
                        backend,
                        reason,
                    }),
                }
            }
        } else {
            for op in ALL_OPS {
                match support(format, backend, op) {
                    Ok(()) => allowed.push((*op).to_string()),
                    Err(reason) => unsupported.push(UnsupportedOp {
                        op: (*op).to_string(),
                        backend,
                        reason: reason.to_string(),
                    }),
                }
            }
        }
        rollout = Some(effective);
    } else {
        for op in ALL_OPS {
            match support(format, backend, op) {
                Ok(()) => allowed.push((*op).to_string()),
                Err(reason) => unsupported.push(UnsupportedOp {
                    op: (*op).to_string(),
                    backend,
                    reason: reason.to_string(),
                }),
            }
        }
    }
    Capabilities {
        format,
        backend,
        allowed_ops: allowed,
        unsupported_ops: unsupported,
        switches: rollout,
    }
}

/// Returns Ok(()) when `op` is supported by `backend` for `format`.
pub fn support(
    format: DocumentFormat,
    backend: WriteBackend,
    op: &str,
) -> Result<(), &'static str> {
    match (format, backend, op) {
        (DocumentFormat::Text, WriteBackend::Rust, "replace_text") => Ok(()),
        (DocumentFormat::Text, WriteBackend::Node, _) => Err("受限 Node 引擎不支持文本文件"),
        (DocumentFormat::Text, WriteBackend::Rust, _) => Err("该操作不适用于文本文件"),

        (DocumentFormat::Pptx, WriteBackend::Rust, "set_text") => Ok(()),
        (DocumentFormat::Pptx, WriteBackend::Rust, "set_shape_bounds") => Ok(()),
        (DocumentFormat::Pptx, WriteBackend::Rust, "replace_office_blocks") => Ok(()),
        (DocumentFormat::Pptx, WriteBackend::Rust, _) => Err("该操作不适用于 PPTX"),

        // Restricted Node engine: allow-listed PPT actions, each dryRun/precheck ->
        // atomic copy -> savePptx -> reopen verification, then Rust validation.
        (DocumentFormat::Pptx, WriteBackend::Node, "set_text")
        | (DocumentFormat::Pptx, WriteBackend::Node, "set_transform")
        | (DocumentFormat::Pptx, WriteBackend::Node, "set_font")
        | (DocumentFormat::Pptx, WriteBackend::Node, "reorder_element")
        | (DocumentFormat::Pptx, WriteBackend::Node, "add_element")
        | (DocumentFormat::Pptx, WriteBackend::Node, "duplicate_slide")
        | (DocumentFormat::Pptx, WriteBackend::Node, "delete_slide")
        | (DocumentFormat::Pptx, WriteBackend::Node, "add_blank_slide")
        | (DocumentFormat::Pptx, WriteBackend::Node, "move_slide") => Ok(()),
        (DocumentFormat::Pptx, WriteBackend::Node, _) => Err("受限 Node 引擎未开放该 PPT 动作"),

        (DocumentFormat::Xlsx, WriteBackend::Rust, "set_cell") => Ok(()),
        (DocumentFormat::Xlsx, WriteBackend::Rust, "set_formula") => Ok(()),
        (DocumentFormat::Xlsx, WriteBackend::Rust, "replace_office_blocks") => Ok(()),
        (DocumentFormat::Xlsx, WriteBackend::Rust, _) => Err("该操作不适用于 XLSX（Rust 后端）"),
        // Restricted Node engine: byte-level xlsx-gateway (P3). Every op is a
        // full-range precheck -> gateway candidate -> Rust independent
        // validation/commit; unsupported targets are rejected, never rewritten
        // by another writer.
        (DocumentFormat::Xlsx, WriteBackend::Node, "set_cell")
        | (DocumentFormat::Xlsx, WriteBackend::Node, "set_formula")
        | (DocumentFormat::Xlsx, WriteBackend::Node, "apply_cells") => Ok(()),
        (DocumentFormat::Xlsx, WriteBackend::Node, "replace_office_blocks") => {
            Err("受限 Node 引擎只接受结构化单元格动作，不接受整块替换")
        }
        (DocumentFormat::Xlsx, WriteBackend::Node, _) => Err("受限 Node 引擎未开放该 XLSX 动作"),

        (DocumentFormat::Docx, WriteBackend::Rust, "insert_paragraph")
        | (DocumentFormat::Docx, WriteBackend::Rust, "delete_paragraph")
        | (DocumentFormat::Docx, WriteBackend::Rust, "set_paragraph_style")
        | (DocumentFormat::Docx, WriteBackend::Rust, "set_run_format")
        | (DocumentFormat::Docx, WriteBackend::Rust, "set_table_cell")
        | (DocumentFormat::Docx, WriteBackend::Rust, "replace_office_blocks") => Ok(()),
        (DocumentFormat::Docx, WriteBackend::Rust, _) => Err("该操作不适用于 DOCX"),
        // Restricted Node engine (P4): docx-engine with a complete ordered
        // SaveBlock plan; every candidate is independently verified in Rust.
        (DocumentFormat::Docx, WriteBackend::Node, "insert_paragraph")
        | (DocumentFormat::Docx, WriteBackend::Node, "delete_paragraph")
        | (DocumentFormat::Docx, WriteBackend::Node, "set_paragraph_style")
        | (DocumentFormat::Docx, WriteBackend::Node, "set_run_format")
        | (DocumentFormat::Docx, WriteBackend::Node, "set_table_cell")
        | (DocumentFormat::Docx, WriteBackend::Node, "replace_text_range")
        | (DocumentFormat::Docx, WriteBackend::Node, "format_text_range")
        | (DocumentFormat::Docx, WriteBackend::Node, "replace_paragraph_runs")
        | (DocumentFormat::Docx, WriteBackend::Node, "merge_paragraphs")
        | (DocumentFormat::Docx, WriteBackend::Node, "set_image_size")
        | (DocumentFormat::Docx, WriteBackend::Node, "split_paragraph")
        | (DocumentFormat::Docx, WriteBackend::Node, "replace_table_cell_runs")
        | (DocumentFormat::Docx, WriteBackend::Node, "table_insert_row")
        | (DocumentFormat::Docx, WriteBackend::Node, "table_insert_column")
        | (DocumentFormat::Docx, WriteBackend::Node, "table_delete_row")
        | (DocumentFormat::Docx, WriteBackend::Node, "table_delete_column")
        | (DocumentFormat::Docx, WriteBackend::Node, "replace_paragraph_list")
        | (DocumentFormat::Docx, WriteBackend::Node, "table_edit") => Ok(()),
        (DocumentFormat::Docx, WriteBackend::Node, "replace_office_blocks") => {
            Err("受限 Node 引擎只接受结构化 DOCX 动作，不接受整块替换")
        }
        (DocumentFormat::Docx, WriteBackend::Node, _) => Err("受限 Node 引擎未开放该 DOCX 动作"),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReadOnlyReason {
    pub code: String,
    pub message: String,
}

impl ReadOnlyReason {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// Format-level read-only reason (unsupported extension).
pub fn format_read_only_reason(path: &str) -> Option<ReadOnlyReason> {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "docm" | "xlsm" | "pptm" | "odt" | "ods" | "odp"
    )
    .then(|| {
        ReadOnlyReason::new(
            "unsupported_format",
            format!("{ext} 仅支持只读预览，不能进入可写文档会话"),
        )
    })
}

/// Stable document id helper for callers that only have a workspace path.
pub fn document_id(workspace_id: &str, path: &str) -> Option<String> {
    DocumentId::derive(workspace_id, path).ok().map(|id| id.0)
}
