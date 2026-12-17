package main

import (
	"bytes"
	"strings"
	"testing"

	"github.com/egoist/mygo/ui"
)

func testApp() *app {
	a := newApp(backendOptions{Workspace: "/tmp/workspace"})
	a.notificationSupportCheck = func() bool { return true }
	return a
}

func TestView(t *testing.T) {
	a := testApp()
	tt := ui.NewTester(a.view, 1100, 760)
	if !tt.HasText("Harness") || !tt.HasText("新对话") {
		t.Fatalf("texts %q", tt.Texts())
	}
	if err := tt.Click("新对话"); err != nil {
		t.Fatal(err)
	}
	if got := a.selected.Peek(); got != 0 {
		t.Errorf("selected %d after New chat", got)
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read once, outside any binding, at %v", u)
	}
}

func TestTranscriptEvents(t *testing.T) {
	a := testApp()
	a.applyEvent(0, map[string]any{"type": "user", "text": "fix the build"})
	a.applyEvent(0, map[string]any{"type": "text", "text": "Looking "})
	a.applyEvent(0, map[string]any{"type": "text", "text": "at it."})
	a.applyEvent(0, map[string]any{"type": "text_end"})
	a.applyEvent(0, map[string]any{"type": "tool_call", "id": "t1", "name": "bash",
		"input": map[string]any{"command": "cargo test\ncargo build"}})
	a.applyEvent(0, map[string]any{"type": "tool_result", "id": "t1", "name": "bash",
		"content": "all tests passed", "is_error": false})

	items := a.items.Peek()
	if len(items) != 3 {
		t.Fatalf("got %d items, want user, assistant and tool", len(items))
	}
	if items[0].Kind != "user" || items[0].UserText != "fix the build" {
		t.Errorf("user item %#v", items[0])
	}
	if got := items[1].Text.Peek(); got != "Looking at it." {
		t.Errorf("assistant text %q", got)
	}
	if !items[1].Done.Peek() {
		t.Error("assistant reply is not done after text_end")
	}
	if got := items[2].ToolState.Peek(); got != "done" {
		t.Errorf("tool state %q, want done", got)
	}
	if got := items[2].Result.Peek(); got != "all tests passed" {
		t.Errorf("tool result %q", got)
	}
	if got := items[2].Summary; got != "cargo test" {
		t.Errorf("tool summary %q", got)
	}
}

func TestToolResultWithoutIDUsesName(t *testing.T) {
	a := testApp()
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "read",
		"input": map[string]any{"path": "src/main.rs"}})
	a.applyEvent(0, map[string]any{"type": "tool_result", "name": "read", "content": "fn main() {}"})
	items := a.items.Peek()
	if len(items) != 1 {
		t.Fatalf("got %d items", len(items))
	}
	if got := items[0].Result.Peek(); got != "fn main() {}" {
		t.Errorf("result %q", got)
	}
}

func TestQuestionFlow(t *testing.T) {
	a := testApp()
	a.applyEvent(0, map[string]any{
		"type": "tool_call", "id": "q1", "name": "ask_user_question",
		"input": map[string]any{"question": "Which one?",
			"options": []any{
				map[string]any{"label": "First", "description": "the first"},
				map[string]any{"label": "Second", "description": "the second"},
			}},
	})
	a.applyEvent(0, map[string]any{
		"type": "user_question", "id": 7, "request": map[string]any{
			"question": "Which one?",
			"options": []any{
				map[string]any{"label": "First"},
				map[string]any{"label": "Second"},
			},
		},
	})
	a.applyEvent(0, map[string]any{
		"type": "user_question_answered", "id": 7, "status": "selected", "answer": "Second",
	})
	items := a.items.Peek()
	if len(items) != 1 {
		t.Fatalf("got %d items, want one question card", len(items))
	}
	q := items[0]
	if q.Kind != "question" || q.QID != 7 {
		t.Errorf("question %#v", q)
	}
	if len(q.Options) != 2 {
		t.Errorf("got %d options", len(q.Options))
	}
	state := q.QState.Peek()
	if !state.Done || state.Answer != "Second" {
		t.Errorf("question state %#v", state)
	}
}

