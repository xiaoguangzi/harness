use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::llm::{Client, Providers};
use crate::security::permissions::Mode;
use crate::settings::Settings;
use crate::tools::{FileTracker, GlobTool, GrepTool, ReadTool, ToolRegistry};

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn client(model: &str, base_url: &str) -> Client {
    let settings = json!({"model": format!("test/{model}"), "providers": {"test": {
        "protocol": "anthropic", "base_url": base_url, "api_key": "fixture", "context_window": 1_000_000,
    }}});
    let settings = Settings::parse(&settings.to_string()).unwrap();
    Client::new(Providers::from_parts(&settings, &|_: &str| None).unwrap()).unwrap()
}

/// Answers each request with the next of `replies`, `(content block, stop
/// reason)`, and keeps the request bodies.
async fn gateway(replies: Vec<(Value, &'static str)>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen = bodies.clone();
    tokio::spawn(async move {
        for (block, stop) in replies {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let body = loop {
                let mut chunk = vec![0; 65536];
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0, "the request broke off");
                raw.extend_from_slice(&chunk[..n]);
                if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    && let Ok(body) = serde_json::from_slice(&raw[i + 4..])
                {
                    break body;
                }
            };
            seen.lock().unwrap().push(body);
            let mut start = block.clone();
            let mut events = Vec::new();
            if block["type"] == "text" {
                start["text"] = json!("");
            } else if block["type"] == "tool_use" {
                start["input"] = json!({});
            }
            events
                .push(json!({"type": "message_start", "message": {"usage": {"input_tokens": 50}}}));
            events.push(json!({"type": "content_block_start", "index": 0, "content_block": start}));
            if block["type"] == "text" {
                events.push(json!({"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": block["text"]}}));
            }
            if block["type"] == "tool_use" && block["input"] != json!({}) {
                events.push(json!({"type":"content_block_delta", "index":0,
                    "delta":{"type":"input_json_delta", "partial_json":block["input"].to_string()}}));
            }
            events.push(json!({"type": "content_block_stop", "index": 0}));
            events.push(json!({"type": "message_delta", "delta": {"stop_reason": stop}, "usage": {"output_tokens": 5}}));
            events.push(json!({"type": "message_stop"}));
            let events: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
            let head =
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
            socket
                .write_all(format!("{head}{events}").as_bytes())
                .await
                .unwrap();
        }
    });
    (url, bodies)
}

#[derive(Default)]
struct Seen {
    compactions: Vec<Compaction>,
    unneeded: usize,
}

impl Observer for Seen {
    fn on_text_delta(&mut self, _: &str) {}
    fn on_text_end(&mut self) {}
    fn on_tool_call(&mut self, _: &str, _: &Value) {}
    fn on_tool_result(&mut self, _: &str, _: &crate::tools::ToolOutput) {}
    fn on_compaction(&mut self, report: &Compaction) {
        self.compactions.push(report.clone());
    }
    fn on_compact_unneeded(&mut self) {
        self.unneeded += 1;
    }
}

fn reply(t: &str) -> (Value, &'static str) {
    (text(t), "end_turn")
}

/// `summary` must be `main` with the reply and an instruction added.
fn assert_extends(main: &Value, summary: &Value) {
    for key in [
        "model",
        "system",
        "tools",
        "thinking",
        "output_config",
        "max_tokens",
    ] {
        assert_eq!(main[key], summary[key], "{key} differs");
    }
    let (main, summary) = (
        main["messages"].as_array().unwrap(),
        summary["messages"].as_array().unwrap(),
    );
    assert_eq!(main[..], summary[..main.len()]);
}

