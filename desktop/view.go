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

	wordmarkStyle = s.Of(s.FontSize(14), s.FontWeight(s.Semibold), s.LetterSpacing(-0.2))
	mutedStyle    = s.TextColor(s.Palette.TextMuted)
	smallStyle    = s.Of(s.FontSize(12), s.TextColor(s.Palette.TextMuted))
	tinyStyle     = s.Of(s.FontSize(11), s.TextColor(s.Palette.TextMuted))
	noteStyle     = s.Of(s.FontSize(12), s.TextColor(s.Palette.TextMuted))
	monoStyle     = s.Of(s.Font("monospace"), s.FontSize(12))
	boldStyle     = s.Of(s.FontWeight(s.Semibold))
	titleStyle    = s.Of(s.FontSize(14), s.FontWeight(s.Semibold), s.SingleLine(true), s.MinWidth(0))

	quietButtonStyle = s.Of(s.Background(s.RGBA(0, 0, 0, 0)), s.BorderWidth(0),
		s.Cursor(s.CursorPointer), s.Hover(s.Background(s.Palette.SurfaceHover)))
	keycapStyle = s.Of(tinyStyle, s.Padding(2, 5), s.SingleLine(true))

	// pillStyle is a tag on a card: quietly tinted, never a second border.
	pillStyle = s.Of(s.Padding(2, 7), s.Radius(6), s.Background(s.Palette.SurfaceHover))

	// brandMarkStyle is the logo tile: a warm gradient square carrying the
	// monogram in the sidebar. The welcome screen keeps only the quiet
	// monogram itself, so the hero reads as one page rather than a tile
	// sitting on it.
	brandMarkStyle = s.Of(
		s.Width(28), s.Height(28), s.Radius(9), flexCenter,
		ui.GradientFill(brandGradient),
		s.Shadow(s.BoxShadow{Y: 2, Blur: 6, Color: emberGlow}),
	)
	heroMarkStyle = s.Of(s.Width(36), s.Height(36), flexCenter)

	sidebarHeadStyle = s.Of(s.Direction(s.Horizontal), s.Gap(9), s.Align(s.Center), s.Padding(0, 10, 0, 14), s.MinHeight(56))

	// The branch picker follows the active checkout below the project list.
	branchChipStyle = s.Of(
		s.Direction(s.Horizontal), s.Gap(7), s.Align(s.Center),
		s.Padding(6, 10), s.Radius(9), s.Cursor(s.CursorPointer),
		s.Hover(s.Background(sidebarHover)),
	)

	// projectHeadStyle is the 项目 heading above the open project rows.
	projectHeadStyle = s.Of(
		s.Direction(s.Horizontal), s.Align(s.Center), s.Gap(4),
		s.Padding(4, 12),
	)

	sidebarPadStyle = s.Of(s.Padding(8, 12, 6, 12), s.Gap(8))

	sectionStyle = s.Of(
		s.FontSize(11), s.FontWeight(s.Semibold), s.TextColor(s.Palette.TextMuted),
		s.Padding(14, 10, 4, 10), s.SingleLine(true), s.LetterSpacing(0.3),
	)

	// groupStyle is a date group's header inside 历史会话.
	groupStyle = s.Of(
		s.FontSize(10.5), s.TextColor(s.Palette.TextMuted),
		s.Padding(8, 10, 3, 10), s.SingleLine(true),
	)

	// historyHeadStyle is 历史会话's heading with its 多选 / 完成 toggle.
	historyHeadStyle = s.Of(
		s.Direction(s.Horizontal), s.Align(s.Center), s.Gap(6),
		s.Padding(10, 10, 2, 10),
	)
	historyLabelStyle = s.Of(
		s.FontSize(11), s.FontWeight(s.Semibold), s.TextColor(s.Palette.TextMuted),
		s.SingleLine(true), s.LetterSpacing(0.3), s.Grow(1),
	)
	// sidebarLinkStyle is a small text action in the sidebar, as 多选,
	// 全选 and 删除所选, quiet until hovered.
	sidebarLinkStyle = s.Of(
		s.FontSize(11), s.Padding(2, 6), s.Radius(6),
		s.Background(s.RGBA(0, 0, 0, 0)), s.BorderWidth(0),
		s.TextColor(s.Palette.TextMuted), s.Cursor(s.CursorPointer),
		s.Hover(s.Background(sidebarHover), s.TextColor(s.Palette.Text)),
	)
	sidebarDangerLinkStyle = s.Of(
		s.FontSize(11), s.Padding(2, 6), s.Radius(6), s.FontWeight(s.Medium),
		s.Background(s.RGBA(0, 0, 0, 0)), s.BorderWidth(0),
		s.TextColor(s.Palette.Danger), s.Cursor(s.CursorPointer),
		s.Hover(s.Background(dangerSoft)),
	)
	// sessionCheckStyle is a history row's check box in multi-select.
	sessionCheckStyle = s.Of(
		s.Width(16), s.Height(16), s.Radius(5), flexCenter,
		s.Background(s.Palette.Surface),
		s.BorderWidth(1), s.BorderColor(hairline),
	)
	sessionCheckOnStyle = s.Of(
		s.Background(s.Palette.Accent), s.BorderColor(s.Palette.Accent),
	)

	rowStyle = s.Of(
		s.Padding(6, 8), s.Radius(9), s.Cursor(s.CursorPointer), s.Gap(6),
		s.Hover(s.Background(sidebarHover)),
	)

	// rowActiveStyle tints the open row in the accent, so the selection
	// reads at a glance.
	rowActiveStyle = s.Of(s.Background(selectionBg))

	cardStyle = s.Of(
		s.Padding(10, 12), s.Radius(12), s.BorderWidth(1), s.BorderColor(hairline),
		s.Background(s.Palette.Surface), s.Gap(6),
	)

	userBubbleStyle = s.Of(
		s.Padding(10, 15), s.Radius(16, 16, 6, 16), s.MinWidth(0),
		s.Background(bubbleBg), s.Gap(6),
	)

	taskHeadStyle = s.Of(
		s.Direction(s.Horizontal), s.Gap(8), s.Align(s.Center),
		s.Padding(0, 14, 0, 18), s.MinHeight(54),
		s.BorderWidth(0, 0, 1, 0), s.BorderColor(hairline),
	)

	// composerCardStyle is the message box: one raised card around the
	// textarea and its controls, barely lifted off the page, and ringing in
	// the accent while typed in.
	composerCardStyle = s.Of(
		s.Width(s.Fill), s.MaxWidth(chatMaxWidth), s.Gap(8),
		s.Padding(14, 14, 10, 14), s.Radius(16),
		s.Background(s.Palette.Surface),
		s.BorderWidth(1), s.BorderColor(hairline),
		s.Shadow(s.BoxShadow{Y: 2, Blur: 12, Color: shadowSmall}),
		s.FocusWithin(
			s.Shadow(s.BoxShadow{Y: 4, Blur: 16, Color: shadowMedium}),
			s.BorderColor(s.Palette.Accent.Alpha(0.35)),
		),
	)

	composerStyle = s.Of(
		s.Align(s.Center), s.Gap(8), s.Padding(12, chatGutter, 14, chatGutter),
	)

	dividerStyle = s.Of(s.Height(1), s.Background(hairline))

	bannerStyle = s.Of(
		s.Direction(s.Horizontal), s.Gap(10), s.Align(s.Center), s.Padding(9, 16),
		s.BorderWidth(0, 0, 1, 0),
	)

	optionStyle = s.Of(
		s.Padding(8, 10), s.Radius(10), s.BorderWidth(1), s.BorderColor(hairline),
		s.Background(s.Palette.Surface), s.Cursor(s.CursorPointer), s.Gap(2),
		s.Hover(s.Background(s.Palette.SurfaceHover)),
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
		s.Background(s.Palette.SurfaceHover),
	)

	// toolBodyStyle is the panel a tool call opens into: input and result
	// on the surface, inset from the row.
	toolBodyStyle = s.Of(
		s.MarginTop(2), s.Padding(10, 12), s.Radius(12), s.Gap(8), s.MinWidth(0),
		s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(hairline),
	)

	// fileCardStyle makes an edit or write one card: a quiet header over
	// its diff, instead of a header row with a separate panel under it.
	fileCardStyle = s.Of(
		s.Width(s.Fill), s.Gap(0), s.Radius(12), s.Overflow(s.Clip),
		s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(hairline),
	)
	fileCardHeadStyle = s.Of(toolHeadStyle, s.Padding(8, 10), s.Radius(0))
	fileCardBodyStyle = s.Of(
		s.Padding(10, 12), s.Gap(8), s.MinWidth(0),
		s.BorderWidth(1, 0, 0, 0), s.BorderColor(hairline),
	)

	chipStyle = s.Of(
		s.Padding(5, 11), s.Radius(999), s.BorderWidth(1), s.BorderColor(hairline),
		s.Cursor(s.CursorPointer), s.Hover(s.Background(s.Palette.SurfaceHover)),
		s.FontSize(12), s.TextColor(s.Palette.TextMuted),
	)

	// deliverableStyle is a delivered file's card under an assistant
	// reply: a quiet file chip that previews the file when clicked.
	deliverableStyle = s.Of(
		s.Direction(s.Horizontal), s.Gap(8), s.Align(s.Center), s.Justify(s.Start),
		s.Padding(7, 10), s.Radius(10), s.MinWidth(0),
		s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(hairline),
		s.Cursor(s.CursorPointer),
		s.Hover(s.Background(s.Palette.SurfaceHover), s.BorderColor(s.Palette.Accent.Alpha(0.45))),
		s.Pressed(s.Background(s.Palette.SurfacePressed)),
	)

	pickerStyle = s.Of(
		s.FontSize(12), s.Padding(4, 8), s.Radius(8),
		s.Cursor(s.CursorPointer), s.SingleLine(true),
		s.Background(s.RGBA(0, 0, 0, 0)), s.BorderWidth(0),
		s.Hover(s.Background(s.Palette.SurfaceHover)),
		s.Pressed(s.Background(s.Palette.SurfacePressed)),
	)

	// roundBtnStyle is the composer's round send and stop buttons.
	roundBtnStyle = s.Of(
		s.Width(34), s.Height(34), s.Radius(17), s.Padding(0),
		s.Justify(s.Center), s.Align(s.Center), s.Cursor(s.CursorPointer),
	)

	rewindRowStyle = s.Of(
		s.Padding(8, 10), s.Radius(9), s.Gap(8), s.Align(s.Center),
		s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	// The composer's completion menu and the dialogs' rows.
	compMenuStyle = s.Of(
		s.Gap(1), s.Padding(6), s.Radius(14),
		s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(hairline),
		s.Shadow(s.BoxShadow{Y: 4, Blur: 18, Color: shadowMedium}),
	)

	compRowStyle = s.Of(
		s.Padding(6, 8), s.Radius(8), s.Gap(8), s.Align(s.Center), s.MinWidth(0),
		s.Cursor(s.CursorPointer), s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	compSelStyle = s.Of(s.Background(selectionBg))

	listRowStyle = s.Of(
		s.Padding(9, 10), s.Radius(9), s.Gap(8), s.Align(s.Center), s.MinWidth(0),
		s.Cursor(s.CursorPointer), s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	pickRowStyle = s.Of(
		s.Padding(6, 10), s.Radius(8), s.Gap(8), s.Align(s.Center),
		s.Cursor(s.CursorPointer), s.Hover(s.Background(s.Palette.SurfaceHover)),
	)

	// pickRowSelStyle tints the picked row in the accent, so the choice
	// reads at a glance instead of a grey band.
	pickRowSelStyle = s.Of(s.Background(selectionBg))

	chipSelStyle = s.Of(
		s.BorderWidth(1), s.BorderColor(s.Palette.Accent.Alpha(0.55)), s.TextColor(s.Palette.Accent),
		s.Background(accentSoft),
	)

	// providerDotStyle is the colored dot naming a provider.
	providerDotStyle = s.Of(s.Width(8), s.Height(8), s.Radius(4))

	// iconBadgeStyle is a dialog title's icon in a tinted rounded square.
	iconBadgeStyle = s.Of(
		s.Padding(6), s.Radius(9), s.Background(accentSoft),
		s.Align(s.Center), s.Justify(s.Center),
	)

	// flexCenter centers what is inside a small tile.
	flexCenter = s.Of(s.Align(s.Center), s.Justify(s.Center))

	// suggestionStyle keeps the welcome screen's prompts as quiet inline
	// actions rather than a row of cards.
	suggestionStyle = s.Of(quietButtonStyle,
		s.Padding(8, 10), s.Radius(10), s.Gap(8), s.Justify(s.Start), s.Align(s.Center),
	)

	// softChipStyle is a quiet text action in a header or a card.
	softChipStyle = s.Of(
		s.Padding(5, 10), s.Radius(999),
		s.Background(s.Transparent), s.BorderWidth(0), s.Cursor(s.CursorPointer),
		s.Hover(s.Background(s.Palette.SurfaceHover)), s.SingleLine(true),
	)

	// dialogPanelStyle is the chrome of the dialogs: roomier than the
	// framework's default, squared off less hard, and quiet in its rule.
	dialogPanelStyle = s.Of(
		s.Padding(20), s.Gap(12), s.Radius(16),
		s.BorderWidth(1), s.BorderColor(hairline),
		s.Shadow(s.BoxShadow{Y: 14, Blur: 44, Color: shadowMedium}),
	)
)

// warningTint and dangerTint wash a banner in its color without shouting.
var (
	warningTint = s.Background(warningSoft)
	dangerTint  = s.Background(dangerSoft)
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
	a.runClock()
	ui.Column().Style(pageStyle).Children(func() {
		// The sidebar folds away, as the desktop chat apps fold theirs:
		// with it closed the conversation takes the whole window.
		ui.Show(func() bool { return a.sidebarOpen.Get() },
			func() {
				ui.Split(a.sidebarWidth, a.sidebarPane, a.mainPane).
					Limits(ui.SplitLimits{FirstMin: 220, FirstMax: 420, SecondMin: 420}).
					Reset(272).
					Gap(0).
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
		Style(quietButtonStyle, s.Width(30), s.Height(30), s.Padding(0), s.Radius(9), flexCenter).
		Children(func() {
			ui.Icon(svg).Style(s.Width(16), s.Height(16))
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
						OnClick(a.restartActiveProject)
					ui.Button("打开设置").Style(s.FontSize(12)).OnClick(a.openSettings)
				})
				ui.ScrollView().Style(s.Height(96)).Children(func() {
					ui.Text(func() string { return a.banner.Get() }).Style(monoStyle).Selectable()
				})
			})
	})
}

func (a *app) sidebarPane() {
	bar := ui.Current().TitleBar()
	ui.Column().Style(s.Width(s.Fill), s.Height(s.Fill), s.MinWidth(0), s.Background(sidebarBg)).Children(func() {
		ui.Row().DragWindow().Style(sidebarHeadStyle, s.Dynamic(func() s.Attr {
			b := bar.Get()
			return s.Of(s.PaddingLeft(max(14, b.Left+8)), s.MinHeight(max(56, b.Bottom+8)))
		})).Children(func() {
			ui.Row().Style(brandMarkStyle).Children(func() {
				ui.Icon(iconBrand).Style(s.Width(16), s.Height(16), s.TextColor(s.Palette.AccentText))
			})
			ui.Text("Harness").Style(wordmarkStyle, s.Grow(1), s.MinWidth(0), s.SingleLine(true))
			a.iconButton(iconPanel, "收起侧栏", func() { a.sidebarOpen.Set(false) })
		})
		ui.Column().Style(sidebarPadStyle).Children(func() {
			ui.Button("").Label("新对话").Style(s.Width(s.Fill), s.MinHeight(36), s.Padding(6, 10),
				s.Radius(10), s.Justify(s.Start), s.Gap(8), s.Background(s.Transparent),
				s.BorderWidth(0), s.Cursor(s.CursorPointer), s.Hover(s.Background(sidebarHover))).
				OnClick(a.startConversation).Children(func() {
				ui.Icon(iconPencil).Style(s.Width(14), s.Height(14), mutedStyle)
				ui.Text("新对话").Style(s.Grow(1), s.FontSize(13), s.FontWeight(s.Medium))
				ui.Text(shortcutLabel("N")).Style(keycapStyle)
			})
			a.searchEl = ui.SearchField(a.query).Placeholder("搜索任务与会话").Label("搜索").
				Tooltip("搜索会话（"+shortcutLabel("K")+"）").
				Style(s.FontSize(12.5), s.MinHeight(34), s.Background(s.Palette.Surface),
					s.BorderColor(s.Transparent), s.Hover(s.BorderColor(hairline)),
					s.Focused(s.BorderColor(s.Palette.Accent.Alpha(0.45))))
			if a.focusSearchOnMount {
				a.focusSearchOnMount = false
				a.searchEl.AutoFocus()
			}
		})
		ui.Row().Style(projectHeadStyle).Children(func() {
			ui.Text("项目").Style(historyLabelStyle)
			ui.Button("").Label("打开项目…").Tooltip("打开项目（"+shortcutLabel("O")+"）").
				Style(sidebarLinkStyle, s.Gap(4), s.Align(s.Center)).
				OnClick(a.chooseWorkspace).Children(func() {
				ui.Icon(iconPlus).Style(s.Width(13), s.Height(13))
				ui.Text("打开项目…").Style(s.FontSize(12))
			})
		})
		ui.ScrollView().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
			ui.Column().Style(s.Padding(2, 6, 12, 6), s.Gap(6)).Children(func() {
				ui.For(a.projectList, func(p *project) string { return p.key }, func(p *project) {
					ui.Column().Style(s.MinWidth(0), s.Gap(1)).Children(func() {
						a.projectRow(p)
						ui.Show(func() bool { return !a.projectCollapsed(p) }, func() {
							ui.Show(func() bool {
								return len(a.projectList.Get()) == 1 || a.selectingIn(p)
							}, a.conversationDetails, func() { a.projectConversations(p) })
						})
					})
				})
				ui.Show(func() bool {
					return len(a.projectList.Get()) == 0 && (len(a.tasks.Get()) > 0 || len(a.sessions.Get()) > 0)
				}, a.conversationDetails)
			})
		})
		ui.Column().Style(s.Padding(0, 8, 2, 8)).Children(func() {
			// The branch chip: where the checkout stands now — and so where
			// the AI's changes land — with a picker to switch branches. It
			// stays hidden outside a git repository.
			ui.Show(func() bool { return a.git.Get().Branch != "" || a.git.Get().Sha != "" }, func() {
				ui.Button("").Label("切换分支").Style(quietButtonStyle, branchChipStyle, s.Width(s.Fill), s.Justify(s.Start)).
					Tooltip(func() string {
						g := a.git.Get()
						if g.Dirty {
							return "当前分支有未提交的改动，点击切换"
						}
						return "点击切换分支"
					}).
					OnClick(a.openBranchPicker).Children(func() {
					ui.Icon(iconBranch).Style(s.Width(14), s.Height(14), s.TextColor(s.Palette.TextMuted))
					ui.Text(func() string { return a.git.Get().label() }).
						Style(s.FontSize(12), s.TextColor(s.Palette.TextMuted), s.SingleLine(true), s.Grow(1), s.MinWidth(0)).TooltipTruncated()
					ui.Icon(iconChevronDown).Style(s.Width(12), s.Height(12), s.TextColor(s.Palette.TextMuted))
				})
			})
		})
		ui.Show(a.sessionSelecting.Get, func() {
			a.sessionSelectionBar()
		}, func() {
			a.sidebarFooter()
		})
	})
}

