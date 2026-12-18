package main

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"github.com/egoist/mygo/ui"
)

// TestAddProviderDialog walks the add-provider flow: the 添加供应商 button
// opens the dialog, the dialog's fields configure the provider, and 确定
// puts it into the settings doc, where its card renders.
func TestAddProviderDialog(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	var info Info
	info.Config.Text = `{
		"providers": {
			"anthropic": {"protocol": "anthropic", "models": {"claude-sonnet-4": {}}}
		}
	}`
	a.loadSettings(&info)
	a.settingsAsk.Set(true)
	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()

	if err := tt.Click("添加供应商"); err != nil {
		t.Fatalf("添加供应商 not clickable: %v", err)
	}
	if !a.providerAsk.Peek() {
		t.Fatal("the provider dialog did not open")
	}
	if !tt.HasText("Base URL") {
		t.Fatalf("the dialog's fields did not render; have %v", tt.Texts())
	}
	if err := tt.Focus("如 anthropic；模型写作 名称/模型"); err != nil {
		t.Fatal(err)
	}
	tt.Type("openai")
	if err := tt.Focus("https://api.example.com"); err != nil {
		t.Fatal(err)
	}
	tt.Type("https://api.openai.com/v1")
	if err := tt.Click("确定"); err != nil {
		t.Fatalf("确定 not clickable: %v", err)
	}
	if a.providerAsk.Peek() {
		t.Error("the dialog stayed open after 确定")
	}
	providers := docMap(a.settingsDoc.Get(), "providers")
	cfg := docMap(providers, "openai")
	if cfg == nil {
		t.Fatalf("the provider was not added; providers %v", providers)
	}
	if docString(cfg, "base_url") != "https://api.openai.com/v1" {
		t.Errorf("base_url %q", docString(cfg, "base_url"))
	}
	if len(a.providerItems.Get()) != 2 {
		t.Errorf("providerItems has %d entries", len(a.providerItems.Get()))
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
}

// TestEditProviderDialogRenaming checks that editing a provider through the
// dialog and changing its name moves the entry.
func TestEditProviderDialogRenaming(t *testing.T) {
	a := testApp()
	var info Info
	info.Config.Text = `{"providers": {"old": {"protocol": "anthropic", "models": {"m1": {}}}}}`
	a.loadSettings(&info)
	a.openProviderDialog("old")
	if a.providerDlgName.Peek() != "old" || a.providerDlgModels.Peek() != "m1" {
		t.Fatalf("the dialog did not load the provider: name %q models %q",
			a.providerDlgName.Peek(), a.providerDlgModels.Peek())
	}
	a.providerDlgName.Set("new")
	a.saveProviderDialog()
	providers := docMap(a.settingsDoc.Get(), "providers")
	if _, ok := providers["old"]; ok {
		t.Error("the old name survived the rename")
	}
	if docMap(providers, "new") == nil {
		t.Error("the renamed provider is missing")
	}
}

// TestModelDialogAppliesMultimodalAndParams walks the per-model editor: the
// model dialog saves limits, effort, price, extra_body and the multimodal
// switch into the provider dialog, and the provider dialog keeps that config
// for the listed models and the existing config for the untoched ones.
func TestModelDialogAppliesMultimodalAndParams(t *testing.T) {
	a := testApp()
	var info Info
	info.Config.Text = `{
		"providers": {
			"gw": {
				"protocol": "anthropic",
				"base_url": "https://gw.example.com",
				"models": {
					"m": {"context_window": 1000},
					"text": {"multimodal": true}
				}
			}
		}
	}`
	a.loadSettings(&info)
	a.openProviderDialog("gw")
	a.openProviderModelDialog("text")
	if !a.providerModelMultimodal.Peek() {
		t.Fatal("multimodal=true did not load as supported")
	}
	a.providerModelMultimodal.Set(false)
	a.providerModelMaxTokens.Set("4096")
	a.providerModelCtxWindow.Set("64000")
	a.providerModelEffort.Set("high")
	a.providerModelPriceInput.Set("1.25")
	a.providerModelPriceOutput.Set("10")
	a.providerModelPriceCacheR.Set("0.5")
	a.providerModelExtraBody.Set(`{"reasoning": {"effort": "high"}}`)
	a.saveProviderModelDialog()
	if a.providerModelAsk.Peek() {
		t.Fatal("the model dialog stayed open after 确定")
	}
	cfg := a.providerDlgModelConfigs["text"]
	if on, ok := cfg["multimodal"].(bool); !ok || on {
		t.Errorf("multimodal = %v", cfg["multimodal"])
	}
	if got := docNumber(cfg, "max_tokens"); got != "4096" {
		t.Errorf("max_tokens = %q", got)
	}
	if got := docNumber(cfg, "context_window"); got != "64000" {
		t.Errorf("context_window = %q", got)
	}
	if got := docString(cfg, "effort"); got != "high" {
		t.Errorf("effort = %q", got)
	}
	if price := docMap(cfg, "price"); price["input"] != 1.25 || price["output"] != 10.0 || price["cache_read"] != 0.5 {
		t.Errorf("price = %v", price)
	}
	if docMap(cfg, "extra_body") == nil {
		t.Errorf("extra_body missing: %v", cfg)
	}

	// An invalid extra_body keeps the dialog open and reports why.
	a.openProviderModelDialog("text")
	a.providerModelExtraBody.Set("[1, 2]")
	a.saveProviderModelDialog()
	if !a.providerModelAsk.Peek() || a.providerModelErr.Peek() == "" {
		t.Fatal("invalid extra_body was accepted")
	}
	if _, ok := a.providerDlgModelConfigs["text"]["multimodal"].(bool); !ok {
		t.Fatal("a rejected edit changed the stored model config")
	}
	a.saveProviderDialog()

	providers := docMap(a.settingsDoc.Get(), "providers")
	gw := docMap(providers, "gw")
	models := docMap(gw, "models")
	text := docMap(models, "text")
	if on, ok := text["multimodal"].(bool); !ok || on {
		t.Errorf("saved multimodal = %v", text["multimodal"])
	}
	if got := docNumber(text, "max_tokens"); got != "4096" {
		t.Errorf("saved max_tokens = %q", got)
	}
	if got := docNumber(docMap(models, "m"), "context_window"); got != "1000" {
		t.Errorf("untouched model context_window = %q", got)
	}
}

func TestProviderModelEditorRenders(t *testing.T) {
	a := testApp()
	var info Info
	info.Config.Text = `{"providers": {"gw": {"protocol": "anthropic", "models": {"text": {"multimodal": false}}}}}`
	a.loadSettings(&info)
	a.openProviderDialog("gw")
	a.settingsAsk.Set(true)
	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()
	for _, want := range []string{"按模型设置（可单独编辑每个模型的参数与多模态）", "text", "不支持多模态"} {
		if !tt.HasText(want) {
			t.Fatalf("provider dialog lacks %q; have %v", want, tt.Texts())
		}
	}
	a.openProviderModelDialog("text")
	tt.Frame()
	if !tt.HasText("编辑模型") || !tt.HasText("支持多模态（图片 / PDF 输入）") {
		t.Fatalf("model dialog did not render; have %v", tt.Texts())
	}
	if a.providerModelMultimodal.Peek() {
		t.Fatal("model dialog did not load multimodal=false")
	}
}

func TestSupportsMultimodalUsesLiveConfigAndSettingsDoc(t *testing.T) {
	a := testApp()
	var info Info
	info.Config.Text = `{"providers": {"gw": {"models": {"text": {"multimodal": false}}}}}`
	a.loadSettings(&info)
	if a.supportsMultimodal("gw/text") {
		t.Error("settings doc said gw/text is text only")
	}
	if !a.supportsMultimodal("gw/vision") {
		t.Error("unconfigured model should default to multimodal")
	}
	info.Config.Active = &ActiveConfig{
		DefaultModel: "gw/text",
		Multimodal:   map[string]bool{"gw/text": true},
	}
	a.loadSettings(&info)
	if !a.supportsMultimodal("gw/text") {
		t.Error("live config should override the settings doc")
	}
}

// TestDeepSeekKeyField walks the DeepSeek tab: it loads the settings
// file's own deepseek section, takes a typed key, and writes it back —
// apart from the providers, which the 模型配置 tab holds.
func TestDeepSeekKeyField(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	var info Info
	info.Config.Text = `{"providers": {"anthropic": {"protocol": "anthropic"}}, "deepseek": {"api_key": "${DEEPSEEK_API_KEY}"}}`
	info.Config.DeepSeek = &DeepSeekState{APIKey: "sk-a…wxyz", Source: "settings"}
	a.loadSettings(&info)
	if got := a.settingsDeepSeek.Peek(); got != "${DEEPSEEK_API_KEY}" {
		t.Fatalf("the field did not load the key: %q", got)
	}
	if status := a.deepSeekStatus(); !strings.Contains(status, "sk-a…wxyz") || !strings.Contains(status, "settings.json") {
		t.Errorf("status %q", status)
	}
	a.settingsAsk.Set(true)
	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()
	if err := tt.Click("DeepSeek"); err != nil {
		t.Fatalf("the DeepSeek tab is not clickable: %v", err)
	}
	if !tt.HasText("DeepSeek API Key") {
		t.Fatalf("the tab did not render its field; have %v", tt.Texts())
	}
	if err := tt.Focus("sk-… 或 ${DEEPSEEK_API_KEY}"); err != nil {
		t.Fatal(err)
	}
	tt.Key(ui.Cmd, ui.KeyA)
	tt.Type("sk-typed")
	if got := a.settingsDeepSeek.Peek(); got != "sk-typed" {
		t.Errorf("typing left the field at %q", got)
	}
	doc := map[string]any{}
	if err := a.applyStateToDoc(doc); err != nil {
		t.Fatal(err)
	}
	if got := docString(docMap(doc, "deepseek"), "api_key"); got != "sk-typed" {
		t.Errorf("the key went to %q", got)
	}
	// Clearing it takes the whole section out again.
	a.settingsDeepSeek.Set("")
	doc = map[string]any{}
	if err := a.applyStateToDoc(doc); err != nil {
		t.Fatal(err)
	}
	if _, ok := doc["deepseek"]; ok {
		t.Error("an empty key left the deepseek section behind")
	}
}

// TestMcpImportDialog walks the import flow: 导入 JSON opens the dialog,
// the pasted mcpServers JSON lands in the settings doc.
func TestMcpImportDialog(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	var info Info
	info.Config.Text = `{"mcpServers": {"exa": {"command": "npx"}}}`
	a.loadSettings(&info)
	a.settingsAsk.Set(true)
	a.settingsTab.Set(1) // MCP 服务
	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()

	if err := tt.Click("导入 JSON"); err != nil {
		t.Fatalf("导入 JSON not clickable: %v", err)
	}
	if !a.mcpAsk.Peek() {
		t.Fatal("the import dialog did not open")
	}
	// The paste goes into the dialog's JSON field, as typing it would.
	a.mcpImportText.Set(`{"github": {"command": "npx", "args": ["-y", "github-mcp"]}}`)
	if err := tt.Click("导入"); err != nil {
		t.Fatalf("导入 not clickable: %v", err)
	}
	if a.mcpAsk.Peek() {
		t.Error("the dialog stayed open after 导入")
	}
	mcp := docMap(a.settingsDoc.Get(), "mcpServers")
	if len(mcp) != 2 || docMap(mcp, "github") == nil {
		t.Fatalf("the server was not imported; mcpServers %v", mcp)
	}
	if len(a.mcpItems.Get()) != 2 {
		t.Errorf("mcpItems has %d entries", len(a.mcpItems.Get()))
	}
}

// TestParseMcpImport checks the shapes the import dialog accepts.
func TestParseMcpImport(t *testing.T) {
	t.Run("mcpServers wrapper", func(t *testing.T) {
		got, err := parseMcpImport("", `{"mcpServers": {"exa": {"command": "npx"}}}`)
		if err != nil {
			t.Fatal(err)
		}
		want := map[string]map[string]any{"exa": {"command": "npx"}}
		if !reflect.DeepEqual(got, want) {
			t.Errorf("got %v, want %v", got, want)
		}
	})
	t.Run("bare map", func(t *testing.T) {
		got, err := parseMcpImport("", `{"exa": {"command": "npx"}, "github": {"url": "http://x"}}`)
		if err != nil {
			t.Fatal(err)
		}
		if len(got) != 2 {
			t.Errorf("got %v", got)
		}
	})
	t.Run("single config with a name", func(t *testing.T) {
		got, err := parseMcpImport("myserver", `{"command": "npx", "args": ["-y"], "env": {"K": "v"}}`)
		if err != nil {
			t.Fatal(err)
		}
		want := map[string]map[string]any{"myserver": {"command": "npx", "args": []any{"-y"}, "env": map[string]any{"K": "v"}}}
		if !reflect.DeepEqual(got, want) {
			t.Errorf("got %v, want %v", got, want)
		}
	})
	t.Run("errors", func(t *testing.T) {
		if _, err := parseMcpImport("", "  "); err == nil {
			t.Error("empty text should fail")
		}
		if _, err := parseMcpImport("", `{oops`); err == nil {
			t.Error("broken JSON should fail")
		}
		if _, err := parseMcpImport("", `{"command": "npx"}`); err == nil {
			t.Error("a single config without a name should fail")
		}
	})
}

// TestParseMcpForm checks the add dialog builds a server's config from its
// fields, and rejects what it cannot use.
func TestParseMcpForm(t *testing.T) {
	t.Run("stdio", func(t *testing.T) {
		got, err := parseMcpForm("exa", "stdio", "npx", "-y\nexa-mcp-server\n\n", "API_KEY=k\n", "", "")
		if err != nil {
			t.Fatal(err)
		}
		want := map[string]any{
			"command": "npx",
			"args":    []string{"-y", "exa-mcp-server"},
			"env":     map[string]any{"API_KEY": "k"},
		}
		if !reflect.DeepEqual(got, want) {
			t.Errorf("got %v, want %v", got, want)
		}
	})
	t.Run("http", func(t *testing.T) {
		got, err := parseMcpForm("remote", "http", "", "", "", "https://mcp.example.com", "Authorization: Bearer t\n")
		if err != nil {
			t.Fatal(err)
		}
		want := map[string]any{
			"url":     "https://mcp.example.com",
			"headers": map[string]any{"Authorization": "Bearer t"},
		}
		if !reflect.DeepEqual(got, want) {
			t.Errorf("got %v, want %v", got, want)
		}
	})
	t.Run("errors", func(t *testing.T) {
		if _, err := parseMcpForm("", "stdio", "npx", "", "", "", ""); err == nil {
			t.Error("a name is required")
		}
		if _, err := parseMcpForm("x", "stdio", "", "", "", "", ""); err == nil {
			t.Error("stdio needs a command")
		}
		if _, err := parseMcpForm("x", "http", "", "", "", "", ""); err == nil {
			t.Error("http needs a url")
		}
		if _, err := parseMcpForm("x", "stdio", "npx", "", "broken", "", ""); err == nil {
			t.Error("an env line that is not KEY=value should fail")
		}
		if _, err := parseMcpForm("x", "http", "", "", "", "https://e.com", "broken"); err == nil {
			t.Error("a header line without a colon should fail")
		}
	})
}

// TestOptionValue checks the settings form converts typed answers as the
// CLI's `plugin configure` does.
func TestOptionValue(t *testing.T) {
	if v, err := optionValue("number", "80"); err != nil || v != int64(80) {
		t.Errorf("number: got %v (%v), want 80", v, err)
	}
	if v, err := optionValue("number", "1.5"); err != nil || v != 1.5 {
		t.Errorf("number: got %v (%v), want 1.5", v, err)
	}
	if _, err := optionValue("number", "x"); err == nil {
		t.Error("a number field should reject text")
	}
	if v, err := optionValue("boolean", "yes"); err != nil || v != true {
		t.Errorf("boolean: got %v (%v), want true", v, err)
	}
	if v, err := optionValue("boolean", "off"); err != nil || v != false {
		t.Errorf("boolean: got %v (%v), want false", v, err)
	}
	if _, err := optionValue("boolean", "maybe"); err == nil {
		t.Error("a boolean field should reject other words")
	}
	if v, err := optionValue("string", " hi "); err != nil || v != " hi " {
		t.Errorf("string: got %q (%v)", v, err)
	}
	home, _ := os.UserHomeDir()
	if v, err := optionValue("directory", "~/x"); err != nil || v != filepath.Join(home, "x") {
		t.Errorf("directory: got %v (%v), want %s/x", v, err, home)
	}
	if v := optionValueText(json.RawMessage(`"s"`)); v != "s" {
		t.Errorf("text of a string: got %q", v)
	}
	if v := optionValueText(json.RawMessage(`{"a":1}`)); v != `{"a":1}` {
		t.Errorf("text of an object: got %q", v)
	}
	if v := optionValueText(nil); v != "" {
		t.Errorf("text of nothing: got %q", v)
	}
}

// TestProviderModelsURL checks the /v1/models URL, not doubling a /v1 base.
func TestProviderModelsURL(t *testing.T) {
	for base, want := range map[string]string{
		"https://api.example.com":     "https://api.example.com/v1/models",
		"https://api.example.com/":    "https://api.example.com/v1/models",
		"https://api.example.com/v1":  "https://api.example.com/v1/models",
		"https://api.example.com/v1/": "https://api.example.com/v1/models",
	} {
		if got := providerModelsURL(base); got != want {
			t.Errorf("providerModelsURL(%q) = %q, want %q", base, got, want)
		}
	}
}

// TestExpandEnv checks ${VAR} and ${VAR:-default} expansion.
func TestExpandEnv(t *testing.T) {
	t.Setenv("HARNESS_TEST_KEY", "secret")
	for in, want := range map[string]string{
		"plain":                             "plain",
		"${HARNESS_TEST_KEY}":               "secret",
		"pre-${HARNESS_TEST_KEY}":           "pre-secret",
		"${HARNESS_TEST_MISSING}":           "",
		"${HARNESS_TEST_MISSING:-fallback}": "fallback",
		"${HARNESS_TEST_KEY:-fallback}":     "secret",
		"${unterminated":                    "${unterminated",
	} {
		if got := expandEnv(in); got != want {
			t.Errorf("expandEnv(%q) = %q, want %q", in, got, want)
		}
	}
}

// TestProviderPickCandidates checks that the picker offers the models
// already in the field first, then the fetched ones, without duplicates.
func TestProviderPickCandidates(t *testing.T) {
	got := providerPickCandidates(providerModelList("claude-opus-5\nclaude-sonnet-4"), []string{"claude-sonnet-4", "claude-haiku-4", ""})
	want := []string{"claude-opus-5", "claude-sonnet-4", "claude-haiku-4"}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("providerPickCandidates = %v, want %v", got, want)
	}
	if got := filterProviderModels(want, "SONNET"); !reflect.DeepEqual(got, []string{"claude-sonnet-4"}) {
		t.Errorf("filterProviderModels = %v", got)
	}
	if got := filterProviderModels(want, " "); !reflect.DeepEqual(got, want) {
		t.Errorf("blank filter = %v, want %v", got, want)
	}
}

