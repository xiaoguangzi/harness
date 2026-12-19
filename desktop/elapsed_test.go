package main

import (
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

func TestFormatElapsed(t *testing.T) {
	for seconds, want := range map[int64]string{
		-5: "0 秒", 0: "0 秒", 59: "59 秒", 60: "1 分 00 秒", 75: "1 分 15 秒",
		3600: "1 小时 00 分", 3725: "1 小时 02 分",
	} {
		if got := formatElapsed(seconds); got != want {
			t.Errorf("formatElapsed(%d) = %q, want %q", seconds, got, want)
		}
	}
}

func TestRunningElapsedTicksAndStops(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set("/tmp/workspace")
	a.selected.Set(1)
	a.tasks.Set([]TaskSummary{{ID: 1, Title: "运行中的任务", Status: "running", Created: 1, Started: 1}})
	a.status.Set(statusInfo{ID: 1, Title: "运行中的任务", Status: "running", Started: 1})

	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()
	now := a.clock.Peek()
	if now <= 1 {
		t.Fatalf("clock did not tick while a task runs: %d", now)
	}
	a.status.Update(func(st statusInfo) statusInfo { st.Started = now - 75; return st })
	a.tasks.Update(func(tasks []TaskSummary) []TaskSummary {
		tasks[0].Started = now - 75
		return tasks
	})
	tt.Frame()
	if !tt.HasText("1 分 15 秒") {
		t.Fatalf("elapsed missing: %v", tt.Texts())
	}
	if !tt.HasText("运行中 · 1 分 15 秒") {
		t.Fatalf("elapsed missing from the status rows: %v", tt.Texts())
	}
	tt.Advance(time.Second)
	if !tt.HasText("1 分 16 秒") || tt.HasText("1 分 15 秒") {
		t.Fatalf("elapsed did not tick: %v", tt.Texts())
	}

	a.applyEvent(0, map[string]any{"type": "done", "pending_tasks": 0, "elapsed_seconds": 76})
	a.tasks.Set([]TaskSummary{{ID: 1, Title: "运行中的任务", Status: "idle", Created: 1, Elapsed: 76}})
	tt.Frame()
	if !tt.HasText("✓ 用时 1 分 16 秒") || !tt.HasText("空闲 · 用时 1 分 16 秒") {
		t.Fatalf("finished duration missing: %v", tt.Texts())
	}
	if tt.HasText("运行中 · 1 分 16 秒") {
		t.Fatalf("live timer stayed after the task finished: %v", tt.Texts())
	}
	stopped := a.clock.Peek()
	tt.Advance(3 * time.Second)
	tt.Frame()
	if a.clock.Peek() != stopped {
		t.Fatalf("clock kept ticking with no active task: %d -> %d", stopped, a.clock.Peek())
	}
}

func TestSessionRowShowsSavedElapsed(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set("/tmp/workspace")
	a.sessions.Set([]SessionSummary{{ID: "s1", Title: "旧会话", Model: "openai/gpt-5-codex", Messages: 12, Updated: 800, Elapsed: 75}})
	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()
	if !tt.HasText("用时 1 分 15 秒") {
		t.Fatalf("saved elapsed missing from history: %v", tt.Texts())
	}
}
