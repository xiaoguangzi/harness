mod cli;
mod oauth_callback;
mod office_mcp;
mod storage;
mod web;

use harness_core::{
    agent, chrome, extensions, llm, memory, mentions, prompt, protocol, security, session,
    settings, setup, subagent, tools, util,
};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result};
use serde_json::Value;

use agent::Agent;
use extensions::{mcp, plugins};
use llm::{Client, Providers};
use security::{permissions, sandbox};
use settings::Settings;
use setup::{Env, Extensions};

const USAGE: &str = "\
Usage: harness [OPTIONS] [PROMPT...]
       harness mcp <command>      Sign in to remote MCP servers (harness mcp help)
       harness plugin <command>   Install and manage plugins (harness plugin help)
       harness provider <command> Add LLM gateways and models (harness provider help)
       harness chrome <command>   Set up the browser extension the chrome_* tools use (harness chrome help)
       harness office <command>   Manage the Office authoring runtime & skills (harness office help)
       harness office-mcp         Run the Office authoring & verification MCP server over stdio

With no PROMPT, starts the interactive REPL; with one, runs it and exits. After `--`,
everything is the PROMPT, `-c` or `--sandbox` too; an unknown option is refused.

Options:
  -c, --continue      Continue this directory's latest conversation
  -r, --resume [ID]   Resume a conversation (pick from a list without ID)
      --desktop       Serve the local desktop API, printing a JSON handshake
      --sandbox       Run the model's commands in an OS sandbox
      --no-sandbox    Turn the sandbox off even if configured
      --chrome        Give the model the chrome_* tools, which use your own Chrome (see harness chrome help)
      --no-chrome     Leave them out even if the settings turn them on
      --settings FILE Read settings from FILE instead
      --plugin-dir DIR Load a plugin, a directory of plugins or a zip (repeatable)
      --plugin-url URL Load a plugin from a git or HTTPS zip URL (repeatable)
      --check-plugins Load the plugins, report what loaded and what not, and exit
      --bare          Start without plugins, hooks, MCP servers, skills, custom agents and AGENTS.md
      --worktree[=NAME]  Work in a git worktree of the repository, on branch harness/NAME
      --permission-mode MODE  default, acceptEdits, plan or bypassPermissions (see the permissions settings)
      --agent NAME    Use an available agent definition for this CLI conversation
      --advisor MODEL Consult a provider/model for this run, or off
      --output-format FORMAT  One-shot output: text (default), json or stream-json
  -h, --help          Print this help
  -V, --version       Print the version

Settings: ~/.harness/settings.json (or $HARNESS_SETTINGS)
";

fn main() -> Result<ExitCode> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--runtime-supervisor")) {
        return harness_core::runtime::supervisor::run();
    }
    run_harness()
}

