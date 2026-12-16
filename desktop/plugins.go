package main

// The plugin browser in the settings dialog: what the harness server's
// plugin endpoints say about the installed plugins, the marketplaces and
// what they offer, and the dialog that installs or configures a plugin
// with the settings its userConfig asks for. Every action goes through the
// server, which edits the settings file; the changes apply at the next
// start or after the server restarts, so each action also refreshes the
// settings doc the dialog holds.

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// PluginInfo is one installed plugin in the detail the server reports:
// what it adds or why it failed, and its settings with whether they are
// answered. A sensitive answer's value never comes back, only that it is
// set.
type PluginInfo struct {
	ID           string         `json:"id"`
	Enabled      bool           `json:"enabled"`
	Description  string         `json:"description"`
	Version      string         `json:"version"`
	Root         string         `json:"root"`
	Parts        []string       `json:"parts"`
	Error        string         `json:"error"`
	Warnings     []string       `json:"warnings"`
	Ignored      []string       `json:"ignored"`
	Unconfigured []string       `json:"unconfigured"`
	Options      []PluginOption `json:"options"`
}

// PluginOption is one setting a plugin's userConfig asks for.
type PluginOption struct {
	Key         string          `json:"key"`
	Title       string          `json:"title"`
	Description string          `json:"description"`
	Kind        string          `json:"kind"`
	Sensitive   bool            `json:"sensitive"`
	Default     json.RawMessage `json:"default"`
	Configured  bool            `json:"configured"`
	Value       json.RawMessage `json:"value"`
}

// MarketplaceInfo is one marketplace the harness knows.
type MarketplaceInfo struct {
	Name       string `json:"name"`
	Source     string `json:"source"`
	AutoUpdate bool   `json:"auto_update"`
	Builtin    bool   `json:"builtin"`
	Personal   bool   `json:"personal"`
}

// AvailableMarketplace is what one marketplace offers; Error says why its
// catalog could not be fetched.
type AvailableMarketplace struct {
	Name    string            `json:"name"`
	Error   string            `json:"error"`
	Plugins []AvailablePlugin `json:"plugins"`
}

// AvailablePlugin is one plugin a marketplace offers, with what is
// installed of it; Enabled is null when it is not installed.
type AvailablePlugin struct {
	ID          string `json:"id"`
	Name        string `json:"name"`
	Description string `json:"description"`
	Version     string `json:"version"`
	Category    string `json:"category"`
	Installed   bool   `json:"installed"`
	Enabled     *bool  `json:"enabled"`
}

// pluginOptionInput is one field of the plugin dialog's settings form: the
// option it answers and the text the user typed.
type pluginOptionInput struct {
	Opt         PluginOption
	Value       *ui.Signal[string]
	Placeholder string
}

func (c *client) listPlugins(ctx context.Context) ([]PluginInfo, error) {
	var out struct {
		Plugins []PluginInfo `json:"plugins"`
	}
	if err := c.do(ctx, http.MethodGet, "/api/plugins", nil, &out); err != nil {
		return nil, err
	}
	return out.Plugins, nil
}

func (c *client) listPluginMarketplaces(ctx context.Context) ([]MarketplaceInfo, error) {
	var out struct {
		Marketplaces []MarketplaceInfo `json:"marketplaces"`
	}
	if err := c.do(ctx, http.MethodGet, "/api/plugins/marketplaces", nil, &out); err != nil {
		return nil, err
	}
	return out.Marketplaces, nil
}

// listAvailablePlugins fetches what each known marketplace offers; the
// first call clones the git catalogs and can take a while.
func (c *client) listAvailablePlugins(ctx context.Context) ([]AvailableMarketplace, error) {
	var out struct {
		Marketplaces []AvailableMarketplace `json:"marketplaces"`
	}
	if err := c.do(ctx, http.MethodGet, "/api/plugins/available", nil, &out); err != nil {
		return nil, err
	}
	return out.Marketplaces, nil
}

