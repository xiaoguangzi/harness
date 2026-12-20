//! Install one agent skill from a public GitHub repository.
//!
//! This deliberately uses the plugin archive downloader and extractor rather
//! than invoking git or a shell. The selected directory is validated before
//! it is moved into the user's skill directory.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Tool, ToolOutput, parse_input, scheduling};

const NAME: &str = "install_skill";
const MAX_SKILL_BYTES: u64 = 512 << 20;
const MAX_SKILL_FILES: usize = 50_000;

pub struct InstallSkillTool;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    owner: String,
    repo: String,
    /// Directory containing SKILL.md, relative to the repository root.
    path: String,
    #[serde(rename = "ref")]
    git_ref: Option<String>,
}

#[async_trait]
impl Tool for InstallSkillTool {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        "Install one skill from a public GitHub repository into the Harness-only user-level ~/.harness/skills directory. Downloads the repository archive safely, validates the selected directory's SKILL.md, refuses an existing destination, and makes the skill available in the next conversation or after reload."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "owner": {"type": "string", "description": "GitHub repository owner."},
                "repo": {"type": "string", "description": "GitHub repository name."},
                "path": {"type": "string", "description": "Directory within the repository containing SKILL.md."},
                "ref": {"type": "string", "description": "Branch, tag, or commit. Defaults to HEAD."}
            },
            "required": ["owner", "repo", "path"],
            "additionalProperties": false
        })
    }

    fn access(&self, _input: &Value) -> scheduling::Access {
        scheduling::Access::Startup
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: Input = match parse_input(input) {
            Ok(input) => input,
            Err(error) => return error,
        };
        if crate::security::sandbox::active().is_some_and(|sandbox| !sandbox.allows_network()) {
            return ToolOutput::error(
                "The sandbox allows no network access, so install_skill cannot download a skill.",
            );
        }
        let result = tokio::task::spawn_blocking(move || install(input)).await;
        match result {
            Ok(Ok(path)) => ToolOutput::ok(format!(
                "Installed skill at {}. It will appear in the next conversation or after reload.",
                path.display()
            )),
            Ok(Err(error)) => ToolOutput::error(format!("Skill installation refused: {error}")),
            Err(error) => ToolOutput::error(format!("Skill installation failed: {error}")),
        }
    }
}

fn install(input: Input) -> Result<PathBuf, String> {
    validate_component(&input.owner, "owner")?;
    validate_component(&input.repo, "repo")?;
    let relative = relative_path(&input.path)?;
    if let Some(git_ref) = input.git_ref.as_deref() {
        validate_ref(git_ref)?;
    }

    let url = github_archive_url(&input.owner, &input.repo, input.git_ref.as_deref())?;
    let data = crate::extensions::plugins::archive::hosted_bytes(&url, 100 << 20)
        .map_err(|error| error.to_string())?;
    let extracted = tempfile::tempdir().map_err(|error| error.to_string())?;
    crate::extensions::plugins::archive::unpack_github(&data, extracted.path())
        .map_err(|error| error.to_string())?;

    let repo_root = archive_root(extracted.path()).map_err(|error| error.to_string())?;
    let source = repo_root.join(&relative);
    let metadata = fs::symlink_metadata(&source)
        .map_err(|error| format!("source path is unavailable: {error}"))?;
    if metadata.file_type().is_symlink() {
        return Err("selected source is a symlink".into());
    }
    if !metadata.is_dir() {
        return Err("selected source is not a directory".into());
    }
    crate::extensions::skills::validate_skill_dir(&source)?;

    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("selected directory has no valid name")?;
    validate_component(name, "skill directory")?;
    let home = std::env::home_dir().ok_or("cannot determine the user's home directory")?;
    let harness = home.join(".harness");
    let root = harness.join("skills");
    crate::subagent::worktree::check_write(&root)?;
    if let Some(sandbox) = crate::security::sandbox::active() {
        sandbox.check_write(&root)?;
    }
    ensure_directory(&harness)?;
    ensure_directory(&root)?;
    let destination = root.join(name);
    if fs::symlink_metadata(&destination).is_ok() {
        return Err(format!(
            "destination {} already exists",
            destination.display()
        ));
    }

    let staging = tempfile::Builder::new()
        .prefix(".install-skill-")
        .tempdir_in(&root)
        .map_err(|error| format!("cannot create staging directory: {error}"))?;
    let staged = staging.path().join(name);
    fs::create_dir(&staged).map_err(|error| error.to_string())?;
    copy_regular_tree(&source, &staged).map_err(|error| format!("cannot copy skill: {error}"))?;

    // Do not replace anything if another installer won the race.
    if fs::symlink_metadata(&destination).is_ok() {
        return Err(format!(
            "destination {} already exists",
            destination.display()
        ));
    }
    fs::rename(&staged, &destination)
        .map_err(|error| format!("cannot install {}: {error}", destination.display()))?;
    Ok(destination)
}

