package main

import (
	"fmt"
	"slices"
	"strings"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// A turn header belongs to the display, not to the event log. Keep the
// original rows (and their IDs) alive when they are folded out of the list.
func (a *app) startTurn(user *chatItem) {
	a.finishTurn("")
	a.appendItem(user)
	a.turn = newChatItem("turn")
	a.turn.ID = "turn-" + user.ID
}

func (a *app) finishTurn(label string) {
	if turn := a.turn; turn != nil {
		turn.Text.Set(label)
		turn.Done.Set(true)
		turn.Open.Set(false)
		a.turn = nil
	}
}

func (a *app) transcriptRows() []*chatItem {
	items := a.items.Get()
	rows := make([]*chatItem, 0, len(items))
	for len(items) > 0 {
		turn := items[0].Turn
		if turn == nil {
			if !items[0].Grouped {
				rows = append(rows, items[0])
			}
			items = items[1:]
			continue
		}
		end := 1
		for end < len(items) && items[end].Turn == turn {
			end++
		}
		rows = appendTurn(rows, turn, items[:end])
		items = items[end:]
	}
	return rows
}

// A later tool or model request makes preceding commentary part of the
// work. Keep the trailing reply, its file cards and actionable prompts out.
func appendTurn(rows []*chatItem, turn *chatItem, items []*chatItem) []*chatItem {
	answer := 0
	for i, it := range items {
		switch it.Kind {
		case "thinking", "tool", "question", "permission":
			answer = i + 1
		}
	}
	open, done := turn.Open.Get(), turn.Done.Get()
	header := len(rows)
	for i, it := range items {
		if it.Grouped {
			continue
		}
		visible := false
		switch it.Kind {
		case "assistant":
			visible = i >= answer || len(it.Files.Get()) != 0
		case "permission":
			visible = !it.Perm.Get().Done
		case "question":
			visible = !it.QState.Get().Done
		case "subagent":
			visible = it.Sub.Get().Running
		case "tool":
			if !done {
				visible = it.FilePath != "" || slices.ContainsFunc(it.Activity.Get(), func(t *chatItem) bool {
					return t.ToolState.Get() == "pending"
				})
			}
		case "note":
			visible = answer == 0 || (!done && i == len(items)-1)
		}
		if !visible && header >= 0 {
			// Insert once, before every detail, even when the first visible
			// item is an interleaved approval or an earlier deliverable.
			rows = slices.Insert(rows, header, turn)
			header = -1
		}
		if visible || open {
			rows = append(rows, it)
		}
	}
	return rows
}

func (a *app) turnRow(turn *chatItem) {
	chatRowWrap(12, 2, func() {
		ui.Button("").Label("展开或收起处理过程").Style(quietButtonStyle, s.AlignSelf(s.Start),
			s.MaxWidth(chatMaxWidth), s.MinWidth(0), s.Align(s.Center), s.Gap(6), s.Padding(4, 0), s.Radius(5)).
			OnClick(func() {
				a.holdTranscript(turn)
				turn.Open.Set(!turn.Open.Peek())
			}).Children(func() {
			ui.Text(func() string {
				if turn.Done.Get() {
					return orDefault(turn.Text.Get(), "处理过程")
				}
				if elapsed := a.runningElapsed(); elapsed != "" {
					return "已用时 " + elapsed
				}
				return "处理过程"
			}).Style(s.FontSize(14), mutedStyle, s.SingleLine(true))
			ui.Icon(iconChevron).Style(s.Width(12), s.Height(12), mutedStyle, disclosureStyle(turn.Open))
		})
		// Follow just the newest line while the full chronology is folded.
		ui.Show(func() bool { return !turn.Done.Get() && !turn.Open.Get() && turn.Text.Get() != "" }, func() {
			ui.Text(turn.Text.Get).Style(smallStyle, s.SingleLine(true), s.Padding(4, 0)).TooltipTruncated()
		})
	})
}

func thinkingPreview(text string) string {
	line := strings.TrimSpace(text)
	if i := strings.LastIndexByte(line, '\n'); i >= 0 {
		line = line[i+1:]
	}
	return strings.TrimSpace(strings.Trim(line, "*# "))
}

// Indicate what the group actually did without making the user open it.
func turnToolLabel(tools []*chatItem) string {
	if len(tools) == 0 {
		return "工具调用"
	}
	name := tools[0].ToolName
	images := 0
	for _, tool := range tools {
		if tool.ToolState.Get() != "done" {
			return activityLabel(tools)
		}
		if tool.ToolName != name {
			name = ""
		}
		for _, file := range tool.Attachments.Get() {
			if !file.document {
				images++
			}
		}
	}
	if images > 0 {
		return fmt.Sprintf("已查看 %d 张图片", images)
	}
	switch name {
	case "bash":
		return fmt.Sprintf("执行了 %d 条命令", len(tools))
	case "read":
		return fmt.Sprintf("读取了 %d 个文件", len(tools))
	case "code":
		return fmt.Sprintf("执行了 %d 次代码", len(tools))
	case "grep", "glob", "web_search", "deepseek_search":
		return fmt.Sprintf("搜索了 %d 次", len(tools))
	}
	return fmt.Sprintf("调用了 %d 次工具", len(tools))
}
