package main

import (
	"context"
	"encoding/json"
	"fmt"
	"runtime"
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

// settingsTabNotifications is the tab index of the desktop notification
// preferences, kept on this machine rather than in settings.json.
const settingsTabNotifications = 8

// The settings dialog is a two-pane window: the sections on the left, the
// chosen one's fields on the right. Its cards group related rows, with a
// quiet header for each group and the save bar fixed at the bottom.
var (
	settingsPanelStyle = s.Of(
		s.Width(s.Fill), s.Height(s.Fill), s.MaxWidth(1000), s.MaxHeight(760),
		s.Padding(0), s.Gap(0), s.Radius(16), s.Overflow(s.Clip),
		s.BorderWidth(1), s.BorderColor(hairline),
		s.Shadow(s.BoxShadow{Y: 14, Blur: 44, Color: shadowMedium}),
	)
	settingsNavStyle = s.Of(
		s.Width(204), s.Height(s.Fill), s.MinHeight(0), s.Gap(0),
		s.Background(sidebarBg), s.BorderWidth(0, 1, 0, 0), s.BorderColor(hairline),
	)
	settingsNavItemStyle = s.Of(
		s.Width(s.Fill), s.MinHeight(32), s.Padding(6, 9), s.Radius(8),
		s.Direction(s.Horizontal), s.Align(s.Center), s.Gap(9), s.Justify(s.Start),
		s.Background(s.RGBA(0, 0, 0, 0)), s.BorderWidth(0), s.Cursor(s.CursorPointer),
		s.Hover(s.Background(sidebarHover)), s.Pressed(s.Background(sidebarHover)),
	)
	settingsNavActiveStyle = s.Of(s.Background(selectionBg))
	settingsNavGroupStyle  = s.Of(
		s.FontSize(10.5), s.FontWeight(s.Semibold), s.TextColor(s.Palette.TextMuted),
		s.LetterSpacing(0.4), s.Padding(12, 10, 4, 10), s.SingleLine(true),
	)
	settingsContentStyle = s.Of(s.Grow(1), s.MinWidth(0), s.Height(s.Fill), s.MinHeight(0))
	settingsHeaderStyle  = s.Of(s.Padding(14, 22, 12, 22), s.Gap(12), s.Align(s.Start))
	settingsFooterStyle  = s.Of(s.Padding(12, 22, 14, 22), s.Gap(8))
	settingsScrollStyle  = s.Of(s.Gap(18), s.Padding(16, 22, 18, 22))
	settingsGroupStyle   = s.Of(
		s.FontSize(11.5), s.FontWeight(s.Semibold), s.TextColor(s.Palette.TextMuted),
		s.LetterSpacing(0.2), s.SingleLine(true),
	)
	settingsCardStyle = s.Of(
		s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(hairline),
		s.Radius(12), s.Gap(0), s.Overflow(s.Clip),
	)
	settingsBlockStyle = s.Of(
		s.Padding(11, 13), s.Radius(12), s.BorderWidth(1), s.BorderColor(hairline),
		s.Background(s.Palette.Surface), s.Gap(6),
	)
	settingsEmptyStyle = s.Of(
		s.Padding(16), s.Radius(12), s.BorderWidth(1), s.BorderColor(hairline),
		s.Background(s.Palette.Surface), s.Align(s.Center), s.Justify(s.Center),
	)
	settingsCardRowStyle  = s.Of(s.Padding(10, 13), s.Gap(10), s.Align(s.Center), s.MinWidth(0))
	settingsFieldRowStyle = s.Of(s.Padding(12, 14), s.Gap(16), s.Align(s.Center), s.MinWidth(0))
	settingsIconTileStyle = s.Of(
		s.Width(26), s.Height(26), s.Radius(7), flexCenter,
		s.Background(s.Palette.SurfaceHover), s.NoShrink(true),
	)
	settingsInputStyle = s.Of(
		s.Background(s.Palette.Background), s.FontSize(12.5), s.MinHeight(30),
	)
)

// settingsSectionMeta is the title and the one-line description the
// dialog's header shows for a section.
func settingsSectionMeta(tab int) (title, desc string) {
	switch tab {
	case 0:
		return "模型配置", "默认模型、思考强度、顾问模型，以及模型供应商与它们的模型列表。"
	case 1:
		return "MCP 服务", "MCP 服务保存在 settings.json 的 mcpServers 里；改动在重启 harness 服务后生效。"
	case 2:
		return "插件", "插件由 harness 服务安装和管理，改动在重启服务后生效。"
	case 3:
		return "技能", "技能是技能目录下的 SKILL.md；在对话里用 /名称 调用。要增删技能，编辑对应目录。"
	case 4:
		return "Agents", "Agent 是 .harness/agents 或 .claude/agents 目录下的定义文件；要增删 Agent，编辑对应目录。"
	case 5:
		return "工具", "服务器向模型提供的全部工具；只读工具不会修改文件或执行命令。"
	case 6:
		return "DeepSeek", "deepseek_search 和 deepseek_fetch 用的 API Key，保存在 settings.json 的 deepseek.api_key 里，与模型供应商无关；密钥不会进入模型执行的 shell 命令。"
	case settingsTabJSON:
		return "JSON", "直接编辑 settings.json（保存时整个文件写回）。MCP、沙箱等改动需重启服务生效。"
	case settingsTabNotifications:
		return "通知", "桌面通知的开关与系统权限状态。这里的偏好只保存在本机，立即生效，不写入 settings.json。"
	}
	return "设置", ""
}

// settingsSectionHead is a group's heading inside the content pane, with
// optional actions or a count on its right.
func settingsSectionHead(title string, trailing func()) {
	ui.Row().Style(s.Gap(8), s.Align(s.Center), s.MinWidth(0)).Children(func() {
		ui.Text(title).Style(settingsGroupStyle, s.Grow(1))
		if trailing != nil {
			trailing()
		}
	})
}

// settingsChipButton is a quiet outlined button in a group's heading.
func settingsChipButton(label string, svg *ui.SVG, onClick func()) ui.Element {
	return ui.Button("").Label(label).Style(softChipStyle, s.Gap(5), s.FontSize(12)).
		OnClick(onClick).Children(func() {
		if svg != nil {
			ui.Icon(svg).Style(s.Width(13), s.Height(13), s.TextColor(s.Palette.TextMuted))
		}
		ui.Text(label).Style(s.FontSize(12), s.TextColor(s.Palette.Text))
	})
}

// settingsEmpty is the calm placeholder a section shows when it has no
// entries.
func settingsEmpty(text string) {
	ui.Row().Style(settingsEmptyStyle).Children(func() {
		ui.Text(text).Style(smallStyle)
	})
}

// settingsErrorBanner shows a reactive error in the settings dialogs'
// danger strip.
func settingsErrorBanner(message func() string) {
	ui.Row().Style(s.Gap(8), s.Align(s.Center), s.Padding(8, 10), s.Radius(8),
		s.Background(dangerSoft)).Children(func() {
		ui.Icon(iconWarning).Style(s.Width(14), s.Height(14), s.TextColor(s.Palette.Danger))
		ui.Text(message).Style(s.FontSize(12), s.TextColor(s.Palette.Danger), s.Grow(1), s.MinWidth(0))
	})
}

// settingsIconTile is a list row's small leading icon.
func settingsIconTile(svg *ui.SVG) ui.Element {
	return ui.Row().Style(settingsIconTileStyle).Children(func() {
		ui.Icon(svg).Style(s.Width(14), s.Height(14), s.TextColor(s.Palette.TextMuted))
	})
}

// notLast is true while current is not the last key of list, so a row
// draws its divider only between rows.
func notLast[T any](list func() []T, key func(T) string, current string) func() bool {
	return func() bool {
		items := list()
		return len(items) > 0 && key(items[len(items)-1]) != current
	}
}

// settingsScroll wraps a section's body in the pane's scrolling area.
func settingsScroll(fn func()) {
	ui.ScrollView().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
		ui.Column().Style(settingsScrollStyle).Children(fn)
	})
}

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
			if a.client() != cl {
				return
			}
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
	a.post(func() {
		if a.client() != cl {
			return
		}
		a.settingsTools.Set(tools)
	})
}

