//! P5 rollout switches: per-format, per-capability enable / disabled /
//! internal-trial states.
//!
//! Resolution order (highest wins), re-read on every check so an env change or
//! config edit takes effect without restarting the server:
//!
//! 1. `HARNESS_OFFICE_SWITCHES` — JSON object (or path to a JSON file)
//!    `{"pptx":{"writeback":"enabled"},"xlsx":{"edit":"disabled"}}`
//! 2. `HARNESS_OFFICE_SWITCH_<FORMAT>_<CAP>` — e.g.
//!    `HARNESS_OFFICE_SWITCH_PPTX_WRITEBACK=enabled`
//! 3. `HARNESS_OFFICE_CAPABILITIES` — inline JSON or path to a JSON file
//! 4. `~/.harness/office-capabilities.json` (or the store-configured file)
//!
//! Capabilities: `read`, `preview`, `edit`, `writeback`, `audit`, `create`.
//! States: `enabled` (启用), `disabled` (停用), `trial` (内部试用).
//!
//! Safe defaults:
//! * `read`, `preview`, `edit`, `audit`, `create` are **enabled** (existing
//!   behavior; the legacy Rust writer stays available unless `edit` is
//!   disabled).
//! * `writeback` — the second-phase restricted Node write-back path — defaults
//!   to **internal trial**: it is never selected automatically and is only
//!   usable after an explicit per-session opt-in (`POST .../backend
//!   {"backend":"node"}` or `trial: true`). Setting it `enabled` makes it the
//!   default writer for new sessions when the runtime is available; setting it
//!   `disabled` refuses the Node path while keeping the legacy Rust path.
//! * `edit = disabled` turns a format read-only (read-only viewing and
//!   read-only export stay available). `read = disabled` refuses all reads.
//!
//! Unknown formats, capabilities and states are ignored (fail closed to the
//! default) and reported in `faults`. Every effective switch carries a
//! human-readable source + reason for the admin read-only API and UI.

use super::capabilities::WriteBackend;
use super::{DocError, DocumentFormat};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Read,
    Preview,
    Edit,
    Writeback,
    Audit,
    Create,
    #[default]
    #[serde(other)]
    Unknown,
}

