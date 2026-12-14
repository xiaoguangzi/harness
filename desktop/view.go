package main

import (
	"fmt"
	"slices"
	"strings"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

var (
	pageStyle = s.Of(s.Width(s.Fill), s.Height(s.Fill), s.Background(s.Palette.Background))

	wordmarkStyle = s.Of(s.FontSize(14), s.FontWeight(s.Bold))
	mutedStyle    = s.TextColor(s.Palette.TextMuted)
	smallStyle    = s.Of(s.FontSize(12), s.TextColor(s.Palette.TextMuted))
	tinyStyle     = s.Of(s.FontSize(11), s.TextColor(s.Palette.TextMuted))
	noteStyle     = s.Of(s.FontSize(12), s.TextColor(s.Palette.TextMuted))
	monoStyle     = s.Of(s.Font("monospace"), s.FontSize(12))
	boldStyle     = s.Of(s.FontWeight(s.Bold))
	titleStyle    = s.Of(s.FontSize(15), s.FontWeight(s.Bold), s.SingleLine(true), s.MinWidth(0))

	quietButtonStyle = s.Of(s.Background(s.RGBA(0, 0, 0, 0)), s.BorderWidth(0),
		s.Cursor(s.CursorPointer), s.Hover(s.Background(s.Palette.SurfaceHover)))
	keycapStyle = s.Of(tinyStyle, s.Padding(2, 5), s.Radius(5),
		s.BorderWidth(1), s.BorderColor(s.Palette.Border), s.SingleLine(true))

	pillStyle = s.Of(s.Padding(2, 8), s.Radius(9), s.Background(s.Palette.Surface))

	// brandMarkStyle is the logo tile: the accent square with the mark in
	// the sidebar's header, as the chat apps put their brand there.
	brandMarkStyle = s.Of(
		s.Width(26), s.Height(26), s.Radius(8),
		s.Background(s.Palette.Accent), s.Align(s.Center), s.Justify(s.Center),
	)

	sidebarHeadStyle = s.Of(s.Direction(s.Horizontal), s.Gap(8), s.Align(s.Center), s.Padding(0, 10, 0, 14), s.MinHeight(56))

	// workspaceChipStyle is the workspace switcher under the sidebar's
	// header, a full-width row that reads as a button.
	workspaceChipStyle = s.Of(
		s.Direction(s.Horizontal), s.Gap(6), s.Align(s.Center),
		s.Padding(6, 10), s.Radius(9), s.Cursor(s.CursorPointer),
		s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	// branchChipStyle is the branch switcher under the workspace chip,
	// its sibling: same look, showing the checkout's branch.
	branchChipStyle = workspaceChipStyle

	sidebarPadStyle = s.Of(s.Padding(8, 12, 6, 12), s.Gap(8))

	sectionStyle = s.Of(
		s.FontSize(11), s.FontWeight(s.Bold), s.TextColor(s.Palette.TextMuted),
		s.Padding(12, 10, 2, 10), s.SingleLine(true),
	)

	// groupStyle is a date group's header inside 历史会话.
	groupStyle = s.Of(
		s.FontSize(10.5), s.TextColor(s.Palette.TextMuted),
		s.Padding(8, 10, 2, 10), s.SingleLine(true),
	)

	rowStyle = s.Of(
		s.Padding(7, 10), s.Radius(9), s.Cursor(s.CursorPointer), s.Gap(3),
		s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	// rowActiveStyle tints the open row in the accent, so the selection
	// reads at a glance.
	rowActiveStyle = s.Of(s.Background(s.Palette.Accent.Alpha(0.12)))

	cardStyle = s.Of(
		s.Padding(10, 12), s.Radius(12), s.BorderWidth(1), s.BorderColor(s.Palette.Border),
		s.Background(s.Palette.Surface), s.Gap(6),
	)

	userBubbleStyle = s.Of(
		s.Padding(12, 16), s.Radius(16, 16, 5, 16), s.MinWidth(0),
		s.Background(s.Palette.SurfaceHover), s.Gap(6),
	)

	taskHeadStyle = s.Of(
		s.Direction(s.Horizontal), s.Gap(10), s.Align(s.Center),
		s.Padding(0, 16, 0, 18), s.MinHeight(56),
		s.BorderWidth(0, 0, 1, 0), s.BorderColor(s.Palette.Border),
	)

	// composerCardStyle is the message box: one raised card around the
	// textarea and its controls, lifting off the page with a shadow, and
	// ringing in the accent while typed in.
	composerCardStyle = s.Of(
		s.Width(s.Fill), s.MaxWidth(chatMaxWidth), s.Gap(8),
		s.Padding(12, 12, 9, 12), s.Radius(18),
		s.Background(s.Palette.Surface),
		s.BorderWidth(1), s.BorderColor(s.Palette.Border),
		s.Shadow(s.BoxShadow{Y: 2, Blur: 12, Color: s.RGBA(0, 0, 0, 0.07)}),
		s.FocusWithin(
			s.Shadow(s.BoxShadow{Y: 5, Blur: 18, Color: s.RGBA(0, 0, 0, 0.12)}),
			s.BorderColor(s.Palette.Accent.Alpha(0.45)),
		),
	)

	composerStyle = s.Of(
		s.Align(s.Center), s.Gap(7), s.Padding(10, chatGutter, 12, chatGutter),
	)

	dividerStyle = s.Of(s.Height(1), s.Background(s.Palette.Border))

	bannerStyle = s.Of(
		s.Direction(s.Horizontal), s.Gap(10), s.Align(s.Center), s.Padding(9, 16),
		s.BorderWidth(0, 0, 1, 0),
	)

	optionStyle = s.Of(
		s.Padding(8, 10), s.Radius(9), s.BorderWidth(1), s.BorderColor(s.Palette.Border),
		s.Cursor(s.CursorPointer), s.Gap(2), s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	toolHeadStyle = s.Of(
		s.Direction(s.Horizontal), s.Gap(8), s.Align(s.Center),
		s.Cursor(s.CursorPointer), s.Padding(4, 6), s.Radius(8),
		s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	// toolIconChipStyle is a tool call's icon in a small rounded square,
	// tinted by the call's state.
	toolIconChipStyle = s.Of(
		s.Width(24), s.Height(24), s.Radius(7), flexCenter,
		s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(s.Palette.Border),
	)

	// toolBodyStyle is the panel a tool call opens into: input and result
	// on the surface, inset from the row.
	toolBodyStyle = s.Of(
		s.MarginTop(2), s.Padding(10, 12), s.Radius(10), s.Gap(8), s.MinWidth(0),
		s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(s.Palette.Border),
	)

	chipStyle = s.Of(
		s.Padding(6, 12), s.Radius(999), s.BorderWidth(1), s.BorderColor(s.Palette.Border),
		s.Cursor(s.CursorPointer), s.Hover(s.Background(s.Palette.SurfaceHover)),
		s.FontSize(12), s.TextColor(s.Palette.TextMuted),
	)

	pickerStyle = s.Of(
		s.FontSize(12), s.Padding(3, 8), s.Radius(8),
		s.Cursor(s.CursorPointer), s.SingleLine(true),
		s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	// roundBtnStyle is the composer's round send and stop buttons.
	roundBtnStyle = s.Of(
		s.Width(32), s.Height(32), s.Radius(16), s.Padding(0),
		s.Justify(s.Center), s.Align(s.Center), s.Cursor(s.CursorPointer),
	)

	rewindRowStyle = s.Of(
		s.Padding(8, 10), s.Radius(8), s.Gap(8), s.Align(s.Center),
		s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	// The composer's completion menu and the dialogs' rows.
	compMenuStyle = s.Of(
		s.Gap(1), s.Padding(5), s.Radius(12),
		s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(s.Palette.Border),
		s.Shadow(s.BoxShadow{Y: 4, Blur: 16, Color: s.RGBA(0, 0, 0, 0.12)}),
	)

	compRowStyle = s.Of(
		s.Padding(5, 8), s.Radius(6), s.Gap(6), s.Align(s.Center), s.MinWidth(0),
		s.Cursor(s.CursorPointer), s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	compSelStyle = s.Of(s.Background(s.Palette.Accent.Alpha(0.13)))

	listRowStyle = s.Of(
		s.Padding(8, 10), s.Radius(8), s.Gap(8), s.Align(s.Center), s.MinWidth(0),
		s.Cursor(s.CursorPointer), s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	pickRowStyle = s.Of(
		s.Padding(6, 10), s.Radius(8), s.Gap(8), s.Align(s.Center),
		s.Cursor(s.CursorPointer), s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	// pickRowSelStyle tints the picked row in the accent, so the choice
	// reads at a glance instead of a grey band.
	pickRowSelStyle = s.Of(s.Background(s.Palette.Accent.Alpha(0.1)))

	chipSelStyle = s.Of(
		s.BorderWidth(1), s.BorderColor(s.Palette.Accent), s.TextColor(s.Palette.Accent),
		s.Background(s.Palette.Accent.Alpha(0.1)),
	)

	// providerDotStyle is the colored dot naming a provider.
	providerDotStyle = s.Of(s.Width(8), s.Height(8), s.Radius(4))

	// iconBadgeStyle is a dialog title's icon in a tinted rounded square.
	iconBadgeStyle = s.Of(
		s.Padding(5), s.Radius(8), s.Background(s.Palette.Accent.Alpha(0.12)),
		s.Align(s.Center), s.Justify(s.Center),
	)

	// flexCenter centers what is inside a small tile.
	flexCenter = s.Of(s.Align(s.Center), s.Justify(s.Center))

	suggestionStyle = s.Of(quietButtonStyle,
		s.Padding(7, 10), s.Radius(999), s.Gap(7), s.Justify(s.Start), s.Align(s.Center),
		s.BorderWidth(1), s.BorderColor(s.Palette.Border), s.Background(s.Palette.Surface),
	)
)

// warningTint and dangerTint wash a banner in its color without shouting.
var (
	warningTint = s.Background(s.Palette.Warning.Alpha(0.12))
	dangerTint  = s.Background(s.Palette.Danger.Alpha(0.1))
)

func stateColor(status string) s.Color {
	switch status {
	case "running":
		return s.Palette.Accent
	case "waiting":
		return s.Palette.Warning
	case "error":
		return s.Palette.Danger
	case "cancelled":
		return s.Palette.TextMuted
	}
	return s.Palette.TextMuted
}

func (a *app) view() {
	applyBrandTheme(ui.Current())
	ui.Column().Style(pageStyle).Children(func() {
		// The sidebar folds away, as the desktop chat apps fold theirs:
		// with it closed the conversation takes the whole window.
		ui.Show(func() bool { return a.sidebarOpen.Get() },
			func() {
				ui.Split(a.sidebarWidth, a.sidebarPane, a.mainPane).
					Limits(ui.SplitLimits{FirstMin: 220, FirstMax: 420, SecondMin: 420}).
					Reset(272).
					Style(s.Grow(1), s.MinHeight(0))
			},
			func() { a.mainPane() })
		a.dialogs()
	})
}

// iconButton is a quiet button showing only an icon, for the sidebar's
// header and the composer's controls.
func (a *app) iconButton(svg *ui.SVG, tip string, onClick func()) ui.Element {
	return ui.Button("").Label(tip).Tooltip(tip).OnClick(onClick).
		Style(quietButtonStyle, s.Width(28), s.Height(28), s.Padding(0), s.Radius(8), flexCenter).
		Children(func() {
			ui.Icon(svg).Style(s.Width(15), s.Height(15))
		})
}

func (a *app) banners() {
	ui.Show(func() bool { return a.configErr.Get() != "" && a.selected.Get() != 0 }, func() {
		ui.Row().Style(bannerStyle, warningTint).Children(func() {
			ui.Icon(iconWarning).Style(s.Width(15), s.Height(15), s.TextColor(s.Palette.Warning))
			ui.Text(func() string { return "模型尚未配置：" + a.configErr.Get() }).
				Style(smallStyle, s.Grow(1), s.SingleLine(true))
			ui.Button("打开设置").Style(s.FontSize(12)).OnClick(a.openSettings)
		})
	})
	ui.Show(func() bool { return a.phase.Get() == "error" && a.banner.Get() != "" }, func() {
		ui.Column().Style(s.Padding(10, 16), s.Gap(8), bannerStyle, dangerTint).
			Children(func() {
				ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
					ui.Icon(iconWarning).Style(s.Width(15), s.Height(15), s.TextColor(s.Palette.Danger))
					ui.Text("harness 服务启动失败").Style(boldStyle, s.FontSize(13), s.Grow(1))
					ui.PrimaryButton("重启服务").Style(s.FontSize(12)).
						OnClick(func() { a.restartBackend(a.workspace.Peek()) })
					ui.Button("打开设置").Style(s.FontSize(12)).OnClick(a.openSettings)
				})
				ui.ScrollView().Style(s.Height(96)).Children(func() {
					ui.Text(func() string { return a.banner.Get() }).Style(monoStyle).Selectable()
				})
			})
	})
}

func (a *app) sidebarPane() {
	tasks := ui.NewMemoFunc(func() []TaskSummary { return a.filteredTasks() }, slices.Equal)
	sessions := ui.NewMemoFunc(func() []SessionSummary { return a.filteredSessions() }, slices.Equal)
	// The history groups by date, as the desktop chat apps group theirs.
	groups := ui.NewMemoFunc(func() []sessionGroup {
		return groupSessionsByDate(sessions.Get())
	}, sessionGroupsEqual)
	bar := ui.Current().TitleBar()
	ui.Column().Style(s.Width(s.Fill), s.Height(s.Fill), s.MinWidth(0), s.Background(s.Palette.SurfaceHover)).Children(func() {
		ui.Row().DragWindow().Style(sidebarHeadStyle, s.Dynamic(func() s.Attr {
			b := bar.Get()
			return s.Of(s.PaddingLeft(max(14, b.Left+8)), s.MinHeight(max(56, b.Bottom+8)))
		})).Children(func() {
			ui.Row().Style(brandMarkStyle).Children(func() {
				ui.Icon(iconSparkles).Style(s.Width(15), s.Height(15), s.TextColor(s.Palette.AccentText))
			})
			ui.Text("Harness").Style(wordmarkStyle, s.Grow(1), s.MinWidth(0), s.SingleLine(true))
			a.iconButton(iconPanel, "收起侧栏", func() { a.sidebarOpen.Set(false) })
		})
		ui.Row().Style(s.Padding(0, 12, 2, 12)).Children(func() {
			ui.Button("").Label("切换工作区").Style(quietButtonStyle, workspaceChipStyle, s.Width(s.Fill), s.Justify(s.Start)).
				Tooltip(func() string { return a.workspace.Get() }).
				OnClick(a.chooseWorkspace).Children(func() {
				ui.Icon(iconFolder).Style(s.Width(13), s.Height(13), s.TextColor(s.Palette.TextMuted))
				ui.Text(func() string {
					name := workspaceName(a.workspace.Get())
					if name == "" {
						return "选择工作区"
					}
					return name
				}).Style(smallStyle, s.SingleLine(true), s.Grow(1), s.MinWidth(0))
				ui.Icon(iconChevronDown).Style(s.Width(12), s.Height(12), s.TextColor(s.Palette.TextMuted))
			})
		})
		// The branch chip: where the checkout stands now — and so where
		// the AI's changes land — with a picker to switch branches. It
		// stays hidden outside a git repository.
		ui.Show(func() bool { return a.git.Get().Branch != "" || a.git.Get().Sha != "" }, func() {
			ui.Row().Style(s.Padding(0, 12, 4, 12)).Children(func() {
				ui.Button("").Label("切换分支").Style(quietButtonStyle, branchChipStyle, s.Width(s.Fill), s.Justify(s.Start)).
					Tooltip(func() string {
						g := a.git.Get()
						if g.Dirty {
							return "当前分支有未提交的改动，点击切换"
						}
						return "点击切换分支"
					}).
					OnClick(a.openBranchPicker).Children(func() {
					ui.Icon(iconBranch).Style(s.Width(13), s.Height(13), s.TextColor(s.Palette.TextMuted))
					ui.Text(func() string { return a.git.Get().label() }).
						Style(smallStyle, s.SingleLine(true), s.Grow(1), s.MinWidth(0)).TooltipTruncated()
					ui.Icon(iconChevronDown).Style(s.Width(12), s.Height(12), s.TextColor(s.Palette.TextMuted))
				})
			})
		})
		ui.Column().Style(sidebarPadStyle).Children(func() {
			ui.Button("").Label("新对话").Style(s.Width(s.Fill), s.MinHeight(35), s.Padding(5, 9),
				s.Justify(s.Start), s.Gap(8), s.Background(s.Palette.Surface), s.BorderColor(s.Palette.Border)).
				OnClick(a.startConversation).Children(func() {
				ui.Icon(iconPencil).Style(s.Width(14), s.Height(14), s.TextColor(s.Palette.Accent))
				ui.Text("新对话").Style(s.Grow(1), s.FontSize(13), s.FontWeight(s.Bold))
				ui.Text(shortcutLabel("N")).Style(keycapStyle)
			})
			a.searchEl = ui.SearchField(a.query).Placeholder("搜索任务与会话").Label("搜索").
				Tooltip("搜索会话（" + shortcutLabel("K") + "）").Style(s.FontSize(12))
			if a.focusSearchOnMount {
				a.focusSearchOnMount = false
				a.searchEl.AutoFocus()
			}
		})
		ui.ScrollView().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
			ui.Column().Style(s.Padding(2, 6, 12, 6), s.Gap(1)).Children(func() {
				ui.Show(func() bool { return len(tasks.Get()) > 0 }, func() {
					ui.Text("任务").Style(sectionStyle)
					ui.For(tasks, func(t TaskSummary) int64 { return t.ID }, func(t TaskSummary) {
						a.taskRow(t)
					})
				})
				ui.Show(func() bool { return len(sessions.Get()) > 0 }, func() {
					ui.Text("历史会话").Style(sectionStyle)
					ui.For(groups, func(g sessionGroup) string { return g.Label }, func(g sessionGroup) {
						ui.Text(g.Label).Style(groupStyle)
						ui.For(g.Items, func(x SessionSummary) string { return x.ID }, func(x SessionSummary) {
							a.sessionRow(x)
						})
					})
				})
				ui.Show(func() bool { return len(tasks.Get()) == 0 && len(sessions.Get()) == 0 }, func() {
					ui.Text(func() string {
						if strings.TrimSpace(a.query.Get()) != "" {
							return "没有匹配的任务或会话"
						}
						return "此工作区还没有会话"
					}).Style(smallStyle, s.Padding(12, 10))
				})
			})
		})
		a.sidebarFooter()
	})
}

func (a *app) sidebarFooter() {
	ui.Row().Style(s.Padding(8, 10, 8, 14), s.Align(s.Center), s.Gap(7),
		s.BorderWidth(1, 0, 0, 0), s.BorderColor(s.Palette.Border)).Children(func() {
		ui.Box().Style(s.Width(7), s.Height(7), s.Radius(4), s.Background(func() s.Color {
			switch a.phase.Get() {
			case "ready":
				return s.Palette.Success
			case "starting":
				return s.Palette.Warning
			}
			return s.Palette.Danger
		}))
		ui.Text(func() string {
			switch a.phase.Get() {
			case "ready":
				return "服务已连接"
			case "starting":
				return "正在启动服务…"
			}
			return "服务未连接"
		}).Style(smallStyle, s.Grow(1), s.SingleLine(true))
		a.iconButton(iconSettings, "设置…", a.openSettings)
	})
}

func (a *app) taskRow(t TaskSummary) {
	row := ui.Column().Style(rowStyle, s.Dynamic(func() s.Attr {
		if a.selected.Get() == t.ID {
			return rowActiveStyle
		}
		return s.Of()
	})).OnClick(func() { a.openTask(t.ID) }).Children(func() {
		ui.Row().Style(s.Gap(7), s.Align(s.Center), s.MinWidth(0)).Children(func() {
			ui.Show(func() bool { return taskActive(t) }, func() {
				ui.Box().Style(s.Width(7), s.Height(7), s.Radius(4), s.Background(stateColor(t.Status)))
			})
			title := t.Title
			if title == "" {
				title = "未命名任务"
			}
			ui.Text(title).Style(s.FontSize(13), s.SingleLine(true), s.Grow(1))
			ui.Text(relativeTime(t.Created)).Style(tinyStyle)
		})
		ui.Row().Style(s.Gap(5), s.Align(s.Center), s.MinWidth(0)).Children(func() {
			ui.Show(func() bool { return taskActive(t) }, func() {
				ui.Text(statusLabel(t.Status)).Style(tinyStyle, s.TextColor(stateColor(t.Status)))
			})
			ui.Show(func() bool { return t.Model != "" }, func() {
				ui.Row().Style(s.Gap(4), s.Align(s.Center), s.MinWidth(0)).Children(func() {
					ui.Box().Style(providerDotStyle, s.Width(6), s.Height(6),
						s.Background(providerColor(providerOf(t.Model))))
					ui.Text(shortModel(t.Model)).Style(tinyStyle, s.SingleLine(true), s.Grow(1))
				})
			}, func() {
				ui.Box().Style(s.Grow(1))
			})
			ui.Show(func() bool { return t.Agent != "" }, func() {
				ui.Text(t.Agent).Style(tinyStyle, s.SingleLine(true))
			})
		})
	})
	row.ContextMenu(func(m *ui.Menu) {
		m.Item("打开").OnClick(func() { a.openTask(t.ID) })
		m.Separator()
		m.Item("删除").Danger().OnClick(func() { a.askDeleteTask(t) })
	})
}

func (a *app) sessionRow(x SessionSummary) {
	row := ui.Column().Style(rowStyle, s.Dynamic(func() s.Attr {
		if a.status.Get().SessionID == x.ID || (x.Task != nil && *x.Task == a.selected.Get()) {
			return rowActiveStyle
		}
		return s.Of()
	})).OnClick(func() { a.resumeSession(x.ID) }).Children(func() {
		ui.Row().Style(s.Gap(7), s.Align(s.Center), s.MinWidth(0)).Children(func() {
			ui.Icon(iconMessage).Style(s.Width(12), s.Height(12), s.TextColor(s.Palette.TextMuted))
			title := x.Title
			if title == "" {
				title = "未命名会话"
			}
			ui.Text(title).Style(s.FontSize(13), s.SingleLine(true), s.Grow(1))
			ui.Text(relativeTime(x.Updated)).Style(tinyStyle)
		})
		ui.Row().Style(s.Gap(4), s.MinWidth(0)).Children(func() {
			ui.Show(func() bool { return x.Model != "" }, func() {
				ui.Text(shortModel(x.Model)).Style(tinyStyle, s.SingleLine(true), s.Grow(1))
			}, func() {
				ui.Box().Style(s.Grow(1))
			})
			if x.Messages > 0 {
				ui.Text(fmt.Sprintf("%d 条消息", x.Messages)).Style(tinyStyle)
			}
		})
	})
	row.ContextMenu(func(m *ui.Menu) {
		m.Item("继续会话").OnClick(func() { a.resumeSession(x.ID) })
		m.Separator()
		if x.Task != nil {
			// The server only deletes a session through the task holding
			// it, so this offers to delete that task instead.
			m.Item("删除").Danger().OnClick(func() { a.askDeleteHeldSession(x) })
		} else {
			m.Item("删除").Danger().OnClick(func() { a.askDeleteSession(x) })
		}
	})
}

func (a *app) mainPane() {
	ui.Column().Style(s.Grow(1), s.MinWidth(0), s.MinHeight(0), s.Height(s.Fill)).Children(func() {
		a.taskHeader()
		a.banners()
		ui.Show(a.isWelcome, func() {
			ui.Box().Style(s.Grow(2), s.MinHeight(0))
			a.emptyState()
		}, func() {
			ui.Column().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
				ui.Show(func() bool { return len(a.transcript.Get()) > 0 }, func() {
					list := a.transcriptList()
					a.chatList = list
					ui.Show(func() bool { return !list.AtEnd() }, func() {
						ui.Row().Style(s.Justify(s.Center), s.Padding(4, 0, 0, 0)).Children(func() {
							ui.Button("↓  回到最新消息").Style(s.FontSize(12), s.Radius(999)).OnClick(list.ScrollToEnd)
						})
					})
				}, func() {
					ui.Column().Style(s.Grow(1), flexCenter, s.Gap(9)).Children(func() {
						ui.Show(a.loadingChat.Get, func() {
							ui.Spinner()
							ui.Text("正在读取对话…").Style(smallStyle)
						}, func() {
							ui.Text("此对话还没有消息").Style(smallStyle)
						})
					})
				})
			})
		})
		a.composer()
		ui.Show(a.isWelcome, func() {
			ui.Show(func() bool { return a.phase.Get() == "ready" && a.configErr.Get() == "" }, a.suggestions)
			ui.Box().Style(s.Grow(3), s.MinHeight(0))
		})
	})
}

func (a *app) isWelcome() bool {
	return a.selected.Get() == 0 && len(a.items.Get()) == 0
}

func (a *app) taskHeader() {
	bar := ui.Current().TitleBar()
	ui.Row().DragWindow().Style(taskHeadStyle, s.Dynamic(func() s.Attr {
		if a.sidebarOpen.Get() {
			return s.Of()
		}
		b := bar.Get()
		return s.Of(s.PaddingLeft(max(14, b.Left+8)), s.MinHeight(max(56, b.Bottom+8)))
	})).Children(func() {
		ui.Show(func() bool { return !a.sidebarOpen.Get() }, func() {
			a.iconButton(iconPanel, "显示侧栏", func() { a.sidebarOpen.Set(true) })
			a.iconButton(iconPencil, "新对话", a.startConversation)
		})
		ui.Column().Style(s.Grow(1), s.Gap(3), s.MinWidth(0)).Children(func() {
			ui.Text(func() string {
				if a.selected.Get() == 0 {
					return "新对话"
				}
				return orDefault(a.status.Get().Title, "未命名对话")
			}).Style(titleStyle).TooltipTruncated()
			ui.Show(func() bool { return a.selected.Get() != 0 }, func() {
				ui.Row().Style(s.Gap(7), s.Align(s.Center), s.MinWidth(0)).Children(func() {
					ui.Box().Style(s.Width(6), s.Height(6), s.Radius(3),
						s.Background(func() s.Color { return stateColor(a.status.Get().Status) }))
					ui.Text(func() string {
						if a.loadingChat.Get() {
							return "正在读取"
						}
						return statusLabel(a.status.Get().Status)
					}).Style(tinyStyle, s.SingleLine(true))
					ui.Text(func() string {
						st := a.status.Get()
						var meta []string
						if st.Model != "" {
							meta = append(meta, shortModel(st.Model))
						}
						if st.Effort != "" {
							meta = append(meta, effortLabel(st.Effort))
						}
						if st.SubagentModel != "" {
							meta = append(meta, "子代理 "+shortModel(st.SubagentModel))
						}
						if st.Agent != "" && st.Agent != "main" {
							meta = append(meta, st.Agent)
						}
						if st.Pending > 0 {
							meta = append(meta, fmt.Sprintf("%d 个后台任务", st.Pending))
						}
						return strings.Join(meta, " · ")
					}).Style(tinyStyle, s.SingleLine(true), s.MinWidth(0)).TooltipTruncated()
				})
			})
		})
		ui.Show(a.opening.Get, func() { ui.Spinner() })
		a.reviewButton()
		ui.Show(func() bool { return a.selected.Get() != 0 }, func() {
			ui.PopoverMenuButton("⋯", func(m *ui.Menu) {
				m.Item("回退到检查点…").OnClick(a.openRewind)
				m.Item("删除任务…").Danger().OnClick(a.askDeleteSelected)
				m.Separator()
				m.Item("设置…").OnClick(a.openSettings)
			}).Style(quietButtonStyle).Tooltip("对话操作")
		})
	})
}

func (a *app) emptyState() {
	ui.Column().Style(s.Align(s.Center), s.Padding(10, chatGutter, 12, chatGutter)).Children(func() {
		ui.Column().Style(s.Width(s.Fill), s.MaxWidth(520), s.Align(s.Center), s.Gap(10)).Children(func() {
			ui.Row().Style(s.Width(48), s.Height(48), s.Radius(14), s.Background(s.Palette.Accent.Alpha(0.13)), flexCenter).Children(func() {
				ui.Icon(iconSparkles).Style(s.Width(24), s.Height(24), s.TextColor(s.Palette.Accent))
			})
			ui.Text("今天想一起做什么？").Style(s.FontSize(30), s.FontWeight(s.Bold), s.TextAlign(s.Center))
			ui.Text(func() string {
				return "你的编程代理 · " + orDefault(workspaceName(a.workspace.Get()), "当前工作区")
			}).Style(mutedStyle, s.FontSize(14), s.SingleLine(true), s.MaxWidth(440)).TooltipTruncated()
			ui.Show(func() bool { return a.configErr.Get() != "" }, func() {
				ui.Text("配置模型后即可开始。").Style(smallStyle)
				ui.PrimaryButton("打开设置").OnClick(a.openSettings)
			})
		})
	})
}

func (a *app) suggestions() {
	ui.Row().Style(s.Wrap(true), s.Justify(s.Center), s.Gap(8), s.Padding(2, chatGutter, 0, chatGutter)).Children(func() {
		for _, suggestion := range []struct {
			Icon          *ui.SVG
			Title, Prompt string
		}{
			{iconFile, "了解代码库", "解释这个代码库的结构，指出主要入口和关键模块。"},
			{iconTerminal, "排查测试失败", "找出并修复失败的测试，说明根因并验证改动。"},
			{iconPencil, "补充项目文档", "检查项目文档，补充缺失的运行步骤或使用示例。"},
		} {
			ui.Button("").Label(suggestion.Title).Style(suggestionStyle).OnClick(func() {
				if strings.TrimSpace(a.draft.Peek()) == "" {
					a.draft.Set(suggestion.Prompt)
				}
				a.focusComposer()
			}).Children(func() {
				ui.Icon(suggestion.Icon).Style(s.Width(15), s.Height(15), s.TextColor(s.Palette.Accent))
				ui.Text(suggestion.Title).Style(s.FontSize(13), s.SingleLine(true))
			})
		}
	})
}

// shortModel trims a "provider/model" name to what reads well in a pill.
func shortModel(model string) string {
	if i := strings.LastIndex(model, "/"); i >= 0 && i+1 < len(model) {
		return model[i+1:]
	}
	return model
}

// permissionModes are the modes a task can run under, as the harness
// names them.
var permissionModes = []struct{ ID, Label, Desc string }{
	{"default", "默认", "执行命令和修改文件前询问"},
	{"acceptEdits", "接受编辑", "自动接受文件编辑"},
	{"plan", "计划模式", "只读探索，先给出计划"},
	{"bypassPermissions", "完全访问", "不再询问，直接执行"},
}

func permissionModeLabel(mode string) string {
	for _, m := range permissionModes {
		if m.ID == mode {
			return m.Label
		}
	}
	if mode == "" {
		return "默认"
	}
	return mode
}