#[tokio::test]
async fn manual_compaction_extends_the_last_request_whatever_changed_since() {
    let (url, bodies) = gateway(vec![reply("done"), reply("the summary"), reply("side")]).await;
    let mut tools = ToolRegistry::new();
    tools.register(GrepTool);
    let mut agent = Agent::new(client("model", &url), tools, "system one");
    let mut seen = Seen::default();

    // A browser turn has its own tools, which go back when it ends.
    let mut browsing = ToolRegistry::new();
    browsing.register(GrepTool);
    browsing.register(GlobTool);
    agent
        .run_turn_with_tools(browsing, vec![text("first")], &mut seen)
        .await
        .unwrap();
    // Reloading settings replaces client, tools and system prompt.
    agent.set_client(client("model", &url));
    let mut tools = ToolRegistry::new();
    tools.register(ReadTool::new(FileTracker::default()));
    agent.set_tools(tools);
    agent.set_system("system two".into());
    // The desktop unloads a finished task and loads it again.
    let saved = agent.conversation();
    agent.unload();
    agent.reload(saved);

    agent.compact(Some("the plan"), &mut seen).await.unwrap();
    {
        let bodies = bodies.lock().unwrap();
        assert_eq!(bodies[0]["tools"].as_array().unwrap().len(), 2);
        assert_extends(&bodies[0], &bodies[1]);
        assert!(
            bodies[1]["messages"]
                .to_string()
                .contains("focus on: the plan")
        );
    }
    assert_eq!(seen.compactions.len(), 1);
    assert_eq!(agent.messages().len(), 1);

    // Nothing new: no request, no loss.
    agent.compact(None, &mut seen).await.unwrap();
    assert_eq!((seen.unneeded, bodies.lock().unwrap().len()), (1, 2));

    // A side question still finds the system prompt and tools in the cache.
    agent.side_question("why?", &mut |_| {}).await.unwrap();
    let bodies = bodies.lock().unwrap();
    assert_eq!(
        (&bodies[0]["system"], &bodies[0]["tools"]),
        (&bodies[2]["system"], &bodies[2]["tools"])
    );
}

#[tokio::test]
async fn a_reply_that_is_no_summary_is_asked_for_again_on_the_same_prefix() {
    let call = json!({"type": "tool_use", "id": "t", "name": "grep", "input": {}});
    let (url, bodies) = gateway(vec![
        reply("done"),
        (call.clone(), "tool_use"),
        reply("the summary"),
    ])
    .await;
    let mut agent = Agent::new(client("model", &url), ToolRegistry::new(), "system");
    let mut seen = Seen::default();
    agent
        .run_turn(vec![text("first")], &mut seen)
        .await
        .unwrap();
    agent.compact(None, &mut seen).await.unwrap();
    {
        let bodies = bodies.lock().unwrap();
        assert_extends(&bodies[0], &bodies[2]);
    }
    // The report has the cost of both.
    assert_eq!(seen.compactions[0].usage.unwrap().input_tokens, 100);

    let (url, _) = gateway(vec![(call.clone(), "tool_use"), (call, "tool_use")]).await;
    let mut agent = Agent::new(client("model", &url), ToolRegistry::new(), "system");
    agent.messages = vec![
        Message::user(vec![text("first")]),
        assistant(vec![text("done")]),
    ];
    assert!(agent.compact(None, &mut seen).await.is_err());
    assert_eq!(
        agent.messages().len(),
        2,
        "a failed compaction changes nothing"
    );
}

#[tokio::test]
async fn a_failed_summary_does_not_end_a_turn_that_still_fits() {
    let (url, bodies) = gateway(vec![
        (text("cut"), "max_tokens"),
        (text("cut"), "max_tokens"),
        reply("answer"),
    ])
    .await;
    let mut agent = Agent::new(client("model", &url), ToolRegistry::new(), "system");
    agent.set_compact_window(Some(4_000));
    agent.messages = vec![
        Message::user(vec![text(&"x".repeat(12_000))]),
        assistant(vec![text("done")]),
    ];
    let mut seen = Seen::default();
    agent.run_turn(vec![text("next")], &mut seen).await.unwrap();
    assert_eq!(bodies.lock().unwrap().len(), 3);
    assert!(seen.compactions.is_empty());
    assert_eq!(agent.messages().len(), 4);
}

