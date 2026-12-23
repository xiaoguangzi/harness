package main

import (
	"fmt"
	"strings"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
	"github.com/egoist/mygo/ui/markdown"
)

const chatMaxWidth = 768
const chatGutter = 24

// chatRowWrap centers one transcript row's content in the reading column,
// with the given vertical room around it.
func chatRowWrap(top, bottom float32, inner func()) {
	ui.Row().Style(s.Padding(top, chatGutter, bottom, chatGutter), s.Justify(s.Center)).Children(func() {
		ui.Column().Style(s.Width(s.Fill), s.MaxWidth(chatMaxWidth), s.MinWidth(0)).Children(inner)
	})
}

func (a *app) transcriptList() *ui.ListElement[*chatItem, string] {
	c := ui.Current()
	messages := make(map[*chatItem]ui.Element)
	var list *ui.ListElement[*chatItem, string]
	ui.Column().Style(s.Grow(1), s.MinHeight(0)).ContextMenu(func(m *ui.Menu) {
		m.EditItems()
		for it, row := range messages {
			if !row.FocusWithin() {
				continue
			}
			text := it.UserText
			if it.Kind == "assistant" {
				text = it.Text.Peek()
			}
			if strings.TrimSpace(text) != "" {
				m.Separator()
				m.Item("复制整条消息").OnClick(func() {
					c.WriteClipboardThen(text, func(err error) {
						if err != nil {
							c.Toast("复制失败：" + err.Error())
							return
						}
						c.Toast("已复制")
					})
				})
			}
			break
		}
	}).Selectable().Children(func() {
		list = ui.List(a.transcript, func(it *chatItem) string { return it.ID }, func(it *chatItem, row ui.ListRow) {
			switch it.Kind {
			case "user", "assistant":
				messages[it] = row.Element()
				ui.OnCleanup(func() { delete(messages, it) })
			default:
				// Skip tool cards when dragging across messages, without
				// disabling their individually selectable text.
				row.Element().Unselectable()
			}
			a.chatRow(it)
		}).FollowEnd().FollowAnimation(ui.Smooth).Style(s.Grow(1), s.MinHeight(0))
	})
	return list
}

// chatRow draws one line of the transcript, as its kind says.
func (a *app) chatRow(it *chatItem) {
	switch it.Kind {
	case "user":
		a.userRow(it)
	case "turn":
		a.turnRow(it)
	case "assistant":
		a.assistantRow(it)
	case "thinking":
		a.thinkingRow(it)
	case "tool":
		if (it.ToolName == "edit" || it.ToolName == "write") && it.FilePath != "" {
			a.fileChangeRow(it)
		} else {
			a.activityRow(it)
		}
	case "permission":
		a.permissionCard(it)
	case "question":
		a.questionCard(it)
	case "subagent":
		a.subagentRow(it)
	case "note":
		a.noteRow(it)
	}
}

func (a *app) userRow(it *chatItem) {
	chatRowWrap(22, 6, func() {
		ui.Column().Style(userBubbleStyle, s.AlignSelf(s.End), s.MaxWidth(580)).Children(func() {
			a.attachmentRow(it.Attachments.Get)
			ui.Text(it.UserText).Style(s.FontSize(15), s.LineHeight(1.5))
			if it.Meta != "" {
				ui.Text(it.Meta).Style(smallStyle).Unselectable()
			}
		})
	})
}

func (a *app) assistantRow(it *chatItem) {
	chatRowWrap(12, 8, func() {
		if it.md == nil {
			it.md = a.markdownFor(it)
		}
		view := markdown.Stream(it.Text, it.Done, it.md)
		view.Style(s.MinWidth(0))
		it.mdView = view
		ui.Show(func() bool { return len(it.Files.Get()) > 0 }, func() {
			ui.Dynamic(func() { a.deliveredFilesRow(it) })
		})
	})
}

