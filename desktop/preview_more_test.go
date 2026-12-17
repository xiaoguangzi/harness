package main

import (
	"image/png"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

// TestDesktopPreviewMore renders the dialogs and the transcript cards that
// TestDesktopPreview does not reach, so the whole set of surfaces can be
// looked at together. Like that test it needs HARNESS_DESKTOP_PREVIEW_DIR
// and touches neither the server nor real history.
func TestDesktopPreviewMore(t *testing.T) {
	dir := os.Getenv("HARNESS_DESKTOP_PREVIEW_DIR")
	if dir == "" {
		t.Skip("set HARNESS_DESKTOP_PREVIEW_DIR to an existing output directory")
	}
	save := func(t *testing.T, tt *ui.Tester, name string) {
		t.Helper()
		f, err := os.Create(filepath.Join(dir, name+".png"))
		if err != nil {
			t.Fatal(err)
		}
		defer f.Close()
		if err := png.Encode(f, tt.Image()); err != nil {
			t.Fatal(err)
		}
	}

	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set("/Users/demo/code/payment-service")
	a.models.Set([]string{"anthropic/claude-sonnet-4", "openai/gpt-5-codex", "deepseek/deepseek-chat"})
	a.modelChoice.Set("anthropic/claude-sonnet-4")
	a.effortChoice.Set("high")
	a.subagentChoice.Set("")
	a.modeChoice.Set("default")
	tt := ui.NewTester(a.view, 1200, 760)
	tt.SetTitleBar(ui.TitleBar{Height: 36, Left: 76, Bottom: 30})

	// The model menu, with a provider list and the effort chips.
	a.modelAsk.Set(true)
	tt.Frame()
	save(t, tt, "model-dialog-light")
	tt.SetDark(true)
	save(t, tt, "model-dialog-dark")
	tt.SetDark(false)
	a.modelAsk.Set(false)

	// The settings dialog, models and plugins tabs.
	var info Info
	info.Config.Text = `{
		"model": "anthropic/claude-sonnet-4",
		"effort": "high",
		"subagent_model": "anthropic/claude-sonnet-4",
		"providers": {
			"anthropic": {
				"protocol": "anthropic",
				"base_url": "https://api.anthropic.com",
				"models": {"claude-sonnet-4": {}, "claude-opus-4": {}}
			},
			"openai": {
				"protocol": "openai-responses",
				"base_url": "https://api.openai.com/v1",
				"models": {"gpt-5-codex": {}}
			}
		},
		"mcpServers": {"exa": {"command": "npx", "args": ["-y", "exa-mcp-server"]}},
		"enabledPlugins": {"fmt@team": true}
	}`
	info.Config.Path = "~/.harness/settings.json"
	info.Config.DeepSeek = &DeepSeekState{APIKey: "sk-a…wxyz", Source: "settings"}
	info.MCP = []any{
		map[string]any{"name": "exa", "tools": []any{map[string]any{"name": "search"}, map[string]any{"name": "fetch"}}},
		map[string]any{"name": "github", "tools": []any{map[string]any{"name": "issues"}}},
	}
	info.Skills = []SkillInfo{
		{Name: "review", Description: "审查当前改动，指出风险和遗漏", Dir: ".harness/skills/review"},
		{Name: "release", Description: "整理发布说明", Dir: "~/.harness/skills/release"},
	}
	info.Agents = []AgentInfo{
		{Name: "explore", Description: "只读探索代码库并汇报", Permission: "只读", Model: "anthropic/claude-sonnet-4"},
		{Name: "general-purpose", Description: "执行一般任务", Permission: "读写"},
	}
	a.loadSettings(&info)
	a.settingsTools.Set([]ToolInfo{
		{Name: "bash", Description: "Run a shell command in the workspace"},
		{Name: "read", Description: "Read a file and track it for edit and write", ReadOnly: true},
		{Name: "edit", Description: "Replace a string in a file"},
		{Name: "web_fetch", Description: "Fetch a URL and return its text"},
	})
	a.pluginList.Set([]PluginInfo{
		{ID: "fmt@team", Enabled: true, Version: "1.2.0", Parts: []string{"2 个技能", "1 个命令"},
			Description: "格式化与提交信息建议"},
		{ID: "broken@team", Enabled: false, Error: "manifest.json 缺少 name"},
	})
	a.pluginMarkets.Set([]MarketplaceInfo{
		{Name: "team", Source: "github.com/acme/plugins", Personal: true, AutoUpdate: true},
		{Name: "claude-plugins-official", Source: "anthropics/claude-plugins-official", Builtin: true},
	})
	a.pluginAvailable.Set([]AvailableMarketplace{{
		Name: "team",
		Plugins: []AvailablePlugin{
			{ID: "lint@team", Name: "lint", Description: "在保存时运行项目 linter，并汇总问题", Version: "0.4.0", Category: "code"},
			{ID: "fmt@team", Name: "fmt", Description: "格式化与提交信息建议", Version: "1.2.0", Category: "code", Installed: true, Enabled: boolPtr(true)},
		},
	}})
	a.pluginAvailMarket.Set("team")
	a.settingsAsk.Set(true)
	for _, tab := range []struct {
		index int
		name  string
	}{
		{0, "settings-models"},
		{1, "settings-mcp"},
		{2, "settings-plugins"},
		{3, "settings-skills"},
		{4, "settings-agents"},
		{5, "settings-tools"},
		{6, "settings-deepseek"},
		{8, "settings-notifications"},
		{7, "settings-json"},
	} {
		a.settingsTab.Set(tab.index)
		tt.Frame()
		save(t, tt, tab.name+"-light")
		tt.SetDark(true)
		save(t, tt, tab.name+"-dark")
		tt.SetDark(false)
	}
	a.settingsAsk.Set(false)

	// The provider dialog with its model picker open, as 获取模型 shows it.
	a.openProviderDialog("anthropic")
	current := providerModelList(a.providerDlgModels.Get())
	a.resetProviderPickChecks(current)
	a.setProviderPick(current, []string{"claude-haiku-4", "claude-opus-4", "claude-sonnet-4"})
	a.providerPickQuery.Set("")
	a.providerPickErr.Set("")
	a.providerPickBusy.Set(false)
	a.providerPickAsk.Set(true)
	tt.Frame()
	save(t, tt, "provider-picker-light")
	tt.SetDark(true)
	save(t, tt, "provider-picker-dark")
	tt.SetDark(false)
	a.providerPickAsk.Set(false)
	a.providerAsk.Set(false)

	// The generic list dialog and the rewind dialog.
	a.openList("继续会话", []dialogRow{
		{Label: "检查支付模块的错误处理", Detail: "claude-sonnet-4 · 10 条消息 · 刚刚"},
		{Label: "完善本地开发文档", Detail: "gpt-5-codex · 5 条消息 · 昨天"},
	})
	tt.Frame()
	save(t, tt, "list-dialog-light")
	a.listAsk.Set(false)
	a.rewindAsk.Set(true)
	a.checkpoints.Set([]Checkpoint{
		{Message: 4, Prompt: "检查支付模块的错误处理", Time: time.Now().Unix() - 300, Files: 3},
		{Message: 2, Prompt: "帮我补充重试相关测试", Time: time.Now().Unix() - 900, Files: 1},
	})
	tt.Frame()
	save(t, tt, "rewind-dialog-light")
	a.rewindAsk.Set(false)

	// Transcript cards: permission, question, subagent, note, edit and write.
	a.tasks.Set([]TaskSummary{
		{ID: 1, Title: "检查支付模块的错误处理", Agent: "main", Model: "anthropic/claude-sonnet-4",
			Status: "waiting", Created: time.Now().Unix()},
	})
	a.selected.Set(1)
	a.status.Set(statusInfo{ID: 1, Title: "检查支付模块的错误处理", Model: "anthropic/claude-sonnet-4", Status: "waiting"})
	a.applyEvent(0, map[string]any{"type": "user", "text": "把重试策略抽出来，并补上测试。"})
	a.applyEvent(0, map[string]any{"type": "text", "text": "我先看现有的重试逻辑，然后开始改动。"})
	a.applyEvent(0, map[string]any{"type": "text_end"})
	a.applyEvent(0, map[string]any{"type": "permission", "id": 9, "tool": "bash",
		"input": map[string]any{"command": "cargo test"}, "reason": "运行 cargo test 会编译并执行整个测试套件。"})
	a.applyEvent(0, map[string]any{"type": "subagent", "id": "a1", "label": "探索支付流程",
		"tool": "grep", "input": map[string]any{"pattern": "pay"}})
	a.applyEvent(0, map[string]any{"type": "subagent_status", "id": "a1", "label": "探索支付流程",
		"agent_type": "explore", "model": "anthropic/claude-sonnet-4", "status": "running",
		"tool_calls": 4, "seconds": 12, "background": true, "last_call": "grep pay",
		"worktree": map[string]any{"branch": "harness/pay", "dir": "/tmp/harness-501/worktrees/demo-pay", "exists": true}})
	a.applyEvent(0, map[string]any{"type": "tool_call", "id": "q1", "name": "ask_user_question",
		"input": map[string]any{"question": "要保留旧接口吗？",
			"options": []any{
				map[string]any{"label": "保留", "description": "向后兼容，新增实现"},
				map[string]any{"label": "移除", "description": "直接替换，清理调用方"},
			}}})
	a.applyEvent(0, map[string]any{"type": "user_question", "id": 7, "request": map[string]any{
		"question": "要保留旧接口吗？",
		"options": []any{
			map[string]any{"label": "保留", "description": "向后兼容，新增实现"},
			map[string]any{"label": "移除", "description": "直接替换，清理调用方"},
		},
	}})
	a.applyEvent(0, map[string]any{"type": "tool_call", "id": "e1", "name": "edit",
		"input": map[string]any{"path": "/repo/src/pay.rs",
			"old_string": "fn pay() {\n    old_pay()\n}\n",
			"new_string": "fn pay() {\n    new_pay()\n}\n"}})
	a.applyEvent(0, map[string]any{"type": "tool_result", "id": "e1", "name": "edit",
		"content": "Edited /repo/src/pay.rs at line 1"})
	a.applyEvent(0, map[string]any{"type": "note", "text": "✻ 正在压缩会话…"})
	tt.Frame()
	save(t, tt, "cards-light")
	tt.SetDark(true)
	save(t, tt, "cards-dark")

	// A settings pane with a populated generic list dialog in dark mode is
	// redundant; make sure every fixture rendered without panics.
	if u := tt.Untracked(); len(u) > 0 {
		t.Fatalf("signals read outside bindings at %v", u)
	}
}

func boolPtr(b bool) *bool { return &b }
