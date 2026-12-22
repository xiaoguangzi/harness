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
		FontSize: 15, LineHeight: 1.72, BlockSpacing: 0.9,
		Text: s.Palette.Text, Muted: s.Palette.TextMuted, Strong: s.Palette.Text,
		Link: s.Palette.Accent, StrongWeight: s.Semibold,
		Code: s.Palette.Text, CodeBackground: codeBg, CodeSize: 0.875, InlineCodeSize: 0.92,
		ItemSpacing: 0.3,
		Headings: [6]markdown.HeadingStyle{
			{Size: 1.44, Weight: s.Semibold, Top: 1.35, Bottom: 0.6},
			{Size: 1.26, Weight: s.Semibold, Top: 1.2, Bottom: 0.5},
			{Size: 1.1, Weight: s.Semibold, Top: 1.05, Bottom: 0.45},
			{Size: 1, Weight: s.Semibold, Top: 1, Bottom: 0.4},
		},
		CodeLineHeight: 1.55, CodeBlockPadding: 0.95,
		CodeBlockBackground: s.Palette.Surface, CodeBlockBorder: hairline, CodeBlockRadius: 12,
		TableHeader: s.Palette.SurfaceHover, TableStripe: s.Palette.Text.Alpha(0.025),
		TableBorder: hairline, TableCellPadding: [2]float32{0.85, 0.5},
		QuoteBar: s.Palette.Accent.Alpha(0.55), QuoteText: s.Palette.TextMuted,
		Rule: hairline,
	}
	a.md.ShareSelection = true
	a.md.Reveal = &markdown.Reveal{Unit: markdown.ByWord, CatchUp: 140 * time.Millisecond, Fade: 120 * time.Millisecond}
	a.md.CodeBlock = func(block *markdown.CodeBlockView) { a.codeBlock(nil, block) }
}

// markdownFor gives one assistant row its own options, so a code block's
// disclosure and a file path's link know which transcript row they belong
// to.
func (a *app) markdownFor(it *chatItem) *markdown.Options {
	return &markdown.Options{
		Theme:          a.md.Theme,
		Extensions:     a.md.Extensions,
		ShareSelection: a.md.ShareSelection,
		Reveal:         a.md.Reveal,
		CodeBlock:      func(block *markdown.CodeBlockView) { a.codeBlock(it, block) },
		CodeLink:       func(code string) (string, bool) { return a.codeLink(code) },
		OnLink:         func(dest string) { a.openLink(it, dest) },
		LinkMenu:       func(m *ui.Menu, dest string) { a.linkMenu(m, dest) },
		Preview:        func(dest string) func(ui.Element) { return a.linkPreview(dest) },
	}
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
func (a *app) codeBlock(it *chatItem, block *markdown.CodeBlockView) {
	open := ui.NewSignal(true)
	name := languageLabel(block.Language)
	ui.Column().Role(ui.RoleGroup).Label("代码块 · "+name).Style(s.MinWidth(0), s.Radius(12),
		s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(hairline), s.Overflow(s.Clip)).Children(func() {
		ui.Row().Style(s.Align(s.Center), s.Padding(5, 10), s.Gap(6), s.Background(codeBg)).Children(func() {
			ui.Button("").Label("展开或折叠代码").Tooltip("展开或折叠代码").Style(quietButtonStyle, s.Padding(4), s.Gap(6), s.MinWidth(0)).OnClick(func() {
				a.holdTranscript(it)
				open.Set(!open.Peek())
			}).Children(func() {
				ui.Icon(iconChevron).Style(s.Width(12), s.Height(12), mutedStyle, disclosureStyle(open))
				ui.Text(name).Style(s.FontSize(12), s.FontWeight(s.Medium), s.SingleLine(true), s.MaxWidth(140)).Unselectable()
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
