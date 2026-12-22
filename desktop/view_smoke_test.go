package main

import (
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

// TestViewRendersEveryCard drives the app through a realistic state and
// renders the whole new view, so a panic in any card — tool, permission,
// question, subagent, dialog — fails the test rather than the app.
func TestViewRendersEveryCard(t *testing.T) {
	a := testApp()

	// A workspace, a connected server, models to pick from.
	a.phase.Set("ready")
	a.workspace.Set("/Users/dev/demo")
	a.git.Set(gitState{Branch: "main", Sha: "1a2b3c4"})
	a.models.Set([]string{"openai/gpt-5-codex", "anthropic/claude-sonnet-4"})
	a.modelChoice.Set("openai/gpt-5-codex")
	a.modeChoice.Set("default")

	// Two tasks and a saved session in the sidebar.
	a.tasks.Set([]TaskSummary{
		{ID: 1, Title: "重构支付模块", Agent: "main", Model: "openai/gpt-5-codex", Status: "running", Turns: 3, Created: 1_000},
		{ID: 2, Title: "", Agent: "explore", Model: "anthropic/claude-sonnet-4", Status: "waiting", Created: 900},
	})
	a.sessions.Set([]SessionSummary{
		{ID: "s1", Title: "旧会话", Model: "openai/gpt-5-codex", Messages: 12, Updated: 800},
	})
	a.selected.Set(1)
	a.status.Set(statusInfo{ID: 1, Title: "重构支付模块", Agent: "main", Model: "openai/gpt-5-codex", Status: "running", Mode: "default", Turns: 3})

	// Build a transcript with one of every card kind.
	a.applyEvent(0, map[string]any{"type": "user", "text": "帮我把支付模块重构一下"})
	a.applyEvent(0, map[string]any{"type": "text", "text": "好的，**我先看看**现有代码。"})
	a.applyEvent(0, map[string]any{"type": "text_end"})
	a.applyEvent(0, map[string]any{"type": "tool_call", "id": "t1", "name": "bash",
		"input": map[string]any{"command": "go test ./..."}})
	a.applyEvent(0, map[string]any{"type": "tool_result", "id": "t1", "name": "bash",
		"content": "ok", "is_error": false})
	a.applyEvent(0, map[string]any{"type": "tool_call", "id": "t2", "name": "read",
		"input": map[string]any{"path": "src/pay.rs"}})
	a.applyEvent(0, map[string]any{"type": "tool_call", "id": "q1", "name": "ask_user_question",
		"input": map[string]any{"question": "要保留旧接口吗？",
			"options": []any{map[string]any{"label": "保留", "description": "向后兼容"}}}})
	a.applyEvent(0, map[string]any{"type": "permission", "id": 9, "tool": "bash",
		"input": map[string]any{"command": "rm -rf build"}, "reason": "dangerous", "suggestion": "rm -rf build"})
	a.applyEvent(0, map[string]any{"type": "subagent", "id": "a1", "label": "探索支付流程",
		"tool": "grep", "input": map[string]any{"pattern": "pay"}})
	a.applyEvent(0, map[string]any{"type": "subagent_status", "id": "a1", "label": "探索支付流程",
		"agent_type": "explore", "model": "anthropic/claude-sonnet-4", "status": "running",
		"tool_calls": 4, "seconds": 12, "background": true, "last_call": "grep pay",
		"worktree": map[string]any{"branch": "harness/pay", "dir": "/tmp/harness-501/worktrees/demo-pay", "exists": true}})
	a.applyEvent(0, map[string]any{"type": "tool_call", "id": "e1", "name": "edit",
		"input": map[string]any{"path": "/repo/src/pay.rs",
			"old_string": "fn pay() {\n    old_pay()\n}\n",
			"new_string": "fn pay() {\n    new_pay()\n}\n"}})
	a.applyEvent(0, map[string]any{"type": "tool_result", "id": "e1", "name": "edit",
		"content": "Edited /repo/src/pay.rs at line 1"})
	a.applyEvent(0, map[string]any{"type": "tool_call", "id": "w1", "name": "write",
		"input": map[string]any{"path": "/repo/notes.md", "content": "# Notes\nline two\n"}})
	a.applyEvent(0, map[string]any{"type": "tool_result", "id": "w1", "name": "write",
		"content": "Created /repo/notes.md (2 lines, 20 bytes)"})
	// File-change diffs are visible by default; only the ordinary activity
	// group is opened here to check its tool cards too.
	for _, it := range a.items.Peek() {
		if it.ActivityOpen != nil && it.ToolName != "edit" && it.ToolName != "write" {
			it.ActivityOpen.Set(true)
		}
	}
	a.applyEvent(0, map[string]any{"type": "note", "text": "✻ 正在压缩会话…"})

	// Open both dialogs on top.
	a.deleteAsk.Set(true)
	a.deleteID.Set(1)
	a.deleteTitle.Set("重构支付模块")
	a.rewindAsk.Set(true)
	a.checkpoints.Set([]Checkpoint{
		{Message: 4, Prompt: "重构支付模块", Time: 990, Files: 3},
	})
	a.sessionAsk.Set(true)
	a.sessionID.Set("s1")
	a.sessionTitle.Set("旧会话")
	a.busy.Set(true)

	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()

	// The sidebar, header and composer chrome.
	for _, want := range []string{
		"Harness", "新对话", "重构支付模块", "运行中", "搜索",
		"默认", "gpt-5-codex", "引用文件…", "正在发送…", "停止",
		"main", // the sidebar's branch chip
	} {
		if !tt.HasText(want) {
			t.Errorf("missing text %q; have %v", want, tt.Texts())
		}
	}

	// Every card kind rendered, including the edit and write diffs.
	for _, want := range []string{
		"运行命令",           // bash tool card
		"读取文件",           // read tool card
		"需要你的回答",         // question card
		"需要许可",           // permission card
		"探索支付流程",         // subagent card
		"分支 harness/pay", // its worktree's branch, on the card
		"正在压缩会话",         // note
		"+1",             // edit diff addition count
		"new_pay()",      // edit diff addition
		"old_pay()",      // edit diff removal
		"/repo/notes.md", // write diff file path
		"# Notes",        // write diff first line
	} {
		if !tt.HasText(want) {
			t.Errorf("missing card text %q; have %v", want, tt.Texts())
		}
	}

	// The dialogs are up.
	if !tt.HasText("删除任务？") {
		t.Errorf("delete dialog missing; have %v", tt.Texts())
	}
	if !tt.HasText("回退到之前的消息") {
		t.Errorf("rewind dialog missing; have %v", tt.Texts())
	}

	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
}

// TestViewSidebarSplit renders a sidebar where only the running task
// lists under 任务: the finished task's conversation lists under
// 历史会话 instead, so the two never cross.
func TestViewSidebarSplit(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	held := int64(2)
	a.tasks.Set([]TaskSummary{
		{ID: 1, Title: "跑着的任务", Agent: "main", Status: "running", Created: 20},
		{ID: 2, Title: "跑完的任务", Agent: "main", Status: "idle", Created: 10},
	})
	a.sessions.Set([]SessionSummary{
		{ID: "s2", Title: "跑完的会话", Model: "openai/gpt-5-codex", Messages: 4, Updated: 10, Task: &held},
	})
	a.selected.Set(1)
	a.status.Set(statusInfo{ID: 1, Title: "跑着的任务", Status: "running"})

	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()
	if !tt.HasText("跑着的任务") {
		t.Errorf("the running task is missing; have %v", tt.Texts())
	}
	if tt.HasText("跑完的任务") {
		t.Errorf("the finished task still lists under 任务; have %v", tt.Texts())
	}
	if !tt.HasText("历史会话") || !tt.HasText("跑完的会话") {
		t.Errorf("the finished task's conversation is missing from history; have %v", tt.Texts())
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
}

// TestViewSidebarGroupsAndFold renders the sidebar with its history
// grouped by date, then folds it away and checks the conversation takes
// the window with the fold toggle back in its header.
func TestViewSidebarGroupsAndFold(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set("/Users/dev/demo")
	now := time.Now().Unix()
	a.sessions.Set([]SessionSummary{
		{ID: "today", Title: "今天的会话", Model: "openai/gpt-5-codex", Updated: now},
		{ID: "old", Title: "更早的会话", Model: "openai/gpt-5-codex", Updated: now - 10*24*3600},
	})

	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()
	for _, want := range []string{"今天", "更早", "今天的会话", "更早的会话", "收起侧栏", "Harness"} {
		if !tt.HasText(want) {
			t.Errorf("missing sidebar text %q; have %v", want, tt.Texts())
		}
	}

	a.sidebarOpen.Set(false)
	tt.Frame()
	if tt.HasText("今天的会话") {
		t.Errorf("the folded sidebar still lists its history; have %v", tt.Texts())
	}
	if !tt.HasText("显示侧栏") {
		t.Errorf("the fold toggle is missing from the header; have %v", tt.Texts())
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
}

func TestFileChangesAreExpandedOutsideActivityGroups(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "read", "id": "before"})
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "edit", "id": "edit",
		"input": map[string]any{"path": "src/main.go", "old_string": "old", "new_string": "new"}})
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "grep", "id": "after"})

	rows := a.transcript.Peek()
	if len(rows) != 3 || rows[0].ToolName != "read" || rows[1].ToolName != "edit" || rows[2].ToolName != "grep" {
		t.Fatalf("file change was grouped with tool activity: %+v", rows)
	}
	if !rows[1].Open.Peek() {
		t.Fatal("edit diff is not expanded by default")
	}
	if rows[1].Grouped {
		t.Fatal("edit still belongs to a collapsed activity group")
	}
}

