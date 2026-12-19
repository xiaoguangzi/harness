package main

import (
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

// Expanding the last row while the model runs should keep the view
// following the end instead of stopping and offering "回到最新消息".
func TestExpandLastRowKeepsFollowingEnd(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.status.Set(statusInfo{ID: 1, Status: "running"})
	for range 12 {
		a.applyEvent(0, map[string]any{"type": "user", "text": "older message that fills space"})
	}
	a.applyEvent(0, map[string]any{"type": "text", "text": "working on it"})
	a.applyEvent(0, map[string]any{"type": "text_end"})
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "read", "id": "one", "input": map[string]any{"path": "a.go"}})
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "grep", "id": "two", "input": map[string]any{"pattern": "x"}})

	tt := ui.NewTester(a.view, 900, 600)
	tt.Frame()
	tt.Advance(2 * time.Second)
	tt.Frame()
	if !a.chatList.AtEnd() || tt.HasText("回到最新消息") {
		t.Fatalf("transcript did not open at the end: atEnd=%v texts=%v", a.chatList.AtEnd(), tt.Texts())
	}

	if err := tt.Click("执行记录 · 2 项 · 2 项运行中"); err != nil {
		t.Fatal(err)
	}
	tt.Frame()
	tt.Advance(2 * time.Second)
	tt.Frame()
	if !tt.HasText("读取文件") {
		t.Fatalf("activity did not expand: %v", tt.Texts())
	}
	if !a.chatList.AtEnd() || tt.HasText("回到最新消息") {
		t.Fatalf("expanding the last row stopped following: atEnd=%v texts=%v", a.chatList.AtEnd(), tt.Texts())
	}

	// A tool card inside the expanded last row toggles without losing the end.
	if err := tt.Click("读取文件"); err != nil {
		t.Fatal(err)
	}
	tt.Frame()
	tt.Advance(2 * time.Second)
	tt.Frame()
	if !a.chatList.AtEnd() || tt.HasText("回到最新消息") {
		t.Fatalf("toggling a grouped tool stopped following: atEnd=%v texts=%v", a.chatList.AtEnd(), tt.Texts())
	}

	// New tools keep streaming into view.
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "bash", "id": "three", "input": map[string]any{"command": "ls"}})
	tt.Frame()
	tt.Advance(2 * time.Second)
	tt.Frame()
	if !a.chatList.AtEnd() || tt.HasText("回到最新消息") {
		t.Fatalf("new tool broke following: atEnd=%v texts=%v", a.chatList.AtEnd(), tt.Texts())
	}
}
