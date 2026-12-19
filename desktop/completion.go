package main

import (
	"context"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// compItem is one row of the composer's completion menu: a slash command,
// a skill, or a file path, as the CLI's menu offers them.
type compItem struct {
	Label  string // the command or skill name, or the path
	Detail string // what the command does, or the skill's description
	Insert string // the text that replaces the typed token when picked
	Kind   string // cmd, skill, file or dir
}

// slashCmd is a built-in command the composer understands, as the CLI's
// BUILTINS lists them. Send submits the command to the server, Run
// does something in the app.
type slashCmd struct {
	Name string
	Desc string
	Send bool
	Run  func(a *app)
}

// slashCommands are those commands, filled in init so the list and the
// dialogs it opens do not form an initialization cycle.
var slashCommands []slashCmd

func init() {
	slashCommands = []slashCmd{
		{Name: "/model", Desc: "选择模型、思考强度与子代理模型", Run: (*app).openModelPicker},
		{Name: "/effort", Desc: "调整思考强度", Run: (*app).openModelPicker},
		{Name: "/clear", Desc: "开始新对话", Run: (*app).startConversation},
		{Name: "/compact", Desc: "压缩当前会话", Send: true},
		{Name: "/init", Desc: "生成 AGENTS.md", Send: true},
		{Name: "/resume", Desc: "继续一个历史会话", Run: func(a *app) { a.openResumeList() }},
		{Name: "/fork", Desc: "把当前会话复制成一个新会话", Run: (*app).forkSelectedTask},
		{Name: "/rewind", Desc: "回退到检查点", Run: func(a *app) { a.openRewind() }},
		{Name: "/tools", Desc: "查看可用工具", Run: func(a *app) { a.openToolsList() }},
		{Name: "/skills", Desc: "使用技能", Run: func(a *app) { a.openSkillsList() }},
		{Name: "/agents", Desc: "查看 Agents", Run: func(a *app) { a.openAgentsList() }},
		{Name: "/mcp", Desc: "查看 MCP 服务", Run: func(a *app) { a.openMcpList() }},
		{Name: "/plugins", Desc: "浏览和管理插件", Run: func(a *app) { a.settingsTab.Set(2); a.openSettings() }},
		{Name: "/tasks", Desc: "查看子代理与后台任务", Run: func(a *app) { a.openSubagentList() }},
		{Name: "/stop", Desc: "停止当前任务", Run: func(a *app) { a.stopTask() }},
		{Name: "/permissions", Desc: "切换权限模式", Run: func(a *app) { a.openModeList() }},
		{Name: "/settings", Desc: "打开设置", Run: func(a *app) { a.openSettings() }},
		{Name: "/help", Desc: "查看命令列表", Run: func(a *app) { a.openHelpList() }},
	}
}

// Only the visible window is limited. The arrows reach every slash entry.
const maxCompRows = 14

// completionItems computes the menu from the draft's tail, as the CLI's
// Menu::items does: `/` at the line start lists commands, skills, models
// and efforts — a command matches only with the same number of spaces, so
// `/model ` offers the models — and a trailing `@path` lists files. It
// reads signals, so the memo around it recomputes as the user types.
func (a *app) completionItems(text string) []compItem {
	if strings.Contains(text, "\n") {
		return nil
	}
	if strings.HasPrefix(text, "/") {
		spaces := strings.Count(text, " ")
		var out []compItem
		seen := make(map[string]bool)
		add := func(name, detail, kind string) {
			if seen[name] || !strings.HasPrefix(name, text) || strings.Count(name, " ") != spaces {
				return
			}
			seen[name] = true
			it := compItem{Label: name, Detail: detail, Kind: kind}
			if kind == "skill" {
				it.Insert = name + " "
			}
			out = append(out, it)
			if name == text {
				// An exact match wins even when a longer command shares the prefix.
				copy(out[1:], out[:len(out)-1])
				out[0] = it
			}
		}
		for _, c := range slashCommands {
			add(c.Name, c.Desc, "cmd")
		}
		if info := a.info.Get(); info != nil {
			for _, sk := range info.Skills {
				add("/"+sk.Name, sk.Description, "skill")
			}
		}
		if strings.HasPrefix(text, "/model ") {
			for _, m := range a.offeredModels() {
				add("/model "+m, "切换到这个模型", "setmodel")
			}
		}
		if strings.HasPrefix(text, "/effort ") {
			for _, e := range effortLevels[1:] {
				add("/effort "+e.Value, e.Desc, "seteffort")
			}
			add("/effort auto", "回到配置的思考强度", "seteffort")
		}
		return out
	}
	word, at := mentionToken(text)
	if at < 0 {
		return nil
	}
	partial := word[at+1:]
	if strings.HasPrefix(partial, `"`) {
		return nil // a quoted path is typed as a whole
	}
	dir, base := splitPartial(partial)
	out := listDirMatches(a.workspace.Get(), dir, base)
	// What git ignores is left out of the listing once the typed directory
	// is one git knows, as the CLI's file_items does.
	index := a.gitIndex.Get()
	if a.gitFromGit.Get() && len(index) > 0 && (dir == "" || containsPath(index, dir)) {
		filtered := out[:0:0]
		for _, it := range out {
			if containsPath(index, it.Label) {
				filtered = append(filtered, it)
			}
		}
		out = filtered
	}
	if base != "" {
		out = appendRanked(out, index, strings.ToLower(partial))
	}
	if len(out) > maxCompRows {
		out = out[:maxCompRows]
	}
	return out
}

// containsPath reports whether the index holds a path.
func containsPath(index []string, p string) bool {
	for _, x := range index {
		if x == p {
			return true
		}
	}
	return false
}

// mentionToken finds the `@` of a trailing mention in text, as the CLI's
// mention_at_end does: the last whitespace-delimited word, with no letter
// or `._-+%` right before the `@` (so an email is not a mention). It
// returns the word and the byte offset of its `@`, or -1.
func mentionToken(text string) (string, int) {
	start := 0
	for i := len(text) - 1; i >= 0; i-- {
		if c := text[i]; c == ' ' || c == '\t' || c == '\n' || c == '\r' {
			start = i + 1
			break
		}
	}
	word := text[start:]
	at := strings.LastIndex(word, "@")
	if at < 0 {
		return word, -1
	}
	if at > 0 {
		c := word[at-1]
		if (c >= '0' && c <= '9') || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
			strings.ContainsRune("._-+%", rune(c)) {
			return word, -1
		}
	}
	return word, at
}

// splitPartial splits a typed `@` partial into its directory part (with a
// trailing separator when non-empty) and its last name, as list_dir does.
func splitPartial(partial string) (string, string) {
	i := strings.LastIndex(partial, "/")
	if i < 0 {
		return "", partial
	}
	return partial[:i+1], partial[i+1:]
}

// listDirMatches lists one directory's entries whose names start with
// prefix, directories with a trailing `/`, hidden ones only when the typed
// prefix starts with `.`, as the CLI's list_dir does.
func listDirMatches(root, dir, prefix string) []compItem {
	entries, err := os.ReadDir(filepath.Join(root, filepath.FromSlash(dir)))
	if err != nil {
		return nil
	}
	var out []compItem
	for _, e := range entries {
		name := e.Name()
		if !strings.HasPrefix(name, prefix) {
			continue
		}
		if strings.HasPrefix(name, ".") && !strings.HasPrefix(prefix, ".") {
			continue
		}
		label := dir + name
		kind := "file"
		if e.IsDir() {
			label += "/"
			kind = "dir"
		}
		out = append(out, compItem{Label: label, Kind: kind})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Label < out[j].Label })
	if len(out) > 50 {
		out = out[:50]
	}
	return out
}

