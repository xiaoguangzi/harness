package main

import (
	"fmt"
	"image"
	"path/filepath"
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

func TestTurnFold(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.status.Set(statusInfo{Status: "running"})
	emit := func(kind, text string) { a.applyEvent(0, map[string]any{"type": kind, "text": text}) }
	emit("user", "检查接口")
	emit("thinking", "第一步")
	tt := ui.NewTester(a.view, 960, 760)
	tt.Frame()
	if !tt.HasText("第一步") {
		t.Fatal(tt.Texts())
	}
	emit("text", "正在检查")
	for i := range 10 {
		emit("thinking", fmt.Sprintf("检查步骤 %d", i))
		for range 2 {
			a.applyEvent(0, map[string]any{"type": "tool_call", "name": "bash"})
			a.applyEvent(0, map[string]any{"type": "tool_result", "name": "bash", "content": "ok"})
		}
	}
	tt.Frame()
	if len(a.transcript.Peek()) != 2 || tt.HasText("执行记录") || tt.HasText("思考内容") {
		t.Fatal(tt.Texts())
	}
	emit("thinking", "最新一行")
	tt.Frame()
	if !tt.HasText("最新一行") {
		t.Fatal(tt.Texts())
	}
	emit("text", "最终结论")
	a.applyEvent(0, map[string]any{"type": "done", "elapsed_seconds": 309})
	tt.Advance(time.Second)
	checkFolded := func() {
		t.Helper()
		if len(a.transcript.Peek()) != 3 || !tt.HasExactText("用时 5 分 09 秒") || !tt.HasText("最终结论") || tt.HasText("最新一行") || tt.HasText("正在检查") || tt.HasText("✓ 用时") {
			t.Fatal(tt.Texts())
		}
	}
	checkFolded()
	toggle := func() {
		t.Helper()
		if err := tt.Click("展开或收起处理过程"); err != nil {
			t.Fatal(err, tt.Texts())
		}
		tt.Advance(time.Second)
	}
	toggle()
	rows := a.transcript.Peek()
	if len(rows) != 26 || rows[2].Kind != "thinking" || rows[3].Text.Peek() != "正在检查" || rows[5].ToolName != "bash" || rows[len(rows)-1].Text.Peek() != "最终结论" {
		t.Fatalf("unexpected rows %d: %v", len(rows), tt.Texts())
	}
	if !tt.HasText("执行了 2 条命令") || tt.HasText("思考内容") {
		t.Fatal(tt.Texts())
	}
	toggle()
	checkFolded()
	if refs := tt.Untracked(); len(refs) > 0 {
		t.Fatal(refs)
	}
}

func TestTurnReplayAndPrompts(t *testing.T) {
	a := testApp()
	emit := func(kind, text string) { a.applyEvent(0, map[string]any{"type": kind, "text": text}) }
	emit("user", "old")
	a.applyEvent(0, map[string]any{"type": "thinking", "text": "saved", "complete": true})
	emit("text", "answer")
	emit("user", "new")
	emit("thinking", "active")
	a.applyEvent(0, map[string]any{"type": "permission", "id": 1, "tool": "read"})
	a.applyEvent(0, map[string]any{"type": "user_question", "id": 2, "request": map[string]any{"question": "choose"}})
	rows := a.transcript.Peek()
	if len(rows) != 7 || rows[1].Kind != "turn" || !rows[1].Done.Peek() || rows[1].Text.Peek() != "" || rows[2].Text.Peek() != "answer" || rows[4].Kind != "turn" || rows[5].Kind != "permission" || rows[6].Kind != "question" {
		t.Fatalf("hidden prompt or missing answer: %v", rows)
	}
	rows[1].Open.Set(true)
	if len(a.transcript.Peek()) != 8 || rows[4].Open.Peek() {
		t.Fatal("turns share disclosure state")
	}
	emit("cancelled", "")
	if last := a.transcript.Peek()[len(a.transcript.Peek())-1]; last.Kind != "note" || last.Turn != nil {
		t.Fatal("cancellation hidden")
	}
	emit("reset", "")
	if len(a.transcript.Peek()) != 0 || a.turn != nil {
		t.Fatal("stale turn")
	}
}

func TestTurnFilesAndImages(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.workspace.Set(t.TempDir())
	file := writeTestFile(t, filepath.Join(a.workspace.Peek(), "报告.docx"), 1024)
	a.applyEvent(0, map[string]any{"type": "user", "text": "生成报告"})
	img := imageBlock(t, image.NewRGBA(image.Rect(0, 0, 80, 40)), "image/png")
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "read"})
	a.applyEvent(0, map[string]any{"type": "tool_result", "name": "read", "images": []any{img, img}})
	a.applyEvent(0, map[string]any{"type": "text", "text": "已完成 `" + file + "`"})
	a.applyEvent(0, map[string]any{"type": "done", "elapsed_seconds": 55})
	tt := ui.NewTester(a.view, 960, 760)
	tt.Advance(time.Second)
	if !tt.HasText("交付文件 · 1") || tt.HasText("预览图片") {
		t.Fatal(tt.Texts())
	}
	if err := tt.Click("用时 55 秒"); err != nil {
		t.Fatal(err)
	}
	awaitPreview(t, tt, "80 × 40", 2)
	if !tt.HasText("已查看 2 张图片") || !tt.HasText("交付文件 · 1") {
		t.Fatal(tt.Texts())
	}
	if err := tt.Click("预览图片 1"); err != nil {
		t.Fatal(err)
	}
	if !tt.HasText("1 / 2") {
		t.Fatal(tt.Texts())
	}
}