func TestActivityCollapsesWithoutHidingPrompts(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "read", "id": "one"})
	a.applyEvent(0, map[string]any{"type": "tool_result", "name": "read", "id": "one", "is_error": true})
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "grep", "id": "two"})
	a.applyEvent(0, map[string]any{"type": "permission", "id": 3, "tool": "bash"})
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "bash", "id": "three"})
	if rows := a.transcript.Peek(); len(rows) != 3 || rows[1].Kind != "permission" {
		t.Fatalf("tool group crossed a permission boundary: %+v", rows)
	}

	tt := ui.NewTester(a.view, 1040, 720)
	tt.Frame()
	if !tt.HasText("执行记录 · 2 项 · 1 项运行中 · 1 项失败") || !tt.HasText("需要许可") || tt.HasText("读取文件") {
		t.Fatalf("unexpected collapsed transcript: %v", tt.Texts())
	}
	if err := tt.Click("执行记录 · 2 项 · 1 项运行中 · 1 项失败"); err != nil {
		t.Fatal(err)
	}
	if !tt.HasText("读取文件") || !tt.HasText("搜索内容") || !tt.HasText("需要许可") {
		t.Fatalf("unexpected expanded transcript: %v", tt.Texts())
	}
}

func TestTranscriptCanJumpToLatest(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(3)
	for range 35 {
		a.applyEvent(0, map[string]any{"type": "user", "text": "一条较早的消息"})
	}
	a.applyEvent(0, map[string]any{"type": "user", "text": "最新的一条消息"})
	tt := ui.NewTester(a.view, 880, 560)
	tt.Frame()
	if a.chatList == nil || !tt.HasText("最新的一条消息") {
		t.Fatalf("transcript did not open at the latest messages: %v", tt.Texts())
	}
	a.chatList.ScrollBy(-400)
	tt.Frame()
	if err := tt.Click("↓  回到最新消息"); err != nil {
		t.Fatal(err)
	}
	if !tt.HasText("最新的一条消息") || tt.HasText("回到最新消息") {
		t.Fatalf("transcript did not jump to the end: %v", tt.Texts())
	}
}

