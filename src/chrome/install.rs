//! `harness chrome …`: writing the extension's files where the browser can
//! load them from, registering the native messaging host with the Chromium
//! browsers installed, and saying how things stand.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{EXTENSION_ID, HOST_NAME, client};

pub const USAGE: &str = "\
Usage: harness chrome <command>

Lets the model use your own Chrome through an extension: the chrome_* tools, in
conversations started with --chrome (or with \"chrome\": true in the settings).

Commands:
  install     Write the extension to ~/harness-extension and register this harness
              as its native host with the Chromium browsers found; then says how to load it
  status      What is installed, and whether a browser is connected (the default)
  uninstall   Remove the extension's files and the native host registrations

In a conversation: /chrome lists instances; /chrome select <instance> chooses one;
/chrome reconnect reconnects to the same instance without replaying any action.
";

/// The extension, as the files `install` writes.
const EXTENSION: [(&str, &str); 7] = [
    ("manifest.json", include_str!("extension/manifest.json")),
    ("background.js", include_str!("extension/background.js")),
    ("page.js", include_str!("extension/page.js")),
    ("driver.js", include_str!("extension/driver.js")),
    ("ownership.js", include_str!("extension/ownership.js")),
    ("popup.html", include_str!("extension/popup.html")),
    ("popup.js", include_str!("extension/popup.js")),
];

/// Chromium browsers and where each keeps its data: under
/// `~/Library/Application Support` on macOS, under `~/.config` on Linux.
/// Each looks for native hosts in `NativeMessagingHosts` there.
const BROWSERS: [(&str, &str, &str); 9] = [
    ("Google Chrome", "Google/Chrome", "google-chrome"),
    ("Google Chrome Beta", "Google/Chrome Beta", "google-chrome-beta"),
    ("Google Chrome Dev", "Google/Chrome Dev", "google-chrome-unstable"),
    ("Google Chrome Canary", "Google/Chrome Canary", "google-chrome-canary"),
    ("Chromium", "Chromium", "chromium"),
    ("Microsoft Edge", "Microsoft Edge", "microsoft-edge"),
    ("Brave", "BraveSoftware/Brave-Browser", "BraveSoftware/Brave-Browser"),
    ("Vivaldi", "Vivaldi", "vivaldi"),
    ("Arc", "Arc/User Data", "arc"),
];

/// Runs `harness chrome <args>`; returns what to print.
pub async fn run(args: &[String]) -> Result<Vec<String>> {
    let setup = Setup::current()?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["help" | "-h" | "--help"] => Ok(USAGE.lines().map(String::from).collect()),
        ["install"] => setup.install(),
        ["uninstall" | "remove"] => setup.uninstall(),
        [] | ["status"] => {
            let mut lines = setup.status();
            lines.extend(client::shared().status().await);
            let on = crate::settings::Settings::load().ok().and_then(|s| s.chrome).unwrap_or(false);
            lines.push(if on {
                "tools: on (\"chrome\": true in the settings)".to_string()
            } else {
                "tools: off unless started with --chrome (or set \"chrome\": true in the settings)".to_string()
            });
            Ok(lines)
        }
        _ => bail!("unknown chrome command `{}`; see `harness chrome help`", args.join(" ")),
    }
}

/// The REPL command never changes settings or installs anything. With tools disabled it can
/// still diagnose the installation, but it must not register a session in a user's browser.
pub(crate) async fn conversation(session: &str, args: &[String], enabled: bool) -> Result<Vec<String>> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (select, reconnect) = match args.as_slice() {
        [] | ["status"] => (None, false),
        ["reconnect"] => (None, true),
        ["select", id] => (Some(*id), false),
        _ => bail!("usage: /chrome | /chrome select <instance> | /chrome reconnect"),
    };
    let mut lines = Setup::current()?.status();
    let unavailable = if !enabled {
        Some("Chrome tools are off for this conversation. Start harness with --chrome, or set \"chrome\": true in settings.")
    } else if crate::security::sandbox::active().is_some_and(|s| !s.allows_network()) {
        Some("The sandbox allows no network access, so the Chrome tools are off.")
    } else { None };
    if let Some(reason) = unavailable {
        lines.extend(client::shared().status().await);
        lines.push(format!("conversation {session}: {reason} No request was sent to the extension."));
    } else {
        match client::shared().register(session, select, reconnect).await {
            Ok(status) => lines.extend(status),
            Err(e) => lines.push(format!("conversation {session}: {e}")),
        }
    }
    Ok(lines)
}

