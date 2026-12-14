package main

import (
	"fmt"
	"path/filepath"
	"strings"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
	"github.com/egoist/mygo/ui/editor"
)

// Use only the recorded input. The workspace may be remote, or have
// changed since the tool ran. Never substitute today's file for a snapshot.
func reviewPath(root, name string, in map[string]any) string {
	path, _ := in["path"].(string)
	if path == "" {
		return ""
	}
	switch name {
	case "edit":
		_, oldOK := in["old_string"].(string)
		_, newOK := in["new_string"].(string)
		if !oldOK || !newOK {
			return ""
		}
	case "write":
		if _, ok := in["content"].(string); !ok {
			return ""
		}
	default:
		return ""
	}
	if filepath.IsAbs(path) && root != "" {
		if rel, err := filepath.Rel(root, path); err == nil && filepath.IsLocal(rel) {
			return rel
		}
	}
	return filepath.Clean(path)
}

type reviewFile struct {
	path  string
	calls []*chatItem
}

func groupChanges(changes []*chatItem) []reviewFile {
	var files []reviewFile
	index := make(map[string]int)
	for _, it := range changes {
		i, ok := index[it.FilePath]
		if !ok {
			i = len(files)
			index[it.FilePath] = i
			files = append(files, reviewFile{path: it.FilePath})
		}
		files[i].calls = append(files[i].calls, it)
	}
	return files
}

func (a *app) reviewButton() {
	ui.Show(func() bool { return len(a.changes.Get()) != 0 }, func() {
		ui.Button("").Label("审阅文件改动").Style(pickerStyle, softChipStyle, s.Gap(6), s.Align(s.Center)).OnClick(func() {
			changes := a.changes.Peek()
			if len(changes) > 0 {
				a.review.Set(changes[len(changes)-1])
			}
		}).Children(func() {
			ui.Icon(iconCode).Style(s.Width(14), s.Height(14), s.TextColor(s.Palette.Accent))
			ui.Text(func() string { return fmt.Sprintf("文件改动 · %d", len(groupChanges(a.changes.Get()))) }).Style(s.FontSize(12))
		})
	})
}

func reviewVerb(it *chatItem) string {
	if it.ToolName == "edit" {
		return "编辑"
	}
	if strings.HasPrefix(it.Result.Peek(), "Created ") {
		return "新建"
	}
	return "写入"
}

func (a *app) reviewDialog() {
	ui.DialogFor(a.review, func(initial *chatItem, panel ui.Element) {
		selected := ui.NewSignal(initial)
		split := ui.NewSignal(false)
		panel.Style(s.Width(s.Fill), s.Height(s.Fill), s.MaxWidth(1350), s.MaxHeight(960), s.Padding(0), s.Radius(16), s.Gap(0), s.Overflow(s.Clip))
		ui.Row().Style(s.Align(s.Center), s.Padding(14, 16), s.Gap(10)).Children(func() {
			ui.Row().Style(iconBadgeStyle).Children(func() {
				ui.Icon(iconCode).Style(s.Width(16), s.Height(16), s.TextColor(s.Palette.Accent))
			})
			ui.Text("文件改动").Style(s.FontSize(16), s.FontWeight(s.Semibold))
			ui.Text(func() string {
				changes := a.changes.Get()
				return fmt.Sprintf("%d 个文件 · %d 次操作", len(groupChanges(changes)), len(changes))
			}).Style(smallStyle, s.Grow(1))
			ui.Button("关闭").Label("关闭审阅").Style(pickerStyle).OnClick(func() { a.review.Set(nil) })
		})
		ui.Box().Style(dividerStyle)
		ui.Row().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
			ui.ScrollView().Style(s.Width(222), s.Height(s.Fill), s.Background(sidebarBg), s.Padding(10, 8),
				s.BorderWidth(0, 1, 0, 0), s.BorderColor(hairline)).Children(func() {
				ui.Column().Style(s.Gap(8)).Children(func() {
					ui.Dynamic(func() {
						for _, file := range groupChanges(a.changes.Get()) {
							reviewFileRows(file, selected)
						}
					})
				})
			})
			ui.Column().Style(s.Grow(1), s.MinWidth(0), s.MinHeight(0), s.Height(s.Fill)).Children(func() {
				ui.DynamicOn(selected.Get, func(it *chatItem) { a.reviewDetail(it, split) })
			})
		})
		ui.Box().Style(dividerStyle)
		ui.Text("仅显示本对话成功的编辑和写入记录，不代表 Git 工作区的净改动。").Style(smallStyle, s.Padding(10, 16))
	})
}

