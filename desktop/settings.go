package main

import (
	"context"
	"encoding/json"
	"fmt"
	"slices"
	"sort"
	"strconv"
	"strings"
	"time"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// settingsState holds the settings dialog's per-entry forms, by name. Only
// plugins keep an inline form — providers and MCP servers are configured
// through their dialogs, which write the settings doc directly.
type settingsState struct {
	plugins map[string]*pluginForm
}

func newSettingsState() *settingsState {
	return &settingsState{
		plugins: map[string]*pluginForm{},
	}
}

// pluginForm is one plugin's enabled state in the settings doc; the
// browser's own actions go through the server, this round-trips the doc's
// values on save.
type pluginForm struct {
	enabled *ui.Signal[bool]
}

// docEntry is one named object of the settings file, for the dialog's
// lists.
type docEntry struct {
	Name string
	Cfg  map[string]any
}

// statusItem is one MCP server's connection state.
type statusItem struct {
	Name   string
	Detail string
}

// docEntries lists a settings file's named objects, sorted by name.
func docEntries(doc map[string]any, key string) []docEntry {
	m := docMap(doc, key)
	out := make([]docEntry, 0, len(m))
	for _, name := range sortedKeys(m) {
		cfg, _ := m[name].(map[string]any)
		out = append(out, docEntry{Name: name, Cfg: cfg})
	}
	return out
}

// docEntriesEqual compares the lists by name, so the rows redraw only when
// the entries come or go, not when their configuration changes.
func docEntriesEqual(a, b []docEntry) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i].Name != b[i].Name {
			return false
		}
	}
	return true
}

// settingsTabJSON is the tab index of the raw JSON editor.
const settingsTabJSON = 7

// openSettings fetches the server's view of itself and opens the dialog.
func (a *app) openSettings() {
	cl := a.client()
	if cl == nil {
		a.toast("harness 服务尚未就绪")
		return
	}
	a.settingsErr.Set("")
	a.refreshPluginData()
	// The marketplace catalog is fetched once per run: the first fetch
	// clones the git catalogs.
	if !a.pluginCatalogFetched {
		a.pluginCatalogFetched = true
		a.refreshPluginCatalog()
	}
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		info, err := cl.info(ctx)
		if err != nil {
			a.toast(err.Error())
			return
		}
		a.post(func() {
			a.loadSettings(info)
			a.settingsAsk.Set(true)
		})
	}()
	go a.fetchSettingsTools()
}

func (a *app) fetchSettingsTools() {
	cl := a.client()
	if cl == nil {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	tools, err := cl.listTools(ctx)
	if err != nil {
		return
	}
	a.post(func() { a.settingsTools.Set(tools) })
}

// loadSettings parses the settings file into the dialog's state.
func (a *app) loadSettings(info *Info) {
	a.info.Set(info)
	text := info.Config.Text
	if strings.TrimSpace(text) == "" {
		text = "{}"
	}
	a.settingsText.Set(text)
	// A freshly loaded file invalidates whatever the provider and MCP
	// dialogs were editing.
	a.providerAsk.Set(false)
	a.mcpAsk.Set(false)
	a.pluginAsk.Set(false)
	var doc map[string]any
	if err := json.Unmarshal([]byte(text), &doc); err != nil {
		doc = map[string]any{}
		a.settingsErr.Set("settings.json 解析失败，可在 JSON 标签页里修正：" + err.Error())
	} else {
		a.settingsErr.Set("")
	}
	a.settingsDoc.Set(doc)
	a.applyDocToState(doc)
}

// applyDocToState points the global fields and the plugin forms at the
// settings file's current content. Providers and MCP servers have no forms:
// their dialogs read and write the doc directly.
func (a *app) applyDocToState(doc map[string]any) {
	a.settingsModel.Set(docString(doc, "model"))
	a.settingsSubagent.Set(docString(doc, "subagent_model"))
	a.settingsEffort.Set(docString(doc, "effort"))
	a.settingsAdvisor.Set(docString(doc, "advisor_model"))
	a.settingsDeepSeek.Set(docString(docMap(doc, "deepseek"), "api_key"))
	st := newSettingsState()
	for name, v := range docMap(doc, "enabledPlugins") {
		enabled, _ := v.(bool)
		st.plugins[name] = &pluginForm{enabled: ui.NewSignal(enabled)}
	}
	a.settingsState = st
}

// saveSettings writes the settings file through the server and updates
// what the app shows from it.
func (a *app) saveSettings(restart bool) {
	cl := a.client()
	if cl == nil {
		a.toast("harness 服务尚未就绪")
		return
	}
	a.settingsErr.Set("")
	text := ""
	if a.settingsTab.Get() == settingsTabJSON {
		// The JSON tab is the source while it is open.
		var doc map[string]any
		if err := json.Unmarshal([]byte(a.settingsText.Get()), &doc); err != nil {
			a.settingsErr.Set("JSON 有误：" + err.Error())
			return
		}
		text = a.settingsText.Get()
	} else {
		doc := a.settingsDoc.Get()
		if doc == nil {
			doc = map[string]any{}
		}
		if err := a.applyStateToDoc(doc); err != nil {
			a.settingsErr.Set(err.Error())
			return
		}
		a.settingsDoc.Set(doc)
		b, err := json.MarshalIndent(doc, "", "  ")
		if err != nil {
			a.settingsErr.Set(err.Error())
			return
		}
		text = string(b)
	}
	a.settingsBusy.Set(true)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
		defer cancel()
		reply, err := cl.saveConfig(ctx, text)
		a.post(func() { a.settingsBusy.Set(false) })
		if err != nil {
			a.post(func() { a.settingsErr.Set(err.Error()) })
			return
		}
		a.post(func() {
			a.applyInfo(&reply.Info)
			message := "设置已保存"
			if reply.RunningTasksKeptOldCfg > 0 {
				message = fmt.Sprintf("设置已保存；%d 个运行中的任务沿用旧配置", reply.RunningTasksKeptOldCfg)
			}
			a.settingsAsk.Set(false)
			a.toast(message)
		})
		if restart {
			a.post(func() {
				a.toast("正在重启 harness 服务…")
				a.restartBackend(a.workspace.Peek())
			})
		}
	}()
}

