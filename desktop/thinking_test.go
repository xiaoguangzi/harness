package main

import (
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

func TestThinkingDisclosure(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.status.Set(statusInfo{Status: "running"})
	tt := ui.NewTester(a.view, 940, 640)
	emit := func(kind, text string) {
		a.applyEvent(0, map[string]any{"type": kind, "text": text})
		tt.Frame()
	}
	toggle := func() {
		t.Helper()
		if err := tt.Click("展开或折叠思考内容"); err != nil {
			t.Fatal(err, tt.Texts())
		}
		tt.Frame()
	}
	emit("thinking", "")
	if a.thinking != nil {
		t.Fatal("empty thinking created a row")
	}
	emit("thinking", "查看日志")
	if !tt.HasText("思考中") || !tt.HasText("查看日志") {
		t.Fatal(tt.Texts())
	}
	it := a.thinking
	toggle()
	emit("thinking", "，对照时间。")
	if it.Open.Peek() || tt.HasText("查看日志") || it.Text.Peek() != "查看日志，对照时间。" {
		t.Fatal("hidden deltas should accumulate without expanding", tt.Texts())
	}
	toggle()
	if !tt.HasText("查看日志，对照时间。") {
		t.Fatal(tt.Texts())
	}
	emit("text", "正文")
	emit("text_end", "")
	tt.Advance(time.Second)
	if a.thinking != nil || !it.Done.Peek() || it.Open.Peek() || !tt.HasText("思考内容") || tt.HasText("查看日志") || !tt.HasText("正文") {
		t.Fatal(tt.Texts())
	}
	toggle()
	if !tt.HasText("查看日志，对照时间。") || !tt.HasText("正文") {
		t.Fatal(tt.Texts())
	}
	if len(a.items.Peek()) != 2 || a.items.Peek()[1].Text.Peek() != "正文" {
		t.Fatal("mixed thinking with reply")
	}
}

func TestThinkingBoundariesAndReplay(t *testing.T) {
	a := testApp()
	think := func(text string) {
		a.applyEvent(0, map[string]any{"type": "thinking", "text": text})
	}
	think("one")
	a.applyEvent(0, map[string]any{"type": "request_progress", "phase": "tool_input"})
	if a.thinking != nil || !a.items.Peek()[0].Done.Peek() {
		t.Fatal("tool input left thinking active")
	}
	for _, kind := range []string{"retry", "cancelled", "error", "done", "reset"} {
		think(kind)
		it := a.thinking
		a.applyEvent(0, map[string]any{"type": kind})
		if a.thinking != nil || it.Open.Peek() || !it.Done.Peek() || it.Text.Peek() != kind {
			t.Fatal(kind)
		}
	}
	a.applyEvent(0, map[string]any{"type": "thinking", "text": "saved", "complete": true})
	it := a.items.Peek()[0]
	if a.thinking != nil || it.Open.Peek() || !it.Done.Peek() || it.Text.Peek() != "saved" {
		t.Fatal("history should start folded")
	}
	think("active")
	a.resetTranscript()
	think("new project")
	if a.thinking.Text.Peek() != "new project" {
		t.Fatal("thinking crossed projects")
	}
}