func (c *client) pluginDetails(ctx context.Context, id string) (*PluginInfo, error) {
	var out PluginInfo
	if err := c.do(ctx, http.MethodGet, "/api/plugins/details?id="+url.QueryEscape(id), nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *client) installPlugin(ctx context.Context, id string, options, secrets map[string]any) ([]string, error) {
	return pluginAnswered(c, ctx, "/api/plugins/install", id, options, secrets)
}

func (c *client) configurePlugin(ctx context.Context, id string, options, secrets map[string]any) ([]string, error) {
	return pluginAnswered(c, ctx, "/api/plugins/configure", id, options, secrets)
}

func pluginAnswered(c *client, ctx context.Context, path, id string, options, secrets map[string]any) ([]string, error) {
	var out struct {
		Lines []string `json:"lines"`
	}
	body := map[string]any{"id": id}
	if len(options) > 0 {
		body["options"] = options
	}
	if len(secrets) > 0 {
		body["secrets"] = secrets
	}
	if err := c.do(ctx, http.MethodPost, path, body, &out); err != nil {
		return nil, err
	}
	return out.Lines, nil
}

func (c *client) uninstallPlugin(ctx context.Context, id string, keepData bool) ([]string, error) {
	var out struct {
		Lines []string `json:"lines"`
	}
	body := map[string]any{"id": id, "keep_data": keepData}
	if err := c.do(ctx, http.MethodPost, "/api/plugins/uninstall", body, &out); err != nil {
		return nil, err
	}
	return out.Lines, nil
}

func (c *client) setPluginEnabled(ctx context.Context, id string, enabled bool) ([]string, error) {
	var out struct {
		Lines []string `json:"lines"`
	}
	body := map[string]any{"id": id, "enabled": enabled}
	if err := c.do(ctx, http.MethodPost, "/api/plugins/enable", body, &out); err != nil {
		return nil, err
	}
	return out.Lines, nil
}

func (c *client) updatePlugins(ctx context.Context) ([]string, error) {
	var out struct {
		Lines []string `json:"lines"`
	}
	if err := c.do(ctx, http.MethodPost, "/api/plugins/update", map[string]any{}, &out); err != nil {
		return nil, err
	}
	return out.Lines, nil
}

func (c *client) addMarketplace(ctx context.Context, source string, autoUpdate bool) ([]string, error) {
	var out struct {
		Lines []string `json:"lines"`
	}
	body := map[string]any{"source": source, "auto_update": autoUpdate}
	if err := c.do(ctx, http.MethodPost, "/api/plugins/marketplaces/add", body, &out); err != nil {
		return nil, err
	}
	return out.Lines, nil
}

func (c *client) removeMarketplace(ctx context.Context, name string) ([]string, error) {
	var out struct {
		Lines []string `json:"lines"`
	}
	body := map[string]any{"name": name}
	if err := c.do(ctx, http.MethodPost, "/api/plugins/marketplaces/remove", body, &out); err != nil {
		return nil, err
	}
	return out.Lines, nil
}

// refreshPluginData fetches the installed plugins and the marketplaces the
// server knows, for the settings' plugin browser.
func (a *app) refreshPluginData() {
	cl := a.client()
	if cl == nil {
		return
	}
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
		defer cancel()
		plugins, err1 := cl.listPlugins(ctx)
		markets, err2 := cl.listPluginMarketplaces(ctx)
		a.post(func() {
			if err1 == nil {
				a.pluginList.Set(plugins)
			}
			if err2 == nil {
				a.pluginMarkets.Set(markets)
			}
		})
	}()
}

// refreshPluginCatalog fetches what the marketplaces offer; the first call
// clones their git repositories.
func (a *app) refreshPluginCatalog() {
	cl := a.client()
	if cl == nil {
		return
	}
	a.pluginErr.Set("")
	a.pluginBusy.Set(true)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 300*time.Second)
		defer cancel()
		available, err := cl.listAvailablePlugins(ctx)
		a.post(func() {
			a.pluginBusy.Set(false)
			if err != nil {
				a.pluginErr.Set(err.Error())
				return
			}
			a.pluginAvailable.Set(available)
			if strings.TrimSpace(a.pluginAvailMarket.Get()) == "" && len(available) > 0 {
				a.pluginAvailMarket.Set(available[0].Name)
			}
		})
	}()
}

