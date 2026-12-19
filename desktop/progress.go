package main

import (
	"fmt"
	"slices"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

type turnActivity struct {
	label  string
	prompt *chatItem
}

// Only look at the current turn. Text itself isn't a dependency: the
// footer stays mounted as tokens arrive, even for a long response.
func (a *app) currentActivity() turnActivity {
	if !a.canStop() || a.loadingChat.Get() || a.opening.Get() || a.phase.Get() != "ready" {
		return turnActivity{}
	}
	var tool *chatItem
	var running int
	var writing bool
	for _, it := range slices.Backward(a.items.Get()) {
		if it.Kind == "user" {
			break
		}
		switch it.Kind {
		case "permission":
			if !it.Perm.Get().Done {
				return turnActivity{"等待你的许可", it}
			}
		case "question":
			if q := it.QState.Get(); q.Status == "pending" && it.QID != 0 {
				return turnActivity{"等待你的回答", it}
			}
		case "tool":
			if it.ToolState.Get() == "pending" {
				if tool == nil {
					tool = it
				}
				running++
			}
		case "assistant":
			writing = writing || !it.Done.Get()
		}
	}
	st := a.status.Get()
	switch {
	case st.Status == "waiting" && st.Pending > 0:
		return turnActivity{label: fmt.Sprintf("等待 %d 个后台任务", st.Pending)}
	case st.Status == "waiting":
		return turnActivity{label: "等待任务继续"}
	case writing:
		return turnActivity{label: "正在生成回复"}
	case running > 1:
		return turnActivity{label: fmt.Sprintf("正在执行 %d 项工具调用", running)}
	case tool != nil:
		label := "正在" + toolVerb(tool.ToolName)
		if tool.Summary != "" {
			label += " · " + firstLine(tool.Summary)
		}
		return turnActivity{label: label}
	default:
		return turnActivity{label: "正在处理请求"}
	}
}

func (a *app) turnProgress() {
	activity := ui.NewMemo(a.currentActivity)
	ui.Show(func() bool { return activity.Get().label != "" }, func() {
		ui.Row().Style(s.Width(s.Fill), s.MaxWidth(chatMaxWidth), s.Align(s.Center), s.Gap(8),
			s.Padding(4, 8), s.MinHeight(28), s.Radius(9),
			s.Dynamic(func() s.Attr {
				if activity.Get().prompt != nil {
					return s.Background(warningSoft)
				}
				return s.Of()
			})).Children(func() {
			ui.Show(func() bool { return activity.Get().prompt != nil }, func() {
				ui.Icon(iconQuestion).Style(s.Width(15), s.Height(15), s.TextColor(s.Palette.Warning))
			}, func() { ui.Spinner().Style(s.Width(14), s.Height(14)) })
			ui.Text(func() string { return activity.Get().label }).Style(smallStyle, s.Grow(1), s.MinWidth(0), s.SingleLine(true)).TooltipTruncated()
			ui.Show(func() bool { return a.runningElapsed() != "" }, func() {
				ui.Text(func() string { return a.runningElapsed() }).Style(tinyStyle, s.SingleLine(true)).Unselectable()
			})
			ui.Show(func() bool { return activity.Get().prompt != nil }, func() {
				ui.Button("前往处理").Style(pickerStyle, softChipStyle).OnClick(func() {
					if i := slices.Index(a.transcript.Peek(), activity.Peek().prompt); i >= 0 && a.chatList != nil {
						a.chatList.ScrollTo(i, s.Start, ui.Smooth)
					}
				})
			})
		})
	})
}
