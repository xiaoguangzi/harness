package main

import (
	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// Harness's own look: warm paper in the day and neutral ink at night, with a
// single ember accent. The palettes start from the framework's defaults
// (which keeps the font size, focus ring and scrollbar metrics) and replace
// the colors. The app's surfaces have a quieter hierarchy than the
// framework tokens carry: the sidebar is only a shade from the canvas, cards
// sit a step above it, and the accent only fills what is truly active.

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
	dark.Background = s.Hex("#0d0d0c")
	dark.Surface = s.Hex("#1a1a18")
	dark.SurfaceHover = s.Hex("#242422")
	dark.SurfacePressed = s.Hex("#2f2f2c")
	dark.Border = s.Hex("#262623")
	dark.Text = s.Hex("#f3f1ec")
	dark.TextMuted = s.Hex("#9a968e")
	dark.Accent = s.Hex("#e1865a")
	dark.AccentHover = s.Hex("#ee9971")
	dark.AccentPressed = s.Hex("#ce7450")
	dark.AccentText = s.Hex("#1e120b")
	dark.InactiveAccent = s.Hex("#6b6861")
	dark.Danger = s.Hex("#f0817a")
	dark.Warning = s.Hex("#e1ac4b")
	dark.Success = s.Hex("#4fc28a")
	dark.Selection = s.RGBA(225, 134, 90, 0.28)
	dark.Focus = s.RGBA(225, 134, 90, 0.42)
	dark.Scrollbar = s.RGBA(255, 255, 255, 0.2)

	for _, t := range []*ui.Theme{&light, &dark} {
		t.Radius = 9
		t.ScrollbarWidth = 8
	}
	c.SetThemes(&light, &dark)
}

// The app's own palette, for surfaces and states the framework theme does
// not name. Pairs made with s.LightDark follow the window's appearance.
var (
	// sidebarBg is the sidebar's paper, barely a step from the canvas so
	// the split reads without a hard border.
	sidebarBg = s.LightDark(s.Hex("#f3f0ea"), s.Hex("#121211"))
	// sidebarHover is a row's background while hovered.
	sidebarHover = s.LightDark(s.Hex("#e8e3d9"), s.Hex("#1f1f1d"))
	// hairline is the quiet border of cards, chips and dividers.
	hairline = s.LightDark(s.Hex("#e7e3da"), s.Hex("#232321"))
	// bubbleBg is the user's message.
	bubbleBg = s.LightDark(s.Hex("#f0ece4"), s.Hex("#1f1f1d"))
	// codeBg backs inline code and code block headers.
	codeBg = s.LightDark(s.Hex("#f3f0e9"), s.Hex("#151514"))
	// soft tints wash a card or chip in its state color.
	accentSoft  = s.LightDark(s.RGBA(180, 84, 47, 0.10), s.RGBA(225, 134, 90, 0.11))
	warningSoft = s.LightDark(s.RGBA(166, 106, 18, 0.08), s.RGBA(225, 172, 75, 0.09))
	dangerSoft  = s.LightDark(s.RGBA(196, 67, 60, 0.08), s.RGBA(240, 129, 122, 0.09))
	successSoft = s.LightDark(s.RGBA(47, 138, 88, 0.10), s.RGBA(79, 194, 138, 0.10))
	// selectionBg is the quiet fill of a selected row or menu entry: the
	// accent tints it by day, a neutral lift in the dark.
	selectionBg = s.LightDark(s.RGBA(180, 84, 47, 0.09), s.RGBA(255, 255, 255, 0.07))
	// shadows: the composer and menus float a little, dialogs more.
	shadowSmall  = s.LightDark(s.RGBA(30, 24, 16, 0.07), s.RGBA(0, 0, 0, 0.28))
	shadowMedium = s.LightDark(s.RGBA(30, 24, 16, 0.12), s.RGBA(0, 0, 0, 0.38))
	// emberGlow is the shadow under the sidebar's mark.
	emberGlow = s.LightDark(s.RGBA(180, 84, 47, 0.24), s.RGBA(225, 134, 90, 0.14))
)

// brandGradient is the logo tile's fill: a warm corner to light.
var brandGradient = ui.LinearGradient{
	From:  s.LightDark(s.Hex("#cf6539"), s.Hex("#f09b70")),
	To:    s.LightDark(s.Hex("#9d4020"), s.Hex("#cc6232")),
	Angle: 145,
	Oklab: true,
}