// fileChangeRow puts a file operation directly in the transcript. Its
// summary is always visible and the diff opens by default, like a focused
// code-review card rather than a raw tool call hidden in activity.
func (a *app) fileChangeRow(it *chatItem) {
	chatRowWrap(5, 5, func() {
		a.toolCard(it)
	})
}

func (a *app) activityRow(it *chatItem) {
	chatRowWrap(4, 4, func() {
		ui.Column().Style(s.MinWidth(0), s.Gap(4)).Children(func() {
			ui.Button("").Label("执行记录").Style(quietButtonStyle, s.Width(s.Fill),
				s.Justify(s.Start), s.Align(s.Center), s.Gap(8), s.Padding(5, 8), s.Radius(8)).
				OnClick(func() {
					a.holdTranscript(it)
					it.ActivityOpen.Update(func(open bool) bool { return !open })
				}).Children(func() {
				ui.Icon(iconTerminal).Style(s.Width(14), s.Height(14), mutedStyle)
				ui.Text(func() string {
					if it.Turn != nil {
						return turnToolLabel(it.Activity.Get())
					}
					return activityLabel(it.Activity.Get())
				}).Style(smallStyle, s.SingleLine(true))
				ui.Icon(iconChevron).Style(s.Width(12), s.Height(12), mutedStyle, disclosureStyle(it.ActivityOpen))
			})
			a.attachmentStrip(it)
			ui.Show(it.ActivityOpen.Get, func() {
				ui.ScrollView().Style(s.MaxHeight(340), s.BorderWidth(0, 0, 0, 1),
					s.BorderColor(hairline), s.Padding(0, 6, 0, 10), s.MarginLeft(14)).Children(func() {
					ui.For(it.Activity, func(tool *chatItem) string { return tool.ID }, func(tool *chatItem) {
						a.toolCard(tool)
					})
				})
			})
		})
	})
}

func activityLabel(tools []*chatItem) string {
	var running, failed int
	for _, tool := range tools {
		switch tool.ToolState.Get() {
		case "pending":
			running++
		case "error":
			failed++
		}
	}
	label := fmt.Sprintf("执行记录 · %d 项", len(tools))
	if running > 0 {
		label += fmt.Sprintf(" · %d 项运行中", running)
	}
	if failed > 0 {
		label += fmt.Sprintf(" · %d 项失败", failed)
	}
	return label
}

func disclosureStyle(open *ui.Signal[bool]) s.Attr {
	return s.Dynamic(func() s.Attr {
		if open.Get() {
			return s.Rotate(90)
		}
		return s.Of()
	})
}

// holdTranscript keeps the clicked row in place while it expands or
// collapses. The last row is left out: if the view is following the end,
// growing the last row should keep following it rather than stop at the
// old end and show the jump-to-latest button.
func (a *app) holdTranscript(it *chatItem) {
	if a.chatList == nil || !a.chatList.Valid() || a.transcriptRowEnds(it) {
		return
	}
	a.chatList.HoldPlace()
}

// transcriptRowEnds reports whether it is shown by the transcript's last
// row, including a tool grouped under the last row's activity.
func (a *app) transcriptRowEnds(it *chatItem) bool {
	if it == nil {
		return false
	}
	rows := a.transcript.Peek()
	if len(rows) == 0 {
		return false
	}
	last := rows[len(rows)-1]
	return it == last || it.Activity != nil && it.Activity == last.Activity
}

// toolIconChipTint colors a tool call's icon square by its state: the
// accent while it runs, the danger once it failed, the plain surface
// otherwise.
func toolIconChipTint(state string) s.Attr {
	switch state {
	case "pending":
		return s.Of(s.Background(accentSoft))
	case "error":
		return s.Of(s.Background(dangerSoft))
	}
	return s.Of()
}

func toolIconColor(state string) s.Color {
	switch state {
	case "pending":
		return s.Palette.Accent
	case "error":
		return s.Palette.Danger
	}
	return s.Palette.TextMuted
}