/// One path for both the installer's files and the startup check.
fn extension_dir(home: &Path) -> PathBuf {
    home.join("harness-extension")
}

pub(crate) fn installed() -> bool {
    std::env::var_os("HOME").is_some_and(|home| extension_dir(Path::new(&home)).join("manifest.json").is_file())
}

/// Where things go: under `home`, with `exe` as the native host.
struct Setup {
    home: PathBuf,
    exe: PathBuf,
    macos: bool,
}

impl Setup {
    fn current() -> Result<Self> {
        let home = std::env::var_os("HOME").map(PathBuf::from).context("HOME is not set")?;
        let exe = std::env::current_exe().context("finding this program")?;
        Ok(Self { home, exe, macos: cfg!(target_os = "macos") })
    }

    /// A directory the browser's "Load unpacked" dialog can show: unlike
    /// `~/.harness`, a dot directory Finder and file dialogs hide.
    fn extension_dir(&self) -> PathBuf {
        extension_dir(&self.home)
    }

    /// The browsers whose data directory exists, each with the file that
    /// registers the host with it.
    fn browsers(&self) -> Vec<(&'static str, PathBuf)> {
        let base = if self.macos { self.home.join("Library/Application Support") } else { self.home.join(".config") };
        BROWSERS
            .iter()
            .map(|(name, mac, linux)| (*name, base.join(if self.macos { mac } else { linux })))
            .filter(|(_, data)| data.is_dir())
            .map(|(name, data)| (name, data.join("NativeMessagingHosts").join(format!("{HOST_NAME}.json"))))
            .collect()
    }

    fn host_manifest(&self) -> Value {
        json!({
            "name": HOST_NAME,
            "description": "harness: lets the harness coding agent use this browser through its extension",
            "path": self.exe,
            "type": "stdio",
            "allowed_origins": [format!("chrome-extension://{EXTENSION_ID}/")],
        })
    }