// applyStateToDoc writes the dialog's fields back into the settings file's
// content. Providers and mcpServers pass through untouched: their dialogs
// and the JSON tab write them into the doc directly.
func (a *app) applyStateToDoc(doc map[string]any) error {
	setDocString(doc, "model", a.settingsModel.Get())
	setDocString(doc, "subagent_model", a.settingsSubagent.Get())
	setDocString(doc, "effort", a.settingsEffort.Get())
	setDocString(doc, "advisor_model", a.settingsAdvisor.Get())

	// The DeepSeek key sits in its own section, apart from the providers.
	deepseek := docMap(doc, "deepseek")
	if deepseek == nil {
		deepseek = map[string]any{}
	}
	setDocString(deepseek, "api_key", a.settingsDeepSeek.Get())
	if len(deepseek) == 0 {
		delete(doc, "deepseek")
	} else {
		doc["deepseek"] = deepseek
	}

	plugins := map[string]any{}
	for name, plf := range a.settingsState.plugins {
		plugins[name] = plf.enabled.Get()
	}
	if len(plugins) == 0 {
		delete(doc, "enabledPlugins")
	} else {
		doc["enabledPlugins"] = plugins
	}
	return nil
}

// applyInfo points the app at a fresh /api/info reply.
func (a *app) applyInfo(info *Info) {
	a.info.Set(info)
	a.configErr.Set(info.Config.Error)
	a.configPath.Set(info.Config.Path)
	if active := info.Config.Active; active != nil {
		a.models.Set(active.Models)
	}
}

// openProviderDialog fills the provider dialog for a new provider, or for
// the named one when editing, and shows it.
func (a *app) openProviderDialog(edit string) {
	var cfg map[string]any
	if edit != "" {
		cfg = docMap(docMap(a.settingsDoc.Peek(), "providers"), edit)
	}
	protocol := "anthropic"
	if cfg != nil {
		protocol = docString(cfg, "protocol")
		if protocol == "" {
			protocol = "anthropic"
		}
	}
	a.providerEditName.Set(edit)
	a.providerDlgName.Set(edit)
	a.providerDlgProtocol.Set(protocol)
	if cfg != nil {
		a.providerDlgBaseURL.Set(docString(cfg, "base_url"))
		a.providerDlgAPIKey.Set(docString(cfg, "api_key"))
		a.providerDlgModels.Set(modelNames(docMap(cfg, "models")))
		a.providerDlgMaxTokens.Set(docNumber(cfg, "max_tokens"))
		a.providerDlgCtxWindow.Set(docNumber(cfg, "context_window"))
	} else {
		a.providerDlgBaseURL.Set("")
		a.providerDlgAPIKey.Set("")
		a.providerDlgModels.Set("")
		a.providerDlgMaxTokens.Set("")
		a.providerDlgCtxWindow.Set("")
	}
	a.providerDlgErr.Set("")
	a.providerDlgFetchErr.Set("")
	a.providerAsk.Set(true)
}

// saveProviderDialog validates the dialog's fields and writes the provider
// into the settings doc, adding it or — when the name changed — renaming
// the one being edited. The settings file itself is written by the
// dialog's 保存.
func (a *app) saveProviderDialog() {
	name := strings.TrimSpace(a.providerDlgName.Get())
	if name == "" {
		a.providerDlgErr.Set("请填写供应商名称")
		return
	}
	doc := a.settingsDoc.Get()
	if doc == nil {
		doc = map[string]any{}
	}
	providers := docMap(doc, "providers")
	if providers == nil {
		providers = map[string]any{}
	}
	editing := a.providerEditName.Get()
	// The old config, so the models the JSON tab configures per model
	// survive the round trip through the dialog.
	var old map[string]any
	if editing != "" {
		old = docMap(providers, editing)
		delete(providers, editing)
	}
	if _, ok := providers[name]; ok && name != editing {
		providers[editing] = old
		a.providerDlgErr.Set("供应商 " + name + " 已存在")
		return
	}
	cfg := map[string]any{}
	setDocString(cfg, "protocol", strings.TrimSpace(a.providerDlgProtocol.Get()))
	setDocString(cfg, "base_url", a.providerDlgBaseURL.Get())
	setDocString(cfg, "api_key", a.providerDlgAPIKey.Get())
	models := map[string]any{}
	if old != nil {
		models = docMap(old, "models")
		if models == nil {
			models = map[string]any{}
		}
	}
	listed := map[string]any{}
	for _, line := range strings.Split(a.providerDlgModels.Get(), "\n") {
		model := strings.TrimSpace(line)
		if model == "" {
			continue
		}
		// Keep what the model already configures, so the dialog does not
		// wipe per-model settings the JSON tab holds.
		if prev, ok := models[model]; ok {
			listed[model] = prev
		} else {
			listed[model] = map[string]any{}
		}
	}
	cfg["models"] = listed
	for key, sig := range map[string]*ui.Signal[string]{
		"max_tokens":     a.providerDlgMaxTokens,
		"context_window": a.providerDlgCtxWindow,
	} {
		text := strings.TrimSpace(sig.Get())
		if text == "" {
			continue
		}
		n, err := strconv.ParseInt(text, 10, 64)
		if err != nil {
			a.providerDlgErr.Set(fmt.Sprintf("%s 不是数字：%s", key, text))
			return
		}
		cfg[key] = n
	}
	providers[name] = cfg
	doc["providers"] = providers
	a.settingsDoc.Set(doc)
	a.providerAsk.Set(false)
}