// pluginAction runs a plugin management call with a spinner, toasts its
// first line and refreshes the browser and the settings doc afterwards.
func (a *app) pluginAction(what string, call func(cl *client, ctx context.Context) ([]string, error)) {
	cl := a.client()
	if cl == nil {
		a.toast("harness 服务尚未就绪")
		return
	}
	a.pluginErr.Set("")
	a.pluginBusy.Set(true)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 300*time.Second)
		defer cancel()
		lines, err := call(cl, ctx)
		a.post(func() {
			a.pluginBusy.Set(false)
			if err != nil {
				a.pluginErr.Set(err.Error())
				a.toast(err.Error())
				return
			}
			message := what
			if len(lines) > 0 {
				message = lines[0]
			}
			a.toast(message)
			a.refreshPluginData()
			a.reloadSettingsDoc()
		})
	}()
}

// setPlugin turns an installed plugin on or off.
func (a *app) setPlugin(id string, enabled bool) {
	a.pluginAction(fmt.Sprintf("%s %s", map[bool]string{true: "已启用", false: "已停用"}[enabled], id),
		func(cl *client, ctx context.Context) ([]string, error) {
			return cl.setPluginEnabled(ctx, id, enabled)
		})
}

// askUninstallPlugin opens the confirmation for removing a plugin.
func (a *app) askUninstallPlugin(id string) {
	a.pluginUninstallID.Set(id)
	a.pluginUninstallAsk.Set(true)
}

func (a *app) uninstallPlugin() {
	id := a.pluginUninstallID.Get()
	a.pluginUninstallAsk.Set(false)
	a.pluginAction("已卸载 "+id, func(cl *client, ctx context.Context) ([]string, error) {
		return cl.uninstallPlugin(ctx, id, false)
	})
}

// askRemoveMarket opens the confirmation for removing a marketplace, which
// takes the plugins installed from it along.
func (a *app) askRemoveMarket(name string) {
	a.pluginMarketName.Set(name)
	a.pluginMarketAsk.Set(true)
}

func (a *app) removeMarket() {
	name := a.pluginMarketName.Get()
	a.pluginMarketAsk.Set(false)
	a.pluginAction("已移除市场 "+name, func(cl *client, ctx context.Context) ([]string, error) {
		return cl.removeMarketplace(ctx, name)
	})
}

// addMarket adds the marketplace the input holds.
func (a *app) addMarket() {
	source := strings.TrimSpace(a.pluginMarketSrc.Get())
	if source == "" {
		a.pluginErr.Set("请填写市场来源：owner/repo、git URL、目录或 marketplace.json")
		return
	}
	auto := a.pluginMarketAuto.Get()
	a.pluginAction("市场已添加", func(cl *client, ctx context.Context) ([]string, error) {
		return cl.addMarketplace(ctx, source, auto)
	})
}

// openPluginDialog fetches plugin `id`'s detail and shows it: installing it
// (with a preview of what it adds and the settings form its userConfig
// builds), answering its settings again, or just reading it.
func (a *app) openPluginDialog(id, mode string) {
	a.pluginDlgMode.Set(mode)
	a.pluginDlgErr.Set("")
	a.pluginDlgInfo.Set(nil)
	a.pluginInputs.Set(nil)
	a.pluginAsk.Set(true)
	cl := a.client()
	if cl == nil {
		a.pluginDlgErr.Set("harness 服务尚未就绪")
		return
	}
	a.pluginBusy.Set(true)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 300*time.Second)
		defer cancel()
		info, err := cl.pluginDetails(ctx, id)
		a.post(func() {
			a.pluginBusy.Set(false)
			if err != nil {
				a.pluginDlgErr.Set(err.Error())
				return
			}
			a.pluginDlgInfo.Set(info)
			var inputs []pluginOptionInput
			for _, opt := range info.Options {
				input := pluginOptionInput{Opt: opt, Value: ui.NewSignal("")}
				switch {
				case opt.Sensitive && opt.Configured:
					input.Placeholder = "已设置；留空则保持不变"
				case opt.Configured:
					input.Value.Set(optionValueText(opt.Value))
				case len(opt.Default) > 0 && string(opt.Default) != "null":
					input.Value.Set(optionValueText(opt.Default))
				}
				inputs = append(inputs, input)
			}
			a.pluginInputs.Set(inputs)
		})
	}()
}