// loadSettings parses the settings file into the dialog's state.
func (a *app) loadSettings(info *Info) {
	a.info.Set(info)
	a.configPath.Set(info.Config.Path)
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
	p := a.activeProject()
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
			if p != nil && a.findProject(p.key) == p {
				a.storeProjectInfo(p, &reply.Info)
			}
			if a.client() != cl {
				// The user switched projects while the save was in flight.
				if restart && p != nil {
					a.restartProject(p)
				}
				return
			}
			a.applyInfo(&reply.Info)
			message := "设置已保存"
			if reply.RunningTasksKeptOldCfg > 0 {
				message = fmt.Sprintf("设置已保存；%d 个运行中的任务沿用旧配置", reply.RunningTasksKeptOldCfg)
			}
			a.settingsAsk.Set(false)
			a.toast(message)
			if restart {
				a.toast("正在重启 harness 服务…")
				a.restartProject(p)
			}
		})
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
	a.providerDlgModelConfigs = map[string]map[string]any{}
	if cfg != nil {
		for name, raw := range docMap(cfg, "models") {
			if m, ok := raw.(map[string]any); ok {
				a.providerDlgModelConfigs[name] = cloneDocMap(m)
			}
		}
	}
	a.providerModelAsk.Set(false)
	a.providerModelRev.Set(a.providerModelRev.Peek() + 1)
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
		// Keep the settings edited in the model dialog, or what the model
		// already configures, so the dialog does not wipe per-model settings.
		if edited, ok := a.providerDlgModelConfigs[model]; ok {
			listed[model] = cloneDocMap(edited)
		} else if prev, ok := models[model]; ok {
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
	a.providerModelAsk.Set(false)
}

// fetchDialogModels opens the model picker for the provider in the dialog
// and asks it for its /v1/models list, as the CLI's `harness provider sync`
// does. The picker lists the provider's models beside the ones already
// filled in, and only the models checked there reach the dialog's model
// field when it is confirmed.
func (a *app) fetchDialogModels() {
	baseURL := strings.TrimSpace(expandEnv(a.providerDlgBaseURL.Get()))
	if baseURL == "" {
		a.providerDlgFetchErr.Set("请先填写 Base URL")
		return
	}
	apiKey := strings.TrimSpace(expandEnv(a.providerDlgAPIKey.Get()))
	protocol := strings.TrimSpace(a.providerDlgProtocol.Get())
	current := providerModelList(a.providerDlgModels.Get())
	a.providerDlgFetchErr.Set("")
	a.providerPickErr.Set("")
	a.providerPickQuery.Set("")
	a.providerPickModels.Set(nil)
	a.providerPickBusy.Set(true)
	a.resetProviderPickChecks(current)
	a.providerPickAsk.Set(true)
	a.providerPickGen++
	gen := a.providerPickGen
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		models, err := listProviderModels(ctx, protocol, baseURL, apiKey)
		a.post(func() {
			if gen != a.providerPickGen {
				return
			}
			a.providerPickBusy.Set(false)
			if err != nil {
				a.providerPickErr.Set(err.Error())
				return
			}
			a.setProviderPick(current, models)
		})
	}()
}

// providerModelList reads the dialog's model field as the ordered, unique
// list of model ids it names.
func providerModelList(text string) []string {
	return providerPickCandidates(nil, strings.Split(text, "\n"))
}

// providerPickCandidates lists the models the picker offers: the ones the
// field already names, then the fetched ones it does not name yet.
func providerPickCandidates(current, fetched []string) []string {
	out := make([]string, 0, len(current)+len(fetched))
	seen := map[string]bool{}
	for _, list := range [][]string{current, fetched} {
		for _, name := range list {
			name = strings.TrimSpace(name)
			if name == "" || seen[name] {
				continue
			}
			seen[name] = true
			out = append(out, name)
		}
	}
	return out
}

// filterProviderModels keeps the models whose id contains query.
func filterProviderModels(models []string, query string) []string {
	q := strings.ToLower(strings.TrimSpace(query))
	if q == "" {
		return models
	}
	out := make([]string, 0, len(models))
	for _, model := range models {
		if strings.Contains(strings.ToLower(model), q) {
			out = append(out, model)
		}
	}
	return out
}

// providerPickCheck is the checked state of one model in the picker.
func (a *app) providerPickCheck(name string) *ui.Signal[bool] {
	sig := a.providerPickChecks[name]
	if sig == nil {
		sig = ui.NewSignal(false)
		a.providerPickChecks[name] = sig
	}
	return sig
}

// resetProviderPickChecks starts a fetch with the field's current models
// checked and everything else unchecked.
func (a *app) resetProviderPickChecks(current []string) {
	a.clearProviderPick()
	for _, name := range current {
		a.providerPickCheck(name).Set(true)
	}
	a.updateProviderPickCount()
}

