package main

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

func TestMentionToken(t *testing.T) {
	cases := []struct {
		text string
		word string
		at   int
	}{
		{"@src", "@src", 0},
		// No whitespace: the whole text is the word, and `@` sits at its
		// byte offset after the CJK prefix.
		{"看看@sr", "看看@sr", 6},
		{"hello world @src/mo", "@src/mo", 0},
		// No mention: the last word, with no `@` in it.
		{"no mention here", "here", -1},
		// An email is not a mention: a letter or `._-+%` before the `@`.
		{"mail me@sr", "me@sr", -1},
		{"file.txt@x", "file.txt@x", -1},
		{"me@sr", "me@sr", -1},
	}
	for _, c := range cases {
		word, at := mentionToken(c.text)
		if word != c.word || at != c.at {
			t.Errorf("mentionToken(%q) = (%q, %d), want (%q, %d)", c.text, word, at, c.word, c.at)
		}
	}
}

func TestSplitPartial(t *testing.T) {
	cases := []struct{ partial, dir, base string }{
		{"src", "", "src"},
		{"src/mod", "src/", "mod"},
		{"src/mod.rs", "src/", "mod.rs"},
		{"", "", ""},
		{"a/b/c", "a/b/", "c"},
	}
	for _, c := range cases {
		dir, base := splitPartial(c.partial)
		if dir != c.dir || base != c.base {
			t.Errorf("splitPartial(%q) = (%q, %q), want (%q, %q)", c.partial, dir, base, c.dir, c.base)
		}
	}
}

func TestSubsequence(t *testing.T) {
	if !subsequence("src/main.rs", "smr") {
		t.Error("smr should match src/main.rs")
	}
	if !subsequence("abc", "abc") {
		t.Error("an exact match should match")
	}
	if subsequence("abc", "d") {
		t.Error("d should not match abc")
	}
	if subsequence("abc", "cab") {
		t.Error("order matters: cab should not match abc")
	}
}

func TestAppendRanked(t *testing.T) {
	index := []string{"src/main.rs", "src/model.go", "src/lib.rs", "README.md", "docs/guide.md"}
	// The file name starting with the partial ranks first.
	out := appendRanked(nil, index, "mod")
	var labels []string
	for _, it := range out {
		labels = append(labels, it.Label)
	}
	if !slices.Equal(labels, []string{"src/model.go"}) {
		t.Errorf("ranked %v, want [src/model.go]", labels)
	}
	// A partial with a directory matches whole paths starting with it,
	// shorter first.
	out = appendRanked(nil, index, "src/m")
	labels = labels[:0]
	for _, it := range out {
		labels = append(labels, it.Label)
	}
	if !slices.Equal(labels, []string{"src/main.rs", "src/model.go"}) {
		t.Errorf("ranked %v, want [src/main.rs src/model.go]", labels)
	}
	// A path already listed by the directory is not shown again.
	out = appendRanked([]compItem{{Label: "src/model.go", Kind: "file"}}, index, "model")
	count := 0
	for _, it := range out {
		if it.Label == "src/model.go" {
			count++
		}
	}
	if count != 1 {
		t.Errorf("src/model.go shown %d times, want once", count)
	}
	// A directory in the index keeps its trailing slash and its kind.
	out = appendRanked(nil, []string{"src/sub/"}, "sub")
	if len(out) != 1 || out[0].Kind != "dir" || out[0].Label != "src/sub/" {
		t.Errorf("directory entry %v", out)
	}
}