// submitPluginDialog sends the form's answers and installs or configures
// the plugin the dialog shows.
func (a *app) submitPluginDialog() {
	info := a.pluginDlgInfo.Get()
	if info == nil {
		return
	}
	options := map[string]any{}
	secrets := map[string]any{}
	for _, in := range a.pluginInputs.Get() {
		text := strings.TrimSpace(in.Value.Get())
		if text == "" {
			continue
		}
		value, err := optionValue(in.Opt.Kind, text)
		if err != nil {
			a.pluginDlgErr.Set(fmt.Sprintf("%s：%v", in.Opt.Key, err))
			return
		}
		if in.Opt.Sensitive {
			secrets[in.Opt.Key] = value
		} else {
			options[in.Opt.Key] = value
		}
	}
	mode := a.pluginDlgMode.Get()
	cl := a.client()
	if cl == nil {
		a.pluginDlgErr.Set("harness 服务尚未就绪")
		return
	}
	a.pluginDlgErr.Set("")
	a.pluginBusy.Set(true)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 300*time.Second)
		defer cancel()
		var lines []string
		var err error
		if mode == "configure" {
			lines, err = cl.configurePlugin(ctx, info.ID, options, secrets)
		} else {
			lines, err = cl.installPlugin(ctx, info.ID, options, secrets)
		}
		a.post(func() {
			a.pluginBusy.Set(false)
			if err != nil {
				a.pluginDlgErr.Set(err.Error())
				return
			}
			a.pluginAsk.Set(false)
			message := "已保存"
			if len(lines) > 0 {
				message = lines[0]
			}
			a.toast(message)
			a.refreshPluginData()
			a.reloadSettingsDoc()
		})
	}()
}

// optionValue converts one typed answer to the value the settings hold,
// as the CLI's `plugin configure` does.
func optionValue(kind, text string) (any, error) {
	switch kind {
	case "number":
		n, err := parseNumber(text)
		if err != nil {
			return nil, fmt.Errorf("%q 不是数字", text)
		}
		return n, nil
	case "boolean":
		switch strings.ToLower(text) {
		case "y", "yes", "true", "1", "on":
			return true, nil
		case "n", "no", "false", "0", "off":
			return false, nil
		}
		return nil, fmt.Errorf("%q 不是 true/false", text)
	case "directory", "file":
		return expandHomePath(text), nil
	default:
		return text, nil
	}
}

func parseNumber(text string) (any, error) {
	n, err := strconv.ParseFloat(text, 64)
	if err != nil {
		return nil, err
	}
	if n == float64(int64(n)) && n > -1e15 && n < 1e15 {
		return int64(n), nil
	}
	return n, nil
}

// expandHomePath resolves a leading `~`, as the CLI does for directory and
// file answers.
func expandHomePath(p string) string {
	if strings.HasPrefix(p, "~/") {
		if home, err := os.UserHomeDir(); err == nil {
			return filepath.Join(home, p[2:])
		}
	}
	return p
}

// optionValueText is one setting's stored value as the form shows it: a
// string as it is, anything else as its JSON.
func optionValueText(raw json.RawMessage) string {
	if len(raw) == 0 {
		return ""
	}
	var v any
	if json.Unmarshal(raw, &v) != nil {
		return string(raw)
	}
	if str, ok := v.(string); ok {
		return str
	}
	b, err := json.Marshal(v)
	if err != nil {
		return ""
	}
	return string(b)
}

// settingsPluginsPane is the plugin browser: what is installed and its
// actions, the marketplaces, and what they offer. Everything goes through
// the harness server, which edits the settings file; the changes apply at
// the next start or after the server restarts.
func (a *app) settingsPluginsPane() {
	settingsScroll(func() {
		ui.Row().Style(s.Gap(6), s.Align(s.Center), s.Justify(s.End)).Children(func() {
			ui.Show(func() bool { return a.pluginBusy.Get() }, func() { ui.Spinner() })
			ui.Button("更新全部").Style(s.FontSize(12), pickerStyle).
				Disabled(func() bool { return a.pluginBusy.Get() }).
				Tooltip("拉取每个插件和市场位的最新版本").
				OnClick(func() {
					a.pluginAction("已更新插件", func(cl *client, ctx context.Context) ([]string, error) {
						return cl.updatePlugins(ctx)
					})
				})
			ui.Button("刷新目录").Style(s.FontSize(12), pickerStyle).
				Disabled(func() bool { return a.pluginBusy.Get() }).
				Tooltip("重新获取各市场提供的插件列表").
				OnClick(a.refreshPluginCatalog)
		})
		ui.Show(func() bool { return a.pluginErr.Get() != "" }, func() {
			settingsErrorBanner(func() string { return a.pluginErr.Get() })
		})
		a.pluginInstalledSection()
		a.pluginMarketSection()
		a.pluginDiscoverSection()
	})
}