impl Capability {
    pub const ALL: &'static [Capability] = &[
        Capability::Read,
        Capability::Preview,
        Capability::Edit,
        Capability::Writeback,
        Capability::Audit,
        Capability::Create,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Preview => "preview",
            Self::Edit => "edit",
            Self::Writeback => "writeback",
            Self::Audit => "audit",
            Self::Create => "create",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "read" => Some(Self::Read),
            "preview" => Some(Self::Preview),
            "edit" => Some(Self::Edit),
            "writeback" | "write_back" => Some(Self::Writeback),
            "audit" => Some(Self::Audit),
            "create" => Some(Self::Create),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Read => "读取",
            Self::Preview => "预览",
            Self::Edit => "编辑",
            Self::Writeback => "写回",
            Self::Audit => "诊断/校核",
            Self::Create => "新建/生成",
            Self::Unknown => "未知",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SwitchState {
    #[default]
    Enabled,
    Disabled,
    /// Internal trial: the capability is available only to callers that opt
    /// in explicitly (per-session backend lock or `trial: true`), never as the
    /// automatic default.
    Trial,
}

impl SwitchState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::Trial => "trial",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "enabled" | "enable" | "on" | "启用" => Some(Self::Enabled),
            "disabled" | "disable" | "off" | "停用" => Some(Self::Disabled),
            "trial" | "internal" | "内部试用" => Some(Self::Trial),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Enabled => "已启用",
            Self::Disabled => "已停用",
            Self::Trial => "内部试用",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct EffectiveSwitch {
    pub format: String,
    pub capability: String,
    pub state: SwitchState,
    pub label: String,
    pub source: String,
    /// Admin-readable reason, e.g. `环境变量 HARNESS_OFFICE_SWITCH_PPTX_WRITEBACK=disabled`.
    pub reason: String,
    /// True when this row is the safe default (writeback internal trial).
    pub default_safe: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct EffectiveMatrix {
    pub formats: Vec<FormatSwitches>,
    pub config_file: String,
    pub sources: Vec<String>,
    pub faults: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FormatSwitches {
    pub format: String,
    pub supported: bool,
    pub capabilities: Vec<EffectiveSwitch>,
}

impl FormatSwitches {
    pub fn get(&self, capability: &str) -> Option<&EffectiveSwitch> {
        self.capabilities
            .iter()
            .find(|item| item.capability == capability)
    }
}

#[derive(Clone, Debug)]
pub struct OfficeSwitches {
    /// Persistent config file (defaults to `~/.harness/office-capabilities.json`).
    pub config_file: PathBuf,
}

fn office_formats() -> [(&'static str, DocumentFormat); 3] {
    [
        ("pptx", DocumentFormat::Pptx),
        ("xlsx", DocumentFormat::Xlsx),
        ("docx", DocumentFormat::Docx),
    ]
}

pub fn format_name(format: DocumentFormat) -> &'static str {
    match format {
        DocumentFormat::Pptx => "pptx",
        DocumentFormat::Xlsx => "xlsx",
        DocumentFormat::Docx => "docx",
        _ => "text",
    }
}

pub fn format_key(format: DocumentFormat) -> Option<&'static str> {
    match format {
        DocumentFormat::Pptx | DocumentFormat::Xlsx | DocumentFormat::Docx => {
            Some(format_name(format))
        }
        _ => None,
    }
}

/// Safe default per capability.
fn default_state(format: DocumentFormat, capability: Capability) -> (SwitchState, bool, String) {
    let _ = format;
    match capability {
        Capability::Writeback => (
            SwitchState::Trial,
            true,
            "默认安全（内部试用）：不自动使用新写入器；显式选择受限 Node 后端时才启用，默认保留旧 Rust 路径"
                .into(),
        ),
        Capability::Edit => (
            SwitchState::Enabled,
            false,
            "默认启用旧 Rust 编辑/保存路径；设为 disabled 后该格式只读（只读导出保留）".into(),
        ),
        Capability::Read => (SwitchState::Enabled, false, "默认启用读取".into()),
        Capability::Preview => (SwitchState::Enabled, false, "默认启用预览".into()),
        Capability::Audit => (SwitchState::Enabled, false, "默认启用诊断/校核".into()),
        Capability::Create => (SwitchState::Enabled, false, "默认启用新建/生成".into()),
        Capability::Unknown => (SwitchState::Disabled, true, "未知能力默认关闭".into()),
    }
}

fn env_key(format: DocumentFormat, capability: Capability) -> String {
    format!(
        "HARNESS_OFFICE_SWITCH_{}_{}",
        format_name(format).to_ascii_uppercase(),
        capability.as_str().to_ascii_uppercase()
    )
}

fn validate_switch_map(
    value: &serde_json::Value,
    source: &str,
    out: &mut BTreeMap<(String, String), (SwitchState, String)>,
    faults: &mut Vec<String>,
) {
    let Some(object) = value.as_object() else {
        faults.push(format!("{source}: 顶层必须是 JSON 对象"));
        return;
    };
    for (format, caps) in object {
        let format = format.trim().to_ascii_lowercase();
        if !matches!(format.as_str(), "pptx" | "xlsx" | "docx") {
            faults.push(format!("{source}: 忽略未知格式 {format}"));
            continue;
        }
        let Some(caps) = caps.as_object() else {
            faults.push(format!("{source}.{format}: 必须是对象"));
            continue;
        };
        for (cap, state) in caps {
            let Some(capability) = Capability::parse(cap) else {
                faults.push(format!("{source}.{format}: 忽略未知能力 {cap}"));
                continue;
            };
            let parsed = match state {
                serde_json::Value::String(text) => SwitchState::parse(text),
                serde_json::Value::Bool(true) => Some(SwitchState::Enabled),
                serde_json::Value::Bool(false) => Some(SwitchState::Disabled),
                other => {
                    faults.push(format!(
                        "{source}.{format}.{cap}: 值 {other} 不是 enabled/disabled/trial"
                    ));
                    None
                }
            };
            let Some(parsed) = parsed else {
                if let serde_json::Value::String(_) = state {
                    faults.push(format!(
                        "{source}.{format}.{cap}: 未知状态 {}（可用 enabled/disabled/trial）",
                        state.as_str().unwrap_or_default()
                    ));
                }
                continue;
            };
            out.insert(
                (format.clone(), capability.as_str().to_string()),
                (
                    parsed,
                    format!("{source} 指定 {}.{}={}", format, cap, parsed.as_str()),
                ),
            );
        }
    }
}

fn read_config_file(
    path: &Path,
    source_label: &str,
    out: &mut BTreeMap<(String, String), (SwitchState, String)>,
    faults: &mut Vec<String>,
) {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            if text.trim().is_empty() {
                return;
            }
            match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(value) => validate_switch_map(
                    &value,
                    &format!("{source_label} {}", path.display()),
                    out,
                    faults,
                ),
                Err(error) => faults.push(format!(
                    "{source_label} {} 不是合法 JSON: {error}",
                    path.display()
                )),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => faults.push(format!(
            "无法读取 {source_label} {}: {error}",
            path.display()
        )),
    }
}

fn configured_overrides(
    config_file: Option<&Path>,
) -> (
    BTreeMap<(String, String), (SwitchState, String)>,
    Vec<String>,
    Vec<String>,
) {
    let mut map: BTreeMap<(String, String), (SwitchState, String)> = BTreeMap::new();
    let mut faults: Vec<String> = Vec::new();
    let mut sources: Vec<String> = Vec::new();

    // Lowest precedence: per-install config file.
    if let Some(config_file) = config_file {
        read_config_file(config_file, "配置文件", &mut map, &mut faults);
    }

    // HARNESS_OFFICE_CAPABILITIES: inline JSON or a path to a file.
    if let Ok(value) = std::env::var("HARNESS_OFFICE_CAPABILITIES") {
        let value = value.trim();
        if !value.is_empty() {
            sources.push("HARNESS_OFFICE_CAPABILITIES".into());
            match serde_json::from_str::<serde_json::Value>(value) {
                Ok(json) => {
                    validate_switch_map(&json, "HARNESS_OFFICE_CAPABILITIES", &mut map, &mut faults)
                }
                Err(_) => read_config_file(
                    Path::new(value),
                    "HARNESS_OFFICE_CAPABILITIES",
                    &mut map,
                    &mut faults,
                ),
            }
        }
    }

    // Per-format env vars.
    for (_, format) in office_formats() {
        for capability in Capability::ALL {
            let key = env_key(format, *capability);
            if let Ok(value) = std::env::var(&key) {
                let value = value.trim();
                if value.is_empty() {
                    continue;
                }
                match SwitchState::parse(value) {
                    Some(state) => {
                        sources.push(key.clone());
                        map.insert(
                            (
                                format_name(format).to_string(),
                                capability.as_str().to_string(),
                            ),
                            (state, format!("环境变量 {key}={value}")),
                        );
                    }
                    None => faults.push(format!(
                        "环境变量 {key}={value} 无效（可用 enabled/disabled/trial）"
                    )),
                }
            }
        }
    }

    // Highest precedence: HARNESS_OFFICE_SWITCHES JSON or path.
    if let Ok(value) = std::env::var("HARNESS_OFFICE_SWITCHES") {
        let value = value.trim();
        if !value.is_empty() {
            sources.push("HARNESS_OFFICE_SWITCHES".into());
            match serde_json::from_str::<serde_json::Value>(value) {
                Ok(json) => {
                    validate_switch_map(&json, "HARNESS_OFFICE_SWITCHES", &mut map, &mut faults)
                }
                Err(_) => read_config_file(
                    Path::new(value),
                    "HARNESS_OFFICE_SWITCHES",
                    &mut map,
                    &mut faults,
                ),
            }
        }
    }

    (map, sources, faults)
}

fn default_config_path() -> PathBuf {
    if let Some(path) = std::env::var_os("HARNESS_OFFICE_CAPABILITIES_FILE") {
        return PathBuf::from(path);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join(".harness").join("office-capabilities.json"))
        .unwrap_or_else(|| PathBuf::from(".harness/office-capabilities.json"))
}

/// Config path under a Harness home (used by the desktop workspace; respects
/// HARNESS_OFFICE_CAPABILITIES_FILE when set explicitly).
pub fn default_config_path_for(home: &Path) -> PathBuf {
    if let Some(path) = std::env::var_os("HARNESS_OFFICE_CAPABILITIES_FILE") {
        return PathBuf::from(path);
    }
    home.join("office-capabilities.json")
}

impl OfficeSwitches {
    pub fn new(config_file: PathBuf) -> Self {
        Self { config_file }
    }