// appendRanked adds the file index's matches for the typed partial, ranked
// as the CLI's rank_paths does: the whole path starting with the partial
// first, then the file name starting with or containing it, then the path
// containing it, then its characters in order; shorter paths win ties. The
// directory listing's entries are not shown twice.
func appendRanked(out []compItem, index []string, query string) []compItem {
	seen := make(map[string]bool, len(out))
	for _, it := range out {
		seen[it.Label] = true
	}
	type ranked struct {
		item compItem
		tier int
	}
	var matches []ranked
	for _, p := range index {
		lower := strings.ToLower(p)
		trimmed := strings.TrimRight(lower, "/")
		name := trimmed[strings.LastIndex(trimmed, "/")+1:]
		var tier int
		switch {
		case strings.HasPrefix(lower, query):
			tier = 0
		case strings.HasPrefix(name, query):
			tier = 1
		case strings.Contains(name, query):
			tier = 2
		case strings.Contains(lower, query):
			tier = 3
		case subsequence(lower, query):
			tier = 4
		default:
			continue
		}
		if seen[p] {
			continue
		}
		seen[p] = true
		kind := "file"
		if strings.HasSuffix(p, "/") {
			kind = "dir"
		}
		matches = append(matches, ranked{compItem{Label: p, Kind: kind}, tier})
	}
	sort.Slice(matches, func(i, j int) bool {
		if matches[i].tier != matches[j].tier {
			return matches[i].tier < matches[j].tier
		}
		if len(matches[i].item.Label) != len(matches[j].item.Label) {
			return len(matches[i].item.Label) < len(matches[j].item.Label)
		}
		return matches[i].item.Label < matches[j].item.Label
	})
	for _, m := range matches {
		if len(out) >= 50 {
			break
		}
		out = append(out, m.item)
	}
	return out
}