func reviewFileRows(file reviewFile, selected *ui.Signal[*chatItem]) {
	ui.Column().Style(s.Gap(2)).Children(func() {
		ui.Row().Style(s.Align(s.Center), s.Padding(6, 8), s.Gap(7)).Children(func() {
			ui.Icon(iconFile).Style(s.Width(14), s.Height(14), mutedStyle)
			ui.Column().Style(s.MinWidth(0), s.Grow(1), s.Gap(2)).Children(func() {
				ui.Text(filepath.Base(file.path)).Style(boldStyle, s.FontSize(13), s.SingleLine(true)).Tooltip(file.path)
				if dir := filepath.Dir(file.path); dir != "." {
					ui.Text(dir).Style(tinyStyle, s.SingleLine(true)).TooltipTruncated()
				}
			})
		})
		for i, it := range file.calls {
			label := fmt.Sprintf("%s · 第 %d 次", reviewVerb(it), i+1)
			ui.Button(label).Label(file.path+" "+label).Style(quietButtonStyle, pickerStyle, s.Padding(6, 10, 6, 29),
				s.Justify(s.Start), s.Width(s.Fill), s.Dynamic(func() s.Attr {
					if selected.Get() == it {
						return s.Of(rowActiveStyle, s.TextColor(s.Palette.Accent))
					}
					return mutedStyle
				})).OnClick(func() { selected.Set(it) })
		}
	})
}

func (a *app) reviewDetail(it *chatItem, split *ui.Signal[bool]) {
	in := parseToolInput(it.ToolInput)
	ui.Row().Style(s.Padding(10, 14), s.Align(s.Center), s.Gap(6)).Children(func() {
		ui.Text(it.FilePath).Style(s.FontSize(13), boldStyle, s.SingleLine(true), s.MinWidth(0), s.Grow(1)).TooltipTruncated()
		a.iconButton(iconCopy, "复制路径", func() { a.copyText(it.FilePath) })
		if it.ToolName == "edit" {
			ui.Button(func() string {
				if split.Get() {
					return "统一视图"
				}
				return "左右对照"
			}).Style(pickerStyle, softChipStyle).OnClick(func() { split.Set(!split.Peek()) })
		}
	})
	ui.Box().Style(dividerStyle)
	body := s.Of(s.Grow(1), s.MinHeight(0), s.MinWidth(0))
	if it.ToolName == "write" {
		content := asString(in["content"])
		editor.View(&editor.State{Buffer: editor.NewBuffer(content), ReadOnly: true, SoftWrap: true, NoScrollPastEnd: true}).Label("写入内容").Style(body)
		info := "写入后的内容 · 无写入前快照"
		if reviewVerb(it) == "新建" {
			info = "新建文件 · 写入内容"
		}
		if content == "" {
			info += " · 空文件"
		}
		ui.Text(info).Style(smallStyle, s.Padding(10, 14))
		return
	}
	ui.DynamicOn(split.Get, func(sideBySide bool) {
		d := &editor.DiffState{
			Old: editor.NewBuffer(asString(in["old_string"])), New: editor.NewBuffer(asString(in["new_string"])),
			Layout: editor.DiffUnified, Indicators: editor.DiffClassic, Wrap: true,
		}
		if sideBySide {
			d.Layout = editor.DiffSplit
		}
		editor.DiffView(d).Label("片段对比").Style(body)
		ui.Row().Style(s.Align(s.Center), s.Padding(10, 14), s.Gap(10)).Children(func() {
			note := "编辑片段 · 行号相对片段"
			if asBool(in["replace_all"]) {
				note += " · 全部替换，仅展示一次"
			}
			ui.Text(note).Style(smallStyle, s.Grow(1), s.SingleLine(true)).TooltipTruncated()
			ui.Text(func() string { n, _ := d.Stats(); return fmt.Sprintf("+%d", n) }).Style(monoStyle, s.TextColor(s.Palette.Success))
			ui.Text(func() string { _, n := d.Stats(); return fmt.Sprintf("−%d", n) }).Style(monoStyle, s.TextColor(s.Palette.Danger))
		})
	})
}