// setProviderPick shows the field's models and the fetched ones in the
// picker; the ones the field already names stay checked.
func (a *app) setProviderPick(current, fetched []string) {
	all := providerPickCandidates(current, fetched)
	for _, name := range all {
		a.providerPickCheck(name)
	}
	a.providerPickModels.Set(all)
	a.updateProviderPickCount()
}

// updateProviderPickCount refreshes the picker's checked total.
func (a *app) updateProviderPickCount() {
	n := 0
	for _, sig := range a.providerPickChecks {
		if sig.Peek() {
			n++
		}
	}
	a.providerPickCount.Set(n)
}

// selectAllProviderPick checks every model the picker holds.
func (a *app) selectAllProviderPick() {
	for _, name := range a.providerPickModels.Peek() {
		a.providerPickCheck(name).Set(true)
	}
	a.updateProviderPickCount()
}

// clearProviderPick unchecks every model the picker holds.
func (a *app) clearProviderPick() {
	for _, sig := range a.providerPickChecks {
		sig.Set(false)
	}
	a.providerPickCount.Set(0)
}

// applyProviderPick writes the checked models back into the provider
// dialog's model field.
func (a *app) applyProviderPick() {
	var picked []string
	for _, name := range a.providerPickModels.Peek() {
		if sig := a.providerPickChecks[name]; sig != nil && sig.Peek() {
			picked = append(picked, name)
		}
	}
	a.providerDlgModels.Set(strings.Join(picked, "\n"))
	a.providerPickAsk.Set(false)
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
		panel.Style(settingsPanelStyle)
		panel.Children(func() { a.settingsPane() })
	})
}

func (a *app) settingsPane() {
	ui.Row().Style(s.Width(s.Fill), s.Height(s.Fill), s.MinHeight(0), s.Gap(0)).Children(func() {
		a.settingsNav()
		ui.Column().Style(settingsContentStyle).Children(func() {
			a.settingsHeader()
			ui.Box().Style(dividerStyle)
			ui.TabPanels(a.settingsTab,
				a.settingsModelsPane, a.settingsMcpPane, a.settingsPluginsPane,
				a.settingsSkillsPane, a.settingsAgentsPane, a.settingsToolsPane,
				a.settingsDeepSeekPane, a.settingsJsonPane, a.settingsNotificationsPane,
			)
			ui.Box().Style(dividerStyle)
			a.settingsFooter()
		})
	})
}

// settingsNav is the dialog's left column: the sections, grouped by what
// they configure, with the chosen one tinted in the accent.
func (a *app) settingsNav() {
	ui.Column().Style(settingsNavStyle).Children(func() {
		ui.Row().Style(s.Padding(14, 14, 11, 16), s.Gap(10), s.Align(s.Center)).Children(func() {
			ui.Row().Style(iconBadgeStyle).Children(func() {
				ui.Icon(iconSettings).Style(s.Width(16), s.Height(16), s.TextColor(s.Palette.Accent))
			})
			ui.Text("设置").Style(s.FontSize(16), s.FontWeight(s.Semibold), s.Grow(1))
		})
		ui.ScrollView().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
			ui.Column().Style(s.Padding(8, 10, 12, 10), s.Gap(1)).Children(func() {
				ui.Text("模型").Style(settingsNavGroupStyle)
				a.settingsNavItem("模型配置", iconModel, 0)
				a.settingsNavItem("DeepSeek", iconKey, 6)
				ui.Text("扩展").Style(settingsNavGroupStyle)
				a.settingsNavItem("MCP 服务", iconPlug, 1)
				a.settingsNavItem("插件", iconPuzzle, 2)
				a.settingsNavItem("技能", iconBook, 3)
				a.settingsNavItem("Agents", iconAgent, 4)
				a.settingsNavItem("工具", iconWrench, 5)
				ui.Text("应用").Style(settingsNavGroupStyle)
				a.settingsNavItem("通知", iconBell, settingsTabNotifications)
				ui.Text("高级").Style(settingsNavGroupStyle)
				a.settingsNavItem("JSON", iconBraces, settingsTabJSON)
			})
		})
	})
}

// settingsNavItem is one section in the left column.
func (a *app) settingsNavItem(label string, svg *ui.SVG, index int) {
	active := func() bool { return a.settingsTab.Get() == index }
	ui.Button("").Label(label).Style(settingsNavItemStyle, s.Dynamic(func() s.Attr {
		if active() {
			return settingsNavActiveStyle
		}
		return s.Of()
	})).OnClick(func() { a.settingsTab.Set(index) }).Children(func() {
		ui.Icon(svg).Style(s.Width(15), s.Height(15), s.Dynamic(func() s.Attr {
			if active() {
				return s.TextColor(s.Palette.Accent)
			}
			return s.TextColor(s.Palette.TextMuted)
		}))
		ui.Text(label).Style(s.FontSize(13), s.Dynamic(func() s.Attr {
			if active() {
				return s.Of(s.FontWeight(s.Semibold), s.TextColor(s.Palette.Accent))
			}
			return s.TextColor(s.Palette.Text)
		}))
	})
}

// settingsHeader names the chosen section and explains what it holds,
// with the dialog's close control at the right.
func (a *app) settingsHeader() {
	ui.Row().Style(settingsHeaderStyle).Children(func() {
		ui.Column().Style(s.Grow(1), s.MinWidth(0), s.Gap(3)).Children(func() {
			ui.Text(func() string {
				title, _ := settingsSectionMeta(a.settingsTab.Get())
				return title
			}).Style(s.FontSize(16), s.FontWeight(s.Semibold), s.SingleLine(true))
			ui.Text(func() string {
				_, desc := settingsSectionMeta(a.settingsTab.Get())
				return desc
			}).Style(smallStyle, s.MaxLines(2))
		})
		a.iconButton(iconClose, "关闭设置", func() { a.settingsAsk.Set(false) })
	})
}