// pluginInstalledSection lists the installed plugins with their state.
func (a *app) pluginInstalledSection() {
	ui.Column().Style(s.Gap(8)).Children(func() {
		settingsSectionHead("已安装", func() {
			ui.Text(func() string { return fmt.Sprintf("%d 个", len(a.pluginList.Get())) }).Style(tinyStyle)
		})
		ui.Show(func() bool { return len(a.pluginList.Get()) == 0 }, func() {
			settingsEmpty("还没有安装插件；在「发现」里浏览，或先添加一个市场。")
		}, func() {
			ui.Column().Style(s.Gap(6)).Children(func() {
				ui.For(a.pluginList, func(p PluginInfo) string { return p.ID }, func(p PluginInfo) {
					a.pluginInstalledRow(p)
				})
			})
		})
	})
}

// pluginInstalledRow is one installed plugin's card: its id, state and
// actions, what it adds or why it failed, and its warnings.
func (a *app) pluginInstalledRow(p PluginInfo) {
	ui.Column().Style(settingsBlockStyle).Children(func() {
		ui.Row().Style(s.Gap(8), s.Align(s.Center), s.MinWidth(0)).Children(func() {
			ui.Text(p.ID).Style(boldStyle, s.FontSize(13), s.SingleLine(true), s.Grow(1))
			if p.Version != "" {
				ui.Text("v" + p.Version).Style(tinyStyle)
			}
			if p.Enabled {
				ui.Text("已启用").Style(pillStyle, tinyStyle, s.TextColor(s.Palette.Success))
			} else {
				ui.Text("已停用").Style(pillStyle, tinyStyle)
			}
			ui.Button("详情").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.openPluginDialog(p.ID, "detail") })
			ui.Show(func() bool { return len(p.Options) > 0 || len(p.Unconfigured) > 0 }, func() {
				ui.Button("配置").Style(s.FontSize(12), pickerStyle).
					OnClick(func() { a.openPluginDialog(p.ID, "configure") })
			})
			ui.Show(func() bool { return p.Enabled }, func() {
				ui.Button("停用").Style(s.FontSize(12), pickerStyle).
					OnClick(func() { a.setPlugin(p.ID, false) })
			}, func() {
				ui.Button("启用").Style(s.FontSize(12), pickerStyle).
					OnClick(func() { a.setPlugin(p.ID, true) })
			})
			ui.Button("卸载").Style(s.FontSize(12), pickerStyle, s.TextColor(s.Palette.Danger)).
				OnClick(func() { a.askUninstallPlugin(p.ID) })
		})
		if p.Error != "" {
			ui.Text("⚠ "+truncate(p.Error, 140)).Style(tinyStyle, s.TextColor(s.Palette.Danger))
		} else if len(p.Parts) > 0 {
			ui.Text(strings.Join(p.Parts, " · ")).Style(tinyStyle, s.SingleLine(true))
		}
		for _, w := range p.Warnings {
			ui.Text("! "+truncate(w, 140)).Style(tinyStyle, s.SingleLine(true))
		}
		if len(p.Description) > 0 {
			ui.Text(truncate(p.Description, 140)).Style(tinyStyle, s.SingleLine(true))
		}
	})
}

