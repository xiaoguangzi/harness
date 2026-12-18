package main

import (
	"context"
	"fmt"
	"slices"
	"sort"
	"strings"
	"time"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// dialogRow is one row of the generic list dialog the `/` commands open:
// a label, a detail, and what a click does. The id keys the row in the
// dialog's list.
type dialogRow struct {
	ID     string
	Label  string
	Detail string
	Click  func()
}

// listDialog is the generic list dialog: what /resume, /tools, /skills,
// /agents, /mcp, /plugins, /tasks, /permissions and /help show.
func (a *app) listDialog() {
	ui.Dialog(a.listAsk, func(panel ui.Element) {
		// The pane fills the panel, so its rows stay inside the dialog.
		panel.Style(s.Width(600), s.MaxWidth(640), dialogPanelStyle)
		panel.Children(func() { a.listPane() })
	})
}

func (a *app) listPane() {
	ui.Column().Style(s.Width(s.Fill), s.Gap(10)).Children(func() {
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.Text(func() string { return a.listTitle.Get() }).Style(s.FontSize(16), s.FontWeight(s.Semibold), s.Grow(1))
			ui.Button("关闭").Style(s.FontSize(12), pickerStyle).OnClick(func() { a.listAsk.Set(false) })
		})
		ui.Show(func() bool { return a.listTitle.Get() == "继续会话" }, func() {
			ui.SearchField(a.resumeFilter).Placeholder("搜索会话标题或模型…").Label("搜索会话").
				Style(s.FontSize(12.5), s.MinHeight(34), s.BorderColor(hairline))
		})
		ui.Box().Style(dividerStyle)
		ui.Show(func() bool { return len(a.filteredListItems()) == 0 }, func() {
			ui.Text(func() string {
				if a.listTitle.Get() == "继续会话" && strings.TrimSpace(a.resumeFilter.Get()) != "" {
					return "没有匹配的会话"
				}
				return "这里什么都没有"
			}).Style(smallStyle, s.Padding(16, 0))
		}, func() {
			ui.ScrollView().Style(s.MaxHeight(400)).Children(func() {
				ui.Column().Style(s.Gap(2)).Children(func() {
					ui.For(a.filteredListItems, func(row dialogRow) string { return row.ID }, func(row dialogRow) {
						ui.Row().Style(listRowStyle).
							OnClick(func() {
								if row.Click != nil {
									a.listAsk.Set(false)
									row.Click()
								}
							}).
							Children(func() {
								ui.Column().Style(s.Grow(1), s.Gap(1), s.MinWidth(0)).Children(func() {
									ui.Text(row.Label).Style(s.FontSize(13), s.SingleLine(true))
									if row.Detail != "" {
										ui.Text(row.Detail).Style(tinyStyle, s.SingleLine(true))
									}
								})
								ui.Show(func() bool { return row.Click != nil }, func() {
									ui.Icon(iconChevron).Style(s.Width(13), s.Height(13), s.TextColor(s.Palette.TextMuted))
								})
							})
					})
				})
			})
		})
	})
}

// openList shows the generic dialog with rows, each given a unique id.
func (a *app) filteredListItems() []dialogRow {
	rows := a.listItems.Get()
	if a.listTitle.Get() != "继续会话" {
		return rows
	}
	q := strings.ToLower(strings.TrimSpace(a.resumeFilter.Get()))
	if q == "" {
		return rows
	}
	filtered := make([]dialogRow, 0, len(rows))
	for _, row := range rows {
		if strings.Contains(strings.ToLower(row.Label), q) || strings.Contains(strings.ToLower(row.Detail), q) {
			filtered = append(filtered, row)
		}
	}
	return filtered
}

func (a *app) openList(title string, rows []dialogRow) {
	if title == "继续会话" {
		a.resumeFilter.Set("")
	}
	for i := range rows {
		if rows[i].ID == "" {
			a.nextListRowID++
			rows[i].ID = fmt.Sprintf("r%d", a.nextListRowID)
		}
	}
	a.listTitle.Set(title)
	a.listItems.Set(rows)
	a.listAsk.Set(true)
}