// fetchDialogModels asks the provider in the dialog's fields for its model
// list, as the CLI's `harness provider sync` does, and merges what comes
// back into the dialog's models field.
func (a *app) fetchDialogModels() {
	baseURL := strings.TrimSpace(expandEnv(a.providerDlgBaseURL.Get()))
	if baseURL == "" {
		a.providerDlgFetchErr.Set("请先填写 Base URL")
		return
	}
	apiKey := strings.TrimSpace(expandEnv(a.providerDlgAPIKey.Get()))
	protocol := strings.TrimSpace(a.providerDlgProtocol.Get())
	a.providerDlgFetchErr.Set("")
	a.providerDlgFetching.Set(true)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		models, err := listProviderModels(ctx, protocol, baseURL, apiKey)
		a.post(func() {
			a.providerDlgFetching.Set(false)
			if err != nil {
				a.providerDlgFetchErr.Set(err.Error())
				return
			}
			a.providerDlgModels.Set(mergeModelLines(a.providerDlgModels.Get(), models))
			a.toast(fmt.Sprintf("获取到 %d 个模型", len(models)))
		})
	}()
}

// removeProvider drops a provider from the settings file.
func (a *app) removeProvider(name string) {
	doc := a.settingsDoc.Get()
	if doc == nil {
		return
	}
	providers := docMap(doc, "providers")
	delete(providers, name)
	if len(providers) == 0 {
		delete(doc, "providers")
	}
	a.settingsDoc.Set(doc)
}

// openMcpImport shows the MCP import dialog with empty fields.
func (a *app) openMcpImport() {
	a.mcpImportName.Set("")
	a.mcpImportText.Set("")
	a.mcpImportErr.Set("")
	a.mcpAsk.Set(true)
}

// importMcp parses the dialog's JSON and merges the servers it holds into
// the settings doc; same-named servers are replaced.
func (a *app) importMcp() {
	servers, err := parseMcpImport(a.mcpImportName.Get(), a.mcpImportText.Get())
	if err != nil {
		a.mcpImportErr.Set(err.Error())
		return
	}
	doc := a.settingsDoc.Get()
	if doc == nil {
		doc = map[string]any{}
	}
	mcp := docMap(doc, "mcpServers")
	if mcp == nil {
		mcp = map[string]any{}
	}
	for name, cfg := range servers {
		mcp[name] = cfg
	}
	doc["mcpServers"] = mcp
	a.settingsDoc.Set(doc)
	a.mcpAsk.Set(false)
	a.toast(fmt.Sprintf("导入了 %d 个 MCP 服务，重启 harness 服务后生效", len(servers)))
}

// removeMcp drops an MCP server from the settings file.
func (a *app) removeMcp(name string) {
	doc := a.settingsDoc.Get()
	if doc == nil {
		return
	}
	mcp := docMap(doc, "mcpServers")
	delete(mcp, name)
	if len(mcp) == 0 {
		delete(doc, "mcpServers")
	}
	a.settingsDoc.Set(doc)
}

// reloadSettingsDoc refreshes the settings dialog's doc from the server:
// the plugin browser's actions edit the settings file behind the dialog's
// back, and its doc must not write them back stale.
func (a *app) reloadSettingsDoc() {
	cl := a.client()
	if cl == nil {
		return
	}
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		info, err := cl.info(ctx)
		if err != nil {
			return
		}
		a.post(func() { a.loadSettings(info) })
	}()
}

// onSettingsJsonChange re-parses the JSON tab as the user types, so the
// form tabs and the save always agree with what the tab shows.
func (a *app) onSettingsJsonChange() {
	var doc map[string]any
	if err := json.Unmarshal([]byte(a.settingsText.Get()), &doc); err != nil {
		a.settingsErr.Set("JSON 有误：" + err.Error())
		return
	}
	a.settingsErr.Set("")
	a.settingsDoc.Set(doc)
	a.applyDocToState(doc)
}

// settingsDialog is the app's settings: what the browser console's
// Models and Agents/Skills/MCP pages show, editable here.
func (a *app) settingsDialog() {
	ui.Dialog(a.settingsAsk, func(panel ui.Element) {
		// The panel fills the window up to a cap, so the panes' fields
		// stay inside the dialog however the window is sized.
		panel.Style(s.Width(s.Fill), s.Height(s.Fill), s.MaxWidth(920), s.MaxHeight(700),
			dialogPanelStyle)
		panel.Children(func() { a.settingsPane() })
	})
}

