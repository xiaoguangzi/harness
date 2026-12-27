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

const KIT_FILES: &[(&str, &str)] = &[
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
            && (sub.ends_with(".js") || sub.ends_with(".mjs"))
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
    find_on_path("node").ok_or_else(|| anyhow!("node not found on PATH; install Node.js 20+"))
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