// conversationDetails keeps the full task metadata, date groups and
// selection controls for a single workspace or a batch operation.
func (a *app) conversationDetails() {
	tasks := ui.NewMemoFunc(func() []TaskSummary { return a.filteredTasks() }, func(x, y []TaskSummary) bool {
		if len(x) != len(y) {
			return false
		}
		for i := range x {
			if x[i].ID != y[i].ID || x[i].Title != y[i].Title || x[i].Status != y[i].Status || x[i].Active != y[i].Active || x[i].PendingTasks != y[i].PendingTasks || x[i].PendingPermissions != y[i].PendingPermissions || x[i].PendingQuestions != y[i].PendingQuestions {
				return false
			}
		}
		return true
	})
	sessions := ui.NewMemoFunc(func() []SessionSummary { return a.filteredSessions() }, slices.Equal)
	// The history groups by date, as the desktop chat apps group theirs.
	groups := ui.NewMemoFunc(func() []sessionGroup {
		return groupSessionsByDate(sessions.Get())
	}, sessionGroupsEqual)
	ui.Column().Style(s.Gap(1)).Children(func() {
		ui.Show(func() bool { return len(tasks.Get()) > 0 }, func() {
			ui.Text("任务").Style(sectionStyle)
			ui.For(tasks, func(t TaskSummary) int64 { return t.ID }, func(t TaskSummary) {
				a.taskRow(t)
			})
		})
		ui.Show(func() bool { return len(sessions.Get()) > 0 }, func() {
			ui.Row().Style(historyHeadStyle).Children(func() {
				ui.Text("历史会话").Style(historyLabelStyle)
				ui.Show(func() bool { return !a.sessionSelecting.Get() }, func() {
					ui.Button("多选").Style(sidebarLinkStyle).
						Tooltip("选择多个会话批量删除（" + batchDeleteLabel() + "）").
						OnClick(a.enterSessionSelect)
				}, func() {
					ui.Button("完成").Style(sidebarLinkStyle).
						Tooltip("结束多选").
						OnClick(a.exitSessionSelect)
				})
			})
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
}

func (a *app) selectingIn(p *project) bool {
	return a.activeProjectKeySig.Get() == p.key && a.sessionSelecting.Get()
}

func (a *app) projectCollapsed(p *project) bool {
	return p.collapsed.Get() && strings.TrimSpace(a.query.Get()) == "" && !a.selectingIn(p)
}

// projectRow is one open project: click to switch, right-click to close.
// Its badge shows tasks that are waiting for attention or still running,
// including ones in background projects.
func (a *app) projectRow(p *project) {
	active := func() bool { return a.activeProjectKeySig.Get() == p.key }
	row := ui.Row().Style(rowStyle, s.Width(s.Fill), s.Dynamic(func() s.Attr {
		if active() {
			return rowActiveStyle
		}
		return s.Of()
	})).Tooltip(func() string { return p.dirSig.Get() }).OnClick(func() {
		if p != a.activeProject() {
			a.switchProject(p)
		} else if !a.sessionSelecting.Peek() && strings.TrimSpace(a.query.Peek()) == "" {
			p.collapsed.Update(func(v bool) bool { return !v })
		}
	}).Children(func() {
		ui.Box().Style(s.Width(2), s.Height(19), s.Radius(1), s.Dynamic(func() s.Attr {
			if active() {
				return s.Background(s.Palette.Accent)
			}
			return s.Background(s.Transparent)
		}))
		ui.Show(func() bool { return a.projectCollapsed(p) }, func() {
			ui.Icon(iconChevron).Style(s.Width(15), s.Height(15), mutedStyle)
		}, func() {
			ui.Icon(iconFolder).Style(s.Width(14), s.Height(14), s.Dynamic(func() s.Attr {
				if active() {
					return s.TextColor(s.Palette.Accent)
				}
				return s.TextColor(s.Palette.TextMuted)
			}))
		})
		ui.Text(func() string { return projectLabel(p, p.dirSig.Get()) }).
			Style(s.FontSize(12.5), s.SingleLine(true), s.Grow(1), s.MinWidth(0),
				s.Dynamic(func() s.Attr {
					if active() {
						return s.FontWeight(s.Medium)
					}
					return s.Of()
				})).TooltipTruncated()
		ui.Show(func() bool { return p.waitingSig.Get() > 0 }, func() {
			ui.Text(func() string { return fmt.Sprintf("%d 待处理", p.waitingSig.Get()) }).
				Style(tinyStyle, s.TextColor(s.Palette.Accent), s.SingleLine(true))
		}, func() {
			ui.Show(func() bool { return p.runningSig.Get() > 0 }, func() {
				ui.Text(func() string { return fmt.Sprintf("%d 运行中", p.runningSig.Get()) }).
					Style(tinyStyle, s.SingleLine(true))
			})
		})
		ui.Show(func() bool { return p.sendingSig.Get() > 0 }, func() {
			ui.Text("发送中").Style(tinyStyle, s.SingleLine(true))
		})
		ui.Show(func() bool { return p.phaseSig.Get() == "error" }, func() {
			ui.Icon(iconWarning).Style(s.Width(13), s.Height(13), s.TextColor(s.Palette.Danger))
		})
		ui.Button("").Label(func() string {
			return "在 " + projectLabel(p, p.dirSig.Get()) + " 中新对话"
		}).Tooltip(func() string {
			return "在 " + projectLabel(p, p.dirSig.Get()) + " 中开始新对话"
		}).Style(quietButtonStyle, s.Width(24), s.Height(24), s.Padding(0), s.Radius(7), flexCenter).
			OnClick(a.inProject(p, a.startConversation)).Children(func() {
			ui.Icon(iconPencil).Style(s.Width(13), s.Height(13), s.TextColor(s.Palette.TextMuted))
		})
		ui.Show(func() bool {
			return p.expanded.Get() && !a.projectCollapsed(p) &&
				strings.TrimSpace(a.query.Get()) == "" &&
				len(a.projectConversationRows(p)) > recentConversationLimit
		}, func() {
			ui.Button("收起").Style(sidebarLinkStyle).
				OnClick(func() { p.expanded.Set(false) })
		})
	})
	ui.Effect(func() {
		if active() {
			row.ScrollIntoView(ui.ScrollIntoViewOptions{})
		}
	})
	row.ContextMenu(func(m *ui.Menu) {
		m.Item("新对话").OnClick(a.inProject(p, a.startConversation))
		m.Item("多选会话").OnClick(a.inProject(p, a.enterSessionSelect))
		m.Separator()
		m.Item("关闭项目").Danger().OnClick(func() { a.closeProject(p) })
	})
}

// sessionSelectionBar is the sidebar footer while multi-select is on.
func (a *app) sessionSelectionBar() {
	selected := func() int {
		return len(pickedSessions(a.sessionPicked.Get(), a.sessions.Get(), a.tasks.Get()))
	}
	ui.Row().Style(s.Padding(8, 10, 8, 14), s.Align(s.Center), s.Gap(6)).Children(func() {
		ui.Text(func() string {
			if n := selected(); n > 0 {
				return fmt.Sprintf("已选 %d 个会话", n)
			}
			return "未选择会话"
		}).Style(smallStyle, s.Grow(1), s.SingleLine(true))
		ui.Button(func() string {
			if allVisibleSessionsPicked(a.sessionPicked.Get(), a.filteredSessions()) {
				return "取消全选"
			}
			return "全选"
		}).Style(sidebarLinkStyle).OnClick(a.toggleAllSessionPicks)
		ui.Button("").Label("删除所选").
			Tooltip("删除选中的会话（" + deleteKeyLabel() + "）").
			Style(sidebarDangerLinkStyle).
			Disabled(func() bool { return selected() == 0 }).
			OnClick(a.askDeletePicked).
			Children(func() {
				ui.Text(func() string {
					if n := selected(); n > 0 {
						return fmt.Sprintf("删除 (%d)", n)
					}
					return "删除"
				})
			})
	})
}

func (a *app) sidebarFooter() {
	ui.Row().Style(s.Padding(8, 10, 8, 14), s.Align(s.Center), s.Gap(7)).Children(func() {
		ui.Box().Style(s.Width(7), s.Height(7), s.Radius(4), s.Background(func() s.Color {
			switch a.phase.Get() {
			case "ready":
				return s.Palette.Success
			case "starting":
				return s.Palette.Warning
			case "empty":
				return s.Palette.TextMuted
			}
			return s.Palette.Danger
		}))
		ui.Text(func() string {
			switch a.phase.Get() {
			case "ready":
				return "服务已连接"
			case "starting":
				return "正在启动服务…"
			case "empty":
				return "没有打开的项目"
			}
			return "服务未连接"
		}).Style(smallStyle, s.Grow(1), s.SingleLine(true))
		a.iconButton(iconSettings, "设置…", a.openSettings)
	})
}

func (a *app) taskRow(t TaskSummary) {
	active := func() bool { return a.selected.Get() == t.ID }
	row := ui.Row().Style(rowStyle, s.Dynamic(func() s.Attr {
		if active() {
			return rowActiveStyle
		}
		return s.Of()
	})).OnClick(func() { a.openTask(t.ID) }).Children(func() {
		ui.Box().Style(s.Width(2), s.Height(28), s.Radius(1), s.Dynamic(func() s.Attr {
			if active() {
				return s.Background(s.Palette.Accent)
			}
			return s.Background(s.Transparent)
		}))
		ui.Column().Style(s.Grow(1), s.MinWidth(0), s.Gap(2)).Children(func() {
			ui.Row().Style(s.Gap(6), s.Align(s.Center), s.MinWidth(0)).Children(func() {
				ui.Show(func() bool { return taskActive(t) }, func() {
					ui.Box().Style(s.Width(6), s.Height(6), s.Radius(3), s.Background(stateColor(t.Status)))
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
					ui.Text(func() string {
						label := statusLabel(t.Status)
						if elapsed := a.elapsedSince(t.Started); elapsed != "" {
							label += " · " + elapsed
						}
						return label
					}).Style(tinyStyle, s.TextColor(stateColor(t.Status)))
				})
				ui.Show(func() bool { return t.PendingPermissions > 0 || t.PendingQuestions > 0 }, func() {
					ui.Text(taskPendingLabel(t)).Style(tinyStyle, s.TextColor(s.Palette.Accent))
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
				ui.Show(func() bool { return t.Worktree != nil && t.Worktree.Exists }, func() {
					ui.Text("worktree").Style(tinyStyle, s.SingleLine(true))
				})
			})
		})
	})
	a.taskMenu(row, a.activeProject(), t)
}

func (a *app) taskMenu(row ui.Element, p *project, t TaskSummary) {
	row.ContextMenu(func(m *ui.Menu) {
		m.Item("打开").OnClick(a.inProject(p, func() { a.openTask(t.ID) }))
		m.Item("Fork 为新会话").OnClick(a.inProject(p, func() { a.forkTask(t.ID) }))
		m.Separator()
		m.Item("删除").Danger().OnClick(a.inProject(p, func() { a.askDeleteTask(t) }))
	})
}

func taskPendingLabel(task TaskSummary) string {
	var pending []string
	if task.PendingPermissions > 0 {
		pending = append(pending, fmt.Sprintf("%d 项待批准", task.PendingPermissions))
	}
	if task.PendingQuestions > 0 {
		pending = append(pending, fmt.Sprintf("%d 个问题待回答", task.PendingQuestions))
	}
	return strings.Join(pending, " · ")
}

func (a *app) sessionRow(x SessionSummary) {
	active := func() bool {
		return a.status.Get().SessionID == x.ID || (x.Task != nil && *x.Task == a.selected.Get())
	}
	picked := func() bool {
		return sessionPickedContains(a.sessionPicked.Get(), x.ID)
	}
	row := ui.Row().Style(rowStyle, s.Dynamic(func() s.Attr {
		if a.sessionSelecting.Get() {
			if picked() {
				return rowActiveStyle
			}
			return s.Of()
		}
		if active() {
			return rowActiveStyle
		}
		return s.Of()
	})).OnClick(func() { a.clickSessionRow(x) }).Children(func() {
		ui.Show(a.sessionSelecting.Get, func() {
			ui.Box().Style(sessionCheckStyle, s.Dynamic(func() s.Attr {
				if picked() {
					return sessionCheckOnStyle
				}
				return s.Of()
			})).Children(func() {
				ui.Show(picked, func() {
					ui.Icon(iconCheck).Style(s.Width(11), s.Height(11), s.TextColor(s.Palette.AccentText))
				})
			})
		}, func() {
			ui.Box().Style(s.Width(2), s.Height(28), s.Radius(1), s.Dynamic(func() s.Attr {
				if active() {
					return s.Background(s.Palette.Accent)
				}
				return s.Background(s.Transparent)
			}))
		})
		ui.Column().Style(s.Grow(1), s.MinWidth(0), s.Gap(2)).Children(func() {
			ui.Row().Style(s.Gap(6), s.Align(s.Center), s.MinWidth(0)).Children(func() {
				title := x.Title
				if title == "" {
					title = "未命名会话"
				}
				ui.Text(title).Style(s.FontSize(13), s.SingleLine(true), s.Grow(1))
				ui.Text(relativeTime(x.Updated)).Style(tinyStyle)
			})
			ui.Row().Style(s.Gap(5), s.Align(s.Center), s.MinWidth(0)).Children(func() {
				ui.Show(func() bool { return x.Model != "" }, func() {
					ui.Row().Style(s.Gap(4), s.Align(s.Center), s.MinWidth(0)).Children(func() {
						ui.Box().Style(providerDotStyle, s.Width(6), s.Height(6),
							s.Background(providerColor(providerOf(x.Model))))
						ui.Text(shortModel(x.Model)).Style(tinyStyle, s.SingleLine(true), s.Grow(1))
					})
				}, func() {
					ui.Box().Style(s.Grow(1))
				})
				if x.Elapsed > 0 {
					ui.Text("用时 " + formatElapsed(x.Elapsed)).Style(tinyStyle)
				}
				if x.Messages > 0 {
					ui.Text(fmt.Sprintf("%d 条消息", x.Messages)).Style(tinyStyle)
				}
			})
		})
	})
	a.sessionMenu(row, a.activeProject(), x)
}

func (a *app) sessionMenu(row ui.Element, p *project, x SessionSummary) {
	row.ContextMenu(func(m *ui.Menu) {
		if p == a.activeProject() && a.sessionSelecting.Peek() {
			if sessionPickedContains(a.sessionPicked.Peek(), x.ID) {
				m.Item("取消选择").OnClick(func() { a.toggleSessionPick(x.ID) })
			} else {
				m.Item("选择").OnClick(func() { a.toggleSessionPick(x.ID) })
			}
			if allVisibleSessionsPicked(a.sessionPicked.Peek(), a.filteredSessions()) {
				m.Item("取消全选").OnClick(a.toggleAllSessionPicks)
			} else {
				m.Item("全选").OnClick(a.toggleAllSessionPicks)
			}
			m.Separator()
			m.Item("删除所选…").Danger().Disabled(len(a.pickedSessionItems()) == 0).OnClick(a.askDeletePicked)
			m.Separator()
			m.Item("结束多选").OnClick(a.exitSessionSelect)
			return
		}
		m.Item("继续会话").OnClick(a.inProject(p, func() { a.resumeSession(x.ID) }))
		m.Item("Fork 为新会话").OnClick(a.inProject(p, func() { a.forkSession(x.ID) }))
		m.Item("多选").OnClick(a.inProject(p, func() {
			a.enterSessionSelect()
			a.toggleSessionPick(x.ID)
		}))
		m.Separator()
		m.Item("删除").Danger().OnClick(a.inProject(p, func() { a.askDeleteHeldSession(x) }))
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
		ui.Show(func() bool { return a.activeProjectKeySig.Get() != "" || a.workspace.Get() != "" }, a.composer)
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
		attrs := []s.Attr{s.BorderColor(hairline)}
		if a.isWelcome() {
			// The welcome screen is its own page: no title or rule repeats
			// what the centered hero already says.
			attrs = append(attrs, s.BorderWidth(0), s.MinHeight(40), s.Padding(0, 10, 0, 10))
		} else {
			attrs = append(attrs, s.BorderWidth(0, 0, 1, 0))
		}
		if !a.sidebarOpen.Get() {
			b := bar.Get()
			attrs = append(attrs, s.PaddingLeft(max(14, b.Left+8)), s.MinHeight(max(52, b.Bottom+8)))
		}
		return s.Of(attrs...)
	})).Children(func() {
		ui.Show(func() bool { return !a.sidebarOpen.Get() }, func() {
			a.iconButton(iconPanel, "显示侧栏", func() { a.sidebarOpen.Set(true) })
			a.iconButton(iconPencil, "新对话", a.startConversation)
		})
		ui.Show(func() bool { return !a.isWelcome() }, func() {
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
							st := a.status.Get()
							label := statusLabel(st.Status)
							if elapsed := a.runningElapsed(); elapsed != "" {
								label += " · " + elapsed
							} else if st.LastElapsed > 0 && st.Status != "running" && st.Status != "waiting" {
								label += " · 用时 " + formatElapsed(st.LastElapsed)
							}
							return label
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
							if st.PendingPermissions > 0 {
								meta = append(meta, fmt.Sprintf("%d 项待批准", st.PendingPermissions))
							}
							if st.PendingQuestions > 0 {
								meta = append(meta, fmt.Sprintf("%d 个问题待回答", st.PendingQuestions))
							}
							return strings.Join(meta, " · ")
						}).Style(tinyStyle, s.SingleLine(true), s.MinWidth(0)).TooltipTruncated()
					})
				})
			})
		})
		ui.Show(a.isWelcome, func() { ui.Box().Style(s.Grow(1)) })
		ui.Show(a.opening.Get, func() { ui.Spinner() })
		ui.Show(func() bool { return !a.isWelcome() }, func() {
			a.reviewButton()
			ui.Show(func() bool { return a.selected.Get() != 0 }, func() {
				ui.Button("").Label("Fork 新会话").Tooltip("把当前会话复制成一个新会话").Style(softChipStyle, s.Gap(5), s.Align(s.Center)).OnClick(a.forkSelectedTask).Children(func() {
					ui.Icon(iconCopy).Style(s.Width(13), s.Height(13), s.TextColor(s.Palette.TextMuted))
					ui.Text("Fork").Style(s.FontSize(12), s.TextColor(s.Palette.TextMuted))
				})
				ui.Button("").Label("对话操作").Tooltip("对话操作").
					Style(quietButtonStyle, s.Width(30), s.Height(30), s.Padding(0), s.Radius(9), flexCenter).
					Children(func() {
						ui.Icon(iconMore).Style(s.Width(16), s.Height(16), mutedStyle)
					}).
					PopoverMenuButton(func(m *ui.Menu) {
						m.Item("Fork 新会话").OnClick(a.forkSelectedTask)
						m.Item("回退到检查点…").OnClick(a.openRewind)
						m.Item("删除任务…").Danger().OnClick(a.askDeleteSelected)
						m.Separator()
						m.Item("设置…").OnClick(a.openSettings)
					}, ui.PopoverMenuButtonOptions{Placement: ui.Placement{Align: s.End}})
			})
		})
	})
}

