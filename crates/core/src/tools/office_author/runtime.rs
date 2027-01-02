//! Managed Office authoring runtime: embedded zero-drift skills & helper kit,
//! isolated Python/Node dependency bootstrap, script execution, and QA runners.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;

pub const SKILL_DOCX: &str = include_str!("../../../../../skills/office/docx/SKILL.md");
pub const SKILL_PPTX: &str = include_str!("../../../../../skills/office/pptx/SKILL.md");
pub const SKILL_XLSX: &str = include_str!("../../../../../skills/office/xlsx/SKILL.md");
pub const SKILL_PDF: &str = include_str!("../../../../../skills/office/pdf/SKILL.md");

const SLIDES: &str = include_str!("kit/harness_office/slides.cjs");
const GENOFFICE: &str = include_str!("kit/harness_office/genoffice.cjs");
const XLSX: &str = include_str!("kit/harness_office/xlsx.cjs");
const XLSX_GATEWAY: &str = include_str!("kit/harness_office/xlsx_gateway.cjs");
const DOCX: &str = include_str!("kit/harness_office/docx.cjs");
const DOCX_ENGINE: &str = include_str!("kit/harness_office/docx_engine.cjs");
const MAX_RUNTIME_BYTES: usize = 32 * 1024 * 1024;
const KIT_FILES: &[(&str, &str)] = &[
    ("harness_office/slides.cjs", SLIDES),
    ("harness_office/genoffice.cjs", GENOFFICE),
    ("harness_office/xlsx.cjs", XLSX),
    ("harness_office/xlsx_gateway.cjs", XLSX_GATEWAY),
    ("harness_office/docx.cjs", DOCX),
    ("harness_office/docx_engine.cjs", DOCX_ENGINE),
    (
        "harness_office/genoffice.NOTICE",
        include_str!("kit/harness_office/genoffice.NOTICE"),
    ),
    (
        "harness_office/xlsx_gateway.NOTICE",
        include_str!("kit/harness_office/xlsx_gateway.NOTICE"),
    ),
    (
        "harness_office/docx_engine.NOTICE",
        include_str!("kit/harness_office/docx_engine.NOTICE"),
    ),
    (
        "harness_office/__init__.py",
        include_str!("kit/harness_office/__init__.py"),
    ),
    (
        "harness_office/ooxml.py",
        include_str!("kit/harness_office/ooxml.py"),
    ),
    (
        "harness_office/docx_helpers.py",
        include_str!("kit/harness_office/docx_helpers.py"),
    ),
    (
        "harness_office/xlsx_helpers.py",
        include_str!("kit/harness_office/xlsx_helpers.py"),
    ),
    (
        "harness_office/pptx_helpers.py",
        include_str!("kit/harness_office/pptx_helpers.py"),
    ),
    (
        "harness_office/pptx_helpers.js",
        include_str!("kit/harness_office/pptx_helpers.js"),
    ),
    (
        "harness_office/pdf_helpers.py",
        include_str!("kit/harness_office/pdf_helpers.py"),
    ),
    (
        "harness_office/verify.py",
        include_str!("kit/harness_office/verify.py"),
    ),
    ("esm_loader.mjs", include_str!("kit/esm_loader.mjs")),
    ("esm_hook.mjs", include_str!("kit/esm_hook.mjs")),
];

const PYTHON_PACKAGES: &[&str] = &[
    "python-docx",
    "python-pptx",
    "openpyxl",
    "reportlab",
    "pypdf",
    "pdfplumber",
    "lxml",
    "Pillow",
    "matplotlib",
];

const NODE_PACKAGES: &[&str] = &["pptxgenjs", "docx", "exceljs"];

pub fn skill_guide(format: &str) -> Result<&'static str> {
    match format.trim().to_ascii_lowercase().as_str() {
        "docx" | "word" | "doc" => Ok(SKILL_DOCX),
        "pptx" | "ppt" | "powerpoint" | "slides" => Ok(SKILL_PPTX),
        "xlsx" | "xls" | "excel" | "spreadsheet" => Ok(SKILL_XLSX),
        "pdf" => Ok(SKILL_PDF),
        other => bail!("unsupported Office format `{other}` (expected docx, pptx, xlsx, or pdf)"),
    }
}

pub fn office_home() -> PathBuf {
    if let Some(custom) = std::env::var_os("HARNESS_OFFICE_DIR")
        && !custom.is_empty()
    {
        return PathBuf::from(custom);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    home.join(".harness").join("office")
}

pub fn kit_dir() -> PathBuf {
    office_home().join("kit")
}

pub fn venv_dir() -> PathBuf {
    office_home().join("venv")
}

pub fn node_dir() -> PathBuf {
    office_home().join("node")
}

fn kit_hash() -> String {
    let mut hasher = Sha256::new();
    for (name, body) in KIT_FILES {
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(body.as_bytes());
        hasher.update(b"\0");
    }
    format!("{:x}", hasher.finalize())
}

/// Materializes the embedded helper kit into `~/.harness/office/kit` (and mirrors
/// `harness_office` into `node/node_modules/harness_office` for bare ESM imports).
pub fn ensure_kit() -> Result<PathBuf> {
    let root = kit_dir();
    let stamp = root.join(".kit-version");
    let expected = kit_hash();
    let node_pkg_dir = node_dir().join("node_modules").join("harness_office");
    let already_fresh = fs::read_to_string(&stamp).is_ok_and(|s| s.trim() == expected)
        && node_pkg_dir.join("genoffice.cjs").is_file()
        && node_pkg_dir.join("pptx_helpers.js").is_file();
    if already_fresh {
        return Ok(root);
    }

    for (rel, content) in KIT_FILES {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        fs::write(&path, content).with_context(|| format!("write {}", path.display()))?;
    }
    fs::write(&stamp, &expected).with_context(|| format!("write {}", stamp.display()))?;

    // Mirror JS helper into managed node_modules so `import ... from "harness_office/pptx_helpers.js"` works.
    fs::create_dir_all(&node_pkg_dir)
        .with_context(|| format!("create {}", node_pkg_dir.display()))?;
    let node_pkg_json = node_dir().join("package.json");
    if !node_pkg_json.is_file() {
        fs::create_dir_all(node_dir())?;
        fs::write(
            &node_pkg_json,
            "{\"name\":\"harness-office-runtime\",\"private\":true,\"type\":\"module\"}\n",
        )?;
    }
    fs::write(
        node_pkg_dir.join("package.json"),
        "{\"name\":\"harness_office\",\"version\":\"1.0.0\",\"type\":\"module\"}\n",
    )?;
    for (rel, content) in KIT_FILES {
        if let Some(sub) = rel.strip_prefix("harness_office/")
            && (sub.ends_with(".js")
                || sub.ends_with(".mjs")
                || sub.ends_with(".cjs")
                || sub.ends_with(".NOTICE"))
        {
            fs::write(node_pkg_dir.join(sub), content)?;
        }
    }
    Ok(root)
}

pub fn managed_python() -> Option<PathBuf> {
    let candidate = if cfg!(windows) {
        venv_dir().join("Scripts").join("python.exe")
    } else {
        venv_dir().join("bin").join("python")
    };
    candidate.is_file().then_some(candidate)
}

pub fn resolve_python() -> Result<PathBuf> {
    if let Some(py) = managed_python() {
        return Ok(py);
    }
    for name in ["python3", "python"] {
        if let Some(found) = find_on_path(name) {
            return Ok(found);
        }
    }
    bail!("python3 not found on PATH; install Python 3.10+ or run `office(action='setup')`")
}

pub fn resolve_node() -> Result<PathBuf> {
    if let Some(path) = find_on_path("node") {
        return Ok(path);
    }
    // Finder launches don't source the user's shell or nvm initialization.
    if let Some(home) = std::env::var_os("HOME") {
        let versions = PathBuf::from(home).join(".nvm/versions/node");
        if let Ok(entries) = fs::read_dir(versions)
            && let Some((_, binary)) = entries
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name();
                    let version = name
                        .to_str()?
                        .strip_prefix('v')?
                        .split('.')
                        .map(str::parse::<u32>)
                        .collect::<Result<Vec<_>, _>>()
                        .ok()?;
                    let path = entry.path().join("bin/node");
                    (version.len() == 3 && version[0] >= 20 && path.is_file())
                        .then_some((version, path))
                })
                .max_by_key(|(version, _)| version.clone())
        {
            return Ok(binary);
        }
    }
    bail!("node not found on PATH; install Node.js 20+")
}

pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    if cfg!(target_os = "macos") {
        for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
            let candidate = Path::new(extra).join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn base_env(kit: &Path, python: &Path) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if let Ok(node) = resolve_node() {
        env.push(("HARNESS_OFFICE_NODE".into(), node.display().to_string()));
    }
    let node_root = node_dir();
    let node_modules = node_root.join("node_modules");
    let py_path = match std::env::var("PYTHONPATH") {
        Ok(existing) if !existing.is_empty() => {
            let sep = if cfg!(windows) { ";" } else { ":" };
            format!("{}{sep}{existing}", kit.display())
        }
        _ => kit.display().to_string(),
    };
    let node_path = match std::env::var("NODE_PATH") {
        Ok(existing) if !existing.is_empty() => {
            let sep = if cfg!(windows) { ";" } else { ":" };
            format!("{}{sep}{existing}", node_modules.display())
        }
        _ => node_modules.display().to_string(),
    };
    let mpl_dir = office_home().join("cache").join("matplotlib");
    let _ = fs::create_dir_all(&mpl_dir);
    env.push(("PYTHONPATH".into(), py_path));
    env.push(("NODE_PATH".into(), node_path));
    env.push(("HARNESS_OFFICE_KIT".into(), kit.display().to_string()));
    env.push((
        "HARNESS_OFFICE_NODE_DIR".into(),
        node_root.display().to_string(),
    ));
    env.push(("HARNESS_OFFICE_PYTHON".into(), python.display().to_string()));
    env.push((
        "HARNESS_OFFICE_ESM_HOOK".into(),
        kit.join("esm_hook.mjs").display().to_string(),
    ));
    env.push(("MPLCONFIGDIR".into(), mpl_dir.display().to_string()));
    env.push(("PYTHONIOENCODING".into(), "utf-8".into()));
    if cfg!(target_os = "macos") && Path::new("/private/tmp").is_dir() {
        env.push(("TMPDIR".into(), "/private/tmp".into()));
        env.push(("TEMP".into(), "/private/tmp".into()));
        env.push(("TMP".into(), "/private/tmp".into()));
    }
    env
}