    fn show(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        }
    }

    fn install(&self) -> Result<Vec<String>> {
        let dir = self.extension_dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        // Files from an earlier install that this one changes.
        let differs = |(name, text): &(&str, &str)| std::fs::read_to_string(dir.join(name)).ok().as_deref() != Some(*text);
        let changed = dir.join("manifest.json").exists() && EXTENSION.iter().any(differs);
        for (name, text) in EXTENSION {
            std::fs::write(dir.join(name), text).with_context(|| format!("writing {}", dir.join(name).display()))?;
        }
        let mut lines = vec![format!("extension: {}", self.show(&dir))];
        let older = self.home.join(".harness/chrome/extension");
        if older.exists() {
            lines.push(format!(
                "extension: an older copy is still at {}; remove it, and the extension loaded from it",
                self.show(&older)
            ));
        }
        let manifest = serde_json::to_string_pretty(&self.host_manifest())? + "\n";
        let browsers = self.browsers();
        for (name, file) in &browsers {
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
            }
            std::fs::write(file, &manifest).with_context(|| format!("writing {}", file.display()))?;
            lines.push(format!("native host: registered with {name} ({})", self.show(file)));
        }
        if browsers.is_empty() {
            lines.push("native host: no Chromium browser found to register it with; install one, start it once, and run this again".into());
        } else {
            lines.push(format!("              it starts {}; run this again if that moves", self.exe.display()));
        }
        lines.push(String::new());
        lines.push("In each browser, once:".into());
        lines.push("  1. open chrome://extensions and turn on \"Developer mode\"".into());
        lines.push(format!("  2. click \"Load unpacked\" and choose {}", dir.display()));
        if changed {
            lines.push("     (already loaded there? click the reload button on its card: its files changed)".into());
        }
        lines.push("Then start harness with --chrome, or set \"chrome\": true in the settings; `harness chrome status` checks the connection.".into());
        Ok(lines)
    }

    fn uninstall(&self) -> Result<Vec<String>> {
        let mut lines = Vec::new();
        for (name, file) in self.browsers() {
            if file.exists() {
                std::fs::remove_file(&file).with_context(|| format!("removing {}", file.display()))?;
                lines.push(format!("native host: no longer registered with {name}"));
            }
        }
        let dir = self.extension_dir();
        if dir.exists() {
            std::fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
            lines.push(format!("extension: removed {}", self.show(&dir)));
        }
        if lines.is_empty() {
            lines.push("nothing was installed".into());
        } else {
            lines.push("Remove \"harness\" at chrome://extensions too, in each browser it was loaded in.".into());
        }
        Ok(lines)
    }

    /// What is installed, without the browser's side.
    fn status(&self) -> Vec<String> {
        let dir = self.extension_dir();
        let written = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
        let mut lines = vec![if EXTENSION.iter().all(|(name, text)| written(name).as_deref() == Some(*text)) {
            format!("extension: {} (load it at chrome://extensions with \"Load unpacked\")", self.show(&dir))
        } else if written("manifest.json").is_some() {
            format!("extension: {} is not this harness's version; run `harness chrome install`, then reload it in the browser", self.show(&dir))
        } else {
            "extension: not installed; run `harness chrome install`".to_string()
        }];
        let mut registered = false;
        for (name, file) in self.browsers() {
            let manifest: Option<Value> = std::fs::read_to_string(&file).ok().and_then(|text| serde_json::from_str(&text).ok());
            let Some(manifest) = manifest else { continue };
            registered = true;
            let path = manifest["path"].as_str().unwrap_or_default();
            lines.push(if Path::new(path) == self.exe {
                format!("native host: registered with {name}")
            } else if Path::new(path).is_file() {
                format!("native host: registered with {name}, starting {path} (not this harness, {})", self.exe.display())
            } else {
                format!("native host: registered with {name}, but {path} is gone; run `harness chrome install`")
            });
        }
        if !registered {
            lines.push("native host: not registered with any browser; run `harness chrome install`".into());
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_for_the_browsers_there_and_removes_it_again() {
        let home = tempfile::tempdir().unwrap();
        let exe = home.path().join("bin/harness");
        std::fs::create_dir_all(home.path().join("bin")).unwrap();
        std::fs::write(&exe, "").unwrap();
        for (macos, data) in [(true, "Library/Application Support/Google/Chrome"), (false, ".config/microsoft-edge")] {
            let setup = Setup { home: home.path().to_path_buf(), exe: exe.clone(), macos };
            assert_eq!(setup.extension_dir(), home.path().join("harness-extension"), "not in a dot directory the dialog hides");
            assert!(setup.status().join("\n").contains("extension: not installed"));
            std::fs::create_dir_all(home.path().join(data)).unwrap();

            let lines = setup.install().unwrap().join("\n");
            assert!(lines.contains("Load unpacked") && !lines.contains("already loaded"), "{lines}");
            let host = home.path().join(data).join("NativeMessagingHosts").join(format!("{HOST_NAME}.json"));
            let manifest: Value = serde_json::from_str(&std::fs::read_to_string(&host).unwrap()).unwrap();
            assert_eq!(manifest["name"], HOST_NAME);
            assert_eq!(manifest["path"], exe.to_str().unwrap());
            assert_eq!(manifest["allowed_origins"], json!([format!("chrome-extension://{EXTENSION_ID}/")]));
            let extension = setup.extension_dir();
            let loaded: Value = serde_json::from_str(&std::fs::read_to_string(extension.join("manifest.json")).unwrap()).unwrap();
            assert_eq!(loaded["background"]["service_worker"], "background.js");
            assert_eq!(loaded["action"]["default_popup"], "popup.html");
            assert!(std::fs::read_to_string(extension.join("background.js")).unwrap().contains("importScripts(\"ownership.js\")"));
            for name in ["background.js", "page.js", "driver.js", "ownership.js", "popup.html", "popup.js"] {
                assert!(extension.join(name).is_file(), "missing installed asset: {name}");
            }

            let status = setup.status().join("\n");
            assert!(status.contains("Load unpacked") && status.contains("native host: registered with"), "{status}");
            // An older harness's files are told apart, and written again.
            std::fs::write(extension.join("page.js"), "// old").unwrap();
            assert!(setup.status()[0].contains("not this harness's version"));
            assert!(setup.install().unwrap().join("\n").contains("already loaded"));

            let removed = setup.uninstall().unwrap().join("\n");
            assert!(removed.contains("no longer registered") && !host.exists() && !extension.exists(), "{removed}");
            assert_eq!(setup.uninstall().unwrap(), ["nothing was installed"]);
        }
    }

    #[test]
    fn the_extension_names_this_host_and_keeps_its_id() {
        let manifest: Value = serde_json::from_str(EXTENSION[0].1).unwrap();
        assert!(manifest["key"].as_str().is_some_and(|key| key.len() > 300), "the key fixes the id the host allows");
        let permissions: Vec<&str> = manifest["permissions"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(permissions.contains(&"nativeMessaging") && permissions.contains(&"debugger"));
        let worker = EXTENSION[1].1;
        assert!(worker.contains(&format!("const HOST = \"{HOST_NAME}\";")));
        assert!(worker.contains(&format!("const PROTOCOL = {};", super::super::PROTOCOL)));
    }
}