func TestListDirMatches(t *testing.T) {
	root := t.TempDir()
	if err := os.MkdirAll(filepath.Join(root, "src"), 0o755); err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"main.rs", "mod.rs", ".hidden.rs", "Makefile"} {
		if err := os.WriteFile(filepath.Join(root, name), []byte("x"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	out := listDirMatches(root, "", "")
	var labels []string
	for _, it := range out {
		labels = append(labels, it.Label)
	}
	want := []string{"Makefile", "main.rs", "mod.rs", "src/"}
	if !slices.Equal(labels, want) {
		t.Errorf("listed %v, want %v", labels, want)
	}
	// Hidden entries show only when the typed prefix starts with a dot.
	if got := listDirMatches(root, "", "."); len(got) != 1 {
		t.Errorf("a dot prefix should show hidden entries, got %v", got)
	}
	// A prefix filters the listing, case-sensitively, as the CLI does.
	out = listDirMatches(root, "", "m")
	labels = labels[:0]
	for _, it := range out {
		labels = append(labels, it.Label)
	}
	if !slices.Equal(labels, []string{"main.rs", "mod.rs"}) {
		t.Errorf("filtered %v", labels)
	}
}

func TestAddIndexDirs(t *testing.T) {
	out := addIndexDirs([]string{"src/main.rs", "docs/a/b.md"})
	want := []string{"src/main.rs", "docs/a/b.md", "docs/", "docs/a/", "src/"}
	if !slices.Equal(out, want) {
		t.Errorf("index %v, want %v", out, want)
	}
}

func TestCompletionItemsSlash(t *testing.T) {
	a := testApp()
	a.models.Set([]string{"openai/gpt-5-codex", "anthropic/claude-sonnet-4"})
	items := a.completionItems("/")
	if len(items) == 0 || items[0].Kind != "cmd" {
		t.Fatalf("slash menu %v", items)
	}
	found := false
	for _, it := range items {
		if it.Label == "/model" {
			found = true
		}
	}
	if !found {
		t.Errorf("/model missing from %v", items)
	}
	// A prefix filters the commands; models wait for a typed space, as the
	// CLI's command_items does.
	items = a.completionItems("/mo")
	if len(items) != 1 || items[0].Label != "/model" {
		t.Errorf("/mo filtered to %v", items)
	}
	items = a.completionItems("/model ")
	if len(items) == 0 {
		t.Fatal("/model  should offer models")
	}
	if items[0].Kind != "setmodel" || items[0].Label != "/model anthropic/claude-sonnet-4" {
		t.Errorf("/model  offers %v", items[:min(2, len(items))])
	}
	// A fully typed argument-taking command leaves the menu alone while
	// the arguments are typed.
	if got := a.completionItems("/compact focus on errors"); len(got) != 0 {
		t.Errorf("/compact with arguments should hide the menu, got %v", got)
	}
	// Effort levels join the menu once the space is typed.
	items = a.completionItems("/effort ")
	kinds := map[string]bool{}
	for _, it := range items {
		kinds[it.Label] = true
	}
	if !kinds["/effort auto"] || !kinds["/effort high"] {
		t.Errorf("/effort  offers %v", items)
	}
	// Skills join the menu, and inserting one puts `/name ` in the draft.
	a.info.Set(&Info{Skills: []SkillInfo{{Name: "review", Description: "审查代码"}}})
	items = a.completionItems("/re")
	skill := false
	for _, it := range items {
		if it.Kind == "skill" {
			skill = true
			if it.Label != "/review" || it.Insert != "/review " {
				t.Errorf("skill item %+v", it)
			}
		}
	}
	if !skill {
		t.Errorf("skill missing from %v", items)
	}
	if got := a.completionItems("/review "); len(got) != 0 {
		t.Errorf("a skill with arguments should hide the menu, got %v", got)
	}
}

func TestCompletionItemsMention(t *testing.T) {
	a := testApp()
	a.workspace.Set(t.TempDir())
	a.gitIndex.Set(addIndexDirs([]string{"src/main.rs", "src/model.go", "src/lib.rs"}))
	items := a.completionItems("看看@src/m")
	var labels []string
	for _, it := range items {
		labels = append(labels, it.Label)
	}
	if !slices.Contains(labels, "src/main.rs") || !slices.Contains(labels, "src/model.go") {
		t.Errorf("mention menu %v", labels)
	}
	if slices.Contains(labels, "src/lib.rs") {
		t.Errorf("src/lib.rs should not match @src/m: %v", labels)
	}
	// Not a mention: no `@`, or an email-like one.
	if got := a.completionItems("hello"); len(got) != 0 {
		t.Errorf("plain text got %v", got)
	}
	if got := a.completionItems("mail me@src"); len(got) != 0 {
		t.Errorf("an email got %v", got)
	}
}

func TestCompletionItemsGitIgnores(t *testing.T) {
	root := t.TempDir()
	if err := os.WriteFile(filepath.Join(root, "tracked.txt"), []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "ignored.txt"), []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	a := testApp()
	a.workspace.Set(root)
	a.gitIndex.Set([]string{"tracked.txt"})
	// Without git's word, the listing shows what is on disk.
	a.gitFromGit.Set(false)
	items := a.completionItems("@")
	labels := make([]string, 0, len(items))
	for _, it := range items {
		labels = append(labels, it.Label)
	}
	if !slices.Contains(labels, "tracked.txt") || !slices.Contains(labels, "ignored.txt") {
		t.Errorf("listing %v", labels)
	}
	// With git's index, an ignored file drops out.
	a.gitFromGit.Set(true)
	items = a.completionItems("@")
	labels = labels[:0]
	for _, it := range items {
		labels = append(labels, it.Label)
	}
	if !slices.Contains(labels, "tracked.txt") || slices.Contains(labels, "ignored.txt") {
		t.Errorf("git listing %v", labels)
	}
}

func TestReplaceMentionToken(t *testing.T) {
	a := testApp()
	a.draft.Set("解释 @src/mai")
	a.replaceMentionToken(compItem{Label: "src/main.rs", Kind: "file"})
	if got := a.draft.Peek(); got != "解释 @src/main.rs " {
		t.Errorf("draft %q", got)
	}
	// A directory keeps the menu open: the trailing slash stays.
	a.draft.Set("看看@sr")
	a.replaceMentionToken(compItem{Label: "src/", Kind: "dir"})
	if got := a.draft.Peek(); got != "看看@src/" {
		t.Errorf("draft %q", got)
	}
	// A path with whitespace is quoted, as the CLI quotes it; the `@` and
	// whatever comes before the partial stay.
	a.draft.Set("@my")
	a.replaceMentionToken(compItem{Label: "my file.txt", Kind: "file"})
	if got := a.draft.Peek(); got != `@"my file.txt" ` {
		t.Errorf("draft %q", got)
	}
}

func TestAcceptSetModelAndEffort(t *testing.T) {
	a := testApp()
	items := []compItem{
		{Label: "/model openai/gpt-5-codex", Kind: "setmodel"},
		{Label: "/effort high", Kind: "seteffort"},
		{Label: "/effort auto", Kind: "seteffort"},
	}
	a.acceptCompletion(items[0])
	if got := a.modelChoice.Peek(); got != "openai/gpt-5-codex" {
		t.Errorf("model %q", got)
	}
	a.acceptCompletion(items[1])
	if got := a.effortChoice.Peek(); got != "high" {
		t.Errorf("effort %q", got)
	}
	a.acceptCompletion(items[2])
	if got := a.effortChoice.Peek(); got != "" {
		t.Errorf("effort after auto %q", got)
	}
}

func TestComposerSlashCompletion(t *testing.T) {
	prompts := make(chan string, 1)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var body struct{ Prompt string }
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			t.Error(err)
		}
		prompts <- body.Prompt
		w.Write([]byte(`{"id":1}`))
	}))
	defer srv.Close()

	for _, tc := range []struct{ input, want string }{
		{"/com", "/compact"},
		{"/c", "/compact"},
		{"/in", "/init"},
		{"/compact focus on errors", "/compact focus on errors"},
	} {
		t.Run(tc.input, func(t *testing.T) {
			a := testApp()
			a.phase.Set("ready")
			a.selected.Set(1)
			a.setClient(newClient(srv.URL, ""))
			tt := ui.NewTester(a.view, 950, 630)
			if err := tt.Focus("消息输入框"); err != nil {
				t.Fatal(err)
			}
			tt.Type(tc.input)
			if tc.input == "/c" {
				if !tt.HasExactText("›") || !tt.HasText("/clear") || !tt.HasText("/compact") {
					t.Fatal("expected a visible selection in the /c menu")
				}
				tt.Key(0, ui.KeyDown)
				if got := a.compSel.Peek(); got != "/compact" {
					t.Fatalf("Down selected %q", got)
				}
				tt.Key(0, ui.KeyUp)
				if got := a.compSel.Peek(); got != "/clear" {
					t.Fatalf("Up selected %q", got)
				}
				tt.Key(0, ui.KeyDown)
			}
			tt.Key(0, ui.KeyEnter)
			select {
			case got := <-prompts:
				if got != tc.want {
					t.Errorf("sent %q, want %q", got, tc.want)
				}
			case <-time.After(2 * time.Second):
				t.Fatal("Enter did not send the command")
			}
		})
	}
}