// subsequence reports whether every character of q appears in s in order,
// the CLI's loosest match tier.
func subsequence(s, q string) bool {
	i := 0
	qr := []rune(q)
	if len(qr) == 0 {
		return true
	}
	for _, c := range s {
		if c == qr[i] {
			i++
			if i == len(qr) {
				return true
			}
		}
	}
	return false
}

// refreshGitIndex loads the workspace's file paths for `@` completion, the
// way the CLI's index does: what git tracks or would track, plus their
// parent directories. When git is not there, it walks the directory
// instead, skipping hidden entries and build directories.
func (a *app) refreshGitIndex() {
	workspace := a.workspace.Peek()
	if workspace == "" {
		return
	}
	go func() {
		paths, err := gitFiles(workspace)
		fromGit := err == nil
		if err != nil {
			paths = walkFiles(workspace)
		}
		paths = addIndexDirs(paths)
		a.post(func() {
			if a.workspace.Peek() != workspace {
				return
			}
			a.gitFromGit.Set(fromGit)
			a.gitIndex.Set(paths)
		})
	}()
}

// maxIndexPaths is how many paths the index holds, as the CLI's MAX_INDEX.
const maxIndexPaths = 50_000

func gitFiles(dir string) ([]string, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, "git", "-C", dir, "ls-files", "-z", "--cached", "--others", "--exclude-standard")
	out, err := cmd.Output()
	if err != nil {
		return nil, err
	}
	var paths []string
	for _, p := range strings.Split(string(out), "\x00") {
		if p == "" {
			continue
		}
		paths = append(paths, filepath.ToSlash(p))
		if len(paths) >= maxIndexPaths {
			break
		}
	}
	return paths, nil
}

// addIndexDirs adds the indexed files' parent directories, with a trailing
// `/`, sorted, as the CLI's Index::build does, so `@src/` can match `src/`.
func addIndexDirs(paths []string) []string {
	dirs := map[string]bool{}
	for _, p := range paths {
		for i := 0; i < len(p); i++ {
			if p[i] == '/' {
				dirs[p[:i+1]] = true
			}
		}
	}
	out := make([]string, 0, len(paths)+len(dirs))
	out = append(out, paths...)
	names := make([]string, 0, len(dirs))
	for d := range dirs {
		names = append(names, d)
	}
	sort.Strings(names)
	return append(out, names...)
}