func (a *app) settingsPane() {
	ui.Column().Style(s.Width(s.Fill), s.Height(s.Fill), s.Gap(8)).Children(func() {
		ui.Row().Style(s.Gap(10), s.Align(s.Center)).Children(func() {
			ui.Row().Style(iconBadgeStyle).Children(func() {
				ui.Icon(iconSettings).Style(s.Width(16), s.Height(16), s.TextColor(s.Palette.Accent))
			})
			ui.Column().Style(s.Grow(1), s.Gap(1), s.MinWidth(0)).Children(func() {
				ui.Text("设置").Style(s.FontSize(17), s.FontWeight(s.Semibold))
				ui.Text(func() string { return a.configPath.Get() }).
					Style(tinyStyle, s.SingleLine(true), s.MinWidth(0)).TooltipTruncated()
			})
			ui.Button("关闭").Style(s.FontSize(12), pickerStyle).OnClick(func() { a.settingsAsk.Set(false) })
		})
		ui.Tabs(a.settingsTab, "模型配置", "MCP 服务", "插件", "技能", "Agents", "工具", "DeepSeek", "JSON")
		ui.TabPanels(a.settingsTab,
			a.settingsModelsPane, a.settingsMcpPane, a.settingsPluginsPane,
			a.settingsSkillsPane, a.settingsAgentsPane, a.settingsToolsPane,
			a.settingsDeepSeekPane, a.settingsJsonPane,
		)
		ui.Show(func() bool { return a.settingsErr.Get() != "" }, func() {
			ui.Text(func() string { return a.settingsErr.Get() }).Style(smallStyle, s.TextColor(s.Palette.Danger))
		})
		ui.Row().Style(s.Gap(8), s.Justify(s.End)).Children(func() {
			ui.Show(func() bool { return a.settingsBusy.Get() }, func() { ui.Spinner() })
			ui.Button("保存并重启服务").Style(s.FontSize(12), pickerStyle).
				Tooltip("保存后重启 harness 服务，让 MCP 等改动生效").
				Disabled(func() bool { return a.settingsBusy.Get() }).
				OnClick(func() { a.saveSettings(true) })
			ui.PrimaryButton("保存").Style(s.FontSize(12)).
				Disabled(func() bool { return a.settingsBusy.Get() }).
				OnClick(func() { a.saveSettings(false) })
		})
	})
}

// providerDialog configures one provider in a modal: 添加供应商 opens it
// empty, a card's 编辑 opens it with the provider's current configuration.
func (a *app) providerDialog() {
	ui.Dialog(a.providerAsk, func(panel ui.Element) {
		panel.Style(s.Width(560), s.MaxWidth(600), dialogPanelStyle)
		panel.Children(func() { a.providerDialogPane() })
	})
}

func (a *app) providerDialogPane() {
	ui.Column().Style(s.Width(s.Fill), s.Gap(10)).Children(func() {
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.Text(func() string {
				if a.providerEditName.Get() != "" {
					return "编辑供应商"
				}
				return "添加供应商"
			}).Style(s.FontSize(16), s.FontWeight(s.Semibold), s.Grow(1))
			ui.Button("关闭").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.providerAsk.Set(false) })
		})
		a.dialogField("名称", a.providerDlgName, "如 anthropic；模型写作 名称/模型", false)
		ui.Column().Style(s.Gap(3)).Children(func() {
			ui.Text("协议").Style(smallStyle)
			ui.Select(a.providerDlgProtocol, []string{"anthropic", "openai-responses"}).Style(s.FontSize(12))
		})
		a.dialogField("Base URL", a.providerDlgBaseURL, "https://api.example.com", false)
		a.dialogField("API Key", a.providerDlgAPIKey, "留空则不改；支持 ${ENV_VAR}", true)
		ui.Column().Style(s.Gap(3)).Children(func() {
			ui.Row().Style(s.Gap(6), s.Align(s.Center)).Children(func() {
				ui.Text("模型（每行一个）").Style(smallStyle)
				ui.Button("获取模型").Style(s.FontSize(12), pickerStyle).
					Tooltip("从供应商的 /v1/models 拉取模型列表，合并进下面的列表").
					Disabled(func() bool { return a.providerDlgFetching.Get() }).
					OnClick(a.fetchDialogModels)
				ui.Show(func() bool { return a.providerDlgFetching.Get() }, func() { ui.Spinner() })
			})
			ui.TextArea(a.providerDlgModels).Lines(3, 8).Placeholder("claude-opus-5\nclaude-sonnet-4").
				Style(s.FontSize(12), s.Font("monospace"))
			ui.Show(func() bool { return a.providerDlgFetchErr.Get() != "" }, func() {
				ui.Text(func() string { return a.providerDlgFetchErr.Get() }).
					Style(tinyStyle, s.TextColor(s.Palette.Danger))
			})
		})
		ui.Row().Style(s.Gap(6), s.Align(s.Center)).Children(func() {
			ui.Text("max_tokens").Style(tinyStyle)
			ui.TextInput(a.providerDlgMaxTokens).Style(s.FontSize(12), s.Width(90))
			ui.Text("context_window").Style(tinyStyle)
			ui.TextInput(a.providerDlgCtxWindow).Style(s.FontSize(12), s.Width(90))
		})
		ui.Show(func() bool { return a.providerDlgErr.Get() != "" }, func() {
			ui.Text(func() string { return a.providerDlgErr.Get() }).
				Style(smallStyle, s.TextColor(s.Palette.Danger))
		})
		ui.Row().Style(s.Gap(8), s.Justify(s.End)).Children(func() {
			ui.Button("取消").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.providerAsk.Set(false) })
			ui.PrimaryButton("确定").Style(s.FontSize(12)).OnClick(a.saveProviderDialog)
		})
	})
}