#[tokio::main]
async fn run_harness() -> Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Chrome started this process for the extension: nothing but its
    // messages may go to stdout.
    if chrome::host_launch(&args) {
        return Ok(chrome::run_host().await);
    }
    if args.first().map(String::as_str) == Some("office-mcp") {
        office_mcp::serve_stdio().await?;
        return Ok(ExitCode::SUCCESS);
    }
    // What follows `--` is the prompt, whatever it looks like: no option
    // reads it.
    let (args, prompt) = match args.iter().position(|a| a == "--") {
        Some(at) => (args[..at].to_vec(), Some(args[at + 1..].to_vec())),
        None => (args, None),
    };
    if matches!(args.first().map(String::as_str), Some("-h" | "--help")) {
        print!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    if matches!(args.first().map(String::as_str), Some("-V" | "--version")) {
        println!("harness {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }
    let (settings_path, args) = settings::parse_flag(args)?;
    settings::set_path(settings_path);
    let desktop = args == ["--desktop"] && prompt.is_none();
    if !desktop && args.iter().any(|a| a == "--web" || a.starts_with("--web=")) {
        anyhow::bail!("the standalone web UI was removed; use the desktop app");
    }
    let args = if desktop { vec!["--bare".into()] } else { args };
    let ask = &mut plugins::manage::TerminalAsk;
    // A subcommand takes its arguments as they were, `--` and all.
    let whole = || -> Vec<String> {
        let tail = prompt
            .iter()
            .flat_map(|p| std::iter::once("--".to_string()).chain(p.iter().cloned()));
        args[1..].iter().cloned().chain(tail).collect()
    };
    let managed = match args.first().map(String::as_str) {
        Some("plugin" | "plugins") => Some(tokio::task::block_in_place(|| {
            plugins::manage::run(&whole(), ask)
        })),
        Some("provider" | "providers") => Some(llm::manage::run(&whole(), ask)),
        Some("chrome") => Some(chrome::manage(&whole()).await),
        Some("office") => Some(tools::office_author::manage(&whole()).await),
        _ => None,
    };
    if let Some(lines) = managed {
        for line in lines? {
            println!("{line}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    // Reclaim stale test scratch directories without delaying startup.
    harness_core::temp_gc::spawn_background_sweep();
    let (plugin_dirs, args) = plugins::parse_flag(args)?;
    let (worktree_flag, args) = subagent::worktree::parse_flag(args)?;
    let mut settings = Settings::load()?;
    harness_core::prompt::instructions::configure(settings.project_doc_fallback_filenames.clone())?;
    let desktop_config = desktop.then(|| settings.desktop_config());
    // Hide MCP credential references even while their connections are disabled.
    tools::bash::hide_env(settings.credential_vars());
    let desktop_mcp = if desktop {
        settings.desktop_mcp()
    } else {
        Default::default()
    };
    if args.first().is_some_and(|s| s == "mcp") && prompt.is_none() {
        mcp::oauth::manage(
            &args[1..],
            &settings,
            &plugin_dirs,
            oauth_callback::callback,
        )
        .await?;
        return Ok(ExitCode::SUCCESS);
    }
    let bare = args.iter().any(|a| a == "--bare");
    let args: Vec<String> = args.into_iter().filter(|a| a != "--bare").collect();
    if bare {
        // Only what the command line names is loaded. The desktop, which
        // passes --bare itself, keeps its user capability and plugin settings
        // and applies its own extension policy in Extensions::desktop.
        util::set_bare();
        if !desktop {
            harness_core::prompt::instructions::disable();
            settings.strip_for_bare();
        }
    }
    let (mode, args) = permissions::parse_flag(args)?;
    if let Some(mode) = mode {
        settings.permissions.default_mode = Some(mode);
    }
    if desktop && !settings.desktop.full_access {
        settings.permissions.require_shell_approval();
    }
    permissions::set(std::mem::take(&mut settings.permissions));
    for file in settings::legacy_files() {
        warn(format!(
            "{} is no longer read; move its settings into ~/.harness/settings.json",
            file.display()
        ));
    }
    if args.iter().any(|a| a == "--check-plugins") {
        if args.len() > 1 || prompt.is_some() || worktree_flag.is_some() {
            anyhow::bail!("--check-plugins takes no other arguments");
        }
        return Ok(setup::check_plugins(&settings, &plugin_dirs).await);
    }
    tools::bash::hide_env(settings.credential_vars());
    tools::deepseek::configure(settings.deepseek.as_ref());
    tools::snapshot::start(settings.shell.snapshot.unwrap_or(true));
    tools::code::set_enabled(settings.code_mode.unwrap_or(true));
    tools::ssh::configure(std::mem::take(&mut settings.ssh))?;
    let (chrome_flag, args) = chrome::parse_flag(args);
    let automatic = desktop_config
        .and_then(|config| config.chrome)
        .or(settings.chrome);
    chrome::set_enabled(chrome_flag.or(automatic).unwrap_or(false));
    if chrome::enabled() && !chrome::installed() {
        warn(
            "the chrome_* tools are on, but their browser extension is not set up: run `harness chrome install`",
        );
    }
    prompt::set_git_status(settings.git_status.unwrap_or(true));
    // The desktop always starts bare, and reads its memories nonetheless.
    memory::set_enabled(settings.memory.unwrap_or(true) && (desktop || !bare));
    cli::status_line::set(settings.status_line.take());
    let (advisor_flag, args) = llm::advisor::parse_flag(args)?;
    let (primary, args) = subagent::parse_flag(args)?;
    let (sandbox_flag, args) = sandbox::parse_flag(args);
    subagent::worktree::configure(std::mem::take(&mut settings.worktree));
    subagent::worktree::sweep_abandoned();
    sandbox::init(sandbox_flag, &settings.sandbox).await?;
    // MCP servers connect in the background: the REPL waits for them only
    // once the first prompt is in.
    let user_mcp = if desktop {
        mcp::Servers::connect_desktop(&desktop_mcp)
    } else {
        mcp::Servers::connect(&settings.mcp_servers, &[])
    };
    let mut ext = if desktop_config.is_some() {
        Extensions::desktop(&settings)
    } else {
        Extensions::load(&mut settings, &plugin_dirs, &[])
    };
    ext.warnings.iter().for_each(warn);
    ext.activate();
    if !bare {
        setup::auto_update(std::mem::take(&mut ext.auto_update));
    }
    if desktop && worktree_flag.is_some() {
        anyhow::bail!(
            "--worktree cannot be used with --desktop (start a task in a worktree from the task page instead)"
        );
    }
    // The desktop can fix a missing or broken provider setup, so it starts
    // without one.
    let providers = match Providers::from_settings(&settings) {
        Err(e) if !desktop => return Err(e),
        loaded => loaded,
    };
    let providers = providers.map(|mut p| {
        if let Some(flag) = &advisor_flag {
            p.advisor_model = llm::advisor::parse(flag);
        }
        p
    });
    let out = cli::Output::stdout();
    // Web tasks show their subagents' progress themselves; this is for the
    // terminal, and for subagents started from the desktop app's tool page.
    let reporter: subagent::Reporter = {
        let out = out.clone();
        Arc::new(move |event: &Value| out.subagent_event(event))
    };
    let mut env = Env::new(ext, user_mcp, reporter, plugin_dirs);
    if desktop {
        return serve_desktop(
            "127.0.0.1:0",
            env,
            providers,
            desktop_config.expect("desktop config"),
        )
        .await;
    }

    let mut client = Client::new(providers?)?;
    if let Some(name) = primary {
        let def = env
            .ext
            .agent_defs
            .iter()
            .find(|def| def.name == name)
            .ok_or_else(|| anyhow::anyhow!("unknown agent `{name}`"))?;
        if let Some(spec) = &def.model {
            client = client.switch(spec)?;
        }
        if let Some(effort) = def.effort {
            client.set_effort(Some(effort));
        }
        env.primary = Some(def.clone());
    }
    // An advisor asked for by name that this model cannot use is an error.
    if let (Some(_), llm::AdvisorState::Unused { model, reason }) =
        (&advisor_flag, client.advisor_state())
    {
        anyhow::bail!(
            "--advisor {model}: not used with {}: {reason}",
            client.spec()
        );
    }
    // With MCP servers still connecting, the REPL checks once they are in.
    if env.mcp_connecting().is_none() {
        env.unknown_agent_tools(&client).iter().for_each(warn);
    }
    let explicit = worktree_flag.as_ref().map(|_| true);
    let requested_name = worktree_flag.as_ref().and_then(|name| name.clone());
    let cwd = std::env::current_dir().context("finding the working directory")?;
    // Judge writers by the final conversation tool registry (including the
    // `agent` and other tools added after the base set), not just base tools.
    let (probe, _) = env.conversation(&client);
    let writer = probe.writes_workspace();
    let mut allocation = subagent::worktree::WorktreeAllocator::lease(
        explicit,
        writer,
        tools::scheduling::Requester::new("cli"),
        cwd,
        requested_name,
    )
    .await?;
    let worktree = allocation.tree.take();
    let _intent = allocation.take_intent();
    if let Some(notice) = allocation.notice.take() {
        eprintln!("{notice}");
    }
    if let Some(tree) = &worktree {
        eprintln!(
            "Working in git worktree {} (branch `{}`).",
            tree.dir.display(),
            tree.branch
        );
    }
    let (registry, system) = harness_workspace::workdir::sync(
        worktree.as_ref().map(|tree| tree.workdir.clone()),
        || env.conversation(&client),
    );
    let mut agent = Agent::new(client, registry, system);
    agent.set_git_status(true);
    if let Some(def) = &env.primary {
        agent.set_profile(def);
    }
    let worktree_checkout = worktree.as_ref().map(|tree| tree.checkout());
    let run = Box::pin(cli::run(
        &mut agent,
        args,
        prompt,
        &mut env,
        out,
        worktree_checkout,
    ));
    let result = match &worktree {
        Some(tree) => subagent::worktree::scope(tree, run).await,
        None => run.await,
    };
    if let Some(tree) = &worktree {
        let keep = agent.shells().list().iter().any(|(_, _, running)| *running)
            || agent
                .subagents()
                .list()
                .iter()
                .any(|subagent| subagent["status"] == "running");
        let message = tree.settle(keep);
        if let Some(report) = tree.report() {
            if let Some(conflicts) = report["conflicts"].as_array().filter(|c| !c.is_empty()) {
                let files: Vec<&str> = conflicts.iter().filter_map(Value::as_str).collect();
                eprintln!(
                    "Potential merge conflicts with {}{}: {}",
                    report["main_branch"]
                        .as_str()
                        .unwrap_or("the main checkout"),
                    report["main_commits"]
                        .as_u64()
                        .filter(|_| report["main_advanced"] == true)
                        .map(|n| format!(" (advanced {n} commit(s))"))
                        .unwrap_or_default(),
                    files.join(", ")
                );
            }
        }
        if tree.dir.exists() {
            eprintln!(
                "Worktree kept at {} (branch `{}`).",
                tree.dir.display(),
                tree.branch
            );
            eprintln!("{message}");
            eprintln!(
                "Its changes are not in your current checkout; review or merge them there. Nothing was merged automatically."
            );
        } else {
            eprintln!("Worktree removed (no changes).");
        }
    }
    // The agent's tools hold the MCP connections; release them first.
    drop(agent);
    env.shutdown().await;
    result
}

/// Runs the desktop's local API on `addr` until it stops, once the MCP
/// servers are in.
async fn serve_desktop(
    addr: &str,
    mut env: Env,
    providers: Result<Providers>,
    desktop_config: settings::Desktop,
) -> Result<ExitCode> {
    env.wait_mcp().await.iter().for_each(warn);
    let mcp = web::mcp_statuses(env.mcp_statuses());
    let setup = web::Setup {
        providers,
        tools: env.base_tools(),
        skills: env.ext.skills.clone(),
        agent_defs: env.ext.agent_defs.clone(),
        mcp,
        disabled_skills: env.ext.disabled_skills.clone(),
        desktop_mcp: std::mem::take(&mut env.user_mcp),
        plugins: env.ext.plugins.to_json(),
        reporter: env.reporter.clone(),
        forks: env.forks.clone(),
        desktop_config,
    };
    let result = web::serve(addr, setup).await;
    env.shutdown().await;
    result.map(|()| ExitCode::SUCCESS)
}

/// A warning at startup, in yellow on stderr.
fn warn(text: impl std::fmt::Display) {
    eprintln!("\x1b[33m{text}\x1b[0m");
}