fn assistant(content: Vec<Value>) -> Message {
    Message {
        role: "assistant",
        content,
        source: Some("test/model".into()),
        at: None,
    }
}

/// A turn under way: a prompt with an image, then a tool call with its result.
fn mid_turn(agent: &mut Agent, result: &str) {
    agent.messages = vec![
        Message::user(vec![
            text("match this"),
            json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}),
        ]),
        assistant(vec![
            json!({"type": "tool_use", "id": "a", "name": "read", "input": {}}),
        ]),
        Message::user(vec![
            json!({"type": "tool_result", "tool_use_id": "a", "content": result}),
        ]),
    ];
    agent.turn_start = Some(0);
}

#[tokio::test]
async fn compacting_mid_turn_keeps_plan_mode_the_image_and_the_task_going() {
    let (url, _) = gateway(vec![reply("the summary")]).await;
    let mut agent = Agent::new(client("model", &url), ToolRegistry::new(), "system");
    mid_turn(&mut agent, &"line\n".repeat(20_000));
    agent.permissions().set_mode(Mode::Plan);
    agent.told_mode = Some(Mode::Plan);
    let prefix = agent.request_prefix(&agent.initial_tools().0);
    let relief = agent
        .relieve(
            Due::Window,
            &prefix,
            &mut TurnState::default(),
            &mut Seen::default(),
            &mut json!({}),
        )
        .await;
    assert!(matches!(relief, Ok(Relief::Compacted)));
    let content = &agent.messages[0].content;
    assert!(content.iter().any(|b| b["type"] == "image"));
    let all = json!(content).to_string();
    assert!(all.contains("Plan mode is on"), "{all}");
    assert!(all.contains("in the middle of a task"), "{all}");
    assert!(agent.mode_notice().is_none(), "told once");
}

#[tokio::test]
async fn a_handoff_fits_a_small_window_and_frees_space() {
    let dir = tempfile::tempdir().unwrap();
    let files = FileTracker::default();
    for i in 0..8 {
        let path = dir.path().join(format!("file{i}.txt"));
        std::fs::write(&path, "content of a file\n".repeat(400)).unwrap();
        files.record(&path);
    }
    let mut tools = ToolRegistry::new();
    tools.track_files(&files);
    let mut agent = Agent::new(client("model", "http://127.0.0.1:9"), tools, "system");
    agent.set_compact_window(Some(20_000));
    // More of the user's own text than the window holds.
    agent.messages = (0..12)
        .map(|i| Message::user(vec![text(&format!("{i} {}", "压缩".repeat(1_500)))]))
        .collect();
    let before = size::messages(&agent.messages);
    let content = agent.handoff(12, "summary", false, &[]);
    let after = size::value(&json!(content));
    assert!(
        after < agent.context_limit() * 6 / 10,
        "{after} of {}",
        agent.context_limit()
    );
    assert!(after < before / 2 + 500, "{after} of {before}");
    // A short conversation does not grow by the files read in it.
    agent.set_compact_window(None);
    agent.messages = vec![
        Message::user(vec![text("hi")]),
        assistant(vec![text("hello")]),
    ];
    assert!(size::value(&json!(agent.handoff(2, "summary", false, &[]))) < 1_300);
    // What was left out still counts as read.
    assert_eq!(
        files.check_writable_whole(&dir.path().join("file0.txt")),
        Ok(())
    );
}

#[test]
fn compaction_follows_the_window_for_all_models() {
    for model in ["deepseek-v4.1-flash", "custom"] {
        let mut agent = Agent::new(
            client(model, "http://127.0.0.1:9"),
            ToolRegistry::new(),
            "system",
        );
        agent.messages.resize(13, Message::user(vec![]));
        let limit = agent.context_limit();
        assert_eq!(limit, 886_000);
        assert_eq!(agent.compaction_due(500_000), None);
        assert_eq!(agent.compaction_due(limit - 1), None);
        assert_eq!(agent.compaction_due(limit), Some(Due::Window));
    }
}