// TestListProviderModels drives the fetch against a fake provider, for the
// OpenAI-style single page and the Anthropic-style paged list.
func TestListProviderModels(t *testing.T) {
	t.Run("openai single page", func(t *testing.T) {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if r.URL.Path != "/v1/models" {
				t.Errorf("asked %q", r.URL.Path)
			}
			if r.Header.Get("authorization") != "Bearer k" {
				t.Errorf("auth header %q", r.Header.Get("authorization"))
			}
			w.Write([]byte(`{"data":[{"id":"gpt-5"},{"id":"gpt-4"}]}`))
		}))
		defer srv.Close()
		models, err := listProviderModels(context.Background(), "openai-responses", srv.URL, "k")
		if err != nil {
			t.Fatal(err)
		}
		if strings.Join(models, ",") != "gpt-5,gpt-4" {
			t.Errorf("models = %v", models)
		}
	})

	t.Run("anthropic pages", func(t *testing.T) {
		var pages int
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if r.URL.Path != "/v1/models" {
				t.Errorf("asked %q", r.URL.Path)
			}
			if r.Header.Get("x-api-key") != "k" || r.Header.Get("anthropic-version") == "" {
				t.Errorf("headers x-api-key=%q version=%q", r.Header.Get("x-api-key"), r.Header.Get("anthropic-version"))
			}
			pages++
			w.Header().Set("Content-Type", "application/json")
			if pages == 1 {
				w.Write([]byte(`{"data":[{"id":"m1"}],"last_id":"m1","has_more":true}`))
			} else {
				w.Write([]byte(`{"data":[{"id":"m2"}],"last_id":"m2","has_more":false}`))
			}
		}))
		defer srv.Close()
		models, err := listProviderModels(context.Background(), "anthropic", srv.URL, "k")
		if err != nil {
			t.Fatal(err)
		}
		if strings.Join(models, ",") != "m1,m2" {
			t.Errorf("models = %v", models)
		}
	})

	t.Run("error status", func(t *testing.T) {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.WriteHeader(http.StatusUnauthorized)
			w.Write([]byte(`{"error":"bad key"}`))
		}))
		defer srv.Close()
		_, err := listProviderModels(context.Background(), "openai-responses", srv.URL, "k")
		if err == nil {
			t.Fatal("expected an error for a 401 reply")
		}
	})
}