func TestSlashEnterUsesLatestEditorText(t *testing.T) {
	a := testApp()
	a.draft.Set("/c")
	a.submitDraft("/com")
	if got := a.draft.Peek(); got != "/compact" {
		t.Fatalf("editor contained /com, completed to %q", got)
	}
}

func TestSlashAPICommands(t *testing.T) {
	for input, path := range map[string]string{
		"/rew": "/api/tasks/1/checkpoints", "/to": "/api/tools",
		"/ta": "/api/tasks/1/subagents", "/st": "/api/tasks/1/cancel",
		"/pl": "/api/info", "/se": "/api/info",
	} {
		t.Run(input, func(t *testing.T) {
			called := make(chan struct{}, 1)
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.URL.Path == path {
					called <- struct{}{}
				}
				w.Write([]byte(`null`))
			}))
			defer srv.Close()
			a := testApp()
			a.phase.Set("ready")
			a.selected.Set(1)
			a.setClient(newClient(srv.URL, ""))
			tt := ui.NewTester(a.view, 950, 630)
			if err := tt.Focus("消息输入框"); err != nil {
				t.Fatal(err)
			}
			tt.Type(input)
			tt.Key(0, ui.KeyEnter)
			if a.draft.Peek() != "" || a.busy.Peek() {
				t.Fatal("command was not handled locally")
			}
			if input == "/pl" && a.settingsTab.Peek() != 2 {
				t.Fatal("/plugins did not choose the plugin tab")
			}
			select {
			case <-called:
			case <-time.After(2 * time.Second):
				t.Fatalf("no request to %s", path)
			}
		})
	}
}

