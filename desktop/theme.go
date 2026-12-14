package main

import (
	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// Harness's own look: the warm terracotta the web UI uses, on warm
// neutrals — paper-white in the day, warm charcoal at night — so the
// desktop app carries a color of its own instead of the system's blue.
// The palettes start from the framework's defaults (which keeps the
// font size, focus ring and scrollbar metrics) and replace the colors,
// with slightly rounder corners on top.

func applyBrandTheme(c *ui.Context) {
	light := *ui.LightTheme()
	light.Background = s.Hex("#fcfbf8")
	light.Surface = s.Hex("#ffffff")
	light.SurfaceHover = s.Hex("#f0eee9")
	light.SurfacePressed = s.Hex("#e8e4dc")
	light.Border = s.Hex("#e2ded5")
	light.Text = s.Hex("#211f1a")
	light.TextMuted = s.Hex("#6d675c")
	light.Accent = s.Hex("#aa4e33")
	light.AccentHover = s.Hex("#944129")
	light.AccentPressed = s.Hex("#813620")
	light.AccentText = s.Hex("#ffffff")
	light.InactiveAccent = s.Hex("#a89f92")
	light.Danger = s.Hex("#c9403a")
	light.Warning = s.Hex("#a8670f")
	light.Success = s.Hex("#2f8f5b")
	light.Selection = s.RGBA(194, 96, 63, 0.22)
	light.Focus = s.RGBA(194, 96, 63, 0.5)
	light.Scrollbar = s.RGBA(0, 0, 0, 0.26)

	dark := *ui.DarkTheme()
	dark.Background = s.Hex("#171614")
	dark.Surface = s.Hex("#201f1c")
	dark.SurfaceHover = s.Hex("#2a2823")
	dark.SurfacePressed = s.Hex("#34312b")
	dark.Border = s.Hex("#322f29")
	dark.Text = s.Hex("#ece9e2")
	dark.TextMuted = s.Hex("#9a948a")
	dark.Accent = s.Hex("#e0805c")
	dark.AccentHover = s.Hex("#ea9473")
	dark.AccentPressed = s.Hex("#d1704d")
	dark.AccentText = s.Hex("#20120c")
	dark.InactiveAccent = s.Hex("#6f6a61")
	dark.Danger = s.Hex("#ef7a72")
	dark.Warning = s.Hex("#e3ac3b")
	dark.Success = s.Hex("#4cc283")
	dark.Selection = s.RGBA(224, 128, 92, 0.3)
	dark.Focus = s.RGBA(224, 128, 92, 0.55)
	dark.Scrollbar = s.RGBA(255, 255, 255, 0.28)

	for _, t := range []*ui.Theme{&light, &dark} {
		t.Radius = 10
	}
	c.SetThemes(&light, &dark)
}
