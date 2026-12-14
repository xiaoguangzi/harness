package main

import (
	"fmt"
	"strings"
	"time"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
	"github.com/egoist/mygo/ui/editor"
	"github.com/egoist/mygo/ui/markdown"
)

type codeSnippet struct {
	language string
	text     string
}

func (a *app) configureMarkdown() {
	a.md.Theme = &markdown.Theme{
		FontSize: 15, LineHeight: 1.65, BlockSpacing: 0.86,
		Headings: [6]markdown.HeadingStyle{
			{Size: 1.48, Weight: s.Bold, Top: 1.2, Bottom: 0.55},
			{Size: 1.28, Weight: s.Bold, Top: 1.1, Bottom: 0.5},
			{Size: 1.12, Weight: s.Bold, Top: 1, Bottom: 0.45},
		},
		CodeLineHeight: 1.5, CodeBlockPadding: 0.95,
		CodeBackground: s.Palette.Accent.Alpha(0.09),
		TableHeader:    s.Palette.SurfaceHover, TableStripe: s.Palette.Text.Alpha(0.025),
		TableCellPadding: [2]float32{0.8, 0.48}, QuoteBar: s.Palette.Accent.Alpha(0.55),
	}
	a.md.ShareSelection = true
	a.md.Reveal = &markdown.Reveal{Unit: markdown.ByWord, CatchUp: 140 * time.Millisecond, Fade: 120 * time.Millisecond}
	a.md.CodeBlock = a.codeBlock
}

func languageLabel(name string) string {
	if lang := editor.LanguageNamed(name); lang != nil {
		return lang.Name
	}
	return orDefault(name, "纯文本")
}

func codeLines(code string) string {
	n := strings.Count(code, "\n")
	if code != "" && !strings.HasSuffix(code, "\n") {
		n++
	}
	return fmt.Sprintf("%d 行", n)
}

// Keep MyGo's incremental syntax highlighting and native Markdown selection.
// Only the toolbar and frame are custom; controls never become copied code.
func (a *app) codeBlock(block *markdown.CodeBlockView) {
	open := ui.NewSignal(true)
	name := languageLabel(block.Language)
	ui.Column().Role(ui.RoleGroup).Label("代码块 · "+name).Style(s.MinWidth(0), s.Radius(12),
		s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(s.Palette.Border), s.Overflow(s.Clip)).Children(func() {
		ui.Row().Style(s.Align(s.Center), s.Padding(4, 8), s.Gap(6), s.Background(s.Palette.SurfaceHover)).Children(func() {
			ui.Button("").Label("展开或折叠代码").Tooltip("展开或折叠代码").Style(quietButtonStyle, s.Padding(4), s.Gap(6), s.MinWidth(0)).OnClick(func() {
				a.holdTranscript()
				open.Set(!open.Peek())
			}).Children(func() {
				ui.Icon(iconChevron).Style(s.Width(12), s.Height(12), mutedStyle, disclosureStyle(open))
				ui.Text(name).Style(s.FontSize(12), boldStyle, s.SingleLine(true), s.MaxWidth(140)).Unselectable()
			})
			ui.Text(func() string { return codeLines(block.Code()) }).Style(tinyStyle, s.SingleLine(true)).Unselectable()
			ui.Spacer()
			ui.Show(block.Open, func() {
				ui.Text("生成中…").Style(smallStyle, s.Padding(5)).Unselectable()
			}, func() {
				ui.Button("放大").Label("放大代码").Style(quietButtonStyle, pickerStyle).OnClick(func() {
					a.snippet.Set(&codeSnippet{language: block.Language, text: block.Code()})
				})
				codeCopyButton(block.Code)
			})
		}).Unselectable()
		ui.Show(open.Get, func() {
			ui.Box().Style(dividerStyle)
			block.Body().Style(s.MarginTop(7), s.MinWidth(0))
		})
	})
}

func codeCopyButton(text func() string) {
	c := ui.Current()
	label := ui.NewSignal("复制代码")
	var cancel func()
	var closed bool
	ui.OnCleanup(func() {
		closed = true
		if cancel != nil {
			cancel()
		}
	})
	ui.Button("").Label("复制代码").Style(quietButtonStyle, pickerStyle, s.Gap(5)).OnClick(func() {
		c.WriteClipboardThen(text(), func(err error) {
			if closed {
				return
			}
			if cancel != nil {
				cancel()
			}
			if err != nil {
				label.Set("复制失败")
			} else {
				label.Set("已复制")
			}
			cancel = c.After(2*time.Second, func() { label.Set("复制代码") })
		})
	}).Children(func() {
		ui.Icon(iconCopy).Style(s.Width(13), s.Height(13))
		ui.Text(label).Style(s.FontSize(12), s.SingleLine(true)).Unselectable()
	})
}

func (a *app) codeDialog() {
	ui.DialogFor(a.snippet, func(code *codeSnippet, panel ui.Element) {
		// The parser terminates each line with a newline; keep it for
		// copying, not as an extra numbered row in the reader.
		buf := editor.NewBuffer(strings.TrimSuffix(code.text, "\n"))
		buf.SetLanguage(editor.LanguageNamed(code.language))
		reader := &editor.State{Buffer: buf, ReadOnly: true, SoftWrap: true, NoScrollPastEnd: true, Font: editor.Font{Size: 16}}
		size := ui.NewSignal(16)
		resize := func(delta int) {
			size.Set(min(24, max(12, size.Peek()+delta)))
			reader.Font.Size = float32(size.Peek())
			reader.Refresh()
		}
		panel.Style(s.Width(s.Fill), s.Height(s.Fill), s.MaxWidth(1250), s.MaxHeight(950), s.Padding(0), s.Gap(0), s.Overflow(s.Clip))
		ui.Row().Style(s.Align(s.Center), s.Padding(10, 14), s.Gap(10)).Children(func() {
			ui.Icon(iconCode).Style(s.Width(17), s.Height(17), s.TextColor(s.Palette.Accent))
			ui.Text(languageLabel(code.language)).Style(titleStyle, s.MaxWidth(240))
			ui.Text(codeLines(code.text)+" · 只读").Style(smallStyle, s.Grow(1))
			ui.Button("−").Label("减小字号").Style(pickerStyle).Disabled(func() bool { return size.Get() <= 12 }).OnClick(func() { resize(-1) })
			ui.Text(func() string { return fmt.Sprintf("%d", size.Get()) }).Style(smallStyle)
			ui.Button("+").Label("增大字号").Style(pickerStyle).Disabled(func() bool { return size.Get() >= 24 }).OnClick(func() { resize(1) })
			codeCopyButton(func() string { return code.text })
			ui.Button("关闭").Label("关闭代码预览").Style(pickerStyle).OnClick(func() { a.snippet.Set(nil) })
		})
		ui.Box().Style(dividerStyle)
		editor.View(reader).Label("代码预览").Style(s.Grow(1), s.MinHeight(0))
	})
}