// walkFiles is the CLI's fallback index: everything under root except
// hidden entries and target / node_modules, up to 50 000 paths.
func walkFiles(root string) []string {
	var out []string
	skip := map[string]bool{"target": true, "node_modules": true}
	_ = filepath.WalkDir(root, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return nil
		}
		if d.IsDir() {
			name := d.Name()
			if p != root && (strings.HasPrefix(name, ".") || skip[name]) {
				return fs.SkipDir
			}
			return nil
		}
		if len(out) >= 50_000 {
			return fs.SkipAll
		}
		if strings.HasPrefix(d.Name(), ".") {
			return nil
		}
		if rel, err := filepath.Rel(root, p); err == nil {
			out = append(out, filepath.ToSlash(rel))
		}
		return nil
	})
	return out
}

// Enter and the send button apply the highlighted slash entry. A closed
// menu still needs to handle fully typed local commands and their arguments.
func (a *app) submitDraft(text string) {
	line := strings.TrimSpace(text)
	if !strings.HasPrefix(line, "/") {
		a.sendText(text)
		return
	}
	if !a.compDismissed.Peek() {
		items := a.compItems.Peek()
		if text != a.draft.Peek() {
			// The editor can have a more recent keystroke than the bound draft.
			items = a.completionItems(text)
		}
		if len(items) > 0 {
			a.acceptCompletion(menuSelection(items, a.compSel.Peek()))
			return
		}
	}
	a.runSlashCommand(line)
}

func (a *app) runSlashCommand(line string) {
	name := strings.Fields(line)[0]
	arg := strings.TrimSpace(line[len(name):])
	for _, c := range slashCommands {
		if c.Name != name {
			continue
		}
		a.compSel.Set("")
		a.compDismissed.Set(c.Send)
		a.sendError.Set("")
		if c.Send {
			a.draft.Set(line)
			if name == "/compact" && a.selected.Peek() == 0 {
				a.toast("新对话还没有可压缩的内容")
				return
			}
			a.sendText(line)
			return
		}
		if arg == "" {
			a.draft.Set("")
			c.Run(a)
			return
		}
		if name == "/model" && strings.IndexFunc(arg, unicode.IsSpace) < 0 {
			a.draft.Set("")
			a.chooseModel(arg)
			return
		}
		if name == "/effort" {
			if arg == "auto" || arg == "default" {
				arg = ""
			}
			for _, level := range effortLevels {
				if level.Value == arg {
					a.draft.Set("")
					a.chooseEffort(arg)
					return
				}
			}
		}
		a.sendError.Set(name + " 的参数无效，请输入 " + name + " 查看选项")
		return
	}
	if info := a.info.Peek(); info != nil {
		for _, sk := range info.Skills {
			if name == "/"+sk.Name {
				a.sendText(line)
				return
			}
		}
		a.sendError.Set("未知命令或技能 " + name + "，输入 /help 查看可用命令")
		return
	}
	a.sendText(line)
}

// Editing through the textarea leaves the caret after the completed name
// and its separator, ready for the next argument.
func (a *app) fillSlashDraft(text string) {
	if a.composerEl != nil && a.composerEl.Valid() {
		a.composerEl.ReplaceText(0, utf8.RuneCountInString(a.draft.Peek()), text)
		a.focusComposer()
	} else {
		a.draft.Set(text)
	}
	a.compSel.Set("")
	a.compDismissed.Set(false)
}