    /// Default from the environment (used where no store is available, e.g.
    /// the core `office` authoring tool).
    pub fn from_env() -> Self {
        if let Some(path) = std::env::var_os("HARNESS_OFFICE_CAPABILITIES_FILE") {
            return Self::new(PathBuf::from(path));
        }
        Self::new(default_config_path())
    }

    /// Effective matrix for the three Office formats based on the current
    /// environment + config files (admin read-only API).
    pub fn matrix(&self) -> EffectiveMatrix {
        let (overrides, sources, faults) = configured_overrides(Some(self.config_file.as_path()));
        let mut formats = Vec::new();
        for (name, format) in office_formats() {
            let mut switches = Vec::new();
            for capability in Capability::ALL {
                let key = (name.to_string(), capability.as_str().to_string());
                let switch = match overrides.get(&key) {
                    Some((state, source)) => EffectiveSwitch {
                        format: name.to_string(),
                        capability: capability.as_str().to_string(),
                        state: *state,
                        label: state.label().into(),
                        source: source.clone(),
                        reason: source.clone(),
                        default_safe: false,
                    },
                    None => {
                        let (state, default_safe, reason) = default_state(format, *capability);
                        EffectiveSwitch {
                            format: name.to_string(),
                            capability: capability.as_str().to_string(),
                            state,
                            label: state.label().into(),
                            source: "默认".into(),
                            reason,
                            default_safe,
                        }
                    }
                };
                switches.push(switch);
            }
            formats.push(FormatSwitches {
                format: name.to_string(),
                supported: true,
                capabilities: switches,
            });
        }
        EffectiveMatrix {
            formats,
            config_file: self.config_file.display().to_string(),
            sources,
            faults,
        }
    }