// settingsFooter is the fixed save bar: the settings file's path, any
// error, and the save actions. The notification tab edits local desktop
// preferences that apply at once, so it shows a quiet note instead.
func (a *app) settingsFooter() {
	ui.Column().Style(settingsFooterStyle).Children(func() {
		ui.Show(func() bool { return a.settingsTab.Get() == settingsTabNotifications }, func() {
			ui.Row().Style(s.Gap(8), s.Align(s.Center), s.MinWidth(0)).Children(func() {
				ui.Icon(iconBell).Style(s.Width(12), s.Height(12), s.TextColor(s.Palette.TextMuted))
				ui.Text("桌面端偏好立即保存在本机，与 harness 服务的 settings.json 无关。").Style(tinyStyle, s.SingleLine(true))
			})
		}, func() {
			ui.Show(func() bool { return a.settingsErr.Get() != "" }, func() {
				settingsErrorBanner(func() string { return a.settingsErr.Get() })
			})
			ui.Row().Style(s.Gap(8), s.Align(s.Center), s.MinWidth(0)).Children(func() {
				ui.Icon(iconFile).Style(s.Width(12), s.Height(12), s.TextColor(s.Palette.TextMuted))
				ui.Text(func() string { return a.configPath.Get() }).
					Style(tinyStyle, s.SingleLine(true), s.MinWidth(0), s.Grow(1)).TooltipTruncated()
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
				ui.Button("获取模型…").Style(s.FontSize(12), pickerStyle).
					Tooltip("从供应商的 /v1/models 拉取模型列表，再选择要保留的模型").
					OnClick(a.fetchDialogModels)
			})
			ui.TextArea(a.providerDlgModels).Lines(3, 8).Placeholder("claude-opus-5\nclaude-sonnet-4").
				Style(s.FontSize(12), s.Font("monospace"))
			ui.Show(func() bool { return a.providerDlgFetchErr.Get() != "" }, func() {
				ui.Text(func() string { return a.providerDlgFetchErr.Get() }).
					Style(tinyStyle, s.TextColor(s.Palette.Danger))
			})
		})
		a.providerModelSettingsList()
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

// providerModelRow is one model's line in the provider dialog: its name and
// a one-line summary of its per-model settings.
type providerModelRow struct {
	Name    string
	Summary string
}

func (a *app) providerModelRows() []providerModelRow {
	_ = a.providerModelRev.Get()
	var rows []providerModelRow
	seen := map[string]bool{}
	for _, line := range strings.Split(a.providerDlgModels.Get(), "\n") {
		name := strings.TrimSpace(line)
		if name == "" || seen[name] {
			continue
		}
		seen[name] = true
		rows = append(rows, providerModelRow{
			Name:    name,
			Summary: modelConfigSummary(a.providerDlgModelConfigs[name]),
		})
	}
	return rows
}

func (a *app) providerModelSettingsList() {
	ui.Show(func() bool { return len(a.providerModelRows()) > 0 }, func() {
		ui.Column().Style(s.Gap(3)).Children(func() {
			ui.Text("按模型设置（可单独编辑每个模型的参数与多模态）").Style(tinyStyle)
			ui.ScrollView().Style(s.MaxHeight(128)).Children(func() {
				ui.Column().Style(s.Gap(4)).Children(func() {
					ui.For(func() []providerModelRow { return a.providerModelRows() },
						func(r providerModelRow) string { return r.Name },
						func(r providerModelRow) {
							ui.Row().Style(
								s.Gap(8), s.Align(s.Center), s.MinWidth(0), s.Padding(4, 8),
								s.Radius(6), s.Background(s.Palette.Background),
								s.BorderWidth(1), s.BorderColor(hairline),
							).Children(func() {
								ui.Text(r.Name).Style(s.FontSize(11.5), s.Font("monospace"), s.Grow(1), s.MinWidth(0), s.SingleLine(true)).TooltipTruncated()
								ui.Text(r.Summary).Style(tinyStyle, s.TextColor(s.Palette.TextMuted), s.SingleLine(true)).TooltipTruncated()
								ui.Button("编辑").Style(s.FontSize(11), pickerStyle).
									OnClick(func() { a.openProviderModelDialog(r.Name) })
							})
						})
				})
			})
		})
	})
}

func (a *app) openProviderModelDialog(model string) {
	cfg := cloneDocMap(a.providerDlgModelConfigs[model])
	if cfg == nil {
		cfg = map[string]any{}
	}
	a.providerModelName.Set(model)
	a.providerModelMaxTokens.Set(docNumber(cfg, "max_tokens"))
	a.providerModelCtxWindow.Set(docNumber(cfg, "context_window"))
	effort := docString(cfg, "effort")
	if effort == "" {
		effort = "默认"
	}
	a.providerModelEffort.Set(effort)
	price := docMap(cfg, "price")
	a.providerModelPriceInput.Set(docFloatString(price, "input"))
	a.providerModelPriceOutput.Set(docFloatString(price, "output"))
	a.providerModelPriceCacheR.Set(docFloatString(price, "cache_read"))
	a.providerModelPriceCacheW.Set(docFloatString(price, "cache_write"))
	if extra := docMap(cfg, "extra_body"); extra != nil {
		if b, err := json.MarshalIndent(extra, "", "  "); err == nil {
			a.providerModelExtraBody.Set(string(b))
		} else {
			a.providerModelExtraBody.Set("")
		}
	} else {
		a.providerModelExtraBody.Set("")
	}
	on := true
	if v, ok := cfg["multimodal"].(bool); ok {
		on = v
	}
	a.providerModelMultimodal.Set(on)
	a.providerModelErr.Set("")
	a.providerModelAsk.Set(true)
}

func (a *app) saveProviderModelDialog() {
	name := a.providerModelName.Get()
	cfg := cloneDocMap(a.providerDlgModelConfigs[name])
	if cfg == nil {
		cfg = map[string]any{}
	}
	for _, key := range []string{"max_tokens", "context_window", "effort", "price", "extra_body", "multimodal"} {
		delete(cfg, key)
	}
	setNumber := func(key, value string) bool {
		value = strings.TrimSpace(value)
		if value == "" {
			return true
		}
		n, err := strconv.ParseUint(value, 10, 32)
		if err != nil {
			a.providerModelErr.Set(fmt.Sprintf("%s 不是有效的非负整数：%s", key, value))
			return false
		}
		cfg[key] = n
		return true
	}
	if !setNumber("max_tokens", a.providerModelMaxTokens.Get()) ||
		!setNumber("context_window", a.providerModelCtxWindow.Get()) {
		return
	}
	if effort := a.providerModelEffort.Get(); effort != "" && effort != "默认" {
		cfg["effort"] = effort
	}
	prices := []struct {
		key, value string
	}{
		{"input", strings.TrimSpace(a.providerModelPriceInput.Get())},
		{"output", strings.TrimSpace(a.providerModelPriceOutput.Get())},
		{"cache_read", strings.TrimSpace(a.providerModelPriceCacheR.Get())},
		{"cache_write", strings.TrimSpace(a.providerModelPriceCacheW.Get())},
	}
	anyPrice := false
	for _, p := range prices {
		if p.value != "" {
			anyPrice = true
		}
	}
	if anyPrice {
		if prices[0].value == "" || prices[1].value == "" {
			a.providerModelErr.Set("price 需要同时填写 input 和 output")
			return
		}
		price := map[string]any{}
		for _, p := range prices {
			if p.value == "" {
				continue
			}
			n, err := strconv.ParseFloat(p.value, 64)
			if err != nil || n < 0 {
				a.providerModelErr.Set(fmt.Sprintf("price.%s 不是有效的非负数：%s", p.key, p.value))
				return
			}
			price[p.key] = n
		}
		cfg["price"] = price
	}
	if text := strings.TrimSpace(a.providerModelExtraBody.Get()); text != "" {
		var obj map[string]any
		if err := json.Unmarshal([]byte(text), &obj); err != nil || obj == nil {
			msg := "extra_body 必须是合法的 JSON 对象"
			if err != nil {
				msg += "：" + err.Error()
			}
			a.providerModelErr.Set(msg)
			return
		}
		cfg["extra_body"] = obj
	}
	if !a.providerModelMultimodal.Get() {
		cfg["multimodal"] = false
	}
	a.providerDlgModelConfigs[name] = cfg
	a.providerModelAsk.Set(false)
	a.providerModelRev.Set(a.providerModelRev.Peek() + 1)
}

// providerModelDialog edits one model's settings inside the provider dialog.
func (a *app) providerModelDialog() {
	ui.Dialog(a.providerModelAsk, func(panel ui.Element) {
		panel.Style(s.Width(560), s.MaxWidth(600), dialogPanelStyle)
		panel.Children(func() { a.providerModelDialogPane() })
	})
}

func (a *app) providerModelDialogPane() {
	ui.Column().Style(s.Width(s.Fill), s.Gap(10)).Children(func() {
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.Text("编辑模型").Style(s.FontSize(16), s.FontWeight(s.Semibold), s.Grow(1))
			ui.Button("关闭").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.providerModelAsk.Set(false) })
		})
		ui.Text(func() string { return a.providerModelName.Get() }).
			Style(s.FontSize(12.5), s.Font("monospace"), s.TextColor(s.Palette.TextMuted), s.SingleLine(true)).
			TooltipTruncated()
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			a.modelNumberField("max_tokens", a.providerModelMaxTokens)
			a.modelNumberField("context_window", a.providerModelCtxWindow)
			ui.Column().Style(s.Gap(3)).Children(func() {
				ui.Text("effort").Style(tinyStyle)
				ui.Select(a.providerModelEffort, []string{"默认", "low", "medium", "high", "xhigh", "max"}).
					Style(s.FontSize(12), s.Width(110))
			})
		})
		ui.Column().Style(s.Gap(3)).Children(func() {
			ui.Text("price（美元 / 百万 token；填写时 input 与 output 必填）").Style(tinyStyle)
			ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
				a.modelNumberField("input", a.providerModelPriceInput)
				a.modelNumberField("output", a.providerModelPriceOutput)
				a.modelNumberField("cache_read", a.providerModelPriceCacheR)
				a.modelNumberField("cache_write", a.providerModelPriceCacheW)
			})
		})
		ui.Column().Style(s.Gap(3)).Children(func() {
			ui.Text("extra_body（JSON 对象，合并进请求）").Style(tinyStyle)
			ui.TextArea(a.providerModelExtraBody).Lines(2, 5).Placeholder("{\"key\": \"value\"}").
				Style(s.FontSize(12), s.Font("monospace"))
		})
		ui.Column().Style(s.Gap(3)).Children(func() {
			ui.Checkbox(a.providerModelMultimodal, "支持多模态（图片 / PDF 输入）").Style(s.FontSize(12))
			ui.Text("关闭后，粘贴或发送图片会被拦截；工具返回的图片在发给该模型时替换为文字占位。").
				Style(tinyStyle, s.TextColor(s.Palette.TextMuted))
		})
		ui.Show(func() bool { return a.providerModelErr.Get() != "" }, func() {
			ui.Text(func() string { return a.providerModelErr.Get() }).
				Style(smallStyle, s.TextColor(s.Palette.Danger))
		})
		ui.Row().Style(s.Gap(8), s.Justify(s.End)).Children(func() {
			ui.Button("取消").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.providerModelAsk.Set(false) })
			ui.PrimaryButton("确定").Style(s.FontSize(12)).OnClick(a.saveProviderModelDialog)
		})
	})
}