func (a *app) emptyState() {
	ui.Column().Style(s.Align(s.Center), s.Padding(6, chatGutter, 0, chatGutter)).Children(func() {
		ui.Column().Style(s.Width(s.Fill), s.MaxWidth(560), s.Align(s.Center)).Children(func() {
			ui.Row().Style(heroMarkStyle).Children(func() {
				ui.Icon(iconBrand).Style(s.Width(32), s.Height(32), s.TextColor(s.Palette.TextMuted))
			})
			ui.Text("今天想一起做什么？").Style(s.FontSize(32), s.FontWeight(s.Semibold),
				s.TextAlign(s.Center), s.LetterSpacing(-0.4), s.MarginTop(22))
			ui.Show(func() bool { return a.activeProjectKeySig.Get() == "" && a.workspace.Get() == "" }, func() {
				ui.Text("选择项目，或创建一个独立会话").Style(mutedStyle, s.FontSize(14), s.MarginTop(6))
				ui.Row().Style(s.Gap(8), s.MarginTop(12)).Children(func() {
					ui.PrimaryButton("独立会话").OnClick(a.newIndependentWorkspace)
					ui.Button("打开项目…").OnClick(a.chooseWorkspace)
				})
			}, func() {
				ui.Text(func() string {
					return "你的编程代理 · " + orDefault(workspaceName(a.workspace.Get()), "当前工作区")
				}).Style(mutedStyle, s.FontSize(14), s.SingleLine(true), s.MaxWidth(440), s.MarginTop(6)).TooltipTruncated()
				ui.Show(func() bool { return a.configErr.Get() != "" }, func() {
					ui.Text("配置模型后即可开始。").Style(smallStyle, s.MarginTop(12))
					ui.PrimaryButton("打开设置").Style(s.MarginTop(8)).OnClick(a.openSettings)
				})
			})
		})
	})
}