    /// Resolve one switch; never fails (unknown formats get an enabled
    /// synthetic switch because switches only govern Office formats).
    pub fn state(&self, format: DocumentFormat, capability: Capability) -> EffectiveSwitch {
        let name = format_name(format);
        if format_key(format).is_none() {
            return EffectiveSwitch {
                format: name.into(),
                capability: capability.as_str().into(),
                state: SwitchState::Enabled,
                label: SwitchState::Enabled.label().into(),
                source: "默认".into(),
                reason: "非 Office 格式，不受 Office 开关控制".into(),
                default_safe: false,
            };
        }
        let (overrides, _, _) = configured_overrides(Some(self.config_file.as_path()));
        let key = (name.to_string(), capability.as_str().to_string());
        if let Some((state, source)) = overrides.get(&key) {
            return EffectiveSwitch {
                format: name.into(),
                capability: capability.as_str().into(),
                state: *state,
                label: state.label().into(),
                source: source.clone(),
                reason: source.clone(),
                default_safe: false,
            };
        }
        let (state, default_safe, reason) = default_state(format, capability);
        EffectiveSwitch {
            format: name.into(),
            capability: capability.as_str().into(),
            state,
            label: state.label().into(),
            source: "默认".into(),
            reason,
            default_safe,
        }
    }

    pub fn read_allowed(&self, format: DocumentFormat) -> bool {
        format_key(format).is_none()
            || !matches!(
                self.state(format, Capability::Read).state,
                SwitchState::Disabled
            )
    }

    pub fn preview_allowed(&self, format: DocumentFormat) -> bool {
        format_key(format).is_none()
            || (self.read_allowed(format)
                && !matches!(
                    self.state(format, Capability::Preview).state,
                    SwitchState::Disabled
                ))
    }

    pub fn audit_allowed(&self, format: DocumentFormat) -> bool {
        format_key(format).is_none()
            || !matches!(
                self.state(format, Capability::Audit).state,
                SwitchState::Disabled
            )
    }

    pub fn create_allowed(&self, format: DocumentFormat) -> bool {
        format_key(format).is_none()
            || !matches!(
                self.state(format, Capability::Create).state,
                SwitchState::Disabled
            )
    }