func TestSlashMenuNavigation(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.info.Set(&Info{Skills: []SkillInfo{{Name: "help"}, {Name: "review"}}})
	tt := ui.NewTester(a.view, 1200, 900)
	if err := tt.Focus("消息输入框"); err != nil {
		t.Fatal(err)
	}
	tt.Type("/")
	if got := len(a.compItems.Peek()); got != len(slashCommands)+1 {
		t.Fatalf("expected all commands plus one distinct skill, got %d", got)
	}
	tt.Key(0, ui.KeyUp)
	if !tt.HasText("/review") {
		t.Fatal("the last skill should scroll into view")
	}
	tt.Key(0, ui.KeyUp)
	if err := tt.Click("发送"); err != nil {
		t.Fatal(err)
	}
	if !a.listAsk.Peek() || a.listTitle.Peek() != "命令" {
		t.Fatal("send did not run the selected /help command")
	}
	if err := tt.Click("/model"); err != nil {
		t.Fatal(err)
	}
	tt.Key(0, ui.KeyEnter)
	if !a.modelAsk.Peek() {
		t.Fatal("Enter did not apply the command picked from /help")
	}
}

func TestSlashLocalCommands(t *testing.T) {
	for input, title := range map[string]string{
		"/res": "继续会话", "/ski": "技能", "/ag": "Agents", "/mc": "MCP 服务",
		"/per": "权限模式", "/help ": "命令",
	} {
		t.Run(input, func(t *testing.T) {
			a := testApp()
			var info Info
			if err := json.Unmarshal([]byte(`{"mcp":[{"name":"docs","tools":["search"]}]}`), &info); err != nil {
				t.Fatal(err)
			}
			a.info.Set(&info)
			tt := ui.NewTester(a.view, 950, 630)
			if err := tt.Focus("消息输入框"); err != nil {
				t.Fatal(err)
			}
			tt.Type(input)
			tt.Key(0, ui.KeyEnter)
			if !a.listAsk.Peek() || a.listTitle.Peek() != title || a.draft.Peek() != "" {
				t.Fatalf("expected %q, got %q, draft %q", title, a.listTitle.Peek(), a.draft.Peek())
			}
			if input == "/mc" && !tt.HasText("docs") {
				t.Fatal("missing connected MCP server")
			}
		})
	}
}

