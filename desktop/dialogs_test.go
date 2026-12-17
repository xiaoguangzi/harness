package main

import (
	"testing"

	"github.com/egoist/mygo/ui"
)

// TestViewCompletionMenu renders the composer with a slash menu open, so
// the menu's rows and the composer's controls draw without a panic.
func TestViewCompletionMenu(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	a.models.Set([]string{"openai/gpt-5-codex"})
	a.draft.Set("/mo")

	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()

	if !tt.HasText("/model") {
		t.Errorf("slash menu missing; have %v", tt.Texts())
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
}

// TestViewDialogs renders the model dialog, the settings dialog and the
// generic list dialog, one at a time.
func TestViewDialogs(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	a.models.Set([]string{"openai/gpt-5-codex", "anthropic/claude-sonnet-4"})
	a.modelChoice.Set("openai/gpt-5-codex")
	a.effortChoice.Set("high")
	a.subagentChoice.Set("anthropic/claude-sonnet-4")

	// The model dialog: main model, effort and subagent sections, the
	// models grouped by provider, and the effort's description.
	a.modelAsk.Set(true)
	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()
	for _, want := range []string{"主模型", "思考强度", "子代理模型", "跟随主模型", "自动",
		"openai", "anthropic", "gpt-5-codex", "claude-sonnet-4", "深入思考，适合复杂推理与大改代码"} {
		if !tt.HasText(want) {
			t.Errorf("model dialog missing %q; have %v", want, tt.Texts())
		}
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
	a.modelAsk.Set(false)

	// The settings dialog: tabs and the models pane's fields.
	var info Info
	info.Config.Text = `{
		"model": "anthropic/claude-sonnet-4",
		"effort": "high",
		"providers": {
			"anthropic": {
				"protocol": "anthropic",
				"base_url": "https://api.anthropic.com",
				"models": {"claude-sonnet-4": {}}
			}
		},
		"mcpServers": {"exa": {"command": "npx"}},
		"enabledPlugins": {"fmt@team": true}
	}`
	a.loadSettings(&info)
	a.settingsAsk.Set(true)
	tt.Frame()
	for _, want := range []string{"模型配置", "MCP 服务", "插件", "技能", "Agents", "工具", "JSON", "默认模型", "供应商", "anthropic"} {
		if !tt.HasText(want) {
			t.Errorf("settings dialog missing %q; have %v", want, tt.Texts())
		}
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
	a.settingsAsk.Set(false)

	// The generic list dialog, as `/resume` and the other commands fill it.
	a.info.Set(&Info{Skills: []SkillInfo{{Name: "review", Description: "审查代码"}}})
	a.listTitle.Set("继续会话")
	a.listItems.Set([]dialogRow{{Label: "旧会话", Detail: "gpt-5-codex · 12 条消息"}})
	a.listAsk.Set(true)
	tt.Frame()
	for _, want := range []string{"继续会话", "旧会话", "gpt-5-codex", "搜索会话"} {
		if !tt.HasText(want) {
			t.Errorf("list dialog missing %q; have %v", want, tt.Texts())
		}
	}
	a.listItems.Set([]dialogRow{
		{ID: "one", Label: "旧会话", Detail: "gpt-5-codex"},
		{ID: "two", Label: "另一段对话", Detail: "claude-sonnet"},
	})
	a.resumeFilter.Set("GPT-5")
	tt.Frame()
	if !tt.HasText("旧会话") || tt.HasText("另一段对话") {
		t.Errorf("resume search did not filter rows: %v", tt.Texts())
	}
}

// TestViewHeaderDetails keeps model, effort and subagent visible in the compact header.
func TestViewHeaderDetails(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.selected.Set(1)
	a.status.Set(statusInfo{
		ID: 1, Title: "重构支付模块", Model: "openai/gpt-5-codex",
		Effort: "high", SubagentModel: "anthropic/claude-sonnet-4",
		Status: "idle", Mode: "default",
	})
	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()
	for _, want := range []string{"high", "子代理 claude-sonnet-4"} {
		if !tt.HasText(want) {
			t.Errorf("header missing %q; have %v", want, tt.Texts())
		}
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
}