func (a *app) suggestions() {
	ui.Row().Style(s.Wrap(true), s.Justify(s.Center), s.Gap(8), s.Padding(2, chatGutter, 0, chatGutter)).Children(func() {
		for _, suggestion := range []struct {
			Icon                   *ui.SVG
			Title, Caption, Prompt string
		}{
			{iconFile, "了解代码库", "解释结构与入口", "解释这个代码库的结构，指出主要入口和关键模块。"},
			{iconTerminal, "排查测试失败", "定位根因并修复", "找出并修复失败的测试，说明根因并验证改动。"},
			{iconPencil, "补充项目文档", "补齐运行步骤", "检查项目文档，补充缺失的运行步骤或使用示例。"},
		} {
			ui.Button("").Label(suggestion.Title).Style(suggestionStyle).OnClick(func() {
				if strings.TrimSpace(a.draft.Peek()) == "" {
					a.draft.Set(suggestion.Prompt)
				}
				a.focusComposer()
			}).Children(func() {
				ui.Row().Style(s.Width(24), s.Height(24), flexCenter).Children(func() {
					ui.Icon(suggestion.Icon).Style(s.Width(15), s.Height(15), mutedStyle)
				})
				ui.Column().Style(s.Gap(1), s.Align(s.Start)).Children(func() {
					ui.Text(suggestion.Title).Style(s.FontSize(13), s.FontWeight(s.Medium), s.SingleLine(true))
					ui.Text(suggestion.Caption).Style(tinyStyle, s.SingleLine(true))
				})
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