    /// Legacy Rust edit/save path availability. Disabled only when `edit` is
    /// explicitly disabled (the format becomes read-only). `writeback=disabled`
    /// keeps the legacy Rust path (it only disables the Node path).
    pub fn legacy_write_allowed(&self, format: DocumentFormat) -> (bool, Option<String>) {
        if format_key(format).is_none() {
            return (true, None);
        }
        let edit = self.state(format, Capability::Edit);
        if matches!(edit.state, SwitchState::Disabled) {
            return (
                false,
                Some(format!(
                    "{} 编辑已被开关停用（{}）；仅保留只读查看与只读导出",
                    format_name(format),
                    edit.reason
                )),
            );
        }
        (true, None)
    }

    /// Restricted Node write-back availability.
    /// * `trial_opt_in` = true for explicit per-session selection (`set_backend`
    ///   node, `trial: true` request flag) or for inspecting a session already
    ///   locked to Node; false for automatic defaults.
    pub fn node_write_allowed(
        &self,
        format: DocumentFormat,
        trial_opt_in: bool,
    ) -> (bool, Option<String>) {
        if format_key(format).is_none() {
            return (false, Some("非 Office 格式没有受限 Node 写入后端".into()));
        }
        let edit = self.state(format, Capability::Edit);
        if matches!(edit.state, SwitchState::Disabled) {
            return (
                false,
                Some(format!(
                    "{} 编辑已被开关停用（{}）；受限 Node 引擎不可用",
                    format_name(format),
                    edit.reason
                )),
            );
        }
        let writeback = self.state(format, Capability::Writeback);
        match writeback.state {
            SwitchState::Enabled => (
                true,
                Some(format!(
                    "{} 写回已启用（{}）",
                    format_name(format),
                    writeback.reason
                )),
            ),
            SwitchState::Trial if trial_opt_in => (
                true,
                Some(format!(
                    "{} 写回处于内部试用（{}）：本次会话已显式选择受限 Node 后端",
                    format_name(format),
                    writeback.reason
                )),
            ),
            SwitchState::Trial => (
                false,
                Some(format!(
                    "{} 写回处于内部试用（{}）：未显式选择受限 Node 后端，保留旧 Rust 路径",
                    format_name(format),
                    writeback.reason
                )),
            ),
            SwitchState::Disabled => (
                false,
                Some(format!(
                    "{} 写回已被开关停用（{}）：保留旧 Rust 写入后端",
                    format_name(format),
                    writeback.reason
                )),
            ),
        }
    }

    /// Default write backend for a brand-new session. Node is chosen only when
    /// writeback is explicitly `enabled` (not trial) and the runtime exists;
    /// otherwise legacy Rust. Read-only formats still open on Rust so the
    /// existing paths keep working and are blocked at write time.
    pub fn default_backend(
        &self,
        format: DocumentFormat,
        node_runtime_available: bool,
    ) -> (WriteBackend, Option<String>) {
        if format_key(format).is_none() {
            return (WriteBackend::Rust, None);
        }
        let writeback = self.state(format, Capability::Writeback);
        if matches!(writeback.state, SwitchState::Enabled) {
            let edit = self.state(format, Capability::Edit);
            if !matches!(edit.state, SwitchState::Disabled) && node_runtime_available {
                return (
                    WriteBackend::Node,
                    Some(format!(
                        "{} 写回已启用（{}）；默认使用受限 Node 引擎",
                        format_name(format),
                        writeback.reason
                    )),
                );
            }
            if !matches!(edit.state, SwitchState::Disabled) && !node_runtime_available {
                return (
                    WriteBackend::Rust,
                    Some(format!(
                        "{} 写回已启用但受限 Node 运行时缺失，已安全降级为旧 Rust 路径",
                        format_name(format)
                    )),
                );
            }
        }
        let (legacy, reason) = self.legacy_write_allowed(format);
        if !legacy {
            return (
                WriteBackend::Rust,
                Some(reason.unwrap_or_else(|| "编辑已停用，只读".into())),
            );
        }
        (
            WriteBackend::Rust,
            Some(format!(
                "{} 写回为{}（{}）；默认保留旧 Rust 写入后端",
                format_name(format),
                writeback.state.label(),
                writeback.reason
            )),
        )
    }

