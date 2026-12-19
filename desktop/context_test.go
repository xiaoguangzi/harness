package main

import (
	"testing"

	"github.com/egoist/mygo/ui"
)

func TestContextUsageFromEventsSummaryAndLabels(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.status.Set(statusInfo{ID: 1, Status: "running", ContextWindow: 200_000})
	a.applyEvent(0, map[string]any{
		"type": "context", "used_tokens": 20_000,
		"context_window_size": 200_000, "used_percentage": 10,
	})
	st := a.status.Peek()
	if st.ContextUsed != 20_000 || st.ContextWindow != 200_000 {
		t.Fatalf("context state %+v", st)
	}

	// Opening a task takes its usage from the summary before events replay.
	summary := taskStatus(TaskSummary{Context: ContextUsage{
		UsedTokens: 150_000, ContextWindowSize: 200_000, UsedPercentage: 75,
	}})
	if summary.ContextUsed != 150_000 || summary.ContextWindow != 200_000 {
		t.Fatalf("summary context %+v", summary)
	}

	tt := ui.NewTester(a.view, 1100, 760)
	tt.Frame()
	if !tt.HasText("20k / 200k · 10%") {
		t.Fatalf("context meter not rendered: %v", tt.Texts())
	}
	if got := contextTooltip(st); got != "上下文窗口：已用 20k / 200k tokens（10%）\n剩余 180k tokens" {
		t.Errorf("tooltip %q", got)
	}
	if contextColor(69) != contextColor(0) || contextColor(70) == contextColor(0) || contextColor(90) == contextColor(70) {
		t.Error("context colors do not change at 70% and 90%")
	}
	for n, want := range map[int64]string{
		0: "0", 999: "999", 1000: "1k", 12_345: "12.3k",
		1_000_000: "1M", 1_500_000: "1.5M",
	} {
		if got := formatTokenCount(n); got != want {
			t.Errorf("formatTokenCount(%d) = %q, want %q", n, got, want)
		}
	}
}