pub struct CommandRun {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub async fn exec_with_timeout<I, S>(
    program: &Path,
    args: I,
    cwd: Option<&Path>,
    envs: &[(String, String)],
    timeout: Duration,
) -> Result<CommandRun>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("spawn {}", program.display()))?;
    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| anyhow!("command timed out after {}s", timeout.as_secs()))?
        .with_context(|| format!("wait for {}", program.display()))?;
    Ok(CommandRun {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// P5 offline deployment manifest for the embedded Office kit: version,
/// pinned upstream commit, every embedded file with its SHA-256 and size,
/// NOTICE presence and the runtime packages this kit does not fetch at
/// runtime. No network access; used by the release preflight.
pub fn kit_manifest() -> Value {
    let mut files = Vec::new();
    for (name, body) in KIT_FILES {
        files.push(json!({
            "name": name,
            "bytes": body.len(),
            "sha256": format!("{:x}", Sha256::digest(body.as_bytes())),
            "notice": name.ends_with(".NOTICE"),
        }));
    }
    let commit = "690a9710a6edd97536476c8cb89598fdbc6caa80";
    let notices: Vec<&str> = KIT_FILES
        .iter()
        .filter(|(name, _)| name.ends_with(".NOTICE"))
        .map(|(name, _)| *name)
        .collect();
    json!({
        "schema": "harness-office-kit-manifest/1",
        "harness_version": env!("CARGO_PKG_VERSION"),
        "engine": "harness_office",
        "upstream": {
            "repo": "https://github.com/genspark-ai/genoffice",
            "pinned_commit": commit,
            "license": "Apache-2.0 (see genoffice.NOTICE and sub-NOTICE files)",
        },
        "files": files,
        "file_count": KIT_FILES.len(),
        "notices": notices,
        "runtime_dependencies": {
            "node_embedded_bundles": ["genoffice.cjs", "xlsx_gateway.cjs", "docx_engine.cjs"],
            "node_entrypoints": ["slides.cjs", "xlsx.cjs", "docx.cjs"],
            "runtime_npm_fetch": false,
            "runtime_private_registry": false,
            "note": "运行时只加载内嵌 bundle，不从 npm/私有源拉包；office(action='setup') 是用户显式触发的可选开发环境准备，不属于运行时依赖。",
        },
        "degradation": "受限 Node 运行时缺失时，写入后端保持旧 Rust 路径，诊断/预览不可用时界面明确提示（运行时缺失），不静默切换写入器。",
    })
}

/// Verify the materialized kit matches the embedded manifest (offline
/// integrity check; missing files are reported, not fetched).
pub fn verify_kit() -> Result<Value> {
    let root = kit_dir();
    let mut missing = Vec::new();
    let mut mismatched = Vec::new();
    for (name, body) in KIT_FILES {
        let path = root.join(name);
        match fs::read(&path) {
            Ok(bytes) => {
                let expected = format!("{:x}", Sha256::digest(body.as_bytes()));
                let actual = format!("{:x}", Sha256::digest(&bytes));
                if expected != actual {
                    mismatched.push(json!({"name": name, "expected": expected, "actual": actual}));
                }
            }
            Err(_) => missing.push(name.to_string()),
        }
    }
    Ok(json!({
        "kit_dir": root.display().to_string(),
        "ok": missing.is_empty() && mismatched.is_empty(),
        "missing": missing,
        "mismatched": mismatched,
        "manifest": kit_manifest(),
    }))
}

pub async fn probe_status() -> Result<Value> {
    let kit = ensure_kit()?;
    let python = resolve_python()?;
    let envs = base_env(&kit, &python);
    let res = exec_with_timeout(
        &python,
        ["-m", "harness_office.verify", "status"],
        None,
        &envs,
        Duration::from_secs(30),
    )
    .await?;
    let mut status: Value = serde_json::from_str(res.stdout.trim()).unwrap_or_else(|_| {
        json!({
            "python": python.display().to_string(),
            "probe_error": res.stderr.trim(),
        })
    });
    let node_modules = node_dir().join("node_modules");
    let mut node_pkgs = serde_json::Map::new();
    for pkg in NODE_PACKAGES {
        node_pkgs.insert((*pkg).into(), Value::Bool(node_modules.join(pkg).is_dir()));
    }
    if let Some(obj) = status.as_object_mut() {
        obj.insert(
            "office_home".into(),
            json!(office_home().display().to_string()),
        );
        obj.insert("kit_dir".into(), json!(kit.display().to_string()));
        obj.insert("managed_venv".into(), json!(managed_python().is_some()));
        obj.insert("node_packages".into(), Value::Object(node_pkgs));
    }
    Ok(status)
}

pub async fn setup_runtime(install_python: bool, install_node: bool) -> Result<Value> {
    let kit = ensure_kit()?;
    let mut steps: Vec<String> = vec![format!("kit synced at {}", kit.display())];

    if install_python {
        let venv = venv_dir();
        if let Some(uv) = find_on_path("uv") {
            if managed_python().is_none() {
                let r = exec_with_timeout(
                    &uv,
                    ["venv", "--seed", &venv.display().to_string()],
                    None,
                    &[],
                    Duration::from_secs(180),
                )
                .await?;
                if r.exit_code != 0 {
                    bail!("uv venv failed: {}", r.stderr.trim());
                }
            }
            let py =
                managed_python().ok_or_else(|| anyhow!("venv python missing after `uv venv`"))?;
            let mut args = vec![
                "pip".into(),
                "install".into(),
                "--python".into(),
                py.display().to_string(),
            ];
            args.extend(PYTHON_PACKAGES.iter().map(|s| (*s).to_string()));
            let r = exec_with_timeout(&uv, &args, None, &[], Duration::from_secs(300)).await?;
            if r.exit_code != 0 {
                bail!("uv pip install failed: {}", r.stderr.trim());
            }
            steps.push(format!("python venv ready via uv at {}", venv.display()));
        } else {
            let sys_py = resolve_python()?;
            if managed_python().is_none() {
                let r = exec_with_timeout(
                    &sys_py,
                    ["-m", "venv", &venv.display().to_string()],
                    None,
                    &[],
                    Duration::from_secs(120),
                )
                .await?;
                if r.exit_code != 0 {
                    bail!("python -m venv failed: {}", r.stderr.trim());
                }
            }
            let py = managed_python()
                .ok_or_else(|| anyhow!("venv python missing after `python -m venv`"))?;
            let mut args = vec![
                "-m".into(),
                "pip".into(),
                "install".into(),
                "--quiet".into(),
            ];
            args.extend(PYTHON_PACKAGES.iter().map(|s| (*s).to_string()));
            let r = exec_with_timeout(&py, &args, None, &[], Duration::from_secs(300)).await?;
            if r.exit_code != 0 {
                bail!("pip install failed: {}", r.stderr.trim());
            }
            steps.push(format!("python venv ready via pip at {}", venv.display()));
        }
    }

    if install_node {
        let nroot = node_dir();
        fs::create_dir_all(&nroot)?;
        let pkg_json = nroot.join("package.json");
        if !pkg_json.is_file() {
            fs::write(
                &pkg_json,
                "{\"name\":\"harness-office-runtime\",\"private\":true,\"type\":\"module\"}\n",
            )?;
        }
        if let Some(npm) = find_on_path("npm") {
            let mut args = vec![
                "install".into(),
                "--no-audit".into(),
                "--no-fund".into(),
                "--silent".into(),
            ];
            args.extend(NODE_PACKAGES.iter().map(|s| (*s).to_string()));
            let r =
                exec_with_timeout(&npm, &args, Some(&nroot), &[], Duration::from_secs(240)).await?;
            if r.exit_code != 0 {
                bail!("npm install failed: {}", r.stderr.trim());
            }
            steps.push(format!("node packages ready at {}", nroot.display()));
        } else {
            steps.push("npm not found on PATH; skipped Node packages".into());
        }
        // Re-ensure harness_office helper inside node_modules after npm install
        let _ = fs::remove_file(kit.join(".kit-version"));
        ensure_kit()?;
    }

    let status = probe_status().await?;
    Ok(json!({"steps": steps, "status": status}))
}

pub async fn run_script(
    runtime: &str,
    script_path: Option<&Path>,
    code: Option<&str>,
    cwd: &Path,
    timeout: Duration,
) -> Result<CommandRun> {
    let kit = ensure_kit()?;
    let python = resolve_python()?;
    let envs = base_env(&kit, &python);

    match runtime.trim().to_ascii_lowercase().as_str() {
        "python" | "py" => {
            if let Some(path) = script_path {
                exec_with_timeout(&python, [path.as_os_str()], Some(cwd), &envs, timeout).await
            } else if let Some(src) = code {
                let tmp = tempfile::Builder::new()
                    .prefix("harness-office-py-")
                    .suffix(".py")
                    .tempfile()?;
                fs::write(tmp.path(), src)?;
                exec_with_timeout(&python, [tmp.path().as_os_str()], Some(cwd), &envs, timeout)
                    .await
            } else {
                bail!("either `script_path` or `code` is required for action `run`")
            }
        }
        "node" | "js" | "mjs" => {
            let node = resolve_node()?;
            let loader_url = file_url(&kit.join("esm_loader.mjs"));
            if let Some(path) = script_path {
                exec_with_timeout(
                    &node,
                    [
                        OsStr::new("--import"),
                        OsStr::new(&loader_url),
                        path.as_os_str(),
                    ],
                    Some(cwd),
                    &envs,
                    timeout,
                )
                .await
            } else if let Some(src) = code {
                let tmp = tempfile::Builder::new()
                    .prefix("harness-office-js-")
                    .suffix(".mjs")
                    .tempfile()?;
                fs::write(tmp.path(), src)?;
                exec_with_timeout(
                    &node,
                    [
                        OsStr::new("--import"),
                        OsStr::new(&loader_url),
                        tmp.path().as_os_str(),
                    ],
                    Some(cwd),
                    &envs,
                    timeout,
                )
                .await
            } else {
                bail!("either `script_path` or `code` is required for action `run`")
            }
        }
        other => bail!("unsupported runtime `{other}` (expected `python` or `node`)"),
    }
}

pub async fn run_verify_cli(args: &[String], cwd: &Path, timeout: Duration) -> Result<CommandRun> {
    let kit = ensure_kit()?;
    let python = resolve_python()?;
    let envs = base_env(&kit, &python);
    let mut full_args = vec!["-m".to_string(), "harness_office.verify".to_string()];
    full_args.extend(args.iter().cloned());
    exec_with_timeout(&python, &full_args, Some(cwd), &envs, timeout).await
}

pub fn install_skills(project: bool) -> Result<Vec<PathBuf>> {
    let base = if project {
        crate::tools::workdir::get().join(".harness").join("skills")
    } else {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("cannot determine HOME directory"))?;
        home.join(".harness").join("skills")
    };
    let skills = [
        ("docx", SKILL_DOCX),
        ("pptx", SKILL_PPTX),
        ("xlsx", SKILL_XLSX),
        ("pdf", SKILL_PDF),
    ];
    let mut installed = Vec::new();
    for (name, body) in skills {
        let dir = base.join(name);
        fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let file = dir.join("SKILL.md");
        fs::write(&file, body).with_context(|| format!("write {}", file.display()))?;
        installed.push(file);
    }
    Ok(installed)
}

fn file_url(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = abs.to_string_lossy().replace('\\', "/");
    let encoded = raw.replace('%', "%25").replace(' ', "%20");
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

/// Restricted Node engine transaction result: verified bytes plus one line of
/// JSON metadata (before/after text, runs, box, warnings). The engine only
/// receives bytes and an allow-listed action through stdin; it never sees
/// workspace paths, scripts or network access.
pub struct NodeSlidesOutcome {
    pub bytes: Vec<u8>,
    pub meta: Value,
}

/// Runs an allow-listed transaction through slides.cjs. `action` is the
/// JSON object accepted by `slides.cjs applytxn`: `{action:"setText", slide,
/// durable|shapeId|creationId, ...}`. Rust callers validate every field before
/// this point; the engine re-validates and rejects unknown keys.
pub async fn apply_slides_txn(bytes: Vec<u8>, action: &Value) -> Result<NodeSlidesOutcome> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    validate_slides_action(action)?;
    let _slot = SLOTS.acquire().await?;
    let node = resolve_node()?.canonicalize()?;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::write(dir.join("slides.cjs"), SLIDES)?;
    fs::write(dir.join("genoffice.cjs"), GENOFFICE)?;
    let input = dir.join("input.pptx");
    fs::write(&input, &bytes)?;
    let output = dir.join("output.pptx");
    let request = action.to_string();
    let mut child = Command::new(node)
        .env_clear()
        .current_dir(dir)
        .args([
            "--max-old-space-size=384",
            "slides.cjs",
            "applytxn",
            "input.pptx",
            "output.pptx",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    {
        use tokio::io::AsyncWriteExt;
        let mut stdin = child.stdin.take().context("no stdin")?;
        stdin.write_all(request.as_bytes()).await?;
        stdin.shutdown().await?;
    }
    let waited = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output()).await??;
    if !waited.status.success() {
        bail!(
            "{}",
            String::from_utf8_lossy(&waited.stderr)
                .trim()
                .chars()
                .take(500)
                .collect::<String>()
        );
    }
    if waited.stdout.len() > 64 * 1024 {
        bail!("Node 引擎输出过大");
    }
    let meta: Value = serde_json::from_slice(&waited.stdout).context("Node 引擎输出无法解析")?;
    let out_bytes = fs::read(&output).context("Node 引擎未生成结果")?;
    if out_bytes.len() > MAX_RUNTIME_BYTES {
        bail!("Node 引擎输出超过大小上限");
    }
    Ok(NodeSlidesOutcome {
        bytes: out_bytes,
        meta,
    })
}

fn check_plain_text(value: &str, label: &str) -> Result<()> {
    if value.chars().count() > 40_000 {
        bail!("{label} 超出上限");
    }
    if value
        .chars()
        .any(|c| matches!(c, '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}'))
    {
        bail!("{label} 包含无效控制字符");
    }
    Ok(())
}

fn check_top_action_keys(action: &Value) -> Result<&serde_json::Map<String, Value>> {
    let obj = action.as_object().context("动作必须是 JSON 对象")?;
    const ALLOWED: &[&str] = &[
        "action",
        "slide",
        "shapeId",
        "creationId",
        "durable",
        "text",
        "paragraphs",
        "box",
        "rotDeg",
        "font",
        "dir",
        "kind",
        "offset",
        "fill",
        "src",
        "to",
    ];
    for key in obj.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            bail!("动作包含不允许的字段: {key}");
        }
    }
    let name = obj
        .get("action")
        .and_then(|v| v.as_str())
        .context("动作缺少 action")?;
    if !matches!(
        name,
        "setText"
            | "setTransform"
            | "setFont"
            | "reorderElement"
            | "addElement"
            | "duplicateSlide"
            | "deleteSlide"
            | "addBlankSlide"
            | "moveSlide"
    ) {
        bail!("不支持的动作: {name}");
    }
    let slide = obj.get("slide").and_then(|v| v.as_u64()).unwrap_or(0);
    if slide == 0 || slide > 10_000 {
        bail!("动作缺少有效的 1-based slide");
    }
    if let Some(text) = obj.get("text").and_then(|v| v.as_str()) {
        check_plain_text(text, "text")?;
        if text.is_empty() {
            bail!("text 不能为空");
        }
    }
    if let Some(paragraphs) = obj.get("paragraphs") {
        let arr = paragraphs.as_array().context("paragraphs 必须是数组")?;
        if arr.is_empty() || arr.len() > 40 {
            bail!("paragraphs 数量须为 1..40");
        }
        for paragraph in arr {
            let runs = paragraph
                .get("runs")
                .and_then(|r| r.as_array())
                .context("paragraph 缺少 runs")?;
            if runs.is_empty() || runs.len() > 200 {
                bail!("runs 数量须为 1..200");
            }
            for run in runs {
                let text = run
                    .get("text")
                    .and_then(|v| v.as_str())
                    .context("run 缺少 text")?;
                check_plain_text(text, "run text")?;
            }
        }
    }
    if let Some(bounds) = obj.get("box").or_else(|| obj.get("offset")) {
        for key in ["x", "y", "cx", "cy"] {
            let value = bounds
                .get(key)
                .and_then(|v| v.as_i64())
                .context("坐标必须是整数 EMU")?;
            if value.abs() > 100_000_000 {
                bail!("坐标超出范围");
            }
        }
        if bounds.get("cx").and_then(|v| v.as_i64()).unwrap_or(0) <= 0
            || bounds.get("cy").and_then(|v| v.as_i64()).unwrap_or(0) <= 0
        {
            bail!("尺寸必须为正");
        }
    }
    if let Some(src) = obj.get("src").and_then(|v| v.as_str()) {
        // Only base64 image data URLs; no paths or network URLs.
        if !src.starts_with("data:image/") || src.len() > 4 * 1024 * 1024 {
            bail!("图片必须是 2 MB 以内的 data:image base64 数据");
        }
        let (_, payload) = src.split_once(',').context("图片 data URL 格式无效")?;
        if payload.len() > 4 * 1024 * 1024
            || !payload
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        {
            bail!("图片 base64 无效");
        }
    }
    if let Some(font) = obj.get("font") {
        let font = font.as_object().context("font 必须是对象")?;
        for key in font.keys() {
            if !matches!(
                key.as_str(),
                "fontSizePt" | "bold" | "italic" | "underline" | "color" | "fontFamily"
            ) {
                bail!("font 包含不允许的字段: {key}");
            }
        }
        if let Some(color) = font.get("color").and_then(|v| v.as_str()) {
            let hex = color.trim_start_matches('#');
            if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                bail!("颜色无效");
            }
        }
        if let Some(family) = font.get("fontFamily").and_then(|v| v.as_str()) {
            check_plain_text(family, "fontFamily")?;
        }
    }
    if let Some(fill) = obj.get("fill").and_then(|v| v.as_str()) {
        let hex = fill.trim_start_matches('#');
        if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!("填充颜色无效");
        }
    }
    if let Some(dir) = obj.get("dir").and_then(|v| v.as_str()) {
        if !matches!(dir, "front" | "back" | "forward" | "backward") {
            bail!("dir 无效");
        }
    }
    if let Some(kind) = obj.get("kind").and_then(|v| v.as_str()) {
        if !matches!(
            kind,
            "textbox" | "rect" | "roundRect" | "ellipse" | "picture"
        ) {
            bail!("kind 无效");
        }
    }
    if let Some(rot) = obj.get("rotDeg").and_then(|v| v.as_f64()) {
        if !rot.is_finite() || rot.abs() > 360.0 {
            bail!("rotDeg 超出 ±360");
        }
    }
    if let Some(to) = obj.get("to") {
        let value = to.as_u64().context("to 必须是非负整数")?;
        if value > 10_000 {
            bail!("to 超出范围");
        }
    }
    Ok(obj)
}