#[test]
fn deepseek_defaults_to_high_and_respects_session_overrides() {
    use crate::llm::Effort;
    let mut client = client("deepseek-v4.1-flash", "http://127.0.0.1:9");
    assert_eq!(client.effort(), Effort::High);
    client.set_effort(Some(Effort::Medium));
    assert_eq!(client.effort(), Effort::Medium);
    client.set_effort(None);
    assert_eq!(client.effort(), Effort::High);
}

#[tokio::test]
async fn deepseek_high_summary_extends_the_main_request() {
    let (url, bodies) = gateway(vec![reply("done"), reply("summary")]).await;
    let mut agent = Agent::new(
        client("deepseek-v4.1-flash", &url),
        ToolRegistry::new(),
        "system",
    );
    let mut seen = Seen::default();
    agent
        .run_turn(vec![text("first")], &mut seen)
        .await
        .unwrap();
    agent.compact(None, &mut seen).await.unwrap();
    let bodies = bodies.lock().unwrap();
    assert_eq!(bodies[0]["output_config"]["effort"], "high");
    assert_extends(&bodies[0], &bodies[1]);
}

#[tokio::test]
async fn incremental_checkpoint_reuses_prefix_and_reloads_the_verbatim_suffix() {
    let (url, bodies) = gateway(vec![reply("done"), reply("checkpoint")]).await;
    let mut agent = Agent::new(
        client("deepseek-v4.1-flash", &url),
        ToolRegistry::new(),
        "system",
    );
    let mut seen = Seen::default();
    for i in 0..9 {
        agent.messages.push(Message::user(vec![text(&format!(
            "task {i} {}",
            "x".repeat(2048)
        ))]));
        agent.messages.push(assistant(vec![text("done")]));
    }
    agent
        .run_turn(vec![text(&"y".repeat(2048))], &mut seen)
        .await
        .unwrap();
    agent.context = Some((20, 500_000));
    let prefix = agent.request_prefix(&agent.initial_tools().0);
    let plan = agent
        .plan_compaction(Some(Due::Window), &prefix.tools)
        .unwrap();
    assert_eq!(plan.cut, 16);
    let original = agent.messages[16..].to_vec();
    agent.checkpoints = true;
    agent.history.begin(0, "old".into());
    agent.history.begin(16, "recent".into());
    agent.turn_start = Some(16);
    agent
        .compact_history(Some(Due::Window), None, &prefix, &mut seen)
        .await
        .unwrap();
    let bodies = bodies.lock().unwrap();
    let mut main = bodies[0].clone();
    main["messages"].as_array_mut().unwrap().truncate(16);
    assert_extends(&main, &bodies[1]);
    assert_eq!(bodies[1]["messages"].as_array().unwrap().len(), 17);
    assert_eq!(agent.turn_start, Some(1));
    assert_eq!(agent.history.checkpoints()[0].message, 1);
    assert_eq!(agent.archived_messages.len(), 16);
    for _ in 0..2 {
        assert_eq!(agent.messages.len(), 5);
        for (m, expected) in agent.messages[1..].iter().zip(&original) {
            assert_eq!(m.content, expected.content);
            assert_eq!(m.role, expected.role);
            assert_eq!(m.source, expected.source);
            assert_eq!(m.at, expected.at);
        }
        agent.reload(agent.conversation());
    }
}

