mod agent;
mod chrome;
mod cli;
mod extensions;
mod llm;
mod mentions;
mod prompt;
mod security;
mod session;
mod settings;
mod setup;
mod subagent;
mod tools;
mod util;
mod web;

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

With no PROMPT, starts the interactive REPL; with one, runs it and exits. After `--`,
everything is the PROMPT, `-c` or `--sandbox` too; an unknown option is refused.

Options:
  -c, --continue      Continue this directory's latest conversation
  -r, --resume [ID]   Resume a conversation (pick from a list without ID)
      --web[=ADDR]    Start the web UI instead (default 127.0.0.1:8787)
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
      --advisor MODEL The model to consult at decision points for this run (opus, fable, sonnet, a model id, or off)
      --output-format FORMAT  One-shot output: text (default), json or stream-json
  -h, --help          Print this help
  -V, --version       Print the version

Settings: ~/.harness/settings.json (or $HARNESS_SETTINGS)
";

#[tokio::main]
async fn main() -> Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Chrome started this process for the extension: nothing but its
    // messages may go to stdout.
    if chrome::host_launch(&args) {
        return Ok(chrome::run_host().await);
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
    let ask = &mut plugins::manage::TerminalAsk;
    // A subcommand takes its arguments as they were, `--` and all.
    let whole = || -> Vec<String> {
        let tail = prompt.iter().flat_map(|p| std::iter::once("--".to_string()).chain(p.iter().cloned()));
        args[1..].iter().cloned().chain(tail).collect()
    };
    let managed = match args.first().map(String::as_str) {
        Some("plugin" | "plugins") => Some(tokio::task::block_in_place(|| plugins::manage::run(&whole(), ask))),
        Some("provider" | "providers") => Some(llm::manage::run(&whole(), ask)),
        Some("chrome") => Some(chrome::manage(&whole()).await),
        _ => None,
    };
    if let Some(lines) = managed {
        for line in lines? {
            println!("{line}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    let (plugin_dirs, args) = plugins::parse_flag(args)?;
    let (worktree_flag, args) = subagent::worktree::parse_flag(args)?;
    let mut settings = Settings::load()?;
    if args.first().is_some_and(|s| s == "mcp") && prompt.is_none() {
        mcp::oauth::manage(&args[1..], &settings, &plugin_dirs).await?;
        return Ok(ExitCode::SUCCESS);
    }
    let bare = args.iter().any(|a| a == "--bare");
    let args: Vec<String> = args.into_iter().filter(|a| a != "--bare").collect();
    if bare {
        // Only what the command line names is loaded.
        util::set_bare();
        settings.strip_for_bare();
    }
    let (mode, args) = permissions::parse_flag(args)?;
    if let Some(mode) = mode {
        settings.permissions.default_mode = Some(mode);
    }
    permissions::set(std::mem::take(&mut settings.permissions));
    for file in settings::legacy_files() {
        warn(format!("{} is no longer read; move its settings into ~/.harness/settings.json", file.display()));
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
    let (chrome_flag, args) = chrome::parse_flag(args);
    chrome::set_enabled(chrome_flag.or(settings.chrome).unwrap_or(false));
    if chrome::enabled() && !chrome::installed() {
        warn("the chrome_* tools are on, but their browser extension is not set up: run `harness chrome install`");
    }
    prompt::set_git_status(settings.git_status.unwrap_or(true));
    cli::status_line::set(settings.status_line.take());
    let (advisor_flag, args) = llm::advisor::parse_flag(args)?;
    let (primary, args) = subagent::parse_flag(args)?;
    let (sandbox_flag, args) = sandbox::parse_flag(args);
    subagent::worktree::configure(std::mem::take(&mut settings.worktree));
    sandbox::init(sandbox_flag, &settings.sandbox).await?;
    // MCP servers connect in the background: the REPL waits for them only
    // once the first prompt is in.
    let user_mcp = mcp::Servers::connect(&settings.mcp_servers, &[]);
    let mut ext = Extensions::load(&mut settings, &plugin_dirs, &[]);
    ext.warnings.iter().for_each(warn);
    ext.activate();
    if !bare {
        setup::auto_update(std::mem::take(&mut ext.auto_update));
    }
    let web_addr = web::parse_flag(&args)?;
    if web_addr.is_some() && (prompt.is_some() || primary.is_some()) {
        anyhow::bail!("--web takes no other arguments");
    }
    if web_addr.is_some() && worktree_flag.is_some() {
        anyhow::bail!("--worktree cannot be used with --web (start a task in a worktree from the task page instead)");
    }
    // The web UI can fix a missing or broken provider setup, so it starts
    // without one.
    let providers = match Providers::from_settings(&settings) {
        Err(e) if web_addr.is_none() => return Err(e),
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
    // terminal, and for subagents started from the web UI's tool page.
    let reporter: subagent::Reporter = {
        let out = out.clone();
        Arc::new(move |event: &Value| out.subagent_event(event))
    };
    let mut env = Env::new(ext, user_mcp, reporter, plugin_dirs);
    if let Some(addr) = web_addr {
        return serve_web(&addr, env, providers).await;
    }

    let mut client = Client::new(providers?)?;
    if let Some(name) = primary {
        let def = env.ext.agent_defs.iter().find(|def| def.name == name)
            .ok_or_else(|| anyhow::anyhow!("unknown agent `{name}`"))?;
        if let Some(spec) = &def.model { client = client.switch(spec)?; }
        if let Some(effort) = def.effort { client.set_effort(Some(effort)); }
        env.primary = Some(def.clone());
    }
    // An advisor asked for by name that this model cannot use is an error.
    if let (Some(_), llm::AdvisorState::Unused { model, reason }) = (&advisor_flag, client.advisor_state()) {
        anyhow::bail!("--advisor {model}: not used with {}: {reason}", client.spec());
    }
    // With MCP servers still connecting, the REPL checks once they are in.
    if env.mcp_connecting().is_none() {
        env.unknown_agent_tools(&client).iter().for_each(warn);
    }
    let worktree = if let Some(name) = worktree_flag {
        let cwd = std::env::current_dir().context("finding the working directory")?;
        let name = name.unwrap_or_else(crate::session::new_id);
        Some(subagent::worktree::Worktree::create(&cwd, &name)?)
    } else {
        None
    };
    if let Some(tree) = &worktree {
        eprintln!("Working in git worktree {} (branch `{}`).", tree.dir.display(), tree.branch);
    }
    let (registry, system) = crate::tools::workdir::sync(worktree.as_ref().map(|tree| tree.workdir.clone()), || env.conversation(&client));
    let mut agent = Agent::new(client, registry, system);
    agent.set_git_status(true);
    if let Some(def) = &env.primary { agent.set_profile(def); }
    let run = Box::pin(cli::run(&mut agent, args, prompt, &mut env, out));
    let result = match &worktree {
        Some(tree) => subagent::worktree::scope(tree, run).await,
        None => run.await,
    };
    if let Some(tree) = &worktree {
        let keep = agent.shells().list().iter().any(|(_, _, running)| *running)
            || agent.subagents().list().iter().any(|subagent| subagent["status"] == "running");
        let _ = tree.settle(keep);
        if tree.dir.exists() {
            eprintln!("Worktree kept at {} (branch `{}`).", tree.dir.display(), tree.branch);
            eprintln!("Its changes are not in your current checkout; review or merge them there.");
        } else {
            eprintln!("Worktree removed (no changes).");
        }
    }
    // The agent's tools hold the MCP connections; release them first.
    drop(agent);
    env.shutdown().await;
    result
}

/// Runs the web UI on `addr` until it stops, once the MCP servers are in.
async fn serve_web(addr: &str, mut env: Env, providers: Result<Providers>) -> Result<ExitCode> {
    env.wait_mcp().await.iter().for_each(warn);
    let mcp = env.mcp_statuses().map(|s| {
        let connect_ms = s.took.as_millis() as u64;
        match &s.outcome {
            Ok(tools) => serde_json::json!({"name": s.name, "tools": tools, "connect_ms": connect_ms}),
            Err(e) => serde_json::json!({"name": s.name, "error": e, "connect_ms": connect_ms}),
        }
    });
    let setup = web::Setup {
        providers,
        tools: env.base_tools(),
        skills: env.ext.skills.clone(),
        agent_defs: env.ext.agent_defs.clone(),
        mcp: Value::Array(mcp.collect()),
        plugins: env.ext.plugins.to_json(),
        reporter: env.reporter.clone(),
        forks: env.forks.clone(),
    };
    let result = web::serve(addr, setup).await;
    env.shutdown().await;
    result.map(|()| ExitCode::SUCCESS)
}

/// A warning at startup, in yellow on stderr.
fn warn(text: impl std::fmt::Display) {
    eprintln!("\x1b[33m{text}\x1b[0m");
}