    /// Backend transition rules (used by `set_backend` and rollback).
    pub fn backend_transition(
        &self,
        format: DocumentFormat,
        from: WriteBackend,
        to: WriteBackend,
        trial_opt_in: bool,
    ) -> Result<Option<String>, String> {
        if format_key(format).is_none() {
            return Err("非 Office 格式不支持切换写入后端".into());
        }
        match (from, to) {
            (WriteBackend::Rust, WriteBackend::Node) => {
                let (ok, reason) = self.node_write_allowed(format, trial_opt_in);
                if ok {
                    Ok(reason)
                } else {
                    Err(reason.unwrap_or_else(|| "受限 Node 写回未启用".into()))
                }
            }
            (WriteBackend::Node, WriteBackend::Rust) => {
                let (ok, reason) = self.legacy_write_allowed(format);
                if ok {
                    Ok(reason)
                } else {
                    Err(reason.unwrap_or_else(|| "旧 Rust 写入后端已停用".into()))
                }
            }
            _ => Ok(None),
        }
    }

    /// Read-only reason imposed by switches, if any. `open` still succeeds so
    /// the user can view the file; writes are refused with this reason.
    ///
    /// `read=disabled` is a separate gate (`read_block_reason`): callers that
    /// serve bytes or list/diagnose content check it explicitly.
    pub fn read_only_reason(
        &self,
        format: DocumentFormat,
    ) -> Option<super::capabilities::ReadOnlyReason> {
        if format_key(format).is_none() {
            return None;
        }
        let edit = self.state(format, Capability::Edit);
        if matches!(edit.state, SwitchState::Disabled) {
            return Some(super::capabilities::ReadOnlyReason::new(
                "switch_disabled",
                format!(
                    "{} 编辑/写回已被开关停用（{}）；仅只读查看与只读导出",
                    format_name(format),
                    edit.reason
                ),
            ));
        }
        None
    }

    /// Reason content must not be served at all (read switch disabled).
    pub fn read_block_reason(
        &self,
        format: DocumentFormat,
    ) -> Option<super::capabilities::ReadOnlyReason> {
        if format_key(format).is_none() {
            return None;
        }
        let read = self.state(format, Capability::Read);
        matches!(read.state, SwitchState::Disabled).then(|| {
            super::capabilities::ReadOnlyReason::new(
                "switch_read_disabled",
                format!(
                    "{} 读取已被开关停用（{}）",
                    format_name(format),
                    read.reason
                ),
            )
        })
    }

    /// Persist an override into the config file atomically (sibling temp +
    /// fsync + rename, create-only/no-replace semantics; existing toggles are
    /// read-modify-written under the same process). `remove` deletes the
    /// override, restoring the safe default.
    pub fn set_config(
        &self,
        format: &str,
        capability: &str,
        state: Option<SwitchState>,
        remove: bool,
    ) -> Result<EffectiveSwitch, DocError> {
        let format = format.trim().to_ascii_lowercase();
        if !matches!(format.as_str(), "pptx" | "xlsx" | "docx") {
            return Err(DocError::InvalidInput(format!(
                "未知格式: {format}（可用 pptx/xlsx/docx）"
            )));
        }
        let capability = Capability::parse(capability)
            .ok_or_else(|| DocError::InvalidInput(format!("未知能力: {capability}")))?;
        if !remove && state.is_none() {
            return Err(DocError::InvalidInput(
                "需要提供 state（enabled/disabled/trial）".into(),
            ));
        }
        let mut root: serde_json::Value = serde_json::Map::new().into();
        match std::fs::read_to_string(&self.config_file) {
            Ok(text) if !text.trim().is_empty() => {
                let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
                    DocError::InvalidInput(format!("现有配置文件不是合法 JSON（未覆盖）: {error}"))
                })?;
                if !parsed.is_object() {
                    return Err(DocError::InvalidInput(
                        "现有配置文件顶层不是对象（未覆盖）".into(),
                    ));
                }
                root = parsed;
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(DocError::Internal(format!(
                    "无法读取现有配置文件（未覆盖）: {error}"
                )));
            }
        }
        if let Some(parent) = self.config_file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| DocError::Internal(format!("无法创建配置目录: {error}")))?;
        }
        let object = root.as_object_mut().expect("checked object");
        let entry = object
            .entry(format.clone())
            .or_insert_with(|| serde_json::Map::new().into());
        let Some(map) = entry.as_object_mut() else {
            return Err(DocError::InvalidInput(format!(
                "配置文件中 {format} 不是对象（未覆盖）"
            )));
        };
        if remove {
            map.remove(capability.as_str());
        } else if let Some(state) = state {
            map.insert(
                capability.as_str().to_string(),
                serde_json::Value::String(state.as_str().to_string()),
            );
        }
        if let Some(obj) = root.as_object_mut() {
            if obj
                .get(&format)
                .is_some_and(|v| v.as_object().is_some_and(|m| m.is_empty()))
            {
                obj.remove(&format);
            }
        }
        let text = serde_json::to_string_pretty(&root)
            .map_err(|error| DocError::Internal(error.to_string()))?;
        let parent = self
            .config_file
            .parent()
            .ok_or_else(|| DocError::InvalidInput("配置路径没有父目录".into()))?;
        let name = self
            .config_file
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| DocError::InvalidInput("配置文件名无效".into()))?;
        // Atomic replace: sibling temp file, fsync, rename. There is no prior
        // digest check: this file is the admin's toggle store, always replaced
        // as a whole with the merged JSON.
        let tmp = format!(
            ".harness-office-switches-{}-{}.tmp",
            std::process::id(),
            super::now_ms()
        );
        let tmp_path = parent.join(&tmp);
        let write_result = (|| -> std::io::Result<()> {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt as _;
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp_path)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&tmp_path, parent.join(name))?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(DocError::Internal(format!("无法写入配置文件: {error}")));
        }
        Ok(self.state(
            match format.as_str() {
                "pptx" => DocumentFormat::Pptx,
                "xlsx" => DocumentFormat::Xlsx,
                _ => DocumentFormat::Docx,
            },
            capability,
        ))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapabilityAvailability {
    pub available: bool,
    pub trial_only: bool,
    pub switch: EffectiveSwitch,
}