#[tokio::test]
async fn handoff_uses_edited_lines_and_translates_earlier_reads() {
    use crate::tools::{EditTool, Tool};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.txt");
    let src = (1..=3000)
        .map(|n| format!("record {n}\n"))
        .collect::<String>();
    std::fs::write(&path, src).unwrap();
    let files = FileTracker::default();
    let read = ReadTool::new(files.clone())
        .run(json!({"path":path,"offset":2700,"limit":3}))
        .await;
    assert!(!read.is_error, "{}", read.content);
    let edit = EditTool::new(files.clone())
        .run(json!({"path":path,"old_string":"record 1500\n","new_string":"changed\ninserted\n"}))
        .await;
    assert!(!edit.is_error, "{}", edit.content);
    let block = crate::mentions::reattach(&path, 1000, &files).unwrap();
    let body = block["text"].as_str().unwrap();
    assert!(
        body.contains("1500\tchanged") && body.contains("2701\trecord 2700"),
        "{body}"
    );
    assert!(!body.contains("1\trecord 1\n"));
    assert!(files.check_writable_whole(&path).is_err());
}

#[tokio::test]
async fn repeated_incremental_compaction_preserves_pending_input_and_saved_results() {
    let (url, bodies) = gateway(vec![reply("first checkpoint"), reply("second checkpoint")]).await;
    let mut agent = Agent::new(
        client("deepseek-v4.1-flash", &url),
        ToolRegistry::new(),
        "system",
    );
    let prefix = agent.request_prefix(&agent.initial_tools().0);
    let mut seen = Seen::default();
    agent
        .messages
        .push(Message::user(vec![text("initial task")]));
    for round in 0..2 {
        for n in 0..10 {
            let id = format!("{round}-{n}");
            agent.messages.push(assistant(vec![
                json!({"type":"tool_use","name":"read","id":id,"input":{}}),
            ]));
            agent.messages.push(Message::user(vec![json!({"type":"tool_result","tool_use_id":id,"content":format!("{id} {}", "z".repeat(4000))})]));
        }
        let last = agent.messages.len() - 1;
        agent
            .full_results
            .insert((last, 0), json!(format!("original {round}")));
        agent.messages.push(assistant(vec![text("done")]));
        agent.context = Some((agent.messages.len(), 500_000));
        let pending = format!("pending request {round}");
        agent.messages.push(Message::user(vec![text(&pending)]));
        let total = agent.conversation_len();
        agent
            .compact_history(Some(Due::Window), None, &prefix, &mut seen)
            .await
            .unwrap();
        assert_eq!(agent.conversation_len(), total + 1);
        assert!(!bodies.lock().unwrap()[round].to_string().contains(&pending));
        assert_eq!(agent.messages.last().unwrap().content[0]["text"], pending);
        let saved = agent.conversation();
        assert_eq!(
            saved[saved.len() - 3].content[0]["content"],
            format!("original {round}")
        );
        assert_eq!(saved.iter().filter(|m| is_compacted(m)).count(), round + 1);
        agent.reload(saved);
        assert_eq!(agent.messages.iter().filter(|m| is_compacted(m)).count(), 1);
        assert_eq!(agent.messages.last().unwrap().content[0]["text"], pending);
    }
}

#[tokio::test]
async fn window_compaction_reuses_cached_prefix_and_continues_with_original_tail() {
    for model in ["deepseek-v4.1-flash", "custom"] {
        let (url, bodies) = gateway(vec![
            reply("latest answer"),
            reply("older history"),
            reply("continued"),
        ])
        .await;
        let mut tools = ToolRegistry::new();
        tools.register(GrepTool);
        tools.register(GlobTool);
        let mut agent = Agent::new(client(model, &url), tools, "system");
        let mut seen = Seen::default();
        for i in 0..12 {
            agent.messages.push(Message::user(vec![text(&format!(
                "message {i} {}",
                "x".repeat(2048)
            ))]));
            agent.messages.push(assistant(vec![text("done")]));
        }
        agent
            .run_turn(vec![text(&"y".repeat(2048))], &mut seen)
            .await
            .unwrap();
        agent.context = Some((agent.messages.len(), agent.context_limit()));
        agent
            .run_turn(vec![text("new prompt")], &mut seen)
            .await
            .unwrap();
        let requests = bodies.lock().unwrap();
        assert_eq!(requests.len(), 3);
        let [main, summary, next] = requests.as_slice() else {
            unreachable!()
        };
        let cut = summary["messages"].as_array().unwrap().len() - 1;
        let previous = main["messages"].as_array().unwrap();
        assert!(cut > 0 && cut < previous.len());
        let mut prefix = main.clone();
        prefix["messages"].as_array_mut().unwrap().truncate(cut);
        assert_extends(&prefix, summary);
        assert_eq!(main["cache_control"], summary["cache_control"]);
        assert!(!summary["messages"].to_string().contains("new prompt"));
        let messages = next["messages"].as_array().unwrap();
        assert!(messages[0].to_string().contains("older history"));
        assert_eq!(messages[1..1 + previous.len() - cut], previous[cut..]);
        assert!(
            messages[messages.len() - 2]
                .to_string()
                .contains("latest answer")
        );
        assert!(messages.last().unwrap().to_string().contains("new prompt"));
    }
}