// TestComposerControlsFitSmallestWindow keeps the project, model, mode,
// context, worktree and send controls inside the composer at the app's
// smallest window size, even with the sidebar open and a task selected.
func TestComposerControlsFitSmallestWindow(t *testing.T) {
	a := testApp()
	p := readyTestProject(t, a, t.TempDir())
	a.setProjects([]*project{p})
	a.switchProject(p)
	defer a.cancelStream()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.status.Set(statusInfo{
		ID: 1, Title: "任务", Status: "idle", Model: "openai/gpt-5-codex",
		ContextUsed: 120000, ContextWindow: 200000,
	})
	a.modelChoice.Set("openai/gpt-5-codex")

	const width, height = 880, 560
	tt := ui.NewTester(a.view, width, height)
	tt.Frame()
	inside := func(label string) {
		t.Helper()
		r, ok := tt.Find(label)
		if !ok {
			t.Errorf("composer missing %q; have %v", label, tt.Texts())
			return
		}
		if r.X < -1 || r.Y < -1 || r.X+r.W > width+1 || r.Y+r.H > height+1 {
			t.Errorf("%q at %+v runs outside the %dx%d window", label, r, width, height)
		}
	}
	for _, label := range []string{"当前项目", "模型与思考强度", "权限模式", "上下文用量", "发送"} {
		inside(label)
	}
	a.selected.Set(0)
	a.status.Set(statusInfo{})
	tt.Frame()
	for _, label := range []string{"当前项目", "模型与思考强度", "权限模式", "worktree", "发送"} {
		inside(label)
	}
}

// TestViewEmptyState renders the empty new-conversation state with its
// suggestion chips.
func TestViewEmptyState(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set("/Users/dev/demo")

	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()

	for _, want := range []string{"Harness", "今天想一起做什么？", "你的编程代理", "了解代码库", "发送"} {
		if !tt.HasText(want) {
			t.Errorf("missing empty-state text %q; have %v", want, tt.Texts())
		}
	}
	if err := tt.Click("了解代码库"); err != nil {
		t.Fatal(err)
	}
	if a.draft.Peek() == "" || !tt.Focused("消息输入框") {
		t.Fatal("suggestion did not fill and focus the composer")
	}
	a.sidebarOpen.Set(false)
	tt.Frame()
	a.focusSearch()
	tt.Frame()
	if !tt.Focused("搜索") {
		t.Fatal("search shortcut did not reopen the sidebar and focus search")
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
}