// pluginMarketSection lists the marketplaces and adds a new one.
func (a *app) pluginMarketSection() {
	ui.Column().Style(s.Gap(8)).Children(func() {
		settingsSectionHead("市场", func() {
			ui.Text(func() string { return fmt.Sprintf("%d 个", len(a.pluginMarkets.Get())) }).Style(tinyStyle)
		})
		ui.Show(func() bool { return len(a.pluginMarkets.Get()) == 0 }, func() {
			settingsEmpty("还没有市场；官方市场（claude-plugins-official、openai-curated）已内置。")
		}, func() {
			ui.Column().Style(settingsCardStyle).Children(func() {
				ui.For(a.pluginMarkets, func(m MarketplaceInfo) string { return m.Name }, func(m MarketplaceInfo) {
					ui.Row().Style(settingsCardRowStyle).Children(func() {
						ui.Text(m.Name).Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.Font("monospace"), s.SingleLine(true))
						badge := marketBadge(m)
						ui.Text(strings.TrimSpace(badge+" "+m.Source)).
							Style(tinyStyle, s.Grow(1), s.SingleLine(true)).TooltipTruncated()
						ui.Show(func() bool { return !m.Builtin }, func() {
							ui.Button("移除").Style(s.FontSize(12), pickerStyle, s.TextColor(s.Palette.Danger)).
								OnClick(func() { a.askRemoveMarket(m.Name) })
						})
					})
					ui.Show(notLast(a.pluginMarkets.Get, func(m MarketplaceInfo) string { return m.Name }, m.Name), func() {
						ui.Box().Style(dividerStyle)
					})
				})
			})
		})
		ui.Row().Style(settingsBlockStyle, s.Direction(s.Horizontal), s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.TextInput(a.pluginMarketSrc).Placeholder("owner/repo、git URL、目录或 marketplace.json").
				Style(settingsInputStyle, s.Grow(1), s.MinWidth(0))
			ui.Checkbox(a.pluginMarketAuto, "自动更新").Style(s.FontSize(12))
			settingsChipButton("添加市场", iconPlus, a.addMarket)
		})
	})
}

// marketBadge is the short mark a marketplace row shows next to its name.
func marketBadge(m MarketplaceInfo) string {
	switch {
	case m.Builtin:
		return "内置"
	case m.Personal:
		return "个人"
	case m.AutoUpdate:
		return "自动更新"
	default:
		return ""
	}
}

// pluginDiscoverSection lists what the chosen marketplace offers, filtered
// by the search field.
func (a *app) pluginDiscoverSection() {
	ui.Column().Style(s.Gap(8)).Children(func() {
		settingsSectionHead("发现", nil)
		ui.Row().Style(s.Gap(6), s.Align(s.Center)).Children(func() {
			ui.Select(a.pluginAvailMarket, a.pluginMarketNames).Style(settingsInputStyle, s.Width(200))
			ui.TextInput(a.pluginSearch).Placeholder("搜索插件").
				Style(settingsInputStyle, s.Grow(1), s.MinWidth(0))
		})
		ui.Show(func() bool { return a.selectedMarketErr() != "" }, func() {
			settingsErrorBanner(func() string { return truncate(a.selectedMarketErr(), 140) })
		})
		ui.Show(func() bool {
			return a.pluginBusy.Get() && len(a.pluginAvailable.Get()) == 0
		}, func() {
			ui.Row().Style(s.Gap(6), s.Align(s.Center)).Children(func() {
				ui.Spinner()
				ui.Text("正在获取市场目录（第一次要克隆市场仓库，可能较慢）…").Style(smallStyle)
			})
		}, func() {
			ui.Show(func() bool { return len(a.pluginAvailItems.Get()) == 0 }, func() {
				settingsEmpty("这个市场没有可显示的插件；点「刷新目录」获取列表。")
			}, func() {
				ui.Column().Style(settingsCardStyle).Children(func() {
					ui.For(a.pluginAvailItems, func(p AvailablePlugin) string { return p.ID }, func(p AvailablePlugin) {
						a.pluginDiscoverRow(p)
						ui.Show(notLast(a.pluginAvailItems.Get, func(p AvailablePlugin) string { return p.ID }, p.ID), func() {
							ui.Box().Style(dividerStyle)
						})
					})
				})
			})
		})
	})
}

// selectedMarketErr is the error of the marketplace the discover section
// shows, or "" when it loaded or none is chosen.
func (a *app) selectedMarketErr() string {
	for _, m := range a.pluginAvailable.Get() {
		if m.Name == a.pluginAvailMarket.Get() {
			return m.Error
		}
	}
	return ""
}

// marketplaceNames are the marketplaces' names, for the discover picker.
func marketplaceNames(available []AvailableMarketplace) []string {
	out := make([]string, 0, len(available))
	for _, m := range available {
		out = append(out, m.Name)
	}
	return out
}