fn validate_component(value: &str, label: &str) -> Result<(), String> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains(['/', '\\', '\0', ':', '?', '#'])
        || !value.chars().all(|c| !c.is_control())
    {
        return Err(format!("invalid {label}"));
    }
    Ok(())
}

fn validate_ref(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.starts_with('/')
        || value.ends_with('/')
        || value.contains(['\\', '?', '#', '\0'])
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || !value.chars().all(|c| !c.is_control())
    {
        return Err("invalid ref".into());
    }
    Ok(())
}

fn relative_path(value: &str) -> Result<PathBuf, String> {
    if value.is_empty() || value.contains(['\\', '\0', ':']) {
        return Err("path must be a relative repository path".into());
    }
    let path = Path::new(value);
    if path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("path must not be absolute or contain `.` or `..`".into());
    }
    Ok(path.to_path_buf())
}

fn github_archive_url(owner: &str, repo: &str, git_ref: Option<&str>) -> Result<String, String> {
    // The owner and repo were validated above, so neither can inject URL syntax.
    // GitHub's endpoint without a ref uses the repository's default branch.
    let archive_ref = git_ref.unwrap_or("HEAD");
    Ok(format!(
        "https://github.com/{owner}/{repo}/archive/{archive_ref}.zip"
    ))
}

fn ensure_directory(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(format!("{} is not a regular directory", path.display()))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(path)
            .map_err(|error| format!("cannot create {}: {error}", path.display())),
        Err(error) => Err(format!("cannot inspect {}: {error}", path.display())),
    }
}

fn archive_root(root: &Path) -> io::Result<PathBuf> {
    let mut entries = fs::read_dir(root)?.collect::<Result<Vec<_>, _>>()?;
    if entries.len() == 1 && entries[0].file_type()?.is_dir() {
        return Ok(entries.pop().unwrap().path());
    }
    Ok(root.to_path_buf())
}

fn copy_regular_tree(source: &Path, destination: &Path) -> io::Result<()> {
    let mut budget = CopyBudget {
        files: MAX_SKILL_FILES,
        bytes: MAX_SKILL_BYTES,
    };
    copy_dir(source, destination, &mut budget)
}

struct CopyBudget {
    files: usize,
    bytes: u64,
}

fn copy_dir(source: &Path, destination: &Path, budget: &mut CopyBudget) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        let metadata = fs::symlink_metadata(&source_path)?;
        let kind = metadata.file_type();
        if kind.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "skill contains a symlink",
            ));
        }
        if kind.is_dir() {
            fs::create_dir(&destination_path)?;
            copy_dir(&source_path, &destination_path, budget)?;
        } else if kind.is_file() {
            budget.files = budget
                .files
                .checked_sub(1)
                .ok_or_else(|| io::Error::other("skill has too many files"))?;
            budget.bytes = budget
                .bytes
                .checked_sub(metadata.len())
                .ok_or_else(|| io::Error::other("skill exceeds the unpacked size limit"))?;
            let mut input = File::open(&source_path)?;
            let mut output = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&destination_path)?;
            io::copy(&mut input, &mut output)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "skill contains a non-regular file",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_unsafe_repository_paths() {
        assert!(relative_path("../skill").is_err());
        assert!(relative_path("/skill").is_err());
        assert!(relative_path("skill\\nested").is_err());
        assert!(relative_path("skills/review").is_ok());
        assert!(validate_component("owner/repo", "repo").is_err());
        assert!(validate_ref("feature/one").is_ok());
        assert!(validate_ref("../main").is_err());
        assert!(
            github_archive_url("owner", "repo", Some("feature/one"))
                .unwrap()
                .ends_with("/archive/feature/one.zip")
        );
        assert!(
            github_archive_url("owner", "repo", None)
                .unwrap()
                .ends_with("/archive/HEAD.zip")
        );
    }

    #[test]
    fn copies_regular_skill_tree_without_overwriting() {
        let source = tempfile::tempdir().unwrap();
        fs::create_dir(source.path().join("references")).unwrap();
        fs::write(source.path().join("SKILL.md"), b"skill").unwrap();
        fs::write(source.path().join("references").join("guide.md"), b"guide").unwrap();
        let destination_root = tempfile::tempdir().unwrap();
        let destination = destination_root.path().join("skill");
        fs::create_dir(&destination).unwrap();
        copy_regular_tree(source.path(), &destination).unwrap();
        assert_eq!(fs::read(destination.join("SKILL.md")).unwrap(), b"skill");
        assert_eq!(
            fs::read(destination.join("references/guide.md")).unwrap(),
            b"guide"
        );
    }
}