// TestFetchDialogModelsNeedsURL checks that fetching without a Base URL
// reports the problem instead of dialing.
func TestFetchDialogModelsNeedsURL(t *testing.T) {
	a := testApp()
	a.providerDlgBaseURL.Set("")
	a.fetchDialogModels()
	if a.providerDlgFetchErr.Get() == "" {
		t.Error("fetching without a base URL set no error")
	}
}

// TestProviderModelPicker checks that fetching opens a picker instead of
// writing every fetched model into the field: the field changes only when
// the picker is confirmed, and only the checked models are written back.
func TestProviderModelPicker(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	a.providerAsk.Set(true)
	a.providerDlgModels.Set("m1\ncustom")
	current := providerModelList(a.providerDlgModels.Get())
	a.resetProviderPickChecks(current)
	a.setProviderPick(current, []string{"m2", "m1"})
	a.providerPickQuery.Set("")
	a.providerPickErr.Set("")
	a.providerPickBusy.Set(false)
	a.providerPickAsk.Set(true)

	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()
	if !tt.HasText("选择模型") {
		t.Fatalf("picker not shown; have %v", tt.Texts())
	}
	if !tt.Checked("m1") || !tt.Checked("custom") || tt.Checked("m2") {
		t.Errorf("initial checks: m1=%v custom=%v m2=%v",
			tt.Checked("m1"), tt.Checked("custom"), tt.Checked("m2"))
	}
	if got := a.providerDlgModels.Peek(); got != "m1\ncustom" {
		t.Errorf("fetching already rewrote the field: %q", got)
	}
	if err := tt.Click("清空"); err != nil {
		t.Fatal(err)
	}
	if got := a.providerPickCount.Peek(); got != 0 {
		t.Errorf("after 清空 the count is %d", got)
	}
	if err := tt.Click("全选"); err != nil {
		t.Fatal(err)
	}
	if got := a.providerPickCount.Peek(); got != 3 {
		t.Errorf("after 全选 the count is %d", got)
	}
	if err := tt.Click("m1"); err != nil {
		t.Fatal(err)
	}
	if tt.Checked("m1") || !tt.Checked("m2") || !tt.Checked("custom") {
		t.Errorf("after unchecking m1: m1=%v custom=%v m2=%v",
			tt.Checked("m1"), tt.Checked("custom"), tt.Checked("m2"))
	}
	if err := tt.Click("确定"); err != nil {
		t.Fatal(err)
	}
	if got := a.providerDlgModels.Peek(); got != "custom\nm2" {
		t.Errorf("confirmed models %q, want %q", got, "custom\nm2")
	}
	if a.providerPickAsk.Peek() {
		t.Error("the picker stayed open after 确定")
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
}