func TestSlashSkillAndKeys(t *testing.T) {
	a := testApp()
	a.info.Set(&Info{Skills: []SkillInfo{{Name: "review"}, {Name: "rev"}}})
	tt := ui.NewTester(a.view, 950, 630)
	if err := tt.Focus("消息输入框"); err != nil {
		t.Fatal(err)
	}
	tt.Type("/rev")
	tt.Key(0, ui.KeyTab)
	tt.Type("changes")
	if got := a.draft.Peek(); got != "/rev changes" {
		t.Fatalf("Tab and skill argument produced %q", got)
	}
	a.fillSlashDraft("/rev")
	tt.Frame()
	if err := tt.Click("/review"); err != nil {
		t.Fatal(err)
	}
	tt.Type("changes")
	if got := a.draft.Peek(); got != "/review changes" {
		t.Fatalf("click and skill argument produced %q", got)
	}
	a.fillSlashDraft("/effort")
	tt.Frame()
	tt.Key(0, ui.KeyEscape)
	if !a.compDismissed.Peek() {
		t.Fatal("Escape did not close the menu")
	}
	tt.Key(0, ui.KeyEnter)
	if !a.modelAsk.Peek() {
		t.Fatal("Enter with the menu dismissed did not open /effort")
	}
}

func TestSlashWithoutMenu(t *testing.T) {
	a := testApp()
	a.info.Set(&Info{})
	a.selected.Set(1)
	a.submitDraft("/clear ")
	if a.selected.Peek() != 0 {
		t.Fatal("/clear did not start a new conversation")
	}
	a.submitDraft("/model  provider/model ")
	a.submitDraft("/effort high ")
	if a.modelChoice.Peek() != "provider/model" || a.effortChoice.Peek() != "high" {
		t.Fatal("typed model or effort not applied")
	}
	a.submitDraft("/effort auto")
	if a.effortChoice.Peek() != "" {
		t.Fatal("auto did not reset effort")
	}
	for _, input := range []string{"/bad", "/effort bogus", "/clear extra"} {
		a.sendError.Set("")
		a.draft.Set(input)
		a.submitDraft(input)
		if a.sendError.Peek() == "" || a.draft.Peek() != input {
			t.Errorf("expected an error and preserved draft for %q", input)
		}
	}
}

func TestCompactRequiresConversation(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.setClient(newClient("", ""))
	tt := ui.NewTester(a.view, 950, 630)
	if err := tt.Focus("消息输入框"); err != nil {
		t.Fatal(err)
	}
	tt.Type("/com")
	tt.Key(0, ui.KeyEnter)
	if a.busy.Peek() || a.draft.Peek() != "/compact" {
		t.Fatal("compact should complete the draft without creating a task")
	}
}

func TestMenuMoveAndSelection(t *testing.T) {
	items := []compItem{{Label: "a"}, {Label: "b"}, {Label: "c"}}
	if got := menuMove(items, "", true); got != "c" {
		t.Errorf("up from nothing wraps to the last, got %q", got)
	}
	if got := menuMove(items, "c", true); got != "b" {
		t.Errorf("up from c, got %q", got)
	}
	if got := menuMove(items, "c", false); got != "a" {
		t.Errorf("down from the last wraps to the first, got %q", got)
	}
	if got := menuSelection(items, "b").Label; got != "b" {
		t.Errorf("selection %q", got)
	}
	if got := menuSelection(items, "").Label; got != "a" {
		t.Errorf("selection with none highlighted starts on the first, got %q", got)
	}
}