// dialogField is one labelled text input of the provider dialog.
func (a *app) dialogField(label string, value *ui.Signal[string], hint string, password bool) {
	ui.Column().Style(s.Gap(3)).Children(func() {
		ui.Text(label).Style(smallStyle)
		ui.TextInput(value).Placeholder(hint).Password(password).Style(s.FontSize(12))
	})
}

// mcpAddDialog adds one MCP server from fields, as Codex desktop's
// Settings → MCP servers → Add server does: a stdio server's command with
// its args and env, or an http server's url with its headers. The JSON
// import stays for whole configs.
func (a *app) mcpAddDialog() {
	ui.Dialog(a.mcpAddAsk, func(panel ui.Element) {
		panel.Style(s.Width(560), s.MaxWidth(600), s.MaxHeight(700), dialogPanelStyle)
		panel.Children(func() { a.mcpAddPane() })
	})
}

func (a *app) mcpAddPane() {
	ui.Column().Style(s.Grow(1), s.MinHeight(0), s.Gap(10)).Children(func() {
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.Text("添加 MCP 服务").Style(s.FontSize(16), s.FontWeight(s.Semibold), s.Grow(1))
			ui.Button("关闭").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.mcpAddAsk.Set(false) })
		})
		ui.Column().Style(s.Gap(3)).Children(func() {
			ui.Text("服务名称").Style(smallStyle)
			ui.TextInput(a.mcpAddName).Placeholder("如 exa").Style(s.FontSize(12))
		})
		ui.Column().Style(s.Gap(3)).Children(func() {
			ui.Text("类型").Style(smallStyle)
			ui.Select(a.mcpAddKind, []string{"stdio", "http"}).Style(s.FontSize(12))
		})
		ui.Show(func() bool { return a.mcpAddKind.Get() == "stdio" }, func() {
			ui.Column().Style(s.Gap(8)).Children(func() {
				ui.Column().Style(s.Gap(3)).Children(func() {
					ui.Text("启动命令").Style(smallStyle)
					ui.TextInput(a.mcpAddCommand).Placeholder("npx").Style(s.FontSize(12), s.Font("monospace"))
				})
				ui.Column().Style(s.Gap(3)).Children(func() {
					ui.Text("参数（每行一个）").Style(smallStyle)
					ui.TextArea(a.mcpAddArgs).Lines(3, 6).Placeholder("-y\nexa-mcp-server").
						Style(s.FontSize(12), s.Font("monospace"))
				})
				ui.Column().Style(s.Gap(3)).Children(func() {
					ui.Text("环境变量（每行 KEY=value，可选）").Style(smallStyle)
					ui.TextArea(a.mcpAddEnv).Lines(2, 5).Placeholder("API_KEY=...").
						Style(s.FontSize(12), s.Font("monospace"))
				})
			})
		})
		ui.Show(func() bool { return a.mcpAddKind.Get() == "http" }, func() {
			ui.Column().Style(s.Gap(8)).Children(func() {
				ui.Column().Style(s.Gap(3)).Children(func() {
					ui.Text("服务 URL").Style(smallStyle)
					ui.TextInput(a.mcpAddURL).Placeholder("https://mcp.example.com").Style(s.FontSize(12), s.Font("monospace"))
				})
				ui.Column().Style(s.Gap(3)).Children(func() {
					ui.Text("请求头（每行 Key: value，可选）").Style(smallStyle)
					ui.TextArea(a.mcpAddHeaders).Lines(2, 5).Placeholder("Authorization: Bearer ...").
						Style(s.FontSize(12), s.Font("monospace"))
				})
			})
		})
		ui.Show(func() bool { return a.mcpAddErr.Get() != "" }, func() {
			ui.Text(func() string { return a.mcpAddErr.Get() }).
				Style(smallStyle, s.TextColor(s.Palette.Danger))
		})
		ui.Box().Style(s.Grow(1))
		ui.Row().Style(s.Gap(8), s.Justify(s.End)).Children(func() {
			ui.Button("取消").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.mcpAddAsk.Set(false) })
			ui.PrimaryButton("添加").Style(s.FontSize(12)).OnClick(a.addMcpForm)
		})
	})
}

// openMcpAdd shows the MCP add dialog with empty fields.
func (a *app) openMcpAdd() {
	a.mcpAddName.Set("")
	a.mcpAddKind.Set("stdio")
	a.mcpAddCommand.Set("")
	a.mcpAddArgs.Set("")
	a.mcpAddEnv.Set("")
	a.mcpAddURL.Set("")
	a.mcpAddHeaders.Set("")
	a.mcpAddErr.Set("")
	a.mcpAddAsk.Set(true)
}

// addMcpForm builds the dialog's fields into one server's config and merges
// it into the settings doc; the file is written by the dialog's 保存, and
// the server picks it up on its restart.
func (a *app) addMcpForm() {
	cfg, err := parseMcpForm(
		a.mcpAddName.Get(), a.mcpAddKind.Get(),
		a.mcpAddCommand.Get(), a.mcpAddArgs.Get(), a.mcpAddEnv.Get(),
		a.mcpAddURL.Get(), a.mcpAddHeaders.Get(),
	)
	if err != nil {
		a.mcpAddErr.Set(err.Error())
		return
	}
	name := strings.TrimSpace(a.mcpAddName.Get())
	doc := a.settingsDoc.Get()
	if doc == nil {
		doc = map[string]any{}
	}
	mcp := docMap(doc, "mcpServers")
	if mcp == nil {
		mcp = map[string]any{}
	}
	mcp[name] = cfg
	doc["mcpServers"] = mcp
	a.settingsDoc.Set(doc)
	a.mcpAddAsk.Set(false)
	a.toast(fmt.Sprintf("已把 %s 加入设置，保存并重启 harness 服务后生效", name))
}