func TestPermissionAnswered(t *testing.T) {
	a := testApp()
	a.applyEvent(0, map[string]any{"type": "permission", "id": 3, "tool": "bash",
		"input": map[string]any{"command": "rm -rf build"}, "reason": "dangerous"})
	a.applyEvent(0, map[string]any{"type": "permission_answered", "id": 3, "answer": "deny"})
	items := a.items.Peek()
	if len(items) != 1 {
		t.Fatalf("got %d items", len(items))
	}
	if state := items[0].Perm.Peek(); !state.Done || state.Answer != "deny" {
		t.Errorf("permission state %#v", state)
	}
}

func TestReset(t *testing.T) {
	a := testApp()
	a.applyEvent(0, map[string]any{"type": "user", "text": "one"})
	a.applyEvent(0, map[string]any{"type": "reset"})
	if got := len(a.items.Peek()); got != 0 {
		t.Errorf("%d items after reset", got)
	}
}

func TestScanSSE(t *testing.T) {
	input := ": keepalive\r\n\r\nid: 4\r\ndata: {\"type\":\"text\"}\r\n\r\n" +
		"id: 5\r\ndata: {\"a\":\r\ndata: 1}\r\n\r\n"
	var got []string
	var ids []int64
	if err := scanSSE(bytes.NewBufferString(input), func(id int64, data []byte) {
		ids = append(ids, id)
		got = append(got, string(data))
	}); err != nil {
		t.Fatal(err)
	}
	if len(got) != 2 {
		t.Fatalf("got %d events: %q", len(got), got)
	}
	if ids[0] != 4 || ids[1] != 5 {
		t.Errorf("ids %v", ids)
	}
	if got[1] != "{\"a\":\n1}" {
		t.Errorf("multi-line data %q", got[1])
	}
}

func TestWithEnvReplaces(t *testing.T) {
	env := withEnv([]string{"A=1", "HARNESS_WEB_TOKEN=old", "B=2"}, "HARNESS_WEB_TOKEN", "new")
	want := []string{"A=1", "B=2", "HARNESS_WEB_TOKEN=new"}
	if strings.Join(env, "|") != strings.Join(want, "|") {
		t.Errorf("env %v, want %v", env, want)
	}
}

func TestPermissionAnswerLabels(t *testing.T) {
	cases := map[string]string{
		"allow": "已允许", "always": "已允许（本会话）", "deny": "已拒绝", "dropped": "调用已取消",
	}
	for in, want := range cases {
		if got := permissionAnswerLabel(in); got != want {
			t.Errorf("%q -> %q, want %q", in, got, want)
		}
	}
}

// TestSidebarSplitsTasksFromHistory checks the sidebar's two lists never
// cross: 任务 holds the tasks still running or waiting — plus a finished
// one whose conversation was never saved, which would be invisible
// otherwise — newest first, and 历史会话 holds the saved conversations,
// newest first, minus the sessions a running task holds open.
func TestSidebarSplitsTasksFromHistory(t *testing.T) {
	a := testApp()
	a.tasks.Set([]TaskSummary{
		{ID: 1, Title: "运行中的任务", Status: "running", Created: 100},
		{ID: 2, Title: "空闲的任务", Status: "idle", Created: 200},
		{ID: 3, Title: "等待回答的任务", Status: "waiting", Created: 50},
		{ID: 4, Title: "出错的任务", Status: "error", Created: 300},
		{ID: 5, Title: "取消的任务", Status: "cancelled", Created: 400},
		{ID: 6, Title: "第一轮就取消的任务", Status: "cancelled", Created: 500},
	})
	running, idle, errored, cancelled := int64(1), int64(2), int64(4), int64(5)
	a.sessions.Set([]SessionSummary{
		{ID: "s-run", Title: "运行任务的会话", Task: &running, Updated: 400},
		{ID: "s-idle", Title: "空闲任务的会话", Task: &idle, Updated: 300},
		{ID: "s-err", Title: "出错任务的会话", Task: &errored, Updated: 250},
		{ID: "s-cancel", Title: "取消任务的会话", Task: &cancelled, Updated: 200},
		{ID: "s-free", Title: "没有任务的会话", Updated: 500},
	})
	// The running and waiting tasks, newest first — and task 6, cancelled
	// mid its first round with nothing saved, which stays reachable.
	got := a.filteredTasks()
	if len(got) != 3 || got[0].ID != 6 || got[1].ID != 1 || got[2].ID != 3 {
		t.Errorf("tasks %v, want 6, 1 and 3, newest first", got)
	}
	// History: every saved conversation except the running task's, newest
	// first — the finished tasks' conversations included.
	sessions := a.filteredSessions()
	if len(sessions) != 4 ||
		sessions[0].ID != "s-free" || sessions[1].ID != "s-idle" ||
		sessions[2].ID != "s-err" || sessions[3].ID != "s-cancel" {
		t.Errorf("sessions %v, want free, idle, error and cancelled, newest first", sessions)
	}

	// The search still narrows what is left.
	a.query.Set("空闲")
	if got := a.filteredSessions(); len(got) != 1 || got[0].ID != "s-idle" {
		t.Errorf("searched sessions %v", got)
	}
	a.query.Set("运行中")
	if got := a.filteredTasks(); len(got) != 1 || got[0].ID != 1 {
		t.Errorf("searched tasks %v", got)
	}
}