// modelDialog is the composer's model menu, as the CLI's `/model` picker:
// the main model, the effort and the subagent model.
func (a *app) modelDialog() {
	ui.Dialog(a.modelAsk, func(panel ui.Element) {
		// The panel is wider than its default cap and the pane fills it,
		// so the rows stay inside the dialog however many models there are.
		panel.Style(s.Width(640), s.MaxWidth(680), dialogPanelStyle)
		panel.Children(func() { a.modelPane() })
	})
}

func (a *app) modelPane() {
	ui.Column().Style(s.Width(s.Fill), s.Gap(10)).Children(func() {
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.Row().Style(iconBadgeStyle).Children(func() {
				ui.Icon(iconModel).Style(s.Width(15), s.Height(15), s.TextColor(s.Palette.Accent))
			})
			ui.Text("模型").Style(s.FontSize(16), s.FontWeight(s.Semibold), s.Grow(1))
			ui.Button("关闭").Style(s.FontSize(12), pickerStyle).OnClick(func() { a.modelAsk.Set(false) })
		})
		ui.Text("和 CLI 的 /model 一致：主模型、思考强度与子代理模型。已有任务立即切换，新对话在发送时生效。").Style(smallStyle)
		ui.SearchField(a.modelFilter).Placeholder("搜索模型或供应商…").Label("搜索模型").
			Style(s.FontSize(12.5), s.MinHeight(34), s.BorderColor(hairline))
		ui.Box().Style(dividerStyle)
		ui.ScrollView().Style(s.MaxHeight(460)).Children(func() {
			ui.Column().Style(s.Gap(4), s.MinWidth(0)).Children(func() {
				ui.Show(func() bool {
					return len(a.filteredModelGroups.Get()) == 0 &&
						strings.TrimSpace(a.modelFilter.Get()) != ""
				}, func() {
					ui.Text("没有匹配的模型").Style(smallStyle, s.Padding(12, 10))
				})
				a.modelSection("主模型", a.modelChoice.Get, func(m string) {
					a.chooseModel(m)
					a.modelAsk.Set(false)
				})
				ui.Text("思考强度").Style(sectionStyle, s.Padding(0))
				effortChips(a.effortChoice.Get, a.chooseEffort)
				ui.Text(func() string { return effortDesc(a.effortChoice.Get()) }).
					Style(tinyStyle, s.Padding(4, 10, 8, 10), s.SingleLine(true))
				ui.Text("子代理模型").Style(sectionStyle, s.Padding(0))
				pickRow("跟随主模型", "", func() bool { return a.subagentChoice.Get() == "" }, func() {
					a.chooseSubagentModel("")
					a.modelAsk.Set(false)
				})
				a.modelSection("", a.subagentChoice.Get, func(m string) {
					a.chooseSubagentModel(m)
					a.modelAsk.Set(false)
				})
			})
		})
	})
}

// modelSection lists the models grouped by provider for one choice, as
// the CLI's /model does. title is "" when a header above already names
// the section; checked gives the choice, pick takes a full "provider/model".
func (a *app) modelSection(title string, checked func() string, pick func(string)) {
	if title != "" {
		ui.Text(title).Style(sectionStyle, s.Padding(0))
	}
	ui.For(a.filteredModelGroups, func(g modelGroup) string { return g.Provider }, func(g modelGroup) {
		if g.Provider != "" {
			ui.Row().Style(s.Gap(6), s.Align(s.Center), s.Padding(6, 10, 0, 10), s.MinWidth(0)).Children(func() {
				ui.Box().Style(providerDotStyle, s.Background(providerColor(g.Provider)))
				ui.Text(g.Provider).Style(tinyStyle, s.FontWeight(s.Medium), s.SingleLine(true), s.Grow(1), s.MinWidth(0))
				ui.Text(fmt.Sprintf("%d 个模型", len(g.Models))).Style(tinyStyle)
			})
		}
		ui.For(g.Models, func(m string) string { return m }, func(m string) {
			detail := ""
			if g.Provider == "" && m != shortModel(m) {
				detail = m
			}
			pickRow(shortModel(m), detail, func() bool { return checked() == m }, func() { pick(m) })
		})
	})
}