func (a *app) modelNumberField(label string, value *ui.Signal[string]) {
	ui.Column().Style(s.Gap(3)).Children(func() {
		ui.Text(label).Style(tinyStyle)
		ui.TextInput(value).Style(s.FontSize(12), s.Width(96))
	})
}

func cloneDocValue(v any) any {
	switch x := v.(type) {
	case map[string]any:
		return cloneDocMap(x)
	case []any:
		out := make([]any, len(x))
		for i, item := range x {
			out[i] = cloneDocValue(item)
		}
		return out
	default:
		return v
	}
}

func cloneDocMap(m map[string]any) map[string]any {
	if m == nil {
		return nil
	}
	out := make(map[string]any, len(m))
	for k, v := range m {
		out[k] = cloneDocValue(v)
	}
	return out
}

func docFloatString(m map[string]any, key string) string {
	if m == nil {
		return ""
	}
	switch v := m[key].(type) {
	case float64:
		return strconv.FormatFloat(v, 'f', -1, 64)
	case int64:
		return strconv.FormatInt(v, 10)
	case string:
		return v
	}
	return ""
}

func modelConfigSummary(cfg map[string]any) string {
	parts := make([]string, 0, 6)
	if v := docNumber(cfg, "max_tokens"); v != "" {
		parts = append(parts, "max "+v)
	}
	if v := docNumber(cfg, "context_window"); v != "" {
		parts = append(parts, "ctx "+v)
	}
	if v := docString(cfg, "effort"); v != "" {
		parts = append(parts, "effort "+v)
	}
	if docMap(cfg, "price") != nil {
		parts = append(parts, "price")
	}
	if docMap(cfg, "extra_body") != nil {
		parts = append(parts, "extra_body")
	}
	if on, ok := cfg["multimodal"].(bool); ok && !on {
		parts = append(parts, "不支持多模态")
	}
	if len(parts) == 0 {
		return "默认配置"
	}
	return strings.Join(parts, " · ")
}