#[tokio::test]
async fn compact_preserves_cached_image_prefix_after_reload() {
    let (url, bodies) = gateway(vec![reply("first"), reply("second"), reply("summary")]).await;
    let mut agent = Agent::new(client("custom", &url), ToolRegistry::new(), "system");
    let mut seen = Seen::default();
    let image =
        json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"YWJj"}});
    agent
        .run_turn(vec![text("inspect"), image], &mut seen)
        .await
        .unwrap();
    agent.reload(agent.conversation());
    agent
        .run_turn(vec![text("continue")], &mut seen)
        .await
        .unwrap();
    agent.compact(None, &mut seen).await.unwrap();
    let bodies = bodies.lock().unwrap();
    assert!(bodies[0]["messages"].to_string().contains("YWJj"));
    assert_extends(&bodies[0], &bodies[1]);
    assert_extends(&bodies[1], &bodies[2]);
}

#[tokio::test]
async fn instructions_next_request_refreshes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("CLAUDE.md");
    std::fs::write(&path, "fallback-sentinel").unwrap();
    let (url, bodies) = gateway(vec![reply("preview"), reply("done"), reply("again")]).await;
    crate::tools::workdir::scope(Some(dir.path().to_owned()), async {
        let tools = ToolRegistry::with_defaults(FileTracker::default());
        let system = crate::prompt::main(&tools);
        let mut agent = Agent::new(client("model", &url), tools, system);
        let mut seen = Seen::default();
        agent
            .run_turn(vec![text("first")], &mut seen)
            .await
            .unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "preferred-sentinel").unwrap();
        for _ in 0..2 {
            agent.run_turn(vec![text("next")], &mut seen).await.unwrap();
        }
    })
    .await;
    let requests = bodies.lock().unwrap();
    assert!(
        requests[0]["system"]
            .to_string()
            .contains("fallback-sentinel")
    );
    assert!(
        requests[1]["system"]
            .to_string()
            .contains("preferred-sentinel")
    );
    assert!(
        !requests[1]["system"]
            .to_string()
            .contains("fallback-sentinel")
    );
    assert_eq!(requests[1]["system"], requests[2]["system"]);
}

#[tokio::test]
async fn instructions_init_write_refreshes_before_return() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("AGENTS.md");
    let call = json!({"type":"tool_use","id":"w1","name":"write","input":{"path":path,"content":"written-sentinel"}});
    let (url, _) = gateway(vec![(call, "tool_use"), reply("done")]).await;
    crate::tools::workdir::scope(Some(dir.path().to_owned()), async {
        let tools = ToolRegistry::with_defaults(FileTracker::default());
        let system = crate::prompt::main(&tools);
        let mut agent = Agent::new(client("model", &url), tools, system);
        agent.permissions().set_mode(Mode::BypassPermissions);
        agent.set_prompt_label("/init");
        agent
            .run_turn(
                vec![text(&crate::prompt::init("").unwrap())],
                &mut Seen::default(),
            )
            .await
            .unwrap();
        assert!(path.is_file(), "{:?}", agent.messages());
        assert!(agent.system().contains("written-sentinel"));
        assert!(crate::prompt::orchestrator(agent.tools()).contains("written-sentinel"));
        assert!(
            crate::prompt::subagent(&crate::subagent::explore(), agent.tools())
                .contains("written-sentinel")
        );
    })
    .await;
}

