package main

import (
	"errors"
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

func TestStreamingCodeBlock(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(2)
	a.status.Set(statusInfo{Status: "running"})
	tt := ui.NewTester(a.view, 940, 680)
	click := func(name string) {
		t.Helper()
		if err := tt.Click(name); err != nil {
			t.Fatalf("%v: %v", err, tt.Texts())
		}
	}
	push := func(text string) {
		a.applyEvent(0, map[string]any{"type": "text", "text": text})
		tt.Advance(time.Second)
	}
	push("检查示例：\n\n```go\nfunc example() {\n")
	if !tt.HasText("正在生成回复") || !tt.HasText("生成中…") || tt.HasText("复制代码") || tt.HasText("复制回复") {
		t.Fatal(tt.Texts())
	}
	push("\tprintln(42)\n}\n```\n")
	a.applyEvent(0, map[string]any{"type": "done"})
	tt.Advance(time.Second)
	if tt.HasText("复制回复") || !tt.HasText("代码块 · Go") || !tt.HasText("3 行") || tt.HasText("生成中…") {
		t.Fatal(tt.Texts())
	}
	click("复制代码")
	tt.Frame()
	const want = "func example() {\n\tprintln(42)\n}\n"
	if tt.Clipboard() != want || !tt.HasText("已复制") {
		t.Fatalf("copied %q, UI %v", tt.Clipboard(), tt.Texts())
	}
	tt.Advance(3 * time.Second)
	tt.FailClipboard(errors.New("unavailable"))
	click("复制代码")
	tt.Frame()
	if !tt.HasText("复制失败") {
		t.Fatal(tt.Texts())
	}
	before, ok := tt.Find("代码块 · Go")
	click("展开或折叠代码")
	folded, _ := tt.Find("代码块 · Go")
	if !ok || folded.H >= before.H {
		t.Fatalf("folding: %v to %v", before, folded)
	}
	click("展开或折叠代码")
	click("放大代码")
	if r, ok := tt.Find("代码预览"); !ok || r.H < 300 || a.snippet.Peek().text != want {
		t.Fatalf("reader: %v", r)
	}
	click("增大字号")
	if !tt.HasExactText("17") {
		t.Fatal(tt.Texts())
	}
	click("减小字号")
	tt.Key(0, ui.KeyEscape)
	if a.snippet.Peek() != nil {
		t.Fatal("Escape did not close the reader")
	}
	click("放大代码")
	a.resetTranscript()
	tt.Frame()
	if a.snippet.Peek() != nil || tt.HasText("代码预览") {
		t.Fatal("stale reader")
	}
	if refs := tt.Untracked(); len(refs) > 0 {
		t.Fatal(refs)
	}
}

func TestCopySelectedReplyText(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.status.Set(statusInfo{Status: "running"})
	tt := ui.NewTester(a.view, 940, 680)
	const firstMessage = "这是**第一段**正文。\n\n仍在第一条消息。"
	a.applyEvent(0, map[string]any{"type": "text", "text": firstMessage})
	a.applyEvent(0, map[string]any{"type": "text_end"})
	a.onToolCall(map[string]any{"name": "read"})
	a.applyEvent(0, map[string]any{"type": "text", "text": "这是第二段正文。"})
	a.applyEvent(0, map[string]any{"type": "done"})
	tt.Advance(time.Second)
	first, ok := tt.Find("这是第一段正文。")
	second, ok2 := tt.Find("这是第二段正文。")
	if !ok || !ok2 || tt.HasText("复制回复") || tt.HasText("复制整条消息") {
		t.Fatal(tt.Texts())
	}
	from := ui.Point{X: first.X + 17, Y: first.Y + first.H/2}
	to := ui.Point{X: second.X + 17, Y: second.Y + second.H/2}
	const selected = "是第一段正文。\n仍在第一条消息。\n这"
	checkClipboard := func(want string) {
		t.Helper()
		if got := tt.Clipboard(); got != want {
			t.Fatalf("copied %q, want %q", got, want)
		}
	}
	tt.Drag(from, to)
	tt.Key(ui.Cmd, ui.KeyC)
	checkClipboard(selected)

	choose := func(label string) {
		t.Helper()
		if err := tt.ChooseMenuItem(label); err != nil {
			t.Fatal(err)
		}
		tt.Frame()
	}
	withinSelection := ui.Point{X: from.X + 15, Y: from.Y}
	tt.RightClickAt(withinSelection)
	choose("复制整条消息")
	checkClipboard(firstMessage)

	tt.Drag(from, to)
	tt.RightClickAt(withinSelection)
	choose("Copy")
	checkClipboard(selected)

	tt.RightClickAt(ui.Point{X: to.X + 30, Y: to.Y})
	choose("复制整条消息")
	checkClipboard("这是第二段正文。")
}

func TestReplyBoundaries(t *testing.T) {
	a := testApp()
	for _, text := range []string{"", "周", "五", " 👋"} {
		a.applyEvent(0, map[string]any{"type": "text", "text": text})
	}
	first := a.assistant
	a.applyEvent(0, map[string]any{"type": "text_end"})
	a.applyEvent(0, map[string]any{"type": "text", "text": "second"})
	if first.Text.Peek() != "周五 👋" || !first.Done.Peek() || a.assistant.Text.Peek() != "second" {
		t.Fatal("reply boundary lost")
	}
	a.applyEvent(0, map[string]any{"type": "reset"})
	a.applyEvent(0, map[string]any{"type": "text", "text": "third"})
	if a.assistant.Text.Peek() != "third" {
		t.Fatal("text carried over after reset")
	}
}

func TestTurnActivity(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.status.Set(statusInfo{Status: "running"})
	tt := ui.NewTester(a.view, 940, 640)
	check := func(want string) {
		t.Helper()
		tt.Frame()
		if !tt.HasExactText(want) {
			t.Fatalf("missing %q: %v", want, tt.Texts())
		}
	}
	check("正在处理请求")
	a.onToolCall(map[string]any{"name": "read", "input": map[string]any{"path": "src/main.rs"}})
	check("正在读取文件 · src/main.rs")
	a.onToolCall(map[string]any{"name": "grep"})
	check("正在执行 2 项工具调用")
	a.applyEvent(0, map[string]any{"type": "permission", "id": 3, "tool": "bash"})
	for i := 0; i < 60; i++ {
		a.addNote("background output")
	}
	check("等待你的许可")
	a.chatList.ScrollToEnd()
	tt.Frame()
	if err := tt.Click("前往处理"); err != nil {
		t.Fatal(err)
	}
	tt.Advance(time.Second)
	if r, ok := tt.Find("需要许可"); !ok || r.Y < 0 || r.Y > 440 {
		t.Fatalf("permission not visible: %v", r)
	}
	a.applyEvent(0, map[string]any{"type": "permission_answered", "id": 3, "answer": "allow"})
	check("正在执行 2 项工具调用")
	a.onToolCall(map[string]any{"name": "ask_user_question", "input": map[string]any{"question": "选哪个？"}})
	tt.Frame()
	if tt.HasText("前往处理") {
		t.Fatal("no live question yet")
	}
	a.applyEvent(0, map[string]any{"type": "user_question", "id": 4, "request": map[string]any{"question": "选哪个？"}})
	check("等待你的回答")
	a.applyEvent(0, map[string]any{"type": "user_question_answered", "id": 4, "status": "cancelled"})
	a.applyEvent(0, map[string]any{"type": "waiting", "pending_tasks": 2})
	check("等待 2 个后台任务")
	a.applyEvent(0, map[string]any{"type": "cancelled"})
	tt.Frame()
	if tt.HasText("前往处理") || tt.HasText("等待 2 个后台任务") {
		t.Fatal(tt.Texts())
	}
	if refs := tt.Untracked(); len(refs) > 0 {
		t.Fatal(refs)
	}
}

func TestReplayedQuestionIsNotInteractive(t *testing.T) {
	a := testApp()
	a.onToolCall(map[string]any{"name": "ask_user_question", "input": map[string]any{"question": "选择环境"}})
	a.onToolResult(map[string]any{"name": "ask_user_question", "content": "测试环境"})
	tt := ui.NewTester(a.view, 920, 630)
	if tt.HasText("提交") || tt.HasText("需要你的回答") || !tt.HasText("历史记录：测试环境") {
		t.Fatal(tt.Texts())
	}
}