// mcpImportDialog imports MCP servers from pasted JSON: a
// {"mcpServers": {...}} wrapper or a bare {name: config} map; a single
// server's config takes the dialog's name field.
func (a *app) mcpImportDialog() {
	ui.Dialog(a.mcpAsk, func(panel ui.Element) {
		panel.Style(s.Width(560), s.MaxWidth(600), dialogPanelStyle)
		panel.Children(func() { a.mcpImportPane() })
	})
}

func (a *app) mcpImportPane() {
	ui.Column().Style(s.Width(s.Fill), s.Gap(10)).Children(func() {
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.Text("导入 MCP 服务").Style(s.FontSize(16), s.FontWeight(s.Semibold), s.Grow(1))
			ui.Button("关闭").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.mcpAsk.Set(false) })
		})
		ui.Text("粘贴 mcpServers 的 JSON，如 {\"exa\": {\"command\": \"npx\", \"args\": [...]}}；同名服务会覆盖。").Style(smallStyle)
		ui.Column().Style(s.Gap(3)).Children(func() {
			ui.Text("服务名称（可选）").Style(smallStyle)
			ui.TextInput(a.mcpImportName).
				Placeholder("JSON 只是单个服务的配置（没有名称）时填这个").Style(s.FontSize(12))
		})
		ui.TextArea(a.mcpImportText).Lines(8, 14).
			Placeholder("{\n  \"exa\": {\"command\": \"npx\", \"args\": [\"-y\", \"exa-mcp-server\"]}\n}").
			Style(s.FontSize(12), s.Font("monospace"))
		ui.Show(func() bool { return a.mcpImportErr.Get() != "" }, func() {
			ui.Text(func() string { return a.mcpImportErr.Get() }).
				Style(smallStyle, s.TextColor(s.Palette.Danger))
		})
		ui.Row().Style(s.Gap(8), s.Justify(s.End)).Children(func() {
			ui.Button("取消").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.mcpAsk.Set(false) })
			ui.PrimaryButton("导入").Style(s.FontSize(12)).OnClick(a.importMcp)
		})
	})
}

// settingsModelsPane edits the default model, the effort, the advisor and
// the providers, as the browser console's Models page does.
func (a *app) settingsModelsPane() {
	// The add row stays outside the scroll view: inside it, one provider's
	// card already pushes the row past the viewport's bottom, where the
	// scroll view clips it to no size and clicks reach nothing.
	ui.Column().Style(s.Grow(1), s.MinHeight(0), s.Gap(6)).Children(func() {
		ui.ScrollView().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
			ui.Column().Style(s.Gap(10), s.Padding(2, 2, 10, 2)).Children(func() {
				a.settingsField("默认模型", a.settingsModel, "provider/model，或留空用内置默认")
				a.settingsField("子代理模型", a.settingsSubagent, "留空跟随配置或主模型")
				ui.Column().Style(s.Gap(4)).Children(func() {
					ui.Text("思考强度").Style(smallStyle)
					effortChips(a.settingsEffort.Get, a.settingsEffort.Set)
					ui.Text(func() string { return effortDesc(a.settingsEffort.Get()) }).Style(tinyStyle)
				})
				a.settingsField("顾问模型", a.settingsAdvisor, "留空不用顾问模型")
				ui.Box().Style(dividerStyle)
				ui.Text("供应商").Style(sectionStyle, s.Padding(0))
				ui.For(a.providerItems, func(e docEntry) string { return e.Name }, func(e docEntry) {
					a.providerCard(e)
				})
			})
		})
		ui.Row().Style(s.Gap(6), s.Align(s.Center)).Children(func() {
			ui.Button("添加供应商").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.openProviderDialog("") })
		})
	})
}

// providerCard is one provider's summary row: its name and a line of what
// it is configured as. Editing happens in the provider dialog, which the
// card's 编辑 opens.
func (a *app) providerCard(e docEntry) {
	name := e.Name
	ui.Column().Style(cardStyle).Children(func() {
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.Box().Style(providerDotStyle, s.Background(providerColor(name)))
			ui.Text(name).Style(boldStyle, s.FontSize(13), s.SingleLine(true))
			ui.Box().Style(s.Grow(1))
			ui.Button("编辑").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.openProviderDialog(name) })
			ui.Button("移除").Style(s.FontSize(12), pickerStyle, s.TextColor(s.Palette.Danger)).
				OnClick(func() { a.removeProvider(name) })
		})
		ui.Text(providerSummary(e)).Style(tinyStyle, s.SingleLine(true))
	})
}

// providerSummary is the one-line description a provider card shows: the
// protocol, the base URL and how many models it lists.
func providerSummary(e docEntry) string {
	protocol := docString(e.Cfg, "protocol")
	if protocol == "" {
		protocol = "anthropic"
	}
	parts := []string{protocol}
	if base := docString(e.Cfg, "base_url"); base != "" {
		parts = append(parts, truncate(base, 48))
	} else {
		parts = append(parts, "未填 Base URL")
	}
	if n := len(docMap(e.Cfg, "models")); n > 0 {
		parts = append(parts, fmt.Sprintf("%d 个模型", n))
	}
	return strings.Join(parts, " · ")
}