/// `/init` explores with the file tools offered directly, while a normal turn
/// in code mode keeps them in scripts.
#[tokio::test]
async fn init_turn_offers_the_file_tools_directly() {
    let dir = tempfile::tempdir().unwrap();
    let (url, bodies) = gateway(vec![reply("done"), reply("done")]).await;
    let names = |body: &Value| -> Vec<String> {
        body["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|t| t["name"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    crate::tools::workdir::scope(Some(dir.path().to_owned()), async {
        let mut tools = ToolRegistry::with_defaults(FileTracker::default());
        let base = tools.clone();
        let reporter: crate::subagent::Reporter = Arc::new(|_: &Value| {});
        tools.register_arc(Arc::new(crate::subagent::AgentTool::new(
            Arc::new(vec![crate::subagent::explore()]),
            base,
            client("model", &url),
            reporter,
        )));
        let code = crate::tools::code::CodeTool::new(&tools);
        tools.register(code);
        let system = crate::prompt::main(&tools);
        let mut agent = Agent::new(client("model", &url), tools, system);
        agent.permissions().set_mode(Mode::BypassPermissions);
        agent.set_prompt_label("/init");
        agent
            .run_turn(
                vec![text(&crate::prompt::init("").unwrap())],
                &mut Seen::default(),
            )
            .await
            .unwrap();
        agent.set_prompt_label("next");
        agent
            .run_turn(vec![text("next")], &mut Seen::default())
            .await
            .unwrap();
        let requests = bodies.lock().unwrap();
        let init = names(&requests[0]);
        for expected in ["read", "grep", "glob", "code", "agent"] {
            assert!(init.contains(&expected.to_string()), "{init:?}");
        }
        let next = names(&requests[1]);
        assert!(!next.contains(&"read".to_string()), "{next:?}");
        assert!(next.contains(&"code".to_string()), "{next:?}");
        assert!(next.contains(&"agent".to_string()), "{next:?}");
    })
    .await;
}

/// `/init` may hand read-only exploration to a subagent: the `agent` tool is
/// offered on its turn and the report returns to the turn that writes.
#[tokio::test]
async fn init_turn_can_start_a_subagent() {
    let dir = tempfile::tempdir().unwrap();
    let (url, bodies) = gateway(vec![
        (
            json!({"type": "tool_use", "id": "s1", "name": "agent", "input": {
                "agent_type": "explore", "description": "locate main", "prompt": "Where is main?"
            }}),
            "tool_use",
        ),
        reply("main is in src/main.rs:1"),
        reply("done"),
    ])
    .await;
    crate::tools::workdir::scope(Some(dir.path().to_owned()), async {
        let mut tools = ToolRegistry::with_defaults(FileTracker::default());
        let base = tools.clone();
        let reporter: crate::subagent::Reporter = Arc::new(|_: &Value| {});
        tools.register_arc(Arc::new(crate::subagent::AgentTool::new(
            Arc::new(vec![crate::subagent::explore()]),
            base,
            client("model", &url),
            reporter,
        )));
        let system = crate::prompt::main(&tools);
        let mut agent = Agent::new(client("model", &url), tools, system);
        agent.permissions().set_mode(Mode::BypassPermissions);
        agent.set_prompt_label("/init");
        agent
            .run_turn(
                vec![text(&crate::prompt::init("").unwrap())],
                &mut Seen::default(),
            )
            .await
            .unwrap();
        let requests = bodies.lock().unwrap();
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert!(
            requests[1].to_string().contains("You find things out"),
            "{}",
            requests[1]["system"]
        );
        assert!(requests[2].to_string().contains("main is in src/main.rs:1"));
    })
    .await;
}