/// Validate a slides.cjs action before it reaches the engine. Kept separate so
/// both the web runtime and tests can assert rejection of arbitrary paths,
/// scripts, URLs and oversized payloads.
pub fn validate_slides_action(action: &Value) -> Result<()> {
    check_top_action_keys(action)?;
    Ok(())
}

/// Version-bound PPTX diagnosis through slides.cjs. `options` is a JSON object
/// (`revision`, `base` as file path inside the temp dir handled here, `fonts`).
/// Returns the diagnosis report JSON; never accepts paths or scripts from web.
pub async fn diagnose_slides(
    bytes: Vec<u8>,
    options: Value,
    base: Option<Vec<u8>>,
) -> Result<Value> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _slot = SLOTS.acquire().await?;
    let node = resolve_node()?.canonicalize()?;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::write(dir.join("slides.cjs"), SLIDES)?;
    fs::write(dir.join("genoffice.cjs"), GENOFFICE)?;
    let input = dir.join("input.pptx");
    fs::write(&input, &bytes)?;
    let mut args = vec![
        "--max-old-space-size=384".to_string(),
        "slides.cjs".to_string(),
        "diagnose".to_string(),
        "input.pptx".to_string(),
        String::new(),
    ];
    if let Some(base_bytes) = base {
        let base_path = dir.join("base.pptx");
        fs::write(&base_path, &base_bytes)?;
        args.push("base.pptx".to_string());
    }
    let options = if options.is_object() {
        options
    } else {
        json!({})
    };
    let mut child = Command::new(node)
        .env_clear()
        .current_dir(dir)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    {
        use tokio::io::AsyncWriteExt;
        let mut stdin = child.stdin.take().context("no stdin")?;
        stdin.write_all(options.to_string().as_bytes()).await?;
        stdin.shutdown().await?;
    }
    let waited = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output()).await??;
    if !waited.status.success() {
        bail!(
            "{}",
            String::from_utf8_lossy(&waited.stderr)
                .trim()
                .chars()
                .take(500)
                .collect::<String>()
        );
    }
    if waited.stdout.len() > 4 * 1024 * 1024 {
        bail!("Node 引擎输出过大");
    }
    serde_json::from_slice(&waited.stdout).context("诊断结果无法解析")
}

/// Also embed a standalone "diagnose" response for tests and local tools.
pub async fn diagnose_slides_for_store(
    bytes: Vec<u8>,
    revision: &str,
    base: Option<Vec<u8>>,
) -> Result<Value> {
    diagnose_slides(bytes, json!({ "revision": revision }), base).await
}

// No project-controlled JS, package resolution or Node preload hooks in previews.
pub async fn preview_slides(bytes: Vec<u8>) -> Result<Vec<u8>> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _slot = SLOTS.acquire().await?;
    let node = resolve_node()?.canonicalize()?;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::write(dir.join("slides.cjs"), SLIDES)?;
    fs::write(dir.join("genoffice.cjs"), GENOFFICE)?;
    fs::write(dir.join("input.pptx"), bytes)?;
    let child = Command::new(node)
        .env_clear()
        .current_dir(dir)
        .args([
            "--max-old-space-size=384",
            "slides.cjs",
            "preview",
            "input.pptx",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let output = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output()).await??;
    if !output.status.success() {
        bail!("PPT 画布无法加载，请使用排版预览");
    }
    Ok(output.stdout)
}

