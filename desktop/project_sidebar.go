package main

import (
	"cmp"
	"slices"
	"strings"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

const recentConversationLimit = 5

// A task and the saved session it owns share a single row. Keep live
// tasks first, then order unsaved tasks and history together by recency.
type projectConversation struct {
	task    TaskSummary
	session SessionSummary
}

func (c projectConversation) updated() int64 {
	if c.task.ID != 0 {
		return c.task.Created
	}
	return c.session.Updated
}

func (l projectLists) conversations(query string) []projectConversation {
	var rows []projectConversation
	for _, t := range l.filteredTasks(query) {
		rows = append(rows, projectConversation{task: t})
	}
	for _, x := range l.historySessions(query) {
		rows = append(rows, projectConversation{session: x})
	}
	slices.SortStableFunc(rows, func(a, b projectConversation) int {
		if taskActive(a.task) != taskActive(b.task) {
			if taskActive(a.task) {
				return -1
			}
			return 1
		}
		return cmp.Compare(b.updated(), a.updated())
	})
	return rows
}

// projectLabel names a project in the sidebar and the composer: the folder
// name (or the path when it has none), and 独立会话 for the isolated one.
func projectLabel(p *project, dir string) string {
	if p == nil {
		return ""
	}
	if p.independent {
		return "独立会话"
	}
	if name := workspaceName(dir); name != "" {
		return name
	}
	return dir
}

// Every sidebar action belongs to its source project, even when several
// servers have a task numbered 1. A refused switch cancels the action.
func (a *app) inProject(p *project, action func()) func() {
	return func() {
		if a.activeProject() == p || a.switchProject(p) {
			action()
		}
	}
}

func (a *app) projectConversationRows(p *project) []projectConversation {
	query := strings.ToLower(strings.TrimSpace(a.query.Get()))
	if a.activeProjectKeySig.Get() == p.key {
		return a.currentLists().conversations(query)
	}
	return p.lists.Get().conversations(query)
}

func (a *app) projectConversations(p *project) {
	query := func() string { return strings.ToLower(strings.TrimSpace(a.query.Get())) }
	all := ui.NewMemoFunc(func() []projectConversation {
		return a.projectConversationRows(p)
	}, nil)
	visible := ui.NewMemoFunc(func() []projectConversation {
		rows := all.Get()
		if p.expanded.Get() || query() != "" || len(rows) <= recentConversationLimit {
			return rows
		}
		return rows[:recentConversationLimit]
	}, nil)
	ui.Column().Style(s.Padding(0, 0, 2, 24), s.Gap(1), s.MinWidth(0)).Children(func() {
		type rowKey struct {
			task    int64
			session string
		}
		ui.For(visible, func(c projectConversation) rowKey {
			return rowKey{c.task.ID, c.session.ID}
		}, func(c projectConversation) {
			a.projectConversationRow(p, c)
		})
		ui.Show(func() bool { return len(all.Get()) == 0 }, func() {
			ui.Text(func() string {
				switch p.phaseSig.Get() {
				case "starting":
					return "正在启动服务…"
				case "error":
					return "服务启动失败"
				}
				if query() != "" {
					return "没有匹配的会话"
				}
				return "暂无会话"
			}).Style(smallStyle, s.Padding(6, 12))
		})
		ui.Show(func() bool {
			return !p.expanded.Get() && len(all.Get()) > recentConversationLimit && query() == ""
		}, func() {
			ui.Button("展开显示").Style(sidebarLinkStyle, s.FontSize(12.5), s.Padding(6, 12), s.Justify(s.Start)).
				OnClick(func() { p.expanded.Set(true) })
		})
	})
}

func (a *app) projectConversationRow(p *project, c projectConversation) {
	t, x := c.task, c.session
	title := orDefault(x.Title, "未命名会话")
	if t.ID != 0 {
		title = orDefault(t.Title, "未命名任务")
	}
	selected := func() bool {
		if a.activeProjectKeySig.Get() != p.key {
			return false
		}
		if t.ID != 0 {
			return a.selected.Get() == t.ID
		}
		return a.status.Get().SessionID == x.ID || (x.Task != nil && *x.Task == a.selected.Get())
	}
	open := a.inProject(p, func() {
		if t.ID != 0 {
			a.openTask(t.ID)
		} else {
			a.clickSessionRow(x)
		}
	})
	row := ui.Row().Style(rowStyle, s.Align(s.Center), s.MinWidth(0), s.Padding(6, 12), s.Dynamic(func() s.Attr {
		if selected() {
			return rowActiveStyle
		}
		return s.Of()
	})).OnClick(open).Children(func() {
		ui.Text(title).Style(s.FontSize(13), s.SingleLine(true), s.MinWidth(0), s.Grow(1)).TooltipTruncated()
		if taskActive(t) {
			ui.Show(func() bool { return a.elapsedSince(t.Started) != "" }, func() {
				ui.Text(func() string { return a.elapsedSince(t.Started) }).Style(tinyStyle, s.SingleLine(true)).Unselectable()
			})
			ui.Box().Style(s.Width(7), s.Height(7), s.Radius(4), s.Background(stateColor(t.Status))).
				Tooltip(func() string {
					label := orDefault(taskPendingLabel(t), statusLabel(t.Status))
					if elapsed := a.elapsedSince(t.Started); elapsed != "" {
						label += " · " + elapsed
					}
					return label
				})
		}
	})
	if t.ID != 0 {
		a.taskMenu(row, p, t)
	} else {
		a.sessionMenu(row, p, x)
	}
}