func (a *app) toolCard(it *chatItem) {
	fileChange := it.ToolName == "edit" || it.ToolName == "write"
	outer := s.Of(s.MinWidth(0))
	head := toolHeadStyle
	body := toolBodyStyle
	if fileChange {
		// A file change is one card: its header and diff share the same
		// surface, so it reads as a review item rather than a tool call.
		outer = fileCardStyle
		head = fileCardHeadStyle
		body = fileCardBodyStyle
	}
	ui.Column().Style(outer).Children(func() {
		ui.Button("").Label(toolVerb(it.ToolName)).Style(quietButtonStyle, head, s.Width(s.Fill)).OnClick(func() {
			a.holdTranscript(it)
			it.Open.Update(func(v bool) bool { return !v })
		}).Children(func() {
			ui.Row().Style(toolIconChipStyle, s.Dynamic(func() s.Attr {
				return toolIconChipTint(it.ToolState.Get())
			})).Children(func() {
				ui.Icon(toolIcon(it.ToolName)).Style(s.Width(13), s.Height(13),
					s.Dynamic(func() s.Attr {
						return s.Of(s.TextColor(toolIconColor(it.ToolState.Get())))
					}))
			})
			ui.Text(toolVerb(it.ToolName)).Style(s.FontSize(13), s.FontWeight(s.Semibold), s.SingleLine(true))
			summary := it.Summary
			if summary == "" {
				summary = it.ToolInput
			}
			summaryEl := ui.Text(summary).Style(smallStyle, s.SingleLine(true), s.Grow(1))
			if summary != "" {
				summaryEl.TooltipTruncated()
			}
			ui.Show(func() bool { return it.ToolState.Get() == "pending" }, func() {
				ui.Spinner()
			}, func() {
				ui.Row().Style(s.Gap(5), s.Align(s.Center), s.MinWidth(0)).Children(func() {
					ui.Box().Style(s.Width(6), s.Height(6), s.Radius(3),
						s.Background(func() s.Color { return stateColor(it.ToolState.Get()) }))
					ui.Text(func() string { return toolStateLabel(it.ToolState.Get()) }).Style(tinyStyle)
				})
			})
			ui.Icon(iconChevron).Style(s.Width(13), s.Height(13), mutedStyle, disclosureStyle(it.Open))
		})
		ui.Show(func() bool { return it.Open.Get() }, func() {
			ui.Column().Style(body).Children(func() {
				if it.ToolName == "edit" || it.ToolName == "write" {
					// File changes show the CLI's diff; a failed one shows
					// the error the tool reported, in red.
					ui.Show(func() bool { return it.ToolState.Get() == "error" }, func() {
						ui.Text(func() string { return it.Result.Get() }).
							Style(monoStyle, s.TextColor(s.Palette.Danger)).Selectable()
					}, func() {
						ui.DynamicOn(it.ToolState.Get, func(state string) {
							a.fileDiffBody(it)
							if state == "done" && it.FilePath != "" {
								ui.Row().Style(s.Justify(s.End), s.Gap(4), s.Align(s.Center)).Children(func() {
									if path, _, ok := existingFile(a.workspace.Peek(), it.FilePath); ok {
										ui.Button("预览").Tooltip("预览文件").Style(pickerStyle).OnClick(func() { a.previewLocalFile(path) })
										ui.Button("在访达中显示").Tooltip("在访达中显示").Style(pickerStyle).OnClick(func() { a.revealLocalFile(path) })
									}
									ui.Button("审阅此改动").Style(pickerStyle).OnClick(func() { a.review.Set(it) })
								})
							}
						})
					})
				} else {
					ui.Show(func() bool { return it.ToolInput != "" }, func() {
						ui.ScrollView().Style(s.MaxHeight(200)).Children(func() {
							ui.Text(it.ToolInput).Style(monoStyle, mutedStyle).Selectable()
						})
					})
					ui.Show(func() bool { return it.Result.Get() != "" }, func() {
						result := ui.ScrollView().Style(s.MaxHeight(260)).Children(func() {
							ui.Text(func() string { return it.Result.Get() }).Style(monoStyle).Selectable()
						})
						result.ContextMenu(func(m *ui.Menu) {
							m.Item("复制结果").OnClick(func() { a.copyText(it.Result.Peek()) })
						})
					})
				}
			})
		})
	})
}