// ---------- P3 Excel (restricted xlsx-gateway engine) ----------

/// Structured outcome of an xlsx-gateway transaction: candidate bytes plus
/// the formula-state / diff metadata returned by xlsx.cjs. Only bytes and
/// validated JSON actions ever cross the process boundary.
pub struct NodeXlsxOutcome {
    pub bytes: Vec<u8>,
    pub meta: Value,
}

const MAX_XLSX_META_BYTES: usize = 8 * 1024 * 1024;
const MAX_XLSX_MODEL_BYTES: usize = 16 * 1024 * 1024;

fn check_xlsx_style(style: &Value) -> Result<()> {
    let obj = style.as_object().context("style 必须是对象")?;
    const KEYS: &[&str] = &[
        "bold",
        "italic",
        "underline",
        "strikethrough",
        "wrapText",
        "fillColor",
        "fontColor",
        "fontFamily",
        "fontSize",
        "numberFormat",
        "horizontalAlignment",
        "borderTop",
        "borderBottom",
        "borderLeft",
        "borderRight",
    ];
    for key in obj.keys() {
        if !KEYS.contains(&key.as_str()) {
            bail!("style 包含不允许的字段: {key}");
        }
    }
    for key in ["bold", "italic", "underline", "strikethrough", "wrapText"] {
        if let Some(value) = obj.get(key) {
            if !value.is_boolean() {
                bail!("style.{key} 必须是布尔值");
            }
        }
    }
    for key in ["fillColor", "fontColor"] {
        if let Some(value) = obj.get(key) {
            if value.is_null() {
                continue;
            }
            let text = value.as_str().context("颜色必须是字符串")?;
            if text.len() != 7
                || !text.starts_with('#')
                || !text[1..].chars().all(|c| c.is_ascii_hexdigit())
            {
                bail!("颜色必须是 #RRGGBB");
            }
        }
    }
    if let Some(value) = obj.get("fontFamily") {
        let text = value.as_str().context("fontFamily 必须是字符串")?;
        check_plain_text(text, "fontFamily")?;
        if text.is_empty() || text.chars().count() > 128 {
            bail!("fontFamily 无效");
        }
    }
    if let Some(value) = obj.get("fontSize") {
        let size = value.as_f64().context("fontSize 必须是数字")?;
        if !(size > 0.0 && size <= 409.0) {
            bail!("fontSize 超出范围");
        }
    }
    if let Some(value) = obj.get("numberFormat") {
        let text = value.as_str().context("numberFormat 必须是字符串")?;
        if text.is_empty() || text.chars().count() > 255 {
            bail!("numberFormat 无效");
        }
    }
    if let Some(value) = obj.get("horizontalAlignment") {
        let text = value.as_str().context("horizontalAlignment 必须是字符串")?;
        if !matches!(
            text,
            "general"
                | "left"
                | "center"
                | "right"
                | "justify"
                | "centerContinuous"
                | "distributed"
        ) {
            bail!("horizontalAlignment 无效");
        }
    }
    for key in ["borderTop", "borderBottom", "borderLeft", "borderRight"] {
        let Some(value) = obj.get(key) else { continue };
        if value.is_null() {
            continue;
        }
        let border = value.as_object().context("边框必须是对象")?;
        for sub in border.keys() {
            if !matches!(sub.as_str(), "style" | "color") {
                bail!("边框包含不允许的字段: {sub}");
            }
        }
        let style = border
            .get("style")
            .and_then(|v| v.as_str())
            .context("边框缺少 style")?;
        if !matches!(
            style,
            "thin"
                | "medium"
                | "thick"
                | "dashed"
                | "dotted"
                | "double"
                | "hair"
                | "dashDot"
                | "dashDotDot"
                | "mediumDashed"
                | "mediumDashDot"
                | "mediumDashDotDot"
                | "slantDashDot"
        ) {
            bail!("边框样式无效");
        }
        if let Some(color) = border.get("color") {
            let text = color.as_str().context("边框颜色必须是字符串")?;
            if text.len() != 7
                || !text.starts_with('#')
                || !text[1..].chars().all(|c| c.is_ascii_hexdigit())
            {
                bail!("边框颜色必须是 #RRGGBB");
            }
        }
    }
    Ok(())
}

/// Validate one xlsx.cjs `applyCells` action before it reaches the engine.
/// Kept separate so both the server runtime and tests can assert rejection of
/// arbitrary paths, scripts, URLs and oversized payloads.
pub fn validate_xlsx_action(action: &Value) -> Result<()> {
    let obj = action.as_object().context("xlsx 动作必须是 JSON 对象")?;
    const KEYS: &[&str] = &["action", "sheet", "edits", "refreshFormulaValues"];
    for key in obj.keys() {
        if !KEYS.contains(&key.as_str()) {
            bail!("xlsx 动作包含不允许的字段: {key}");
        }
    }
    let name = obj
        .get("action")
        .and_then(|v| v.as_str())
        .context("xlsx 动作缺少 action")?;
    if name != "applyCells" {
        bail!("不支持的 xlsx 动作: {name}");
    }
    let sheet = obj
        .get("sheet")
        .and_then(|v| v.as_str())
        .context("缺少 sheet")?;
    if sheet.trim().is_empty() || sheet.chars().count() > 128 {
        bail!("sheet 名称无效");
    }
    if let Some(refresh) = obj.get("refreshFormulaValues") {
        if !refresh.is_boolean() {
            bail!("refreshFormulaValues 必须是布尔值");
        }
    }
    let edits = obj
        .get("edits")
        .and_then(|v| v.as_array())
        .context("缺少 edits")?;
    if edits.is_empty() || edits.len() > 2000 {
        bail!("edits 数量须为 1..2000");
    }
    for (index, edit) in edits.iter().enumerate() {
        let edit = edit
            .as_object()
            .with_context(|| format!("edit {index} 必须是对象"))?;
        const EDIT_KEYS: &[&str] = &[
            "row",
            "column",
            "writeValue",
            "value",
            "kind",
            "formula",
            "style",
            "styleReset",
        ];
        for key in edit.keys() {
            if !EDIT_KEYS.contains(&key.as_str()) {
                bail!("edit {index} 包含不允许的字段: {key}");
            }
        }
        let row = edit
            .get("row")
            .and_then(|v| v.as_u64())
            .with_context(|| format!("edit {index} 缺少 row"))?;
        let column = edit
            .get("column")
            .and_then(|v| v.as_u64())
            .with_context(|| format!("edit {index} 缺少 column"))?;
        if row > 1_048_575 || column > 16_383 {
            bail!("edit {index} 坐标超出范围");
        }
        if edit.contains_key("style") {
            check_xlsx_style(edit.get("style").unwrap())?;
        }
        if edit.contains_key("styleReset") && !edit.get("styleReset").unwrap().is_boolean() {
            bail!("edit {index} styleReset 必须是布尔值");
        }
        let write_value = edit
            .get("writeValue")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if edit.contains_key("writeValue") && !edit.get("writeValue").unwrap().is_boolean() {
            bail!("edit {index} writeValue 必须是布尔值");
        }
        if write_value {
            if let Some(kind) = edit.get("kind").and_then(|v| v.as_str()) {
                if !matches!(kind, "formula" | "blank" | "clear" | "value") {
                    bail!("edit {index} kind 无效: {kind}");
                }
                if kind == "formula" {
                    let formula = edit
                        .get("formula")
                        .and_then(|v| v.as_str())
                        .context("formula 动作缺少 formula")?;
                    if formula.trim().is_empty() || formula.len() > 8192 {
                        bail!("edit {index} 公式无效");
                    }
                    check_plain_text(formula, "formula")?;
                }
            }
            if let Some(value) = edit.get("value") {
                if let Some(text) = value.as_str() {
                    if text.chars().count() > 32_767 {
                        bail!("edit {index} 文本过长");
                    }
                    check_plain_text(text, "value")?;
                } else if let Some(number) = value.as_f64() {
                    if !number.is_finite() {
                        bail!("edit {index} 数字无效");
                    }
                } else if !value.is_boolean() && !value.is_null() {
                    bail!("edit {index} value 类型无效");
                }
            }
        } else if !edit.contains_key("style")
            && edit.get("styleReset").and_then(|v| v.as_bool()) != Some(true)
        {
            bail!("edit {index} 既无值也无样式");
        }
    }
    Ok(())
}