impl CapabilityAvailability {
    pub fn read_only_reason(&self) -> Option<super::capabilities::ReadOnlyReason> {
        if self.available {
            None
        } else if self.trial_only {
            Some(super::capabilities::ReadOnlyReason::new(
                "switch_trial",
                format!(
                    "{} {} 处于内部试用状态，本次未显式开启（{}）",
                    self.switch.format, self.switch.capability, self.switch.reason
                ),
            ))
        } else {
            Some(super::capabilities::ReadOnlyReason::new(
                "switch_disabled",
                format!(
                    "{} {} 已被开关停用（{}）",
                    self.switch.format, self.switch.capability, self.switch.reason
                ),
            ))
        }
    }
}

/// Parse a `trial` client opt-in from request headers/body.
pub fn parse_trial_flag(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "trial"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_safe() {
        let switches = OfficeSwitches::new(PathBuf::from("/nonexistent/harness-p5.json"));
        // Writeback defaults to internal trial (explicit opt-in only).
        let writeback = switches.state(DocumentFormat::Pptx, Capability::Writeback);
        assert_eq!(writeback.state, SwitchState::Trial);
        assert!(writeback.default_safe);
        assert!(!switches.node_write_allowed(DocumentFormat::Pptx, false).0);
        assert!(switches.node_write_allowed(DocumentFormat::Pptx, true).0);
        // Legacy Rust editing remains allowed by default.
        assert!(switches.legacy_write_allowed(DocumentFormat::Xlsx).0);
        // Default backend stays Rust unless writeback is explicitly enabled.
        assert_eq!(
            switches.default_backend(DocumentFormat::Docx, true).0,
            WriteBackend::Rust
        );
        let read = switches.state(DocumentFormat::Xlsx, Capability::Read);
        assert_eq!(read.state, SwitchState::Enabled);
        assert!(!read.default_safe);
    }

    #[test]
    fn parses_states_and_bools() {
        assert_eq!(SwitchState::parse("trial"), Some(SwitchState::Trial));
        assert_eq!(SwitchState::parse("off"), Some(SwitchState::Disabled));
        assert_eq!(Capability::parse("writeback"), Some(Capability::Writeback));
        assert_eq!(Capability::parse("nope"), None);
        assert!(parse_trial_flag(Some(" TRUE ")));
        assert!(!parse_trial_flag(Some("0")));
    }
}