func toolStateLabel(state string) string {
	switch state {
	case "done":
		return "完成"
	case "error":
		return "错误"
	case "cancelled":
		return "已取消"
	}
	return "…"
}

func (a *app) permissionCard(it *chatItem) {
	chatRowWrap(4, 4, func() {
		ui.Column().Style(
			s.Padding(13, 14), s.Radius(12), s.Gap(8), s.MinWidth(0),
			s.Background(warningSoft),
			s.BorderWidth(1), s.BorderColor(s.Palette.Warning.Alpha(0.32)),
		).Children(func() {
			ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
				ui.Icon(iconShield).Style(s.Width(15), s.Height(15), s.TextColor(s.Palette.Warning))
				ui.Text("需要许可").Style(boldStyle, s.FontSize(13))
				ui.Text(it.ToolName).Style(pillStyle, smallStyle)
				if it.Agent != "" {
					ui.Text(it.Agent).Style(smallStyle)
				}
				ui.Box().Style(s.Grow(1))
				ui.Show(func() bool { return it.Perm.Get().Busy }, func() { ui.Spinner() })
			})
			if it.Reason != "" {
				ui.Text(it.Reason).Style(smallStyle)
			}
			if it.ToolName == "edit" || it.ToolName == "write" {
				// The CLI's approval prompt shows red old lines and green
				// new lines for an edit, a line count for a write.
				a.permissionFilePreview(it)
			} else if it.ToolInput != "" {
				ui.ScrollView().Style(s.MaxHeight(140)).Children(func() {
					ui.Text(it.ToolInput).Style(monoStyle).Selectable()
				})
			}
			ui.Show(func() bool { return !it.Perm.Get().Done }, func() {
				ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
					busy := func() bool { return it.Perm.Get().Busy }
					ui.PrimaryButton("允许").Style(s.FontSize(12)).Disabled(busy).OnClick(func() {
						a.answerPermission(it, "allow")
					})
					if it.Suggestion != "" {
						ui.Button("本会话都允许").Style(s.FontSize(12)).Disabled(busy).OnClick(func() {
							a.answerPermission(it, "always")
						})
					}
					ui.Button("拒绝").Style(s.FontSize(12), s.TextColor(s.Palette.Danger)).Disabled(busy).OnClick(func() {
						a.answerPermission(it, "deny")
					})
				})
			}, func() {
				ui.Row().Style(s.Gap(6), s.Align(s.Center)).Children(func() {
					ui.Icon(iconCheck).Style(s.Width(13), s.Height(13), s.TextColor(s.Palette.TextMuted))
					ui.Text(permissionAnswerLabel(it.Perm.Peek().Answer)).
						Style(smallStyle, s.TextColor(s.Palette.TextMuted))
				})
			})
		})
	})
}

func permissionAnswerLabel(answer string) string {
	switch answer {
	case "allow":
		return "已允许"
	case "always":
		return "已允许（本会话）"
	case "deny":
		return "已拒绝"
	case "dropped":
		return "调用已取消"
	}
	return answer
}