// pluginDiscoverRow is one plugin a marketplace offers: its name and
// description, and the button its state calls for.
func (a *app) pluginDiscoverRow(p AvailablePlugin) {
	ui.Row().Style(settingsCardRowStyle).Children(func() {
		ui.Column().Style(s.Grow(1), s.MinWidth(0)).Children(func() {
			ui.Row().Style(s.Gap(6), s.Align(s.Center)).Children(func() {
				ui.Text(p.Name).Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.SingleLine(true))
				if p.Category != "" {
					ui.Text(p.Category).Style(tinyStyle)
				}
				if p.Version != "" {
					ui.Text("v" + p.Version).Style(tinyStyle)
				}
			})
			if p.Description != "" {
				ui.Text(truncate(p.Description, 110)).Style(tinyStyle, s.SingleLine(true))
			}
		})
		enabled := p.Enabled != nil && *p.Enabled
		ui.Show(func() bool { return enabled }, func() {
			ui.Text("已启用").Style(tinyStyle)
			ui.Button("详情").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.openPluginDialog(p.ID, "detail") })
		}, func() {
			ui.Show(func() bool { return p.Installed }, func() {
				ui.Button("启用").Style(s.FontSize(12), pickerStyle).
					OnClick(func() { a.setPlugin(p.ID, true) })
			}, func() {
				ui.Button("安装").Style(s.FontSize(12), pickerStyle).
					OnClick(func() { a.openPluginDialog(p.ID, "install") })
			})
		})
	})
}

// pluginDialog shows one plugin's detail, and installs or configures it
// with the settings form its userConfig builds.
func (a *app) pluginDialog() {
	ui.Dialog(a.pluginAsk, func(panel ui.Element) {
		panel.Style(s.Width(560), s.MaxWidth(640), s.MaxHeight(700), dialogPanelStyle)
		panel.Children(func() { a.pluginDialogPane() })
	})
}

func (a *app) pluginDialogPane() {
	ui.Column().Style(s.Grow(1), s.MinHeight(0), s.Gap(10)).Children(func() {
		ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
			ui.Text(func() string {
				switch a.pluginDlgMode.Get() {
				case "install":
					return "安装插件"
				case "configure":
					return "配置插件"
				default:
					return "插件详情"
				}
			}).Style(s.FontSize(16), s.FontWeight(s.Semibold))
			ui.Show(func() bool { return a.pluginBusy.Get() }, func() { ui.Spinner() })
			ui.Box().Style(s.Grow(1))
			ui.Button("关闭").Style(s.FontSize(12), pickerStyle).
				OnClick(func() { a.pluginAsk.Set(false) })
		})
		ui.Show(func() bool { return a.pluginDlgErr.Get() != "" }, func() {
			ui.Text(func() string { return a.pluginDlgErr.Get() }).Style(smallStyle, s.TextColor(s.Palette.Danger))
		})
		ui.Show(func() bool { return a.pluginDlgInfo.Get() == nil && !a.pluginBusy.Get() }, func() {
			ui.Text("读取插件信息…").Style(smallStyle)
		})
		ui.Show(func() bool { return a.pluginDlgInfo.Get() != nil }, func() {
			a.pluginDialogBody(a.pluginDlgInfo.Get())
		})
		ui.Row().Style(s.Gap(8), s.Justify(s.End)).Children(func() {
			ui.Show(func() bool { return a.pluginDlgMode.Get() == "detail" && a.pluginDlgInfo.Get() != nil }, func() {
				ui.Show(func() bool { return len(a.pluginDlgInfo.Get().Options) > 0 }, func() {
					ui.Button("配置").Style(s.FontSize(12), pickerStyle).
						OnClick(func() { a.openPluginDialog(a.pluginDlgInfo.Get().ID, "configure") })
				})
			})
			ui.Show(func() bool { return a.pluginDlgMode.Get() != "detail" }, func() {
				ui.PrimaryButton(func() string {
					if a.pluginDlgMode.Get() == "configure" {
						return "保存"
					}
					return "安装"
				}).Style(s.FontSize(12)).
					Disabled(func() bool { return a.pluginBusy.Get() || a.pluginDlgInfo.Get() == nil }).
					OnClick(a.submitPluginDialog)
			})
		})
	})
}

