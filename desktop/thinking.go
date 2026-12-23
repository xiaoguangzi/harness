package main

import (
	"strings"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
	"github.com/egoist/mygo/ui/markdown"
)

// Keep the visible summary separate from the answer and its file links.
// A saved block arrives complete, so history never briefly expands it.
func (a *app) appendThinking(text string, complete bool) {
	if complete {
		a.finishThinking()
	}
	if a.thinking == nil {
		if strings.TrimSpace(text) == "" {
			return
		}
		a.finishAssistant()
		it := newChatItem("thinking")
		it.Open.Set(!complete)
		it.Done.Set(complete)
		if complete {
			it.Text.Set(text)
			a.appendItem(it)
			return
		}
		a.thinking = it
		a.appendItem(it)
	}
	a.thinkingText.WriteString(text)
	fullText := a.thinkingText.String()
	a.thinking.Text.Set(fullText)
	if turn := a.thinking.Turn; turn != nil {
		turn.Text.Set(thinkingPreview(fullText))
	}
}

func (a *app) finishThinking() {
	if it := a.thinking; it != nil {
		if it.Turn != nil {
			it.Turn.Text.Set("")
		}
		it.Done.Set(true)
		it.Open.Set(false)
		a.thinking = nil
		a.thinkingText.Reset()
	}
}

func (a *app) thinkingRow(it *chatItem) {
	if it.Turn != nil {
		chatRowWrap(7, 5, func() { a.thinkingBody(it) })
		return
	}
	chatRowWrap(4, 4, func() {
		ui.Button("").Label("展开或折叠思考内容").Style(quietButtonStyle, s.Width(s.Fill),
			s.Justify(s.Start), s.Align(s.Center), s.Gap(8), s.Padding(5, 8), s.Radius(8)).
			OnClick(func() {
				a.holdTranscript(it)
				it.Open.Set(!it.Open.Peek())
			}).Children(func() {
			ui.Icon(iconSparkles).Style(s.Width(14), s.Height(14), mutedStyle)
			ui.Text(func() string {
				if it.Done.Get() {
					return "思考内容"
				}
				return "思考中…"
			}).Style(smallStyle)
			ui.Icon(iconChevron).Style(s.Width(12), s.Height(12), mutedStyle, disclosureStyle(it.Open))
		})
		ui.Show(it.Open.Get, func() { a.thinkingBody(it) })
	})
}

func (a *app) thinkingBody(it *chatItem) {
	ui.Column().Style(s.MinWidth(0), s.BorderWidth(0, 0, 0, 1), s.BorderColor(hairline),
		s.MarginLeft(14), s.Padding(3, 8, 5, 15)).Children(func() {
		if it.md == nil {
			theme := *a.md.Theme
			theme.FontSize, theme.LineHeight = 13, 1.55
			theme.Text, theme.Strong = s.Palette.TextMuted, s.Palette.TextMuted
			it.md = &markdown.Options{Theme: &theme, Reveal: &markdown.Reveal{Unit: markdown.AtOnce, Fade: -1}}
		}
		markdown.Stream(it.Text, it.Done, it.md).Style(s.MinWidth(0))
	})
}
