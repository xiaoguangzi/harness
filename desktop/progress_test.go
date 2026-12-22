package main

import (
	"testing"

	"github.com/egoist/mygo/ui"
)

func TestRequestProgress(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.status.Set(statusInfo{Status: "running"})
	a.clock.Set(100)
	tt := ui.NewTester(a.view, 940, 640)
	check := func(want string) {
		t.Helper()
		tt.Frame()
		if !tt.HasExactText(want) {
			t.Fatalf("missing %q: %v", want, tt.Texts())
		}
	}
	progress := func(phase string, n int) {
		a.applyEvent(0, map[string]any{"type": "request_progress", "phase": phase, "received_bytes": n, "at": a.clock.Peek()})
	}
	progress("waiting", 0)
	check("正在等待首包")
	progress("receiving", 60)
	check("正在接收响应 · 已接收 60 B")
	progress("thinking", 800)
	check("模型正在思考 · 已接收 800 B")
	progress("tool_input", 4096)
	check("正在生成工具参数 · 已接收 4 KB")
	a.clock.Set(110)
	check("正在生成工具参数 · 已接收 4 KB · 10 秒未收到新数据")
	progress("tool_input", 8192)
	check("正在生成工具参数 · 已接收 8 KB")
	if len(a.items.Peek()) != 0 {
		t.Fatal("progress appeared in transcript")
	}
	a.applyEvent(0, map[string]any{"type": "retry", "attempt": 1, "max": 3})
	check("等待重试")
	progress("waiting", 0)
	check("正在等待首包")
	progress("text", 92)
	a.applyEvent(0, map[string]any{"type": "text", "text": "hello"})
	check("正在生成回复 · 已接收 92 B")
	a.applyEvent(0, map[string]any{"type": "text_end"})
	progress("tool_input", 129)
	a.applyEvent(0, map[string]any{"type": "tool_call", "name": "read", "input": map[string]any{"path": "main.go"}})
	check("正在读取文件 · main.go")
	if a.status.Peek().Progress.phase != "" {
		t.Fatal("progress survived tool execution")
	}
	a.applyEvent(0, map[string]any{"type": "cancelled"})
	tt.Frame()
	if a.currentActivity().label != "" {
		t.Fatal("activity survived cancellation")
	}
}