// TestNewConversationFallsBackToConfiguredSubagentModel checks a new
// conversation picks up the configured subagent model from /api/info
// instead of resetting to "", which would show "follows the main model"
// while the server still runs the configured one.
func TestNewConversationFallsBackToConfiguredSubagentModel(t *testing.T) {
	a := testApp()
	info := &Info{}
	info.Config.Active = &ActiveConfig{SubagentModel: "deepseek/deepseek-v4.1-flash"}
	a.info.Set(info)
	a.subagentChoice.Set("openai/gpt-5-codex")
	a.newConversation()
	if got := a.subagentChoice.Peek(); got != "deepseek/deepseek-v4.1-flash" {
		t.Errorf("subagent choice %q after new conversation, want the configured model", got)
	}

	// With no info yet (or none active), "" stands for following config.
	b := testApp()
	b.subagentChoice.Set("openai/gpt-5-codex")
	b.newConversation()
	if got := b.subagentChoice.Peek(); got != "" {
		t.Errorf("subagent choice %q without config, want empty (follows)", got)
	}
	c := testApp()
	c.info.Set(&Info{})
	c.subagentChoice.Set("openai/gpt-5-codex")
	c.newConversation()
	if got := c.subagentChoice.Peek(); got != "" {
		t.Errorf("subagent choice %q with no active config, want empty", got)
	}

	// Leaving a selected task also falls back to the configured model.
	d := testApp()
	info2 := &Info{}
	info2.Config.Active = &ActiveConfig{SubagentModel: "anthropic/claude-sonnet-4"}
	d.info.Set(info2)
	d.selected.Set(3)
	d.status.Set(statusInfo{ID: 3, SubagentModel: "openai/gpt-5-codex"})
	d.subagentChoice.Set("openai/gpt-5-codex")
	d.newConversation()
	if d.selected.Peek() != 0 || d.subagentChoice.Peek() != "anthropic/claude-sonnet-4" {
		t.Errorf("after leaving task: selected %d, subagent choice %q", d.selected.Peek(), d.subagentChoice.Peek())
	}
}

// TestAskDeleteHeldSession checks deleting a session a task holds offers
// to delete that task, titled after the task when the app knows it.
func TestAskDeleteHeldSession(t *testing.T) {
	a := testApp()
	held := int64(7)
	a.tasks.Set([]TaskSummary{{ID: 7, Title: "持有会话的任务"}})
	a.askDeleteHeldSession(SessionSummary{ID: "s1", Title: "会话标题", Task: &held})
	if !a.deleteAsk.Peek() || a.deleteID.Peek() != 7 || a.deleteTitle.Peek() != "持有会话的任务" {
		t.Errorf("confirmation for task %d %q (ask=%v)", a.deleteID.Peek(), a.deleteTitle.Peek(), a.deleteAsk.Peek())
	}

	// Without the task in the list, the session's title stands in; a
	// session no task holds deletes as a session.
	b := testApp()
	b.askDeleteHeldSession(SessionSummary{ID: "s1", Title: "会话标题", Task: &held})
	if b.deleteTitle.Peek() != "会话标题" || b.deleteID.Peek() != 7 {
		t.Errorf("fallback confirmation %d %q", b.deleteID.Peek(), b.deleteTitle.Peek())
	}
	c := testApp()
	c.askDeleteHeldSession(SessionSummary{ID: "s1", Title: "会话标题"})
	if !c.sessionAsk.Peek() || c.sessionID.Peek() != "s1" {
		t.Errorf("unheld session should delete as a session")
	}
}