func (a *app) questionCard(it *chatItem) {
	chatRowWrap(4, 4, func() {
		ui.Column().Style(
			s.Padding(13, 14), s.Radius(12), s.Gap(8), s.MinWidth(0),
			s.Background(accentSoft),
			s.BorderWidth(1), s.BorderColor(s.Palette.Accent.Alpha(0.3)),
		).Children(func() {
			ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
				ui.Icon(iconQuestion).Style(s.Width(15), s.Height(15), s.TextColor(s.Palette.Accent))
				ui.Text(func() string {
					if it.QState.Get().Done {
						return "提问记录"
					}
					return "需要你的回答"
				}).Style(boldStyle, s.FontSize(13))
				if it.Agent != "" {
					ui.Text("来自子代理 " + it.Agent).Style(smallStyle)
				}
				ui.Box().Style(s.Grow(1))
				ui.Show(func() bool { return it.QState.Get().Busy }, func() { ui.Spinner() })
			})
			ui.Text(it.Question).Style(s.FontSize(14), s.FontWeight(s.Semibold)).Selectable()
			ui.Show(func() bool { return !it.QState.Get().Done }, func() {
				ui.Show(func() bool { return it.QState.Get().Status == "pending" }, func() {
					a.questionForm(it)
				}, func() { ui.Text("等待提问请求…").Style(smallStyle) })
			}, func() {
				ui.Row().Style(s.Gap(6), s.Align(s.Center)).Children(func() {
					ui.Icon(iconCheck).Style(s.Width(13), s.Height(13), s.TextColor(s.Palette.Success))
					ui.Text(func() string { return questionAnswerLabel(it.QState.Get()) }).Style(smallStyle)
				})
			})
		})
	})
}

func (a *app) questionForm(it *chatItem) {
	ui.Column().Style(s.Gap(6)).Children(func() {
		for i, opt := range it.Options {
			index := i
			ui.Row().Style(optionStyle, s.Gap(10)).OnClick(func() {
				a.answerQuestion(it, map[string]any{"status": "selected", "index": index})
			}).Children(func() {
				ui.Row().Style(s.Width(22), s.Height(22), s.Radius(11), s.BorderWidth(1),
					s.BorderColor(hairline), s.Background(s.Palette.Surface), flexCenter).Children(func() {
					ui.Text(fmt.Sprint(index+1)).Style(tinyStyle, s.FontWeight(s.Bold))
				})
				ui.Column().Style(s.Grow(1), s.Gap(1), s.MinWidth(0)).Children(func() {
					ui.Text(opt.Label).Style(boldStyle, s.FontSize(13))
					if opt.Description != "" {
						ui.Text(opt.Description).Style(smallStyle)
					}
				})
			})
		}
		ui.TextArea(it.Custom).Lines(1, 4).
			Placeholder("也可以自己填写回答…").
			Style(s.Width(s.Fill), s.MinHeight(40))
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.PrimaryButton("提交").Style(s.FontSize(12)).Disabled(func() bool {
				return it.QState.Get().Busy || strings.TrimSpace(it.Custom.Get()) == ""
			}).OnClick(func() {
				text := strings.TrimSpace(it.Custom.Peek())
				if text == "" {
					return
				}
				a.answerQuestion(it, map[string]any{"status": "custom", "text": text})
			})
			ui.Button("取消").Style(s.FontSize(12)).OnClick(func() {
				a.answerQuestion(it, map[string]any{"status": "cancelled"})
			})
		})
	})
}

func questionAnswerLabel(q questionState) string {
	switch q.Status {
	case "recorded":
		return "历史记录：" + q.Answer
	case "cancelled":
		return "已取消"
	case "selected", "custom":
		if q.Answer != "" {
			return "已回答：" + q.Answer
		}
		return "已回答"
	}
	if q.Done {
		return "已回答"
	}
	return ""
}

