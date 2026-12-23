package main

import (
	"encoding/base64"
	"runtime"
	"slices"
	"strconv"
	"strings"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// composer is the message box at the bottom: the textarea, the completion
// menu above it, the file and model and mode pickers, and send or stop.
func (a *app) composer() {
	ui.Column().Style(composerStyle).Children(func() {
		a.turnProgress()
		ui.Column().Style(composerCardStyle).
			OnFileDrop(func(paths []string) { a.addFileReferences(paths) }).
			Children(func() {
				ui.Show(func() bool {
					items := a.compItems.Get()
					return len(items) > 0 && !a.compDismissed.Get()
				}, func() {
					a.completionMenu()
				})
				a.draftAttachments()
				ui.For(func() []uint64 { return []uint64{a.draftEditor.Get()} }, func(key uint64) uint64 { return key }, func(uint64) {
					a.composerField()
				})
				ui.Row().Style(s.Gap(6), s.Align(s.Center), s.MinWidth(0)).Children(func() {
					a.iconButton(iconAttach, "引用文件…", a.attachFiles)
					a.projectPicker()
					a.modelPicker()
					a.modePicker()
					a.contextMeter()
					ui.Show(func() bool { return a.selected.Get() == 0 }, func() {
						ui.Checkbox(a.worktreeChoice, "worktree").
							Style(s.FontSize(12)).
							Tooltip("在独立的 git worktree 和分支里运行这个任务，不改动当前检出")
					})
					ui.Box().Style(s.Grow(1))
					ui.Show(a.busy.Get, func() { ui.Spinner() })
					ui.Show(a.canStop, func() {
						ui.Button("").Label("停止").Tooltip("停止任务").
							Style(roundBtnStyle, s.TextColor(s.Palette.Danger),
								s.Background(dangerSoft), s.BorderWidth(1), s.BorderColor(s.Palette.Danger.Alpha(0.28)),
								s.Hover(s.Background(s.Palette.Danger.Alpha(0.16)))).
							OnClick(a.stopTask).Children(func() {
							ui.Icon(iconStop).Style(s.Width(13), s.Height(13))
						})
					})
					ui.Show(func() bool { return !a.canStop() || strings.TrimSpace(a.draft.Get()) != "" }, func() {
						ui.PrimaryButton("").Label("发送").Tooltip("发送（Enter）").
							Disabled(func() bool { return a.sendBlocked() || strings.TrimSpace(a.draft.Get()) == "" }).
							Style(roundBtnStyle).OnClick(func() { a.submitDraft(a.draft.Peek()) }).Children(func() {
							ui.Icon(iconArrowUp).Style(s.Width(16), s.Height(16))
						})
					})
				})
			})
		ui.Text(a.composerHint).Style(tinyStyle, s.SingleLine(true), s.MaxWidth(chatMaxWidth),
			s.Dynamic(func() s.Attr {
				if a.sendError.Get() != "" {
					return s.TextColor(s.Palette.Danger)
				}
				return s.Of()
			})).TooltipTruncated()
	})
}

func (a *app) composerField() {
	area := ui.TextArea(a.draft).Lines(2, 7).
		Placeholder("描述你想完成的任务…").
		OnChange(func() {
			a.sendError.Set("")
			a.compSel.Set("")
			a.compDismissed.Set(false)
		}).
		OnTextKey(func(k ui.TextKey) bool {
			if runtime.GOOS == "darwin" && k.Key == ui.KeyV && k.Mods&ui.Ctrl != 0 && k.Mods&ui.Cmd == 0 {
				// Ctrl+V pastes the clipboard's image, as the CLI's does.
				if !a.pasteImage() {
					a.toast("剪贴板里没有图片")
				}
				return true
			}
			items := a.compItems.Peek()
			if len(items) > 0 && !a.compDismissed.Peek() {
				switch k.Key {
				case ui.KeyUp:
					a.compSel.Update(func(sel string) string { return menuMove(items, sel, true) })
					return true
				case ui.KeyDown:
					a.compSel.Update(func(sel string) string { return menuMove(items, sel, false) })
					return true
				case ui.KeyEnter:
					if k.Mods&ui.Shift == 0 && !strings.HasPrefix(k.Text(), "/") {
						a.acceptCompletion(menuSelection(items, a.compSel.Peek()))
						return true
					}
				case ui.KeyTab:
					a.acceptCompletion(menuSelection(items, a.compSel.Peek()))
					return true
				case ui.KeyEscape:
					a.compDismissed.Set(true)
					return true
				}
			}
			if k.Key != ui.KeyEnter || k.Mods&ui.Shift != 0 {
				return false
			}
			a.submitDraft(k.Text())
			return true
		}).
		OnPaste(func(text string) bool {
			// A paste with no text on the clipboard attaches its image,
			// as Cmd+V and the Edit menu's Paste do.
			if text != "" {
				return false
			}
			return a.pasteImage()
		})
	a.composerEl = area
	area.Label("消息输入框").Style(s.Width(s.Fill), s.BorderWidth(0), s.MinHeight(0), s.Padding(2), s.FontSize(15))
	if a.focusDraftOnMount {
		a.focusDraftOnMount = false
		area.AutoFocus(ui.FocusOptions{PreventScroll: true})
	}
}

func (a *app) canStop() bool {
	st := a.status.Get()
	return a.selected.Get() != 0 && (st.Status == "running" || st.Status == "waiting")
}

func (a *app) composerHint() string {
	switch {
	case a.sendError.Get() != "":
		return "发送失败，草稿已保留：" + a.sendError.Get()
	case a.opening.Get() || a.loadingChat.Get():
		return "正在打开对话…"
	case a.phase.Get() == "empty":
		return "打开一个项目以开始"
	case a.phase.Get() == "starting":
		return "正在连接项目 · 可以先写草稿"
	case a.phase.Get() != "ready":
		return "服务未连接 · 草稿不会被发送"
	case a.busy.Get():
		return "正在发送…"
	case a.canStop():
		return "任务运行中 · 可继续补充说明 · Enter 发送"
	default:
		return "Enter 发送   ·   Shift+Enter 换行   ·   / 命令   ·   @ 引用文件"
	}
}

// Images still travel through the CLI-compatible placeholder syntax, but
// the composer gives them their own removable, previewable thumbnails above
// the text.
func (a *app) draftAttachments() {
	attachments := ui.NewMemoFunc(func() []int {
		_ = a.draftEditor.Get()
		return a.draftImageNumbers(a.draft.Get())
	}, slices.Equal[[]int])
	ui.Show(func() bool { return len(attachments.Get()) > 0 }, func() {
		ui.Row().Style(s.Gap(8), s.Wrap(true), s.Align(s.Center)).Children(func() {
			ui.For(attachments, func(n int) int { return n }, func(n int) {
				label := "图片 " + strconv.Itoa(n)
				item, ok := a.draftImageItem(n)
				if !ok {
					return
				}
				ui.Row().Style(s.Gap(4), s.Align(s.Center)).Children(func() {
					ui.Button("").Label("预览"+label).Tooltip("点击预览"+label).Style(
						s.Direction(s.Vertical), flexCenter, s.Width(64), s.Height(64), s.Padding(3),
						s.Radius(10), s.Cursor(s.CursorPointer),
						s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(hairline),
						s.Hover(s.BorderColor(s.Palette.Accent.Alpha(0.55)), s.Background(s.Palette.SurfaceHover)),
					).OnClick(func() { a.previewDraftImage(n) }).Children(func() {
						previewImage(item, 128)
					})
					ui.Button("×").Label("移除"+label).Tooltip("移除"+label).Style(
						s.Width(20), s.Height(20), s.Radius(10), s.Padding(0), flexCenter,
						s.FontSize(12), s.TextColor(s.Palette.TextMuted), s.Background(s.RGBA(0, 0, 0, 0)),
						s.BorderWidth(0), s.Cursor(s.CursorPointer),
						s.Hover(s.Background(s.Palette.SurfaceHover)),
					).OnClick(func() {
						a.draft.Update(func(text string) string { return strings.ReplaceAll(text, imagePlaceholder(n), "") })
						a.focusComposer()
					})
				})
			})
		})
	})
}

// draftImageNumbers lists the pasted images the draft still carries
// placeholders for, in order.
func (a *app) draftImageNumbers(text string) []int {
	var present []int
	for n := 1; n <= a.imgSeq; n++ {
		if _, ok := a.imgData[n]; ok && strings.Contains(text, imagePlaceholder(n)) {
			present = append(present, n)
		}
	}
	return present
}

// draftImageItem turns pasted image n into one the previewer can decode.
func (a *app) draftImageItem(n int) (toolAttachment, bool) {
	img, ok := a.imgData[n]
	if !ok {
		return toolAttachment{}, false
	}
	item := toolAttachment{title: "图片 " + strconv.Itoa(n), data: base64.StdEncoding.EncodeToString(img.data)}
	if img.mediaType != "image/png" && img.mediaType != "image/jpeg" {
		item.note = "不支持的图片格式"
	}
	return item, true
}

// previewDraftImage opens the gallery at draft image n.
func (a *app) previewDraftImage(n int) {
	var items []toolAttachment
	start := -1
	for _, num := range a.draftImageNumbers(a.draft.Peek()) {
		item, ok := a.draftImageItem(num)
		if !ok {
			continue
		}
		if num == n {
			start = len(items)
		}
		items = append(items, item)
	}
	if start >= 0 {
		a.gallery.Set(&imageGallery{images: items, start: start})
	}
}

// projectPicker names the active project and lets the composer switch to
// another open project, or open a new one, without leaving the message box.
func (a *app) projectPicker() ui.Element {
	name := func() string {
		a.activeProjectKeySig.Get()
		if p := a.activeProject(); p != nil {
			return projectLabel(p, p.dirSig.Get())
		}
		return "项目"
	}
	btn := ui.Button("").Label("当前项目").
		Tooltip(func() string {
			a.activeProjectKeySig.Get()
			if p := a.activeProject(); p != nil {
				return "当前项目：" + p.dirValue() + "（点击切换）"
			}
			return "选择项目"
		}).
		Style(pickerStyle, quietButtonStyle, s.Gap(5), s.MaxWidth(170), s.MinWidth(0)).
		Children(func() {
			ui.Icon(iconFolder).Style(s.Width(13), s.Height(13), s.TextColor(s.Palette.TextMuted))
			ui.Text(name).Style(s.FontSize(12), s.SingleLine(true), s.MinWidth(0)).TooltipTruncated()
			ui.Icon(iconChevronDown).Style(s.Width(11), s.Height(11), mutedStyle)
		})
	return btn.PopoverMenuButton(func(m *ui.Menu) {
		projects := a.allProjects()
		active := a.activeProject()
		for _, p := range projects {
			p := p
			dir := p.dirSig.Peek()
			item := m.Item(projectLabel(p, dir)).Checked(active == p).
				OnClick(func() { a.pickProject(p) })
			if !p.independent {
				item.Subtitle(dir)
			}
		}
		if len(projects) > 0 {
			m.Separator()
		}
		m.Item("打开项目…").Subtitle("添加已有的项目文件夹").OnClick(a.chooseWorkspace)
		m.Item("独立会话").Subtitle("在独立的目录中开始会话").OnClick(a.newIndependentWorkspace)
	}, ui.PopoverMenuButtonOptions{Placement: ui.Placement{Side: ui.SideTop}})
}

func (a *app) openModelPicker() {
	a.modelFilter.Set("")
	a.modelAsk.Set(true)
}

// modelPicker shows the model the task runs with, the effort as a meter
// and the subagent model, and opens the model dialog to change them, as
// the CLI's /model picker does.
func (a *app) modelPicker() ui.Element {
	btn := ui.Button("").Label("模型与思考强度").
		Tooltip(func() string {
			label := "主模型 " + orDefault(a.modelChoice.Peek(), "默认")
			label += " · 思考强度 " + effortLabel(a.effortChoice.Peek())
			if sub := a.subagentChoice.Peek(); sub != "" {
				label += " · 子代理 " + shortModel(sub)
			} else {
				label += " · 子代理跟随主模型"
			}
			return label + "（点击更改）"
		}).
		Style(pickerStyle, quietButtonStyle, s.Gap(6), s.MaxWidth(225), s.MinWidth(0)).
		OnClick(a.openModelPicker).
		Children(func() {
			ui.Box().Style(providerDotStyle, s.Width(7), s.Height(7),
				s.Background(func() s.Color { return providerColor(providerOf(a.modelChoice.Get())) }))
			ui.Text(func() string {
				if model := a.modelChoice.Get(); model != "" {
					return truncate(shortModel(model), 26)
				}
				return "模型"
			}).Style(s.FontSize(12), s.SingleLine(true))
			effortMeter(a.effortChoice.Get)
			ui.Icon(iconChevronDown).Style(s.Width(11), s.Height(11), mutedStyle)
		})
	return btn
}

// orDefault is what a picker shows for an empty choice.
func orDefault(value, fallback string) string {
	if value == "" {
		return fallback
	}
	return value
}

// modePicker shows the permission mode and switches it.
func (a *app) modePicker() ui.Element {
	color := func() s.Color {
		switch a.modeChoice.Get() {
		case "plan":
			return s.Palette.Accent
		case "bypassPermissions":
			return s.Palette.Warning
		}
		return s.Palette.TextMuted
	}
	btn := ui.Button("").Label("权限模式").Tooltip("权限模式").
		Style(pickerStyle, quietButtonStyle, s.Gap(5)).
		Children(func() {
			ui.Icon(iconShield).Style(s.Width(12), s.Height(12), s.TextColor(color))
			ui.Text(func() string { return permissionModeLabel(a.modeChoice.Get()) }).
				Style(s.FontSize(12), s.SingleLine(true), s.TextColor(color))
		})
	btn.PopoverMenu(func(m *ui.Menu) {
		for _, mode := range permissionModes {
			mode := mode
			m.Item(mode.Label).Subtitle(mode.Desc).
				Checked(a.modeChoice.Peek() == mode.ID || (a.modeChoice.Peek() == "" && mode.ID == "default")).
				OnClick(func() { a.chooseMode(mode.ID) })
		}
	})
	return btn
}

// confirmDialog asks before a delete: the delete button starts focused,
// so Enter confirms and Escape cancels; ⌘Enter and ⌘⌫ confirm from
// anywhere in the dialog.
func confirmDialog(open *ui.Signal[bool], title, message func() string, onConfirm func()) {
	ui.Dialog(open, func(panel ui.Element) {
		panel.Role(ui.RoleAlertDialog).Label(title).
			Style(s.Width(400), s.MaxWidth(560), dialogPanelStyle).
			OnKey(func(k ui.KeyEvent) bool {
				if k.Repeat {
					return false
				}
				confirm := k.Key == ui.KeyEnter && k.Mods == ui.Cmd ||
					(k.Key == ui.KeyBackspace || k.Key == ui.KeyDelete) && k.Mods == ui.Cmd
				if !confirm {
					return false
				}
				open.Set(false)
				onConfirm()
				return true
			})
		panel.Children(func() {
			ui.Row().Style(s.Gap(9), s.Align(s.Center)).Children(func() {
				ui.Row().Style(s.Padding(6), s.Radius(9), s.Background(dangerSoft), flexCenter).Children(func() {
					ui.Icon(iconTrash).Style(s.Width(15), s.Height(15), s.TextColor(s.Palette.Danger))
				})
				ui.Text(title).Style(s.FontSize(16), s.FontWeight(s.Semibold), s.Grow(1), s.MinWidth(0))
			})
			ui.Text(message).Style(s.FontSize(13), s.TextColor(s.Palette.TextMuted))
			ui.Row().Style(s.Gap(8), s.Justify(s.End), s.Padding(8, 0, 0, 0)).Children(func() {
				ui.Button("").Label("取消").Style(s.Gap(8)).
					OnClick(func() { open.Set(false) }).Children(func() {
					ui.Text("取消")
					ui.Text("Esc").Style(keycapStyle)
				})
				ui.Button("").Label("删除").Style(s.Gap(8), s.TextColor(s.Palette.Danger)).
					AutoFocus().
					OnClick(func() {
						open.Set(false)
						onConfirm()
					}).Children(func() {
					ui.Text("删除")
					ui.Text("↵").Style(keycapStyle)
				})
			})
		})
	})
}

// dialogs are the window's modals: the delete confirmations, the rewind
// picker, the model menu, the `/` commands' list dialog and the settings.
func (a *app) dialogs() {
	confirmDialog(a.deleteAsk,
		func() string { return "删除任务？" },
		func() string {
			return "任务「" + a.deleteTitle.Get() + "」会被删除，它已保存的对话也会一并移除。"
		},
		a.deleteTask,
	)
	confirmDialog(a.sessionAsk,
		func() string { return "删除会话？" },
		func() string {
			return "已保存的对话「" + a.sessionTitle.Get() + "」会被删除，无法恢复。"
		},
		a.deleteSession,
	)
	confirmDialog(a.batchAsk,
		func() string { return batchDeleteTitle(a.batchItems.Get()) },
		func() string { return batchDeleteMessage(a.batchItems.Get()) },
		a.deletePicked,
	)
	ui.Dialog(a.rewindAsk, func(panel ui.Element) {
		panel.Style(s.Width(620), s.MaxWidth(660), dialogPanelStyle)
		panel.Children(func() { a.rewindPane() })
	})
	a.reviewDialog()
	a.imageDialog()
	a.codeDialog()
	a.modelDialog()
	a.listDialog()
	a.settingsDialog()
	// The provider, MCP and plugin dialogs open on top of the settings.
	a.providerDialog()
	a.providerPickDialog()
	a.providerModelDialog()
	a.mcpImportDialog()
	a.mcpAddDialog()
	a.pluginDialog()
	a.uninstallDialog()
	a.removeMarketDialog()
}

// rewindPane lists the checkpoints a conversation can go back to.
func (a *app) rewindPane() {
	ui.Column().Style(s.Width(s.Fill), s.Gap(10)).Children(func() {
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.Icon(iconRewind).Style(s.Width(16), s.Height(16), s.TextColor(s.Palette.Accent))
			ui.Text("回退到之前的消息").Style(s.FontSize(16), s.FontWeight(s.Semibold))
		})
		ui.Text("把代码和对话回退到某条消息之前。任务需要处于空闲状态。").Style(smallStyle)
		ui.Box().Style(dividerStyle)
		ui.Show(func() bool { return len(a.checkpoints.Get()) == 0 }, func() {
			ui.Row().Style(s.Gap(8), s.Align(s.Center), s.Padding(16, 0)).Children(func() {
				ui.Show(func() bool { return a.checkpoints.Get() == nil }, func() {
					ui.Spinner()
					ui.Text("正在读取检查点…").Style(smallStyle)
				}, func() {
					ui.Text("没有可回退的消息").Style(smallStyle)
				})
			})
		}, func() {
			ui.ScrollView().Style(s.MaxHeight(320)).Children(func() {
				ui.Column().Style(s.Gap(2)).Children(func() {
					ui.For(a.checkpoints, func(cp Checkpoint) int { return cp.Message }, func(cp Checkpoint) {
						a.rewindRow(cp)
					})
				})
			})
		})
		ui.Row().Style(s.Justify(s.End)).Children(func() {
			ui.Button("关闭").OnClick(func() { a.rewindAsk.Set(false) })
		})
	})
}

func (a *app) rewindRow(cp Checkpoint) {
	ui.Row().Style(rewindRowStyle).Children(func() {
		ui.Column().Style(s.Grow(1), s.Gap(2), s.MinWidth(0)).Children(func() {
			ui.Text(truncate(cp.Prompt, 90)).Style(s.FontSize(13), s.SingleLine(true))
			ui.Text(checkpointMeta(cp)).Style(tinyStyle)
		})
		ui.Button("仅代码").Style(s.FontSize(12), pickerStyle).
			Tooltip("把文件恢复到这条消息之前，对话保留").
			OnClick(func() { a.rewindTo(cp, true, false) })
		ui.Button("代码+对话").Style(s.FontSize(12), pickerStyle).
			Tooltip("文件和对话都回到这条消息之前").
			OnClick(func() { a.rewindTo(cp, true, true) })
	})
}

func checkpointMeta(cp Checkpoint) string {
	meta := relativeTime(cp.Time)
	if cp.Files > 0 {
		if meta != "" {
			meta += " · "
		}
		meta += "之后改过 " + strconv.Itoa(cp.Files) + " 个文件"
	}
	return meta
}