// settingsField is one labelled model field: free text, as the settings
// file holds any "provider/model", with the server's models suggested as
// it is typed.
func (a *app) settingsField(label string, value *ui.Signal[string], hint string) {
	ui.Column().Style(s.Gap(3), s.MaxWidth(560)).Children(func() {
		ui.Text(label).Style(smallStyle)
		ui.Autocomplete(value, a.modelOptionsFor(value)).Placeholder(hint).Style(s.FontSize(12))
	})
}

// modelOptionsFor lists the models a settings model field suggests: the
// server's, plus what the field already holds, so it stays selectable.
func (a *app) modelOptionsFor(current *ui.Signal[string]) func() []string {
	return func() []string {
		out := slices.Clone(a.models.Get())
		if v := strings.TrimSpace(current.Get()); v != "" && !slices.Contains(out, v) {
			out = append(out, v)
		}
		sort.Strings(out)
		return out
	}
}

// settingsMcpPane lists the MCP servers in the settings file and shows
// what the server connected to. Servers come and go as JSON: the import
// dialog takes a pasted mcpServers JSON, and the JSON tab edits the rest.
func (a *app) settingsMcpPane() {
	ui.Column().Style(s.Grow(1), s.MinHeight(0), s.Gap(6)).Children(func() {
		ui.ScrollView().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
			ui.Column().Style(s.Gap(10), s.Padding(2, 2, 10, 2)).Children(func() {
				ui.Text("MCP 服务保存在 settings.json 的 mcpServers 里；改动在重启 harness 服务后生效。").Style(smallStyle)
				ui.Text("已连接").Style(sectionStyle, s.Padding(0))
				ui.For(a.mcpStatus, func(it statusItem) string { return it.Name }, func(it statusItem) {
					ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
						ui.Text(it.Name).Style(s.FontSize(12), s.Grow(1), s.SingleLine(true))
						ui.Text(it.Detail).Style(tinyStyle)
					})
				})
				ui.Show(func() bool { return len(a.mcpStatus.Get()) == 0 }, func() {
					ui.Text("这个会话还没有连接 MCP 服务").Style(smallStyle)
				})
				ui.Box().Style(dividerStyle)
				ui.Text("配置").Style(sectionStyle, s.Padding(0))
				ui.For(a.mcpItems, func(e docEntry) string { return e.Name }, func(e docEntry) {
					name := e.Name
					ui.Row().Style(s.Gap(8), s.Align(s.Center), s.MinWidth(0)).Children(func() {
						ui.Text(name).Style(smallStyle, s.Font("monospace"), s.SingleLine(true))
						ui.Text(mcpSummary(e)).Style(tinyStyle, s.Grow(1), s.SingleLine(true))
						ui.Button("移除").Style(s.FontSize(12), pickerStyle, s.TextColor(s.Palette.Danger)).
							OnClick(func() { a.removeMcp(name) })
					})
				})
				ui.Show(func() bool { return len(a.mcpItems.Get()) == 0 }, func() {
					ui.Text("还没有配置 MCP 服务").Style(smallStyle)
				})
				ui.Text("环境变量、headers 等完整字段请在 JSON 标签页里编辑。").Style(tinyStyle)
			})
		})
		ui.Row().Style(s.Gap(6), s.Align(s.Center)).Children(func() {
			ui.Button("添加 MCP 服务").Style(s.FontSize(12), pickerStyle).
				OnClick(a.openMcpAdd)
			ui.Button("导入 JSON").Style(s.FontSize(12), pickerStyle).
				OnClick(a.openMcpImport)
		})
	})
}

// mcpSummary is the one-line description an MCP server row shows: its
// command or URL, whichever the config holds.
func mcpSummary(e docEntry) string {
	if cmd := docString(e.Cfg, "command"); cmd != "" {
		return truncate(cmd, 80)
	}
	if url := docString(e.Cfg, "url"); url != "" {
		return truncate(url, 80)
	}
	return ""
}

// settingsSkillsPane lists the skills, as the console's env page does.
func (a *app) settingsSkillsPane() {
	ui.ScrollView().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
		ui.Column().Style(s.Gap(6), s.Padding(2, 2, 10, 2)).Children(func() {
			ui.Text("技能是技能目录下的 SKILL.md；在对话里用 /名称 调用。要增删技能，编辑对应目录。").Style(smallStyle)
			ui.For(a.skillItems, func(sk SkillInfo) string { return sk.Name }, func(sk SkillInfo) {
				ui.Row().Style(s.Gap(8), s.Align(s.Center), s.MinWidth(0)).Children(func() {
					ui.Text("/"+sk.Name).Style(smallStyle, s.Font("monospace"), s.Width(160), s.SingleLine(true))
					ui.Column().Style(s.Grow(1), s.MinWidth(0)).Children(func() {
						ui.Text(sk.Description).Style(tinyStyle, s.SingleLine(true))
						ui.Text(sk.Dir).Style(tinyStyle, s.SingleLine(true))
					})
				})
			})
			ui.Show(func() bool { return len(a.skillItems.Get()) == 0 }, func() {
				ui.Text("没有可用的技能").Style(smallStyle)
			})
		})
	})
}

