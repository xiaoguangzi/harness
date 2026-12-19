package main

import (
	"fmt"
	"strings"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// unknownContextWindow is what the server reports when the model's window is
// unknown (the largest u32); the UI then shows only the used tokens.
const unknownContextWindow = 1<<32 - 1

var contextMeterStyle = s.Of(
	s.Direction(s.Horizontal), s.Gap(6), s.Align(s.Center),
	s.Padding(4, 8), s.Radius(8), s.MinWidth(0),
)

// contextMeter shows how full the selected task's context window is: a small
// bar and the tokens used of the window, colored as it nears compaction.
func (a *app) contextMeter() {
	ui.Show(func() bool {
		st := a.status.Get()
		return a.selected.Get() != 0 && st.ContextWindow > 0
	}, func() {
		ui.Row().Style(contextMeterStyle).
			Label("上下文用量").
			Tooltip(func() string { return contextTooltip(a.status.Get()) }).
			Children(func() {
				ui.Show(func() bool { return contextWindowKnown(a.status.Get()) }, func() {
					ui.Row().Style(s.Width(34), s.Height(4), s.Radius(2),
						s.Background(s.Palette.Border), s.Overflow(s.Clip)).Children(func() {
						ui.Box().Style(
							s.Height(4),
							s.Dynamic(func() s.Attr {
								pct := contextPercent(a.status.Get())
								if pct <= 0 {
									return s.Width(0)
								}
								return s.Width(s.Percent(float32(min(pct, 100))))
							}),
							s.Dynamic(func() s.Attr {
								return s.Background(contextColor(contextPercent(a.status.Get())))
							}),
						)
					})
				})
				ui.Text(func() string { return contextLabel(a.status.Get()) }).
					Style(s.FontSize(12), s.SingleLine(true), s.TextColor(s.Palette.TextMuted))
			})
	})
}

func contextWindowKnown(st statusInfo) bool {
	return st.ContextWindow > 0 && st.ContextWindow < unknownContextWindow
}

func contextPercent(st statusInfo) int {
	if st.ContextWindow <= 0 || st.ContextUsed <= 0 {
		return 0
	}
	return int(st.ContextUsed * 100 / st.ContextWindow)
}

func contextColor(pct int) s.Color {
	switch {
	case pct >= 90:
		return s.Palette.Danger
	case pct >= 70:
		return s.Palette.Warning
	default:
		return s.Palette.Success
	}
}

func contextLabel(st statusInfo) string {
	if !contextWindowKnown(st) {
		return "约 " + formatTokenCount(st.ContextUsed)
	}
	return fmt.Sprintf("%s / %s · %d%%",
		formatTokenCount(st.ContextUsed), formatTokenCount(st.ContextWindow), contextPercent(st))
}

func contextTooltip(st statusInfo) string {
	if !contextWindowKnown(st) {
		return "上下文窗口：约 " + formatTokenCount(st.ContextUsed) + " tokens"
	}
	remaining := max(int64(0), st.ContextWindow-st.ContextUsed)
	return fmt.Sprintf("上下文窗口：已用 %s / %s tokens（%d%%）\n剩余 %s tokens",
		formatTokenCount(st.ContextUsed), formatTokenCount(st.ContextWindow),
		contextPercent(st), formatTokenCount(remaining))
}

// formatTokenCount is the CLI's compact token count: 12345 -> 12.3k,
// 1000000 -> 1M.
func formatTokenCount(n int64) string {
	if n < 0 {
		n = 0
	}
	switch {
	case n < 1000:
		return fmt.Sprintf("%d", n)
	case n < 1_000_000:
		return strings.Replace(fmt.Sprintf("%.1fk", float64(n)/1000), ".0k", "k", 1)
	default:
		return strings.Replace(fmt.Sprintf("%.1fM", float64(n)/1_000_000), ".0M", "M", 1)
	}
}