// acceptCompletion runs what the menu's row offers.
func (a *app) acceptCompletion(it compItem) {
	switch it.Kind {
	case "cmd", "setmodel", "seteffort":
		a.runSlashCommand(it.Label)
	case "skill":
		a.fillSlashDraft(it.Insert)
		a.compDismissed.Set(true)
	case "file", "dir":
		a.replaceMentionToken(it)
	}
}

// menuSelection finds the menu's highlighted row, or its first when none
// is highlighted, as the CLI's menu starts on the first entry.
func menuSelection(items []compItem, sel string) compItem {
	if len(items) == 0 {
		return compItem{}
	}
	return items[menuIndex(items, sel)]
}

func menuIndex(items []compItem, sel string) int {
	for i, it := range items {
		if it.Label == sel {
			return i
		}
	}
	return 0
}

// menuMove returns the label the arrow keys select from: the row before
// or after the highlighted one, wrapping at the ends.
func menuMove(items []compItem, sel string, up bool) string {
	if len(items) == 0 {
		return ""
	}
	idx := menuIndex(items, sel)
	if up {
		return items[(idx+len(items)-1)%len(items)].Label
	}
	return items[(idx+1)%len(items)].Label
}

func mentionPath(path string) string {
	if strings.IndexFunc(path, unicode.IsSpace) >= 0 {
		return `"` + path + `"`
	}
	return path
}

// replaceMentionToken swaps the typed partial for the picked path, keeping
// the `@` and whatever comes before it, as the CLI's file_text does: a
// directory keeps its `/` and the menu stays open, a file ends with a
// space, and a path with whitespace is quoted.
func (a *app) replaceMentionToken(it compItem) {
	insert := it.Label
	if it.Kind == "file" {
		insert = mentionPath(it.Label) + " "
	}
	text := a.draft.Get()
	word, at := mentionToken(text)
	if at < 0 {
		return
	}
	// The partial starts after the `@`; everything before it stays.
	partialStart := len(text) - len(word) + at + 1
	a.draft.Set(text[:partialStart] + insert)
	a.compSel.Set("")
	if it.Kind == "dir" {
		a.compDismissed.Set(false)
	}
}

// completionMenu is the popup above the textarea: the menu's rows, picked
// with the arrow keys and Enter or Tab, or with the mouse.
func (a *app) completionMenu() ui.Element {
	return ui.Column().Style(compMenuStyle).Children(func() {
		ui.For(func() []compItem {
			items := a.compItems.Get()
			if len(items) <= maxCompRows {
				return items
			}
			i := menuIndex(items, a.compSel.Get())
			start := min(max(0, i-maxCompRows/2), len(items)-maxCompRows)
			return items[start : start+maxCompRows]
		}, func(it compItem) string { return it.Label }, func(it compItem) {
			selected := func() bool { return menuSelection(a.compItems.Get(), a.compSel.Get()).Label == it.Label }
			ui.Row().Style(compRowStyle, s.Dynamic(func() s.Attr {
				if selected() {
					return compSelStyle
				}
				return s.Of()
			})).
				OnClick(func() {
					a.acceptCompletion(it)
				}).
				Children(func() {
					ui.Text(func() string {
						if selected() {
							return "›"
						}
						return ""
					}).Style(s.Width(10), s.TextColor(s.Palette.Accent), s.FontWeight(s.Bold))
					switch it.Kind {
					case "dir":
						ui.Icon(iconFolder).Style(s.Width(12), s.Height(12), s.TextColor(s.Palette.TextMuted))
					case "file":
						ui.Icon(iconFile).Style(s.Width(12), s.Height(12), s.TextColor(s.Palette.TextMuted))
					}
					ui.Text(it.Label).Style(smallStyle, s.Font("monospace"), s.SingleLine(true))
					ui.Box().Style(s.Grow(1))
					if it.Detail != "" {
						ui.Text(truncate(it.Detail, 60)).Style(tinyStyle, s.SingleLine(true), s.MaxWidth(300))
					}
				})
		})
	})
}