// providerPickDialog is the model picker over the provider dialog: the
// provider's models plus the ones the dialog already names, each one
// checked or not, written back only when the picker is confirmed.
func (a *app) providerPickDialog() {
	ui.Dialog(a.providerPickAsk, func(panel ui.Element) {
		panel.Style(s.Width(600), s.MaxWidth(640), dialogPanelStyle)
		panel.Children(func() { a.providerPickPane() })
	})
}

func (a *app) providerPickPane() {
	ui.Column().Style(s.Width(s.Fill), s.Gap(10)).Children(func() {
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.Text("选择模型").Style(s.FontSize(16), s.FontWeight(s.Semibold), s.Grow(1))
			ui.Button("关闭").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.providerPickAsk.Set(false) })
		})
		ui.Text("模型来自供应商的 /v1/models；勾选要保留在模型列表里的项。").Style(smallStyle)
		ui.Show(func() bool { return a.providerPickBusy.Get() }, func() {
			ui.Row().Style(s.Padding(18, 0), s.Align(s.Center), s.Justify(s.Center), s.Gap(8)).Children(func() {
				ui.Spinner()
				ui.Text("正在获取模型列表…").Style(smallStyle)
			})
		}, func() {
			ui.Show(func() bool { return a.providerPickErr.Get() != "" }, func() {
				ui.Column().Style(s.Gap(8)).Children(func() {
					settingsErrorBanner(func() string { return a.providerPickErr.Get() })
					ui.Row().Style(s.Gap(6)).Children(func() {
						ui.Button("重试").Style(s.FontSize(12), pickerStyle).OnClick(a.fetchDialogModels)
					})
				})
			}, func() {
				ui.Show(func() bool { return len(a.providerPickModels.Get()) == 0 }, func() {
					settingsEmpty("供应商没有返回可选的模型。")
				}, func() {
					ui.SearchField(a.providerPickQuery).Placeholder("搜索模型").
						Style(s.FontSize(12.5), s.MinHeight(30), s.Background(s.Palette.Surface), s.BorderColor(hairline))
					ui.Row().Style(s.Gap(6), s.Align(s.Center)).Children(func() {
						ui.Text(func() string {
							return fmt.Sprintf("已选 %d / 共 %d 个", a.providerPickCount.Get(), len(a.providerPickModels.Get()))
						}).Style(smallStyle, s.Grow(1))
						ui.Button("全选").Style(s.FontSize(12), pickerStyle).OnClick(a.selectAllProviderPick)
						ui.Button("清空").Style(s.FontSize(12), pickerStyle).OnClick(a.clearProviderPick)
					})
					ui.ScrollView().Style(s.MaxHeight(360)).Children(func() {
						ui.Show(func() bool { return len(a.providerPickShown.Get()) == 0 }, func() {
							settingsEmpty("没有匹配的模型。")
						}, func() {
							ui.Column().Style(settingsCardStyle).Children(func() {
								ui.For(a.providerPickShown, func(name string) string { return name }, func(name string) {
									ui.Row().Style(settingsCardRowStyle).Children(func() {
										ui.Checkbox(a.providerPickCheck(name), name).
											Style(s.FontSize(12), s.Font("monospace"), s.Grow(1)).
											OnChange(func() { a.updateProviderPickCount() })
									})
									ui.Show(notLast(a.providerPickShown.Get, func(name string) string { return name }, name), func() {
										ui.Box().Style(dividerStyle)
									})
								})
							})
						})
					})
				})
			})
		})
		ui.Row().Style(s.Gap(8), s.Justify(s.End)).Children(func() {
			ui.Button("取消").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.providerPickAsk.Set(false) })
			ui.PrimaryButton("确定").Style(s.FontSize(12)).
				Disabled(func() bool {
					return a.providerPickBusy.Get() || a.providerPickErr.Get() != "" ||
						len(a.providerPickModels.Get()) == 0
				}).
				OnClick(a.applyProviderPick)
		})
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
	settingsScroll(func() {
		ui.Column().Style(s.Gap(8)).Children(func() {
			settingsSectionHead("模型", nil)
			ui.Column().Style(settingsCardStyle).Children(func() {
				a.settingsModelField("默认模型", a.settingsModel, "provider/model，或留空用内置默认", "provider/model")
				ui.Box().Style(dividerStyle)
				a.settingsModelField("子代理模型", a.settingsSubagent, "留空跟随配置或主模型", "provider/model")
				ui.Box().Style(dividerStyle)
				ui.Column().Style(s.Padding(12, 14), s.Gap(8)).Children(func() {
					ui.Column().Style(s.Gap(2)).Children(func() {
						ui.Text("思考强度").Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.SingleLine(true))
						ui.Text(func() string { return effortDesc(a.settingsEffort.Get()) }).Style(tinyStyle)
					})
					effortChips(a.settingsEffort.Get, a.settingsEffort.Set)
				})
				ui.Box().Style(dividerStyle)
				a.settingsModelField("顾问模型", a.settingsAdvisor, "留空不用顾问模型", "provider/model")
			})
		})
		ui.Column().Style(s.Gap(8)).Children(func() {
			settingsSectionHead("供应商", func() {
				ui.Text(func() string { return fmt.Sprintf("%d 个", len(a.providerItems.Get())) }).Style(tinyStyle)
				settingsChipButton("添加供应商", iconPlus, func() { a.openProviderDialog("") })
			})
			ui.Show(func() bool { return len(a.providerItems.Get()) == 0 }, func() {
				settingsEmpty("还没有配置供应商。添加一个后，它的模型就能在默认模型里选用。")
			}, func() {
				ui.Column().Style(settingsCardStyle).Children(func() {
					ui.For(a.providerItems, func(e docEntry) string { return e.Name }, func(e docEntry) {
						a.providerRow(e)
						ui.Show(notLast(a.providerItems.Get, func(e docEntry) string { return e.Name }, e.Name), func() {
							ui.Box().Style(dividerStyle)
						})
					})
				})
			})
		})
	})
}