// pickRow is one choice row in the model dialog: an accent check when
// picked, on a tinted row. The label and the check are bindings, so the
// row redraws as the choice moves.
func pickRow[L ui.StringValue](label L, detail string, checked func() bool, onClick func()) ui.Element {
	return ui.Row().Style(pickRowStyle, s.MinWidth(0), s.Dynamic(func() s.Attr {
		if checked() {
			return pickRowSelStyle
		}
		return s.Of()
	})).OnClick(onClick).Children(func() {
		ui.Text(func() string {
			if checked() {
				return "✓"
			}
			return ""
		}).Style(s.Width(16), s.Dynamic(func() s.Attr {
			if checked() {
				return s.Of(s.TextColor(s.Palette.Accent), s.FontWeight(s.Bold))
			}
			return s.Of()
		}))
		ui.Text(label).Style(s.FontSize(13), s.Grow(1), s.SingleLine(true), s.MinWidth(0))
		if detail != "" {
			ui.Text(shortModel(detail)).Style(tinyStyle, s.SingleLine(true), s.MaxWidth(220))
		}
	})
}

// offeredModels are the models the server lists, plus the model the
// composer or the task already runs, so it stays selectable.
func (a *app) offeredModels() []string {
	out := slices.Clone(a.models.Get())
	add := func(m string) {
		if m == "" {
			return
		}
		for _, x := range out {
			if x == m {
				return
			}
		}
		out = append(out, m)
	}
	add(a.modelChoice.Get())
	add(a.status.Get().Model)
	sort.Strings(out)
	return out
}

// openResumeList lists the saved conversations `/resume` continues.
func (a *app) openResumeList() {
	var rows []dialogRow
	for _, x := range a.historySessions("") {
		x := x
		detail := strings.TrimSpace(shortModel(x.Model) + " · " + relativeTime(x.Updated))
		if x.Messages > 0 {
			detail += fmt.Sprintf(" · %d 条消息", x.Messages)
		}
		title := x.Title
		if title == "" {
			title = "(无标题)"
		}
		rows = append(rows, dialogRow{Label: title, Detail: detail, Click: func() { a.resumeSession(x.ID) }})
	}
	if len(rows) == 0 {
		rows = append(rows, dialogRow{Label: "这个工作区还没有保存的会话"})
	}
	a.openList("继续会话", rows)
}

// openToolsList fetches the server's tools, as `/tools` browses them.
func (a *app) openToolsList() {
	cl := a.client()
	if cl == nil {
		a.toast("harness 服务尚未就绪")
		return
	}
	a.openList("工具", []dialogRow{{Label: "正在读取工具列表…"}})
	request := a.nextListRowID
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		tools, err := cl.listTools(ctx)
		var rows []dialogRow
		for _, t := range tools {
			detail := truncate(t.Description, 90)
			if t.ReadOnly {
				detail += " · 只读"
			}
			rows = append(rows, dialogRow{Label: t.Name, Detail: detail})
		}
		a.post(func() {
			if a.client() == cl {
				a.finishList(request, rows, err)
			}
		})
	}()
}

// Ignore replies for a dialog that has since been closed or replaced.
func (a *app) finishList(request int, rows []dialogRow, err error) {
	if !a.listAsk.Peek() || request != a.nextListRowID {
		return
	}
	if err != nil {
		rows = []dialogRow{{Label: "读取失败", Detail: err.Error()}}
	}
	a.openList(a.listTitle.Peek(), rows)
}

// openSkillsList lists the skills `/skills` offers; picking one puts
// `/<name>` in the draft, as the CLI does.
func (a *app) openSkillsList() {
	var rows []dialogRow
	for _, it := range a.completionItems("/") {
		if it.Kind != "skill" {
			continue
		}
		rows = append(rows, dialogRow{
			Label:  it.Label,
			Detail: truncate(it.Detail, 90),
			Click:  func() { a.acceptCompletion(it) },
		})
	}
	if len(rows) == 0 {
		rows = append(rows, dialogRow{Label: "没有可用的技能", Detail: "技能放在 .harness/skills 或 .claude/skills 目录下"})
	}
	a.openList("技能", rows)
}