// pluginDialogBody is the dialog's scrollable content: the plugin's detail
// and, in the install and configure modes, its settings form.
func (a *app) pluginDialogBody(info *PluginInfo) {
	ui.ScrollView().Style(s.Grow(1), s.MinHeight(0)).Children(func() {
		ui.Column().Style(s.Gap(8), s.Padding(2, 2, 6, 2)).Children(func() {
			ui.Row().Style(s.Gap(8), s.Align(s.Center)).Children(func() {
				ui.Text(info.ID).Style(boldStyle, s.FontSize(13), s.Font("monospace"))
				if info.Version != "" {
					ui.Text("v" + info.Version).Style(tinyStyle)
				}
			})
			if info.Description != "" {
				ui.Text(info.Description).Style(smallStyle)
			}
			if info.Error != "" {
				ui.Text("⚠ "+info.Error).Style(smallStyle, s.TextColor(s.Palette.Danger))
			} else if len(info.Parts) > 0 {
				ui.Column().Style(s.Gap(2)).Children(func() {
					ui.Text("将安装").Style(smallStyle)
					for _, part := range info.Parts {
						ui.Text("  · " + part).Style(tinyStyle)
					}
				})
			}
			for _, w := range info.Warnings {
				ui.Text("! "+w).Style(tinyStyle, s.TextColor(s.Palette.Danger))
			}
			for _, ig := range info.Ignored {
				ui.Text("- 不使用：" + ig).Style(tinyStyle)
			}
			ui.Show(func() bool { return len(info.Unconfigured) > 0 }, func() {
				ui.Text("还缺少这些设置："+strings.Join(info.Unconfigured, ", ")).
					Style(tinyStyle, s.TextColor(s.Palette.Danger))
			})
			ui.Show(func() bool { return len(a.pluginInputs.Get()) > 0 }, func() {
				ui.Box().Style(dividerStyle)
				ui.Text("插件的设置").Style(sectionStyle, s.Padding(0))
				ui.For(a.pluginInputs, func(in pluginOptionInput) string { return in.Opt.Key }, func(in pluginOptionInput) {
					a.pluginOptionField(in)
				})
			})
		})
	})
}

// pluginOptionField is one setting of the plugin's userConfig: its label,
// description and input, masked when it is sensitive.
func (a *app) pluginOptionField(in pluginOptionInput) {
	label := in.Opt.Key
	if in.Opt.Title != "" {
		label = in.Opt.Title
	}
	ui.Column().Style(s.Gap(3)).Children(func() {
		ui.Text(label + "（" + in.Opt.Kind + "）").Style(smallStyle)
		if in.Opt.Description != "" {
			ui.Text(in.Opt.Description).Style(tinyStyle)
		}
		ui.TextInput(in.Value).Password(in.Opt.Sensitive).Placeholder(in.Placeholder).Style(s.FontSize(12))
	})
}

// uninstallDialog asks before removing a plugin, as its files and data go
// with it.
func (a *app) uninstallDialog() {
	ui.AlertDialog(a.pluginUninstallAsk, "卸载插件？",
		func() string {
			return "插件「" + a.pluginUninstallID.Get() + "」会被卸载，它的缓存和数据目录会一并删除。"
		},
		ui.AlertButton{Label: "取消"},
		ui.AlertButton{Label: "卸载", Destructive: true, OnClick: a.uninstallPlugin},
	)
}

// removeMarketDialog asks before removing a marketplace, which takes the
// plugins installed from it along.
func (a *app) removeMarketDialog() {
	ui.AlertDialog(a.pluginMarketAsk, "移除市场？",
		func() string {
			return "市场「" + a.pluginMarketName.Get() + "」和从它安装的插件都会被移除。"
		},
		ui.AlertButton{Label: "取消"},
		ui.AlertButton{Label: "移除", Destructive: true, OnClick: a.removeMarket},
	)
}

// availableEqual compares the discover rows by id, so the list redraws
// only when what the marketplace offers changes.
func availableEqual(a, b []AvailablePlugin) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i].ID != b[i].ID || a[i].Installed != b[i].Installed ||
			(a[i].Enabled == nil) != (b[i].Enabled == nil) ||
			(a[i].Enabled != nil && *a[i].Enabled != *b[i].Enabled) {
			return false
		}
	}
	return true
}