// subagentRow is a background subagent's live card: what it is, how far
// it got, and a stop while it runs.
func (a *app) subagentRow(it *chatItem) {
	chatRowWrap(3, 3, func() {
		ui.Column().Style(cardStyle).Children(func() {
			ui.Row().Style(s.Gap(8), s.Align(s.Center), s.MinWidth(0)).Children(func() {
				ui.Row().Style(s.Width(24), s.Height(24), s.Radius(7),
					s.Background(accentSoft), flexCenter).Children(func() {
					ui.Icon(iconAgent).Style(s.Width(14), s.Height(14), s.Dynamic(func() s.Attr {
						if it.Sub.Get().Running {
							return s.Of(s.TextColor(s.Palette.Accent))
						}
						return s.Of(s.TextColor(s.Palette.TextMuted))
					}))
				})
				ui.Text(func() string { return it.Sub.Get().Label }).
					Style(s.FontSize(13), s.FontWeight(s.Bold), s.SingleLine(true), s.Grow(1))
				ui.Show(func() bool { return it.Sub.Get().Running }, func() {
					ui.Spinner()
				}, func() {
					ui.Badge(func() string { return subagentStateLabel(it.Sub.Get().Status) }).
						Style(s.TextColor(func() s.Color {
							switch it.Sub.Get().Status {
							case "completed":
								return s.Palette.Success
							case "failed":
								return s.Palette.Danger
							}
							return s.Palette.TextMuted
						}))
				})
				ui.Show(func() bool { return it.Sub.Get().Running }, func() {
					subID := it.SubID
					ui.Button("停止").Style(s.FontSize(12), s.TextColor(s.Palette.Danger)).
						OnClick(func() { a.stopSubagent(subID) })
				})
			})
			ui.Row().Style(s.Gap(6), s.Align(s.Center), s.Wrap(true), s.MinWidth(0)).Children(func() {
				ui.Show(func() bool { return it.Sub.Get().AgentType != "" }, func() {
					ui.Text(func() string { return it.Sub.Get().AgentType }).Style(pillStyle, tinyStyle)
				})
				ui.Show(func() bool { return it.Sub.Get().Model != "" }, func() {
					ui.Text(func() string { return shortModel(it.Sub.Get().Model) }).
						Style(pillStyle, tinyStyle, s.SingleLine(true))
				})
				// An isolated subagent's changes live on its worktree's
				// branch, not in the checkout: name where they are.
				ui.Show(func() bool { return it.Sub.Get().WorktreeBranch != "" && it.Sub.Get().WorktreeExists }, func() {
					ui.Text(func() string { return "分支 " + it.Sub.Get().WorktreeBranch }).
						Style(pillStyle, tinyStyle, s.SingleLine(true)).
						Tooltip(func() string {
							return "它的改动在 git worktree 里：" + it.Sub.Get().WorktreeDir
						})
				})
				ui.Show(func() bool { return it.Sub.Get().Background }, func() {
					ui.Text("后台").Style(pillStyle, tinyStyle)
				})
				ui.Text(func() string {
					st := it.Sub.Get()
					return subagentProgressLabel(st)
				}).Style(tinyStyle, s.Grow(1))
			})
			ui.Show(func() bool { return it.Sub.Get().Description != "" }, func() {
				ui.Text(func() string { return it.Sub.Get().Description }).Style(smallStyle)
			})
			ui.Show(func() bool { return it.Sub.Get().LastCall != "" }, func() {
				ui.Text(func() string { return it.Sub.Get().LastCall }).
					Style(monoStyle, mutedStyle, s.SingleLine(true))
			})
		})
	})
}

func subagentStateLabel(status string) string {
	switch status {
	case "running":
		return "运行中"
	case "completed":
		return "完成"
	case "failed":
		return "失败"
	case "stopped":
		return "已停止"
	}
	return status
}

func subagentProgressLabel(st subagentState) string {
	var parts []string
	if st.ToolCalls > 0 {
		parts = append(parts, fmt.Sprintf("%d 次工具调用", st.ToolCalls))
	}
	if st.Seconds > 0 {
		parts = append(parts, fmt.Sprintf("%d 秒", st.Seconds))
	}
	return strings.Join(parts, " · ")
}

func (a *app) noteRow(it *chatItem) {
	textStyle := noteStyle
	if strings.HasPrefix(it.Note, "✖") {
		textStyle = s.Of(noteStyle, s.TextColor(s.Palette.Danger))
	}
	ui.Row().Style(s.Padding(4, 20), s.Justify(s.Center)).Children(func() {
		ui.Text(it.Note).Style(textStyle).Selectable()
	})
}
