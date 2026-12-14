package main

import (
	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// Harness's own look: warm paper in the day and warm ink at night, with a
// single ember accent. The palettes start from the framework's defaults
// (which keeps the font size, focus ring and scrollbar metrics) and replace
// the colors. The app's surfaces have a quieter hierarchy than the
// framework tokens carry: the sidebar sits on its own paper, cards are a
// shade above the canvas, and the accent only fills what is truly active.

func applyBrandTheme(c *ui.Context) {
	light := *ui.LightTheme()
	light.Background = s.Hex("#f8f6f2")
	light.Surface = s.Hex("#ffffff")
	light.SurfaceHover = s.Hex("#efebe4")
	light.SurfacePressed = s.Hex("#e5e0d6")
	light.Border = s.Hex("#e3dfd6")
	light.Text = s.Hex("#1e1c18")
	light.TextMuted = s.Hex("#757066")
	light.Accent = s.Hex("#b4542f")
	light.AccentHover = s.Hex("#9e4725")
	light.AccentPressed = s.Hex("#893c1e")
	light.AccentText = s.Hex("#ffffff")
	light.InactiveAccent = s.Hex("#a79f92")
	light.Danger = s.Hex("#c4433c")
	light.Warning = s.Hex("#a66a12")
	light.Success = s.Hex("#2f8a58")
	light.Selection = s.RGBA(180, 84, 47, 0.22)
	light.Focus = s.RGBA(180, 84, 47, 0.38)
	light.Scrollbar = s.RGBA(0, 0, 0, 0.22)

	dark := *ui.DarkTheme()
	dark.Background = s.Hex("#121110")
	dark.Surface = s.Hex("#1d1c19")
	dark.SurfaceHover = s.Hex("#262420")
	dark.SurfacePressed = s.Hex("#312e29")
	dark.Border = s.Hex("#2c2924")
	dark.Text = s.Hex("#efece5")
	dark.TextMuted = s.Hex("#989186")
	dark.Accent = s.Hex("#e1865a")
	dark.AccentHover = s.Hex("#ee9971")
	dark.AccentPressed = s.Hex("#ce7450")
	dark.AccentText = s.Hex("#1e120b")
	dark.InactiveAccent = s.Hex("#6e685f")
	dark.Danger = s.Hex("#f0817a")
	dark.Warning = s.Hex("#e1ac4b")
	dark.Success = s.Hex("#4fc28a")
	dark.Selection = s.RGBA(225, 134, 90, 0.32)
	dark.Focus = s.RGBA(225, 134, 90, 0.5)
	dark.Scrollbar = s.RGBA(255, 255, 255, 0.24)

	for _, t := range []*ui.Theme{&light, &dark} {
		t.Radius = 9
		t.ScrollbarWidth = 8
	}
	c.SetThemes(&light, &dark)
}

// The app's own palette, for surfaces and states the framework theme does
// not name. Pairs made with s.LightDark follow the window's appearance.
var (
	// sidebarBg is the sidebar's paper, a step from the conversation's
	// canvas so the split reads without a hard border.
	sidebarBg = s.LightDark(s.Hex("#f3f0ea"), s.Hex("#171614"))
	// sidebarHover is a row's background while hovered.
	sidebarHover = s.LightDark(s.Hex("#e8e3d9"), s.Hex("#23211d"))
	// hairline is the quiet border of cards, chips and dividers.
	hairline = s.LightDark(s.Hex("#e7e3da"), s.Hex("#2a2722"))
	// bubbleBg is the user's message.
	bubbleBg = s.LightDark(s.Hex("#f0ece4"), s.Hex("#25231f"))
	// codeBg backs inline code and code block headers.
	codeBg = s.LightDark(s.Hex("#f3f0e9"), s.Hex("#191815"))
	// soft tints wash a card or chip in its state color.
	accentSoft  = s.LightDark(s.RGBA(180, 84, 47, 0.10), s.RGBA(225, 134, 90, 0.15))
	warningSoft = s.LightDark(s.RGBA(166, 106, 18, 0.08), s.RGBA(225, 172, 75, 0.11))
	dangerSoft  = s.LightDark(s.RGBA(196, 67, 60, 0.08), s.RGBA(240, 129, 122, 0.11))
	successSoft = s.LightDark(s.RGBA(47, 138, 88, 0.10), s.RGBA(79, 194, 138, 0.13))
	// selectionBg is the quiet fill of a selected row or menu entry.
	selectionBg = s.LightDark(s.RGBA(180, 84, 47, 0.09), s.RGBA(225, 134, 90, 0.12))
	// shadows: the composer and menus float a little, dialogs more.
	shadowSmall  = s.LightDark(s.RGBA(30, 24, 16, 0.07), s.RGBA(0, 0, 0, 0.36))
	shadowMedium = s.LightDark(s.RGBA(30, 24, 16, 0.12), s.RGBA(0, 0, 0, 0.46))
	// emberGlow is the shadow under the welcome screen's mark.
	emberGlow = s.LightDark(s.RGBA(180, 84, 47, 0.24), s.RGBA(225, 134, 90, 0.20))
)

// brandGradient is the logo tile's fill: a warm corner to light.
var brandGradient = ui.LinearGradient{
	From:  s.LightDark(s.Hex("#cf6539"), s.Hex("#f09b70")),
	To:    s.LightDark(s.Hex("#9d4020"), s.Hex("#cc6232")),
	Angle: 145,
	Oklab: true,
}
