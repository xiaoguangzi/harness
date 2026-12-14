package main

import (
	"slices"
	"sort"
	"strings"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// effortLevel is one reasoning effort, as the CLI's /effort names it:
// the value the server takes, the name the UI shows, and what it does.
type effortLevel struct {
	Value string
	Label string
	Desc  string
}

// effortLevels are the efforts the pickers offer, auto first.
var effortLevels = []effortLevel{
	{"", "自动", "跟随设置与 CLI 的默认强度"},
	{"low", "low", "最快响应，适合简单问答与小改动"},
	{"medium", "medium", "平衡速度与质量，适合日常任务"},
	{"high", "high", "深入思考，适合复杂推理与大改代码"},
	{"xhigh", "xhigh", "更深的推理，适合高难度任务"},
	{"max", "max", "最强推理，速度最慢，适合极难问题"},
}

// effortBars is how many of the meter's five bars the effort fills;
// auto fills none, so the meter reads as "no override".
func effortBars(effort string) int {
	switch effort {
	case "low":
		return 1
	case "medium":
		return 2
	case "high":
		return 3
	case "xhigh":
		return 4
	case "max":
		return 5
	}
	return 0
}

// effortDesc describes what an effort does, for the pickers' hint line.
func effortDesc(effort string) string {
	for _, l := range effortLevels {
		if l.Value == effort {
			return l.Desc
		}
	}
	return ""
}

// effortLabel names an effort, for the pills and buttons that show it.
func effortLabel(effort string) string {
	for _, l := range effortLevels {
		if l.Value == effort {
			return l.Label
		}
	}
	if effort == "" {
		return "自动"
	}
	return effort
}

// effortColors give each level its own color, so the meter reads as an
// intensity: calm green at low, the brand ember at high, hot red at max.
var effortColors = map[string]s.Color{
	"low":    s.LightDark(s.Hex("#10b981"), s.Hex("#34d399")),
	"medium": s.LightDark(s.Hex("#0ea5e9"), s.Hex("#38bdf8")),
	"high":   s.LightDark(s.Hex("#b4542f"), s.Hex("#e1865a")),
	"xhigh":  s.LightDark(s.Hex("#d98a0b"), s.Hex("#f5b942")),
	"max":    s.LightDark(s.Hex("#dc3b3b"), s.Hex("#f87171")),
}

// effortMeter draws the effort as a signal-strength meter: five bars,
// filled up to the level in the level's color, so the effort reads at a
// glance. current gives the effort; the bars redraw as it changes.
func effortMeter(current func() string) ui.Element {
	heights := []float32{4, 6, 8, 10, 12}
	return ui.Row().Style(s.Direction(s.Horizontal), s.Gap(2), s.Align(s.End)).Children(func() {
		for i, h := range heights {
			i, h := i, h
			ui.Box().Style(s.Width(3), s.Height(h), s.Radius(1.5), s.Dynamic(func() s.Attr {
				if i < effortBars(current()) {
					return s.Background(effortColors[current()])
				}
				return s.Background(s.Palette.Border)
			}))
		}
	})
}

// effortChips is the effort picker: a row of chips, each showing its
// meter and name, choosing the effort. The model dialog and the settings
// both pick effort through it.
func effortChips(current func() string, pick func(string)) ui.Element {
	return ui.Row().Style(s.Gap(6), s.Wrap(true)).Children(func() {
		for _, level := range effortLevels {
			level := level
			ui.Row().Style(chipStyle, s.Gap(6), s.Align(s.Center), s.Dynamic(func() s.Attr {
				if current() == level.Value {
					return chipSelStyle
				}
				return s.Of()
			})).OnClick(func() { pick(level.Value) }).Children(func() {
				effortMeter(func() string { return level.Value })
				ui.Text(level.Label).Style(s.FontSize(12), s.SingleLine(true))
			})
		}
	})
}

// modelGroup is the models of one provider, for the model dialog's list.
// Provider is "" for models that carry none.
type modelGroup struct {
	Provider string
	Models   []string
}

// modelGroups groups "provider/model" names by provider: providerless
// models first, then the providers alphabetical, the models as given.
func modelGroups(models []string) []modelGroup {
	var bare []string
	byProvider := map[string][]string{}
	var order []string
	for _, m := range models {
		provider := ""
		if i := strings.LastIndex(m, "/"); i >= 0 && i+1 < len(m) {
			provider = m[:i]
		}
		if provider == "" {
			bare = append(bare, m)
			continue
		}
		if _, ok := byProvider[provider]; !ok {
			order = append(order, provider)
		}
		byProvider[provider] = append(byProvider[provider], m)
	}
	sort.Strings(order)
	out := make([]modelGroup, 0, len(order)+1)
	if len(bare) > 0 {
		out = append(out, modelGroup{Models: bare})
	}
	for _, p := range order {
		out = append(out, modelGroup{Provider: p, Models: byProvider[p]})
	}
	return out
}

// modelGroupsEqual compares the groups by provider and models, so the
// dialog's list redraws only when the models come or go.
func modelGroupsEqual(a, b []modelGroup) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i].Provider != b[i].Provider || !slices.Equal(a[i].Models, b[i].Models) {
			return false
		}
	}
	return true
}

// filterModelGroups keeps the groups whose provider or models match the
// query, case-insensitively; a provider match keeps all of its models. An
// empty query keeps everything.
func filterModelGroups(groups []modelGroup, query string) []modelGroup {
	q := strings.ToLower(strings.TrimSpace(query))
	if q == "" {
		return groups
	}
	var out []modelGroup
	for _, g := range groups {
		if strings.Contains(strings.ToLower(g.Provider), q) {
			out = append(out, g)
			continue
		}
		var models []string
		for _, m := range g.Models {
			if strings.Contains(strings.ToLower(m), q) {
				models = append(models, m)
			}
		}
		if len(models) > 0 {
			out = append(out, modelGroup{Provider: g.Provider, Models: models})
		}
	}
	return out
}

// providerOf is the provider a "provider/model" name belongs to, "" for
// providerless names.
func providerOf(model string) string {
	if i := strings.LastIndex(model, "/"); i >= 0 && i+1 < len(model) {
		return model[:i]
	}
	return ""
}

// providerColors are the dots the model dialog and the settings give
// providers, so each reads as its own.
var providerColors = []s.Color{
	s.Hex("#c2603f"), s.Hex("#0ea5e9"), s.Hex("#10b981"), s.Hex("#f59e0b"),
	s.Hex("#ef4444"), s.Hex("#8b5cf6"), s.Hex("#ec4899"), s.Hex("#14b8a6"),
}

// providerColor is the provider's dot: a stable pick from the palette,
// by the name's hash.
func providerColor(name string) s.Color {
	if name == "" {
		return s.Palette.TextMuted
	}
	var h uint32 = 2166136261
	for _, c := range []byte(name) {
		h ^= uint32(c)
		h *= 16777619
	}
	return providerColors[int(h%uint32(len(providerColors)))]
}