// settingsAgentsPane lists the agent types, as the console's env page does.
func (a *app) settingsAgentsPane() {
	ui.ScrollView().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
		ui.Column().Style(s.Gap(6), s.Padding(2, 2, 10, 2)).Children(func() {
			ui.Text("Agent 是 .harness/agents 或 .claude/agents 目录下的定义文件；要增删 Agent，编辑对应目录。").Style(smallStyle)
			ui.For(a.agentItems, func(ag AgentInfo) string { return ag.Name }, func(ag AgentInfo) {
				ui.Row().Style(s.Gap(8), s.Align(s.Center), s.MinWidth(0)).Children(func() {
					ui.Text(ag.Name).Style(smallStyle, s.Font("monospace"), s.Width(160), s.SingleLine(true))
					ui.Column().Style(s.Grow(1), s.MinWidth(0)).Children(func() {
						ui.Text(ag.Description).Style(tinyStyle, s.SingleLine(true))
						detail := ag.Permission
						if ag.Model != "" {
							detail += " · " + shortModel(ag.Model)
						}
						ui.Text(detail).Style(tinyStyle, s.SingleLine(true))
					})
				})
			})
			ui.Show(func() bool { return len(a.agentItems.Get()) == 0 }, func() {
				ui.Text("没有定义的 Agent").Style(smallStyle)
			})
		})
	})
}

// settingsToolsPane lists the tools the server exposes, as `/tools` does.
func (a *app) settingsToolsPane() {
	ui.ScrollView().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
		ui.Column().Style(s.Gap(6), s.Padding(2, 2, 10, 2)).Children(func() {
			ui.Show(func() bool { return len(a.settingsTools.Get()) == 0 }, func() {
				ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
					ui.Spinner()
					ui.Text("正在读取工具列表…").Style(smallStyle)
				})
			})
			ui.For(a.settingsTools, func(t ToolInfo) string { return t.Name }, func(t ToolInfo) {
				ui.Row().Style(s.Gap(8), s.Align(s.Center), s.MinWidth(0)).Children(func() {
					ui.Text(t.Name).Style(smallStyle, s.Font("monospace"), s.Width(160), s.SingleLine(true))
					ui.Text(truncate(t.Description, 90)).Style(tinyStyle, s.Grow(1), s.SingleLine(true))
					ui.Show(func() bool { return t.ReadOnly }, func() {
						ui.Text("只读").Style(tinyStyle)
					})
				})
			})
		})
	})
}

// settingsDeepSeekPane holds the key the deepseek_search and
// deepseek_fetch tools run with. It is not one of the model's providers,
// so it gets a tab of its own instead of a field in 模型配置.
func (a *app) settingsDeepSeekPane() {
	ui.ScrollView().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
		ui.Column().Style(s.Gap(10), s.Padding(2, 2, 10, 2)).Children(func() {
			ui.Text("deepseek_search 和 deepseek_fetch 用的 API Key，保存在 settings.json 的 deepseek.api_key 里，与模型供应商无关；密钥不会进入模型执行的 shell 命令。").Style(smallStyle)
			a.dialogField("DeepSeek API Key", a.settingsDeepSeek, "留空则用环境里的 DEEPSEEK_API_KEY；支持 ${ENV_VAR}", true)
			ui.Text(func() string { return a.deepSeekStatus() }).Style(tinyStyle)
		})
	})
}

// deepSeekStatus says which key the server is running with now, as it
// reported it: the settings file's, the environment's, or none.
func (a *app) deepSeekStatus() string {
	info := a.info.Peek()
	if info == nil {
		return ""
	}
	state := info.Config.DeepSeek
	if state == nil {
		return "当前没有可用的 Key：填上面的字段，或在环境里设置 DEEPSEEK_API_KEY。"
	}
	switch state.Source {
	case "settings":
		return "当前生效：" + state.APIKey + "（来自 settings.json）"
	case "environment":
		return "当前生效：" + state.APIKey + "（来自环境变量 DEEPSEEK_API_KEY）"
	}
	return "当前生效：" + state.APIKey
}

// settingsJsonPane edits the whole settings file as JSON.
func (a *app) settingsJsonPane() {
	ui.Column().Style(s.Grow(1), s.MinHeight(0), s.Gap(4)).Children(func() {
		ui.Text("直接编辑 settings.json（保存时整个文件写回）。MCP、沙箱等改动需重启服务生效。").Style(smallStyle)
		ui.TextArea(a.settingsText).Lines(12, 40).
			Placeholder("{}").
			OnChange(a.onSettingsJsonChange).
			Style(s.FontSize(12), s.Font("monospace"), s.Grow(1))
	})
}

// docString reads a string field of a settings doc.
func docString(m map[string]any, key string) string {
	if m == nil {
		return ""
	}
	str, _ := m[key].(string)
	return str
}

// docMap reads a nested object of a settings doc.
func docMap(m map[string]any, key string) map[string]any {
	if m == nil {
		return nil
	}
	sub, _ := m[key].(map[string]any)
	return sub
}

// docNumber reads a numeric field as it should be shown in a text input.
func docNumber(m map[string]any, key string) string {
	if m == nil {
		return ""
	}
	switch v := m[key].(type) {
	case float64:
		return strconv.FormatInt(int64(v), 10)
	case int64:
		return strconv.FormatInt(v, 10)
	case string:
		return v
	}
	return ""
}

// setDocString sets a string field, or removes it when empty.
func setDocString(m map[string]any, key, value string) {
	if value = strings.TrimSpace(value); value == "" {
		delete(m, key)
		return
	}
	m[key] = value
}

// modelNames lists a provider's model keys, one per line.
func modelNames(models map[string]any) string {
	return strings.Join(sortedKeys(models), "\n")
}

// sortedKeys sorts a doc's keys, for stable form order.
func sortedKeys(m map[string]any) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}