async fn run_xlsx_node(
    args: &[&str],
    input: &[u8],
    stdin: Option<&[u8]>,
    output_file: Option<&str>,
    max_output: usize,
    timeout: Duration,
) -> Result<(std::process::Output, Option<Vec<u8>>)> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _slot = SLOTS.acquire().await?;
    let node = resolve_node()?.canonicalize()?;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::write(dir.join("xlsx.cjs"), XLSX)?;
    fs::write(dir.join("xlsx_gateway.cjs"), XLSX_GATEWAY)?;
    fs::write(dir.join("input.xlsx"), input)?;
    let mut command = Command::new(node);
    command
        .env_clear()
        .current_dir(dir)
        .args(["--max-old-space-size=384", "xlsx.cjs"])
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().context("spawn xlsx engine")?;
    if let Some(payload) = stdin {
        use tokio::io::AsyncWriteExt;
        let mut pipe = child.stdin.take().context("no stdin")?;
        pipe.write_all(payload).await?;
        pipe.shutdown().await?;
    }
    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| anyhow!("xlsx engine timed out after {}s", timeout.as_secs()))??;
    let body = if output.status.success() {
        if let Some(name) = output_file {
            if fs::metadata(dir.join(name)).is_ok() {
                let bytes = fs::read(dir.join(name)).context("读取 xlsx 引擎输出失败")?;
                if bytes.len() > max_output {
                    bail!("xlsx 引擎输出超过大小上限");
                }
                Some(bytes)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    Ok((output, body))
}

fn xlsx_error(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr)
        .trim()
        .chars()
        .take(500)
        .collect::<String>()
}

/// Apply a validated cell-edit batch through xlsx.cjs (xlsx-gateway). The
/// engine only receives bytes + allow-listed action JSON; it returns candidate
/// bytes plus formula/diff metadata. Rust validates every field before this
/// point and the candidate again after (see `xlsx_validate`).
pub async fn apply_xlsx_txn(bytes: Vec<u8>, action: &Value) -> Result<NodeXlsxOutcome> {
    validate_xlsx_action(action)?;
    if bytes.len() > MAX_RUNTIME_BYTES {
        bail!("工作簿超过大小上限");
    }
    let (output, body) = run_xlsx_node(
        &["apply", "input.xlsx", "output.xlsx"],
        &bytes,
        Some(action.to_string().as_bytes()),
        Some("output.xlsx"),
        MAX_RUNTIME_BYTES,
        Duration::from_secs(20),
    )
    .await?;
    if !output.status.success() {
        bail!("{}", xlsx_error(&output));
    }
    if output.stdout.len() > MAX_XLSX_META_BYTES {
        bail!("xlsx 引擎元数据过大");
    }
    let meta: Value = serde_json::from_slice(&output.stdout).context("xlsx 引擎输出无法解析")?;
    let out = body.context("xlsx 引擎未生成候选文件")?;
    if out.is_empty() {
        bail!("xlsx 引擎输出为空");
    }
    Ok(NodeXlsxOutcome { bytes: out, meta })
}

/// Read-only workbook view for the grid: sheets, rows/cols, merges, styles,
/// number formats, formulas and their trust state. Never writes anything.
pub async fn load_xlsx_view(bytes: Vec<u8>) -> Result<Value> {
    if bytes.len() > MAX_RUNTIME_BYTES {
        bail!("工作簿超过大小上限");
    }
    let (output, body) = run_xlsx_node(
        &["load", "input.xlsx", "view.json"],
        &bytes,
        None,
        Some("view.json"),
        MAX_XLSX_MODEL_BYTES,
        Duration::from_secs(20),
    )
    .await?;
    if !output.status.success() {
        bail!("{}", xlsx_error(&output));
    }
    let body = body.context("xlsx 引擎未生成视图")?;
    let mut view: Value = serde_json::from_slice(&body).context("xlsx 视图无法解析")?;
    if let Some(obj) = view.as_object_mut() {
        obj.insert("schema".into(), json!("harness-xlsx-view/1"));
    }
    Ok(view)
}

/// Read-only feature census (used by inspect/capabilities).
pub async fn inspect_xlsx(bytes: Vec<u8>) -> Result<Value> {
    if bytes.len() > MAX_RUNTIME_BYTES {
        bail!("工作簿超过大小上限");
    }
    let (output, _) = run_xlsx_node(
        &["inspect", "input.xlsx"],
        &bytes,
        None,
        None,
        MAX_XLSX_META_BYTES,
        Duration::from_secs(20),
    )
    .await?;
    if !output.status.success() {
        bail!("{}", xlsx_error(&output));
    }
    if output.stdout.len() > MAX_XLSX_META_BYTES {
        bail!("xlsx 引擎输出过大");
    }
    serde_json::from_slice(&output.stdout).context("xlsx 检查结果无法解析")
}

// ===================== P4 DOCX engine (restricted Node subprocess) =====================

/// Structured outcome of a docx-engine transaction: candidate bytes plus the
/// complete-SaveBlock plan summary (counts only, never trusted for validation).
pub struct NodeDocxOutcome {
    pub bytes: Vec<u8>,
    pub meta: Value,
}

const MAX_DOCX_META_BYTES: usize = 2 * 1024 * 1024;
const MAX_DOCX_VIEW_BYTES: usize = 32 * 1024 * 1024;

fn check_docx_hex_color(value: &Value, label: &str) -> Result<()> {
    match value {
        Value::Null => Ok(()),
        Value::String(text) if text == "auto" => Ok(()),
        Value::String(text) if text.len() == 6 && text.chars().all(|c| c.is_ascii_hexdigit()) => {
            Ok(())
        }
        _ => bail!("{label} 必须是 6 位十六进制颜色或 auto"),
    }
}

fn check_docx_runs(runs: &Value, label: &str) -> Result<()> {
    let arr = runs
        .as_array()
        .with_context(|| format!("{label} 必须是数组"))?;
    if arr.is_empty() || arr.len() > 400 {
        bail!("{label} 数量须为 1..400");
    }
    let mut total = 0usize;
    for run in arr {
        let obj = run.as_object().context("run 必须是对象")?;
        for key in obj.keys() {
            if !matches!(
                key.as_str(),
                "text" | "bold" | "italic" | "underline" | "color"
            ) {
                bail!("{label} run 包含不允许的字段: {key}");
            }
        }
        let text = obj
            .get("text")
            .and_then(|v| v.as_str())
            .context("run 缺少 text")?;
        check_plain_text(text, "run text")?;
        total += text.chars().count();
        for flag in ["bold", "italic", "underline"] {
            if let Some(value) = obj.get(flag) {
                if !value.is_boolean() {
                    bail!("run.{flag} 必须是布尔值");
                }
            }
        }
        if let Some(color) = obj.get("color") {
            check_docx_hex_color(color, "run.color")?;
        }
    }
    if total > 40_000 {
        bail!("{label} 文本超出上限");
    }
    Ok(())
}

fn check_docx_range(action: &Value, label: &str) -> Result<()> {
    let start = action
        .get("start")
        .and_then(|v| v.as_u64())
        .context("缺少 start")?;
    let end = action
        .get("end")
        .and_then(|v| v.as_u64())
        .context("缺少 end")?;
    if start > end || end > 1_000_000 {
        bail!("{label} 字符区间无效");
    }
    if let Some(expected) = action.get("expected") {
        let text = expected.as_str().context("expected 必须是字符串")?;
        check_plain_text(text, "expected")?;
    }
    Ok(())
}

/// Validate one docx.cjs allow-listed action before it reaches the engine.
/// Kept separate so both the server runtime and tests can assert rejection of
/// arbitrary paths, scripts, URLs, unknown actions and oversized payloads.
pub fn validate_docx_action(action: &Value) -> Result<()> {
    let obj = action.as_object().context("docx 动作必须是 JSON 对象")?;
    let name = obj
        .get("action")
        .and_then(|v| v.as_str())
        .context("docx 动作缺少 action")?;
    let allowed_keys: &[&str] = match name {
        "applyBlocks" => &["action", "edits"],
        "replaceRange" => &[
            "action",
            "docxIndex",
            "start",
            "end",
            "expected",
            "replacement",
            "format",
        ],
        "formatRange" => &["action", "docxIndex", "start", "end", "expected", "format"],
        "setStyle" => &["action", "docxIndex", "style"],
        "insertParagraph" => &[
            "action", "before", "after", "text", "runs", "style", "list", "numDef",
        ],
        "deleteParagraph" => &["action", "docxIndex"],
        "mergeParagraphs" => &["action", "into", "docxIndex"],
        "setTableCell" => &["action", "docxIndex", "row", "col", "paras", "expected"],
        "imageSize" => &["action", "docxIndex", "widthPx", "heightPx"],
        "splitParagraph" => &["action", "docxIndex", "at", "expected"],
        "replaceRuns" => &["action", "docxIndex", "runs", "style", "type", "list"],
        "replaceTableCellRuns" => &["action", "docxIndex", "row", "col", "paras"],
        "tableEdit" => &["action", "docxIndex", "edit", "index"],
        "setList" => &["action", "docxIndex", "kind", "numId", "ilvl"],
        other => bail!("不支持的 docx 动作: {other}"),
    };
    for key in obj.keys() {
        if !allowed_keys.contains(&key.as_str()) {
            bail!("docx 动作包含不允许的字段: {key}");
        }
    }
    let index = |key: &str| -> Result<u64> {
        let value = obj
            .get(key)
            .and_then(|v| v.as_u64())
            .context(format!("缺少 {key}"))?;
        if value > 20_000 {
            bail!("{key} 超出范围");
        }
        Ok(value)
    };
    let check_format = |value: Option<&Value>| -> Result<()> {
        let Some(value) = value else { return Ok(()) };
        let map = value.as_object().context("format 必须是对象")?;
        for key in map.keys() {
            if !matches!(key.as_str(), "bold" | "italic" | "underline" | "color") {
                bail!("format 包含不允许的字段: {key}");
            }
        }
        for flag in ["bold", "italic", "underline"] {
            if let Some(v) = map.get(flag) {
                if !v.is_boolean() {
                    bail!("format.{flag} 必须是布尔值");
                }
            }
        }
        if let Some(color) = map.get("color") {
            check_docx_hex_color(color, "format.color")?;
        }
        Ok(())
    };
    match name {
        "applyBlocks" => {
            let edits = obj
                .get("edits")
                .and_then(|v| v.as_array())
                .context("缺少 edits")?;
            if edits.is_empty() || edits.len() > 500 {
                bail!("edits 数量须为 1..500");
            }
            for edit in edits {
                let e = edit.as_object().context("edit 必须是对象")?;
                for key in e.keys() {
                    if !matches!(
                        key.as_str(),
                        "docxIndex"
                            | "runs"
                            | "styleId"
                            | "removeStyle"
                            | "type"
                            | "list"
                            | "delete"
                    ) {
                        bail!("edit 包含不允许的字段: {key}");
                    }
                }
                let idx = e
                    .get("docxIndex")
                    .and_then(|v| v.as_u64())
                    .context("edit 缺少 docxIndex")?;
                if idx > 20_000 {
                    bail!("edit.docxIndex 超出范围");
                }
                if e.get("delete").and_then(|v| v.as_bool()) == Some(true) {
                    continue;
                }
                check_docx_runs(e.get("runs").context("edit 缺少 runs")?, "edit.runs")?;
                if let Some(style) = e.get("styleId").and_then(|v| v.as_str()) {
                    if style.is_empty()
                        || style.len() > 80
                        || !style
                            .chars()
                            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                    {
                        bail!("edit.styleId 无效");
                    }
                }
                if let Some(kind) = e.get("type").and_then(|v| v.as_str()) {
                    if !matches!(kind, "paragraph" | "heading" | "listItem") {
                        bail!("edit.type 无效");
                    }
                }
            }
        }
        "replaceRange" => {
            index("docxIndex")?;
            check_docx_range(action, "replaceRange")?;
            check_format(obj.get("format"))?;
            if let Some(replacement) = obj.get("replacement") {
                let text = replacement.as_str().context("replacement 必须是字符串")?;
                check_plain_text(text, "replacement")?;
                if text.contains('\n') || text.contains('\t') {
                    bail!("replacement 不能包含换行或制表符");
                }
            }
        }
        "formatRange" => {
            index("docxIndex")?;
            check_docx_range(action, "formatRange")?;
            let format = obj.get("format").context("formatRange 需要 format")?;
            check_format(Some(format))?;
        }
        "setStyle" => {
            index("docxIndex")?;
            let style = obj
                .get("style")
                .and_then(|v| v.as_str())
                .context("缺少 style")?;
            if style.is_empty()
                || style.len() > 80
                || !style
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
            {
                bail!("style 无效");
            }
        }
        "insertParagraph" => {
            if obj.contains_key("before") == obj.contains_key("after") {
                bail!("insertParagraph 需要且只能指定 before 或 after");
            }
            if let Some(v) = obj.get("before").or_else(|| obj.get("after")) {
                let n = v.as_u64().context("锚点必须是整数")?;
                if n > 20_000 {
                    bail!("锚点超出范围");
                }
            }
            if let Some(text) = obj.get("text") {
                let text = text.as_str().context("text 必须是字符串")?;
                check_plain_text(text, "text")?;
                if text.is_empty() {
                    bail!("text 不能为空");
                }
            }
            if let Some(runs) = obj.get("runs") {
                check_docx_runs(runs, "insert.runs")?;
            }
            if !obj.contains_key("text") && !obj.contains_key("runs") {
                bail!("insertParagraph 需要 text 或 runs");
            }
            if let Some(style) = obj.get("style").and_then(|v| v.as_str()) {
                if style.is_empty()
                    || style.len() > 80
                    || !style
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                {
                    bail!("insert.style 无效");
                }
            }
            if let Some(list) = obj.get("list") {
                let list = list.as_object().context("list 必须是对象")?;
                for key in list.keys() {
                    if !matches!(key.as_str(), "kind" | "numId" | "ilvl") {
                        bail!("list 包含不允许的字段: {key}");
                    }
                }
                if !matches!(
                    list.get("kind").and_then(|v| v.as_str()),
                    Some("bullet" | "ordered")
                ) {
                    bail!("list.kind 无效");
                }
                let num = list
                    .get("numId")
                    .and_then(|v| v.as_str())
                    .context("list 缺少 numId")?;
                if num.is_empty()
                    || num.len() > 20
                    || !num.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    bail!("list.numId 无效");
                }
                if let Some(ilvl) = list.get("ilvl").and_then(|v| v.as_u64()) {
                    if ilvl > 8 {
                        bail!("list.ilvl 超出范围");
                    }
                }
            }
            if let Some(def) = obj.get("numDef") {
                let def = def.as_object().context("numDef 必须是对象")?;
                for key in def.keys() {
                    if !matches!(key.as_str(), "kind" | "levels") {
                        bail!("numDef 包含不允许的字段: {key}");
                    }
                }
                if !matches!(
                    def.get("kind").and_then(|v| v.as_str()),
                    Some("bullet" | "ordered")
                ) {
                    bail!("numDef.kind 无效");
                }
                if let Some(levels) = def.get("levels").and_then(|v| v.as_array()) {
                    if levels.len() > 9 {
                        bail!("numDef.levels 最多 9 级");
                    }
                }
            }
        }
        "deleteParagraph" => {
            index("docxIndex")?;
        }
        "mergeParagraphs" => {
            index("into")?;
            index("docxIndex")?;
        }
        "setTableCell" => {
            index("docxIndex")?;
            let row = obj
                .get("row")
                .and_then(|v| v.as_u64())
                .context("缺少 row")?;
            let col = obj
                .get("col")
                .and_then(|v| v.as_u64())
                .context("缺少 col")?;
            if row > 1000 || col > 200 {
                bail!("row/col 超出范围");
            }
            let paras = obj
                .get("paras")
                .and_then(|v| v.as_array())
                .context("缺少 paras")?;
            if paras.is_empty() || paras.len() > 20 {
                bail!("paras 数量须为 1..20");
            }
            for para in paras {
                let text = para.as_str().context("paras 必须是字符串数组")?;
                check_plain_text(text, "paras")?;
            }
        }
        "imageSize" => {
            index("docxIndex")?;
            let width = obj
                .get("widthPx")
                .and_then(|v| v.as_f64())
                .context("缺少 widthPx")?;
            let height = obj
                .get("heightPx")
                .and_then(|v| v.as_f64())
                .context("缺少 heightPx")?;
            if !width.is_finite()
                || !height.is_finite()
                || width <= 4.0
                || width >= 4000.0
                || height <= 4.0
                || height >= 4000.0
            {
                bail!("imageSize 超出范围");
            }
        }
        "splitParagraph" => {
            index("docxIndex")?;
            let at = obj.get("at").and_then(|v| v.as_u64()).context("缺少 at")?;
            if at > 40_000 {
                bail!("at 超出范围");
            }
            let expected = obj
                .get("expected")
                .and_then(|v| v.as_str())
                .context("缺少 expected")?;
            check_plain_text(expected, "expected")?;
        }
        "replaceRuns" => {
            index("docxIndex")?;
            check_docx_runs(obj.get("runs").context("缺少 runs")?, "replaceRuns.runs")?;
            if let Some(style) = obj.get("style").and_then(|v| v.as_str()) {
                if style.is_empty()
                    || style.len() > 80
                    || !style
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                {
                    bail!("replaceRuns.style 无效");
                }
            }
            if let Some(kind) = obj.get("type").and_then(|v| v.as_str()) {
                if !matches!(kind, "paragraph" | "heading" | "listItem") {
                    bail!("replaceRuns.type 无效");
                }
            }
            if let Some(list) = obj.get("list") {
                if !list.is_null() {
                    let list = list.as_object().context("replaceRuns.list 必须是对象")?;
                    for key in list.keys() {
                        if !matches!(key.as_str(), "kind" | "numId" | "ilvl") {
                            bail!("replaceRuns.list 包含不允许的字段: {key}");
                        }
                    }
                    if !matches!(
                        list.get("kind").and_then(|v| v.as_str()),
                        Some("bullet" | "ordered")
                    ) {
                        bail!("replaceRuns.list.kind 无效");
                    }
                    let num = list
                        .get("numId")
                        .and_then(|v| v.as_str())
                        .context("replaceRuns.list 缺少 numId")?;
                    if num.is_empty()
                        || num.len() > 20
                        || !num.chars().all(|c| c.is_ascii_alphanumeric())
                    {
                        bail!("replaceRuns.list.numId 无效");
                    }
                }
            }
        }
        "replaceTableCellRuns" => {
            index("docxIndex")?;
            let row = obj
                .get("row")
                .and_then(|v| v.as_u64())
                .context("缺少 row")?;
            let col = obj
                .get("col")
                .and_then(|v| v.as_u64())
                .context("缺少 col")?;
            if row > 1000 || col > 200 {
                bail!("row/col 超出范围");
            }
            let paras = obj
                .get("paras")
                .and_then(|v| v.as_array())
                .context("缺少 paras")?;
            if paras.is_empty() || paras.len() > 20 {
                bail!("paras 数量须为 1..20");
            }
            for para in paras {
                let runs = para.get("runs").context("para 缺少 runs")?;
                check_docx_runs(runs, "para.runs")?;
            }
        }
        "tableEdit" => {
            index("docxIndex")?;
            let edit = obj
                .get("edit")
                .and_then(|v| v.as_str())
                .context("缺少 edit")?;
            if !matches!(
                edit,
                "insert_row" | "delete_row" | "insert_column" | "delete_column"
            ) {
                bail!("tableEdit.edit 无效");
            }
            let at = obj
                .get("index")
                .and_then(|v| v.as_u64())
                .context("缺少 index")?;
            if at > 1000 {
                bail!("tableEdit.index 超出范围");
            }
        }
        "setList" => {
            index("docxIndex")?;
            if let Some(kind) = obj.get("kind").and_then(|v| v.as_str()) {
                if !matches!(kind, "bullet" | "ordered") {
                    bail!("setList.kind 无效");
                }
                let num = obj
                    .get("numId")
                    .and_then(|v| v.as_str())
                    .context("setList 缺少 numId")?;
                if num.is_empty()
                    || num.len() > 20
                    || !num.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    bail!("setList.numId 无效");
                }
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

async fn run_docx_node(
    args: &[&str],
    input: &[u8],
    stdin: Option<&[u8]>,
    output_file: Option<&str>,
    max_output: usize,
    timeout: Duration,
) -> Result<(std::process::Output, Option<Vec<u8>>)> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _slot = SLOTS.acquire().await?;
    let node = resolve_node()?.canonicalize()?;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::write(dir.join("docx.cjs"), DOCX)?;
    fs::write(dir.join("docx_engine.cjs"), DOCX_ENGINE)?;
    fs::write(dir.join("input.docx"), input)?;
    let mut command = Command::new(node);
    command
        .env_clear()
        .current_dir(dir)
        .args(["--max-old-space-size=512", "docx.cjs"])
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().context("spawn docx engine")?;
    if let Some(payload) = stdin {
        use tokio::io::AsyncWriteExt;
        let mut pipe = child.stdin.take().context("no stdin")?;
        pipe.write_all(payload).await?;
        pipe.shutdown().await?;
    }
    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| anyhow!("docx engine timed out after {}s", timeout.as_secs()))??;
    if output.stdout.len() > 64 * 1024 {
        bail!("docx 引擎输出过大");
    }
    let body = if output.status.success() {
        if let Some(name) = output_file {
            if fs::metadata(dir.join(name)).is_ok() {
                let bytes = fs::read(dir.join(name)).context("读取 docx 引擎输出失败")?;
                if bytes.len() > max_output {
                    bail!("docx 引擎输出超过大小上限");
                }
                Some(bytes)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    Ok((output, body))
}

fn docx_error(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr)
        .trim()
        .chars()
        .take(600)
        .collect::<String>()
}

/// Read-only DOCX view: blocks, runs, styles, numbering, tables, media,
/// hyperlinks, sections/header/footer and protection flags. Never writes.
pub async fn parse_docx_view(bytes: Vec<u8>) -> Result<Value> {
    if bytes.len() > MAX_RUNTIME_BYTES {
        bail!("文档超过大小上限");
    }
    let (output, body) = run_docx_node(
        &["parse", "input.docx", "view.json"],
        &bytes,
        None,
        Some("view.json"),
        MAX_DOCX_VIEW_BYTES,
        Duration::from_secs(20),
    )
    .await?;
    if !output.status.success() {
        bail!("{}", docx_error(&output));
    }
    let body = body.context("docx 引擎未生成视图")?;
    serde_json::from_slice(&body).context("docx 视图无法解析")
}

/// Apply one validated docx action through docx.cjs (docx-engine). The engine
/// receives bytes + allow-listed action JSON only and writes the complete
/// candidate package built from an ordered SaveBlock plan.
pub async fn apply_docx_txn(bytes: Vec<u8>, action: &Value) -> Result<NodeDocxOutcome> {
    validate_docx_action(action)?;
    if bytes.len() > MAX_RUNTIME_BYTES {
        bail!("文档超过大小上限");
    }
    let (output, body) = run_docx_node(
        &["apply", "input.docx", "output.docx"],
        &bytes,
        Some(action.to_string().as_bytes()),
        Some("output.docx"),
        MAX_RUNTIME_BYTES,
        Duration::from_secs(20),
    )
    .await?;
    if !output.status.success() {
        bail!("{}", docx_error(&output));
    }
    if output.stdout.len() > MAX_DOCX_META_BYTES {
        bail!("docx 引擎元数据过大");
    }
    let meta: Value = serde_json::from_slice(&output.stdout).context("docx 引擎输出无法解析")?;
    let out = body.context("docx 引擎未生成候选文件")?;
    if out.is_empty() {
        bail!("docx 引擎输出为空");
    }
    Ok(NodeDocxOutcome { bytes: out, meta })
}
