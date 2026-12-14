package main

import (
	"testing"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// TestEffortBars checks the meter's fill per effort.
func TestEffortBars(t *testing.T) {
	for effort, want := range map[string]int{
		"": 0, "low": 1, "medium": 2, "high": 3, "xhigh": 4, "max": 5, "bogus": 0,
	} {
		if got := effortBars(effort); got != want {
			t.Errorf("effortBars(%q) = %d, want %d", effort, got, want)
		}
	}
}

// TestEffortLabelDesc checks the names and the hint the pickers show.
func TestEffortLabelDesc(t *testing.T) {
	if got := effortLabel(""); got != "自动" {
		t.Errorf("effortLabel(\"\") = %q", got)
	}
	if got := effortLabel("high"); got != "high" {
		t.Errorf("effortLabel(high) = %q", got)
	}
	if got := effortLabel("weird"); got != "weird" {
		t.Errorf("effortLabel(weird) = %q", got)
	}
	if got := effortDesc("max"); got == "" {
		t.Error("effortDesc(max) is empty")
	}
	if got := effortDesc("nope"); got != "" {
		t.Errorf("effortDesc(nope) = %q", got)
	}
}

// TestModelGroups checks the grouping the model dialog lists by.
func TestModelGroups(t *testing.T) {
	groups := modelGroups([]string{
		"openai/gpt-5-codex", "anthropic/claude-sonnet-4", "plain-model",
		"anthropic/claude-opus-5", "openai/o3",
	})
	if len(groups) != 3 {
		t.Fatalf("got %d groups: %+v", len(groups), groups)
	}
	// Providerless models first, then providers alphabetical.
	if groups[0].Provider != "" || len(groups[0].Models) != 1 || groups[0].Models[0] != "plain-model" {
		t.Errorf("bare group wrong: %+v", groups[0])
	}
	if groups[1].Provider != "anthropic" || len(groups[1].Models) != 2 {
		t.Errorf("anthropic group wrong: %+v", groups[1])
	}
	if groups[2].Provider != "openai" || len(groups[2].Models) != 2 {
		t.Errorf("openai group wrong: %+v", groups[2])
	}
	// The groups keep the full "provider/model" names.
	if groups[1].Models[0] != "anthropic/claude-sonnet-4" {
		t.Errorf("group holds %q", groups[1].Models[0])
	}
	if !modelGroupsEqual(groups, modelGroups([]string{
		"openai/gpt-5-codex", "anthropic/claude-sonnet-4", "plain-model",
		"anthropic/claude-opus-5", "openai/o3",
	})) {
		t.Error("modelGroupsEqual rejected the same grouping")
	}
	if modelGroupsEqual(groups, modelGroups([]string{"openai/gpt-5-codex"})) {
		t.Error("modelGroupsEqual accepted a different grouping")
	}
}

// TestSettingsDialogFits renders the settings dialog at the window's
// smallest size and checks its panel and fields stay inside the window:
// the dialog used to lay its pane wider than the window, running the
// fields off the screen.
func TestSettingsDialogFits(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	a.models.Set([]string{"openai/gpt-5-codex", "anthropic/claude-sonnet-4"})
	var info Info
	info.Config.Text = `{"model": "anthropic/claude-sonnet-4", "effort": "high"}`
	a.loadSettings(&info)
	a.settingsAsk.Set(true)

	for _, size := range [][2]int{{880, 560}, {1200, 800}} {
		tt := ui.NewTester(a.view, float32(size[0]), float32(size[1]))
		tt.Frame()
		for _, label := range []string{"设置", "默认模型", "思考强度", "供应商", "保存"} {
			r, ok := tt.Find(label)
			if !ok {
				t.Errorf("%dx%d: settings dialog missing %q", size[0], size[1], label)
				continue
			}
			if r.X < -1 || r.Y < -1 || r.X+r.W > float32(size[0])+1 || r.Y+r.H > float32(size[1])+1 {
				t.Errorf("%dx%d: %q at %+v runs outside the window", size[0], size[1], label, r)
			}
		}
		if u := tt.Untracked(); len(u) > 0 {
			t.Errorf("signals read outside bindings at %v", u)
		}
	}
}

// TestFilterModelGroups checks the dialog's search: a provider match
// keeps the group whole, a model match keeps only the matching models.
func TestFilterModelGroups(t *testing.T) {
	groups := modelGroups([]string{
		"openai/gpt-5-codex", "anthropic/claude-sonnet-4", "anthropic/claude-opus-5",
	})
	if got := filterModelGroups(groups, ""); !modelGroupsEqual(got, groups) {
		t.Error("an empty query kept nothing")
	}
	got := filterModelGroups(groups, "GPT")
	if len(got) != 1 || len(got[0].Models) != 1 || got[0].Models[0] != "openai/gpt-5-codex" {
		t.Errorf("model match wrong: %+v", got)
	}
	got = filterModelGroups(groups, "anthropic")
	if len(got) != 1 || len(got[0].Models) != 2 {
		t.Errorf("provider match should keep the group whole: %+v", got)
	}
	if got := filterModelGroups(groups, "nothing-matches"); len(got) != 0 {
		t.Errorf("no match kept %+v", got)
	}
}

// TestProviderColor checks the provider dots are stable and spread.
func TestProviderColor(t *testing.T) {
	first := providerColor("anthropic")
	if providerColor("anthropic") != first {
		t.Error("providerColor is not stable")
	}
	seen := map[s.Color]bool{first: true}
	for _, name := range []string{"openai", "magpie", "airrouter", "deepseek", "x/y/z", "qwen"} {
		seen[providerColor(name)] = true
	}
	if len(seen) < 3 {
		t.Errorf("provider colors barely spread: %d distinct", len(seen))
	}
	if providerColor("") != s.Palette.TextMuted {
		t.Error("the empty provider has no dot color")
	}
}

// TestModelDialogFits checks the model dialog's rows stay inside the
// dialog, grouped and with the effort's meter and hint, and that its
// search narrows the list.
func TestModelDialogFits(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	a.models.Set([]string{"openai/gpt-5-codex", "anthropic/claude-sonnet-4"})
	a.modelChoice.Set("openai/gpt-5-codex")
	a.effortChoice.Set("high")
	a.modelAsk.Set(true)

	tt := ui.NewTester(a.view, 880, 560)
	tt.Frame()
	// The dialog panel is 640 wide, centered in 880: it spans 120..760.
	for _, label := range []string{"模型", "主模型", "思考强度", "子代理模型", "gpt-5-codex", "关闭", "✓"} {
		r, ok := tt.Find(label)
		if !ok {
			t.Errorf("model dialog missing %q", label)
			continue
		}
		if r.X < 119 || r.X+r.W > 761 || r.Y < -1 || r.Y+r.H > 561 {
			t.Errorf("%q at %+v runs outside the dialog", label, r)
		}
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
	// The search keeps only what matches. The group headers name the
	// providers, so they say which groups survived; the composer's model
	// chip behind the dialog also shows the chosen model, so check the
	// headers rather than a model name.
	a.modelFilter.Set("claude")
	tt.Frame()
	if tt.HasText("openai") {
		t.Error("the search kept a non-matching group")
	}
	if !tt.HasText("anthropic") || !tt.HasText("claude-sonnet-4") {
		t.Error("the search dropped a matching model")
	}
}