// providerRow is one provider in the settings list: its name and a line of
// what it is configured as. Editing happens in the provider dialog, which
// the row's 编辑 opens.
func (a *app) providerRow(e docEntry) {
	name := e.Name
	ui.Row().Style(settingsCardRowStyle).Children(func() {
		ui.Box().Style(providerDotStyle, s.Background(providerColor(name)))
		ui.Column().Style(s.Grow(1), s.MinWidth(0), s.Gap(2)).Children(func() {
			ui.Text(name).Style(boldStyle, s.FontSize(13), s.SingleLine(true))
			ui.Text(providerSummary(e)).Style(tinyStyle, s.SingleLine(true)).TooltipTruncated()
		})
		ui.Button("编辑").Style(s.FontSize(12), pickerStyle).
			OnClick(func() { a.openProviderDialog(name) })
		ui.Button("移除").Style(s.FontSize(12), pickerStyle, s.TextColor(s.Palette.Danger)).
			OnClick(func() { a.removeProvider(name) })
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

// settingsFieldRow is one setting: its label and hint on the left, its
// control on the right.
func (a *app) settingsFieldRow(label string, hint func() string, control func()) {
	ui.Row().Style(settingsFieldRowStyle).Children(func() {
		ui.Column().Style(s.Width(190), s.Gap(2)).Children(func() {
			ui.Text(label).Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.SingleLine(true))
			ui.Text(hint).Style(tinyStyle)
		})
		ui.Row().Style(s.Grow(1), s.MinWidth(0), s.Justify(s.End)).Children(control)
	})
}

// settingsModelField is one free-text model field, with the server's
// models suggested as it is typed.
func (a *app) settingsModelField(label string, value *ui.Signal[string], hint, placeholder string) {
	a.settingsFieldRow(label, func() string { return hint }, func() {
		ui.Autocomplete(value, a.modelOptionsFor(value)).Placeholder(placeholder).
			Style(settingsInputStyle, s.Width(300))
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
	settingsScroll(func() {
		ui.Column().Style(s.Gap(8)).Children(func() {
			settingsSectionHead("已连接", nil)
			ui.Show(func() bool { return len(a.mcpStatus.Get()) == 0 }, func() {
				settingsEmpty("这个会话还没有连接 MCP 服务。")
			}, func() {
				ui.Column().Style(settingsCardStyle).Children(func() {
					ui.For(a.mcpStatus, func(it statusItem) string { return it.Name }, func(it statusItem) {
						ui.Row().Style(settingsCardRowStyle).Children(func() {
							ui.Box().Style(s.Width(7), s.Height(7), s.Radius(4), s.Background(s.Palette.Success))
							ui.Text(it.Name).Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.Grow(1), s.SingleLine(true))
							ui.Text(it.Detail).Style(tinyStyle, s.SingleLine(true))
						})
						ui.Show(notLast(a.mcpStatus.Get, func(it statusItem) string { return it.Name }, it.Name), func() {
							ui.Box().Style(dividerStyle)
						})
					})
				})
			})
		})
		ui.Column().Style(s.Gap(8)).Children(func() {
			settingsSectionHead("配置", func() {
				ui.Text(func() string { return fmt.Sprintf("%d 个", len(a.mcpItems.Get())) }).Style(tinyStyle)
				settingsChipButton("添加 MCP 服务", iconPlus, a.openMcpAdd)
				settingsChipButton("导入 JSON", iconFile, a.openMcpImport)
			})
			ui.Show(func() bool { return len(a.mcpItems.Get()) == 0 }, func() {
				settingsEmpty("还没有配置 MCP 服务。可以从字段添加，也可以粘贴 mcpServers JSON 导入。")
			}, func() {
				ui.Column().Style(settingsCardStyle).Children(func() {
					ui.For(a.mcpItems, func(e docEntry) string { return e.Name }, func(e docEntry) {
						a.mcpRow(e)
						ui.Show(notLast(a.mcpItems.Get, func(e docEntry) string { return e.Name }, e.Name), func() {
							ui.Box().Style(dividerStyle)
						})
					})
				})
			})
			ui.Text("环境变量、headers 等完整字段请在 JSON 标签页里编辑。").Style(tinyStyle)
		})
	})
}

// mcpRow is one configured MCP server: its transport, name and command
// or URL.
func (a *app) mcpRow(e docEntry) {
	name := e.Name
	svg := iconTerminal
	if docString(e.Cfg, "url") != "" {
		svg = iconGlobe
	}
	ui.Row().Style(settingsCardRowStyle).Children(func() {
		settingsIconTile(svg)
		ui.Column().Style(s.Grow(1), s.MinWidth(0), s.Gap(2)).Children(func() {
			ui.Text(name).Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.Font("monospace"), s.SingleLine(true))
			ui.Text(mcpSummary(e)).Style(tinyStyle, s.SingleLine(true)).TooltipTruncated()
		})
		ui.Button("移除").Style(s.FontSize(12), pickerStyle, s.TextColor(s.Palette.Danger)).
			OnClick(func() { a.removeMcp(name) })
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
	settingsScroll(func() {
		ui.Column().Style(s.Gap(8)).Children(func() {
			settingsSectionHead("已加载", func() {
				ui.Text(func() string { return fmt.Sprintf("%d 个", len(a.skillItems.Get())) }).Style(tinyStyle)
			})
			ui.Show(func() bool { return len(a.skillItems.Get()) == 0 }, func() {
				settingsEmpty("没有可用的技能。")
			}, func() {
				ui.Column().Style(settingsCardStyle).Children(func() {
					ui.For(a.skillItems, func(sk SkillInfo) string { return sk.Name }, func(sk SkillInfo) {
						ui.Row().Style(settingsCardRowStyle).Children(func() {
							settingsIconTile(iconSparkles)
							ui.Column().Style(s.Grow(1), s.MinWidth(0), s.Gap(2)).Children(func() {
								ui.Text("/"+sk.Name).Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.Font("monospace"), s.SingleLine(true))
								ui.Text(sk.Description).Style(tinyStyle, s.SingleLine(true))
								ui.Text(sk.Dir).Style(tinyStyle, s.SingleLine(true))
							})
						})
						ui.Show(notLast(a.skillItems.Get, func(sk SkillInfo) string { return sk.Name }, sk.Name), func() {
							ui.Box().Style(dividerStyle)
						})
					})
				})
			})
		})
	})
}

// settingsAgentsPane lists the agent types, as the console's env page does.
func (a *app) settingsAgentsPane() {
	settingsScroll(func() {
		ui.Column().Style(s.Gap(8)).Children(func() {
			settingsSectionHead("已加载", func() {
				ui.Text(func() string { return fmt.Sprintf("%d 个", len(a.agentItems.Get())) }).Style(tinyStyle)
			})
			ui.Show(func() bool { return len(a.agentItems.Get()) == 0 }, func() {
				settingsEmpty("没有定义的 Agent。")
			}, func() {
				ui.Column().Style(settingsCardStyle).Children(func() {
					ui.For(a.agentItems, func(ag AgentInfo) string { return ag.Name }, func(ag AgentInfo) {
						detail := ag.Permission
						if ag.Model != "" {
							detail += " · " + shortModel(ag.Model)
						}
						ui.Row().Style(settingsCardRowStyle).Children(func() {
							settingsIconTile(iconAgent)
							ui.Column().Style(s.Grow(1), s.MinWidth(0), s.Gap(2)).Children(func() {
								ui.Text(ag.Name).Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.Font("monospace"), s.SingleLine(true))
								ui.Text(ag.Description).Style(tinyStyle, s.SingleLine(true))
								ui.Text(detail).Style(tinyStyle, s.SingleLine(true))
							})
						})
						ui.Show(notLast(a.agentItems.Get, func(ag AgentInfo) string { return ag.Name }, ag.Name), func() {
							ui.Box().Style(dividerStyle)
						})
					})
				})
			})
		})
	})
}

// settingsToolsPane lists the tools the server exposes, as `/tools` does.
func (a *app) settingsToolsPane() {
	settingsScroll(func() {
		ui.Show(func() bool { return len(a.settingsTools.Get()) == 0 }, func() {
			ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
				ui.Spinner()
				ui.Text("正在读取工具列表…").Style(smallStyle)
			})
		}, func() {
			ui.Column().Style(s.Gap(8)).Children(func() {
				settingsSectionHead("全部工具", func() {
					ui.Text(func() string { return fmt.Sprintf("%d 个", len(a.settingsTools.Get())) }).Style(tinyStyle)
				})
				ui.Column().Style(settingsCardStyle).Children(func() {
					ui.For(a.settingsTools, func(t ToolInfo) string { return t.Name }, func(t ToolInfo) {
						ui.Row().Style(settingsCardRowStyle).Children(func() {
							settingsIconTile(toolIcon(t.Name))
							ui.Column().Style(s.Grow(1), s.MinWidth(0), s.Gap(2)).Children(func() {
								ui.Row().Style(s.Gap(6), s.Align(s.Center), s.MinWidth(0)).Children(func() {
									ui.Text(t.Name).Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.Font("monospace"), s.SingleLine(true))
									ui.Show(func() bool { return t.ReadOnly }, func() {
										ui.Text("只读").Style(pillStyle, tinyStyle)
									})
								})
								ui.Text(truncate(t.Description, 140)).Style(tinyStyle, s.SingleLine(true))
							})
						})
						ui.Show(notLast(a.settingsTools.Get, func(t ToolInfo) string { return t.Name }, t.Name), func() {
							ui.Box().Style(dividerStyle)
						})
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
	settingsScroll(func() {
		ui.Column().Style(settingsCardStyle).Children(func() {
			ui.Column().Style(s.Padding(12, 14), s.Gap(5)).Children(func() {
				ui.Text("DeepSeek API Key").Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.SingleLine(true))
				ui.Text("留空则用环境里的 DEEPSEEK_API_KEY；支持 ${ENV_VAR}").Style(tinyStyle)
				ui.TextInput(a.settingsDeepSeek).Placeholder("sk-… 或 ${DEEPSEEK_API_KEY}").Password(true).
					Style(settingsInputStyle, s.Width(380), s.MarginTop(4))
			})
			ui.Box().Style(dividerStyle)
			ui.Row().Style(settingsCardRowStyle).Children(func() {
				ui.Box().Style(s.Width(7), s.Height(7), s.Radius(4), s.Background(func() s.Color {
					info := a.info.Peek()
					if info == nil || info.Config.DeepSeek == nil {
						return s.Palette.Warning
					}
					return s.Palette.Success
				}))
				ui.Text(func() string { return a.deepSeekStatus() }).
					Style(tinyStyle, s.Grow(1), s.MinWidth(0))
			})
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
	ui.Column().Style(s.Grow(1), s.MinHeight(0), s.Gap(10), s.Padding(16, 22, 18, 22)).Children(func() {
		ui.TextArea(a.settingsText).Lines(12, 40).
			Placeholder("{}").
			OnChange(a.onSettingsJsonChange).
			Style(settingsInputStyle, s.Font("monospace"), s.Padding(10, 12),
				s.Background(s.Palette.Surface), s.Grow(1), s.MinHeight(0))
	})
}

// settingsNotificationsPane holds the desktop app's notification switch,
// system permission state and test actions. The preference lives in the
// app's own preference file and applies immediately.
func (a *app) settingsNotificationsPane() {
	settingsScroll(func() {
		ui.Column().Style(s.Gap(8)).Children(func() {
			settingsSectionHead("桌面通知", nil)
			ui.Column().Style(settingsCardStyle).Children(func() {
				a.settingsFieldRow("通知", func() string {
					return "任务完成、遇到错误，或需要你批准操作/回答问题时提醒"
				}, func() {
					ui.Switch(a.notificationEnabled, "启用桌面通知").OnChange(func() {
						a.setNotificationsEnabled(a.notificationEnabled.Peek())
					})
				})
				ui.Box().Style(dividerStyle)
				ui.Row().Style(settingsCardRowStyle).Children(func() {
					ui.Box().Style(s.Width(7), s.Height(7), s.Radius(4), s.Background(func() s.Color {
						if !a.notificationEnabled.Get() {
							return s.Palette.TextMuted
						}
						if !a.systemNotificationsSupported() || a.notificationDenied.Get() {
							return s.Palette.Warning
						}
						return s.Palette.Success
					}))
					ui.Text(func() string { return a.notificationStatusText() }).
						Style(tinyStyle, s.Grow(1), s.MinWidth(0))
				})
				ui.Box().Style(dividerStyle)
				ui.Row().Style(settingsCardRowStyle).Children(func() {
					ui.Column().Style(s.Grow(1), s.MinWidth(0), s.Gap(2)).Children(func() {
						ui.Text("测试与系统权限").Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.SingleLine(true))
						ui.Text("发送一条测试通知，确认系统是否允许提醒；macOS 的权限开关在系统设置 → 通知 → Harness。").Style(tinyStyle)
					})
					ui.Button("发送测试通知").Style(s.FontSize(12), pickerStyle).
						Disabled(func() bool { return !a.notificationEnabled.Get() }).
						OnClick(a.sendTestNotification)
					if runtime.GOOS == "darwin" {
						ui.Button("打开系统通知设置").Style(s.FontSize(12), pickerStyle).
							OnClick(a.openSystemNotificationSettings)
					}
				})
			})
			ui.Text("通知偏好保存在本机，立即生效。发送测试通知不会创建或修改会话。").Style(tinyStyle)
		})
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
	case uint64:
		return strconv.FormatUint(v, 10)
	case int:
		return strconv.Itoa(v)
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