// openAgentsList lists the subagent types `/agents` browses.
func (a *app) openAgentsList() {
	var rows []dialogRow
	if info := a.info.Get(); info != nil {
		for _, ag := range info.Agents {
			detail := ag.Permission
			if ag.Model != "" {
				detail += " · " + shortModel(ag.Model)
			}
			if ag.Description != "" {
				detail += " · " + truncate(ag.Description, 70)
			}
			rows = append(rows, dialogRow{Label: ag.Name, Detail: detail})
		}
	}
	if len(rows) == 0 {
		rows = append(rows, dialogRow{Label: "没有定义的 Agent", Detail: "Agent 放在 .harness/agents 或 .claude/agents 目录下"})
	}
	a.openList("Agents", rows)
}

// openMcpList shows the MCP servers' state, as `/mcp` does.
func (a *app) openMcpList() {
	var rows []dialogRow
	for _, server := range a.mcpStatus.Peek() {
		rows = append(rows, dialogRow{Label: server.Name, Detail: server.Detail})
	}
	if len(rows) == 0 {
		rows = append(rows, dialogRow{Label: "没有连接 MCP 服务", Detail: "在 设置 → MCP 服务 里添加"})
	}
	a.openList("MCP 服务", rows)
}

// openSubagentList shows the selected task's subagents and background
// tasks, as `/tasks` does.
func (a *app) openSubagentList() {
	id := a.selected.Peek()
	cl := a.client()
	if id == 0 || cl == nil {
		a.toast("先选择一个任务")
		return
	}
	a.openList("子代理与后台任务", []dialogRow{{Label: "正在读取…"}})
	request := a.nextListRowID
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		subs, err := cl.listSubagents(ctx, id)
		var rows []dialogRow
		for _, snap := range subs {
			label := snap.Label
			if label == "" {
				label = snap.AgentType
			}
			detail := subagentStateLabel(snap.Status)
			if snap.Model != "" {
				detail += " · " + shortModel(snap.Model)
			}
			if snap.ToolCalls > 0 {
				detail += fmt.Sprintf(" · %d 次工具调用", snap.ToolCalls)
			}
			if snap.Background {
				detail += " · 后台"
			}
			if snap.Worktree != nil {
				// Where its changes live: a worktree of its own, on a
				// branch of its own, kept after the run while it exists.
				if snap.Worktree.Exists {
					detail += " · 分支 " + snap.Worktree.Branch
					if snap.Worktree.Dir != "" {
						detail += "（" + truncate(snap.Worktree.Dir, 48) + "）"
					}
				} else {
					detail += " · worktree 已删除"
				}
			}
			rows = append(rows, dialogRow{Label: label, Detail: detail})
		}
		if len(rows) == 0 {
			rows = append(rows, dialogRow{Label: "这个任务没有子代理或后台任务"})
		}
		a.post(func() {
			if a.client() == cl && a.selected.Peek() == id {
				a.finishList(request, rows, err)
			}
		})
	}()
}

// openModeList lists the permission modes `/permissions` switches between.
func (a *app) openModeList() {
	var rows []dialogRow
	for _, mode := range permissionModes {
		mode := mode
		rows = append(rows, dialogRow{
			Label:  mode.Label,
			Detail: mode.Desc,
			Click:  func() { a.chooseMode(mode.ID) },
		})
	}
	a.openList("权限模式", rows)
}

// openHelpList lists the commands the composer understands.
func (a *app) openHelpList() {
	var rows []dialogRow
	for _, c := range slashCommands {
		c := c
		rows = append(rows, dialogRow{Label: c.Name, Detail: c.Desc, Click: func() {
			a.fillSlashDraft(c.Name)
		}})
	}
	a.openList("命令", rows)
}