func TestSettingsRoundTrip(t *testing.T) {
	a := testApp()
	var info Info
	info.Config.Text = `{
		"model": "anthropic/claude-opus-5",
		"subagent_model": "anthropic/claude-haiku-4",
		"effort": "high",
		"providers": {
			"anthropic": {
				"protocol": "anthropic",
				"base_url": "https://api.anthropic.com",
				"api_key": "sk-test",
				"models": {"claude-opus-5": {"effort": "max"}},
				"max_tokens": 64000
			}
		},
		"mcpServers": {"exa": {"command": "npx", "args": ["-y", "exa"]}},
		"enabledPlugins": {"fmt@team": true}
	}`
	a.loadSettings(&info)
	if got := a.settingsModel.Peek(); got != "anthropic/claude-opus-5" {
		t.Errorf("model %q", got)
	}
	if got := a.settingsEffort.Peek(); got != "high" {
		t.Errorf("effort %q", got)
	}
	if plf := a.settingsState.plugins["fmt@team"]; plf == nil || !plf.enabled.Peek() {
		t.Errorf("plugin form %+v", plf)
	}
	// The provider dialog edits the model list; saving it keeps the
	// per-model configuration the JSON tab holds, and the settings save
	// passes providers and mcpServers through untouched.
	a.openProviderDialog("anthropic")
	if got := a.providerDlgModels.Peek(); got != "claude-opus-5" {
		t.Errorf("dialog models %q", got)
	}
	if got := a.providerDlgMaxTokens.Peek(); got != "64000" {
		t.Errorf("dialog max_tokens %q", got)
	}
	a.providerDlgModels.Set("claude-opus-5\nclaude-new")
	a.saveProviderDialog()
	if a.providerAsk.Peek() {
		t.Error("the dialog should close on save")
	}
	models := docMap(docMap(docMap(a.settingsDoc.Get(), "providers"), "anthropic"), "models")
	if _, ok := models["claude-opus-5"]; !ok {
		t.Error("claude-opus-5 lost")
	}
	if _, ok := models["claude-new"]; !ok {
		t.Error("claude-new missing")
	}
	if cfg, isMap := models["claude-opus-5"].(map[string]any); !isMap || cfg["effort"] != "max" {
		t.Errorf("claude-opus-5 config lost: %v", models["claude-opus-5"])
	}
	a.settingsEffort.Set("low")
	doc := a.settingsDoc.Get()
	if err := a.applyStateToDoc(doc); err != nil {
		t.Fatal(err)
	}
	if doc["effort"] != "low" {
		t.Errorf("effort %v", doc["effort"])
	}
	if mcp := docMap(doc, "mcpServers"); len(mcp) != 1 {
		t.Errorf("mcp %v", mcp)
	}
	if plugins := docMap(doc, "enabledPlugins"); len(plugins) != 1 {
		t.Errorf("plugins %v", plugins)
	}
}

func TestSettingsRejectsBadNumbers(t *testing.T) {
	a := testApp()
	var info Info
	info.Config.Text = `{"providers": {"p": {"protocol": "anthropic"}}}`
	a.loadSettings(&info)
	a.openProviderDialog("p")
	a.providerDlgMaxTokens.Set("abc")
	a.saveProviderDialog()
	if a.providerDlgErr.Get() == "" {
		t.Error("a non-numeric max_tokens should fail the dialog's save")
	}
	if !a.providerAsk.Peek() {
		t.Error("the dialog closed on a validation error; it should stay open")
	}
}

func TestSettingsBrokenJSON(t *testing.T) {
	a := testApp()
	var info Info
	info.Config.Text = `{oops`
	a.loadSettings(&info)
	if a.settingsErr.Get() == "" {
		t.Error("broken settings should report an error")
	}
}

func TestSettingsJsonChange(t *testing.T) {
	a := testApp()
	a.settingsText.Set(`{"model": "anthropic/x", "effort": "max"}`)
	a.onSettingsJsonChange()
	if a.settingsErr.Get() != "" {
		t.Fatalf("valid JSON errored: %s", a.settingsErr.Get())
	}
	if got := a.settingsModel.Peek(); got != "anthropic/x" {
		t.Errorf("model %q", got)
	}
	if got := a.settingsEffort.Peek(); got != "max" {
		t.Errorf("effort %q", got)
	}
	a.settingsText.Set(`{oops`)
	a.onSettingsJsonChange()
	if a.settingsErr.Get() == "" {
		t.Error("broken JSON should report an error")
	}
}
