package main

import (
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"unicode"
	"unicode/utf8"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// Delivered files: the Office documents, PDFs and Markdown files an
// assistant reply points to that exist on this machine. The reply's paths
// become links the user can preview (Quick Look on macOS, the default app
// elsewhere), and the finished reply lists its document deliverables under
// 交付文件 so they never stay dead paths in the text. Code, config and data
// files the reply mentions remain ordinary links, not 交付文件.

const maxDeliveredFiles = 24

// maxBarePathBytes bounds a bare path candidate taken from prose.
const maxBarePathBytes = 1024

type deliveredFile struct {
	Path string // absolute
	Size int64
}

func (f deliveredFile) Name() string { return filepath.Base(f.Path) }

func (f deliveredFile) Meta() string {
	ext := strings.ToUpper(strings.TrimPrefix(filepath.Ext(f.Path), "."))
	size := formatFileSize(f.Size)
	if ext == "" {
		return size
	}
	return ext + " · " + size
}

func deliveredFilesEqual(x, y []deliveredFile) bool {
	if len(x) != len(y) {
		return false
	}
	for i := range x {
		if x[i] != y[i] {
			return false
		}
	}
	return true
}

func formatFileSize(n int64) string {
	switch {
	case n >= 1<<20:
		return fmt.Sprintf("%.1f MB", float64(n)/(1<<20))
	case n >= 1024:
		return fmt.Sprintf("%d KB", (n+512)/1024)
	}
	return fmt.Sprintf("%d B", n)
}

// existingFile resolves raw, as written in a message, to an absolute path
// of an existing regular file. Relative paths are relative to workspace,
// a leading ~ is the user's home, file:// URLs are decoded, and a trailing
// :line or :line:col is dropped when the file without it exists.
func existingFile(workspace, raw string) (string, int64, bool) {
	raw = strings.TrimSpace(raw)
	raw = strings.Trim(raw, "\"'`<>")
	if raw == "" || strings.ContainsRune(raw, 0) {
		return "", 0, false
	}
	if strings.HasPrefix(raw, "file:") {
		u, err := url.Parse(raw)
		if err != nil || u.Path == "" {
			return "", 0, false
		}
		return statResolved(workspace, u.Path)
	}
	for _, candidate := range fileCandidates(raw) {
		if path, size, ok := statResolved(workspace, candidate); ok {
			return path, size, true
		}
	}
	// Markdown links often percent-encode spaces and non-ASCII names.
	if strings.Contains(raw, "%") {
		if decoded, err := url.PathUnescape(raw); err == nil && decoded != raw {
			for _, candidate := range fileCandidates(decoded) {
				if path, size, ok := statResolved(workspace, candidate); ok {
					return path, size, true
				}
			}
		}
	}
	return "", 0, false
}

// fileCandidates lists raw, then raw without a trailing :line or :line:col.
func fileCandidates(raw string) []string {
	out := []string{raw}
	cur := raw
	for i := 0; i < 2; i++ {
		base, ok := stripLineSuffix(cur)
		if !ok {
			break
		}
		out = append(out, base)
		cur = base
	}
	return out
}

func stripLineSuffix(s string) (string, bool) {
	i := strings.LastIndexByte(s, ':')
	if i <= 0 || i == len(s)-1 {
		return "", false
	}
	for _, r := range s[i+1:] {
		if r < '0' || r > '9' {
			return "", false
		}
	}
	// Do not touch a URL scheme or a Windows drive.
	if strings.Contains(s[:i], "://") {
		return "", false
	}
	return s[:i], true
}

func statResolved(workspace, path string) (string, int64, bool) {
	if path == "~" || strings.HasPrefix(path, "~/") {
		home, err := os.UserHomeDir()
		if err != nil {
			return "", 0, false
		}
		path = filepath.Join(home, strings.TrimPrefix(path, "~"))
	}
	if !filepath.IsAbs(path) {
		if workspace == "" {
			return "", 0, false
		}
		path = filepath.Join(workspace, path)
	}
	path = filepath.Clean(path)
	if abs, err := filepath.Abs(path); err == nil {
		path = abs
	}
	st, err := os.Stat(path)
	if err != nil || !st.Mode().IsRegular() {
		return "", 0, false
	}
	return path, st.Size(), true
}

// fileLinkURL is the destination a local file link carries in Markdown.
func fileLinkURL(path string) string {
	return (&url.URL{Scheme: "file", Path: path}).String()
}

func isWebLink(dest string) bool {
	lower := strings.ToLower(dest)
	return strings.HasPrefix(lower, "http://") || strings.HasPrefix(lower, "https://") || strings.HasPrefix(lower, "mailto:")
}

// hasURLScheme reports whether dest starts with a URI scheme other than
// a Windows drive letter.
func hasURLScheme(dest string) bool {
	for i := 0; i < len(dest); i++ {
		c := dest[i]
		if c == ':' {
			return i > 0
		}
		if !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || i > 0 && (c >= '0' && c <= '9' || c == '+' || c == '-' || c == '.')) {
			return false
		}
	}
	return false
}

// localPathFromDest resolves a Markdown link destination to an existing
// local file, relative to the conversation's workspace.
func (a *app) localPathFromDest(dest string) (string, bool) {
	dest = strings.TrimSpace(dest)
	if dest == "" || strings.HasPrefix(dest, "#") || isWebLink(dest) {
		return "", false
	}
	if strings.HasPrefix(dest, "file:") {
		u, err := url.Parse(dest)
		if err != nil || u.Path == "" {
			return "", false
		}
		path, _, ok := statResolved(a.workspace.Peek(), u.Path)
		return path, ok
	}
	if hasURLScheme(dest) {
		return "", false
	}
	path, _, ok := existingFile(a.workspace.Peek(), dest)
	return path, ok
}

// codeLink makes an inline code span that names an existing local file a
// link to it, so a path in backticks is clickable in the reply.
func (a *app) codeLink(code string) (string, bool) {
	raw := strings.TrimSpace(code)
	if raw == "" || strings.ContainsAny(raw, "\r\n`") || !looksLikePath(raw) {
		return "", false
	}
	path, _, ok := existingFile(a.workspace.Peek(), raw)
	if !ok {
		return "", false
	}
	return fileLinkURL(path), true
}

func looksLikePath(raw string) bool {
	if strings.HasPrefix(raw, "file:") || strings.HasPrefix(raw, "~/") || strings.HasPrefix(raw, "./") || strings.HasPrefix(raw, "../") {
		return true
	}
	if strings.ContainsAny(raw, `/\`) {
		return true
	}
	return filepath.Ext(raw) != ""
}

// openLink handles clicks on links in an assistant reply: local files open
// in the preview, web links keep opening in the browser, and heading
// anchors scroll the reply.
func (a *app) openLink(it *chatItem, dest string) {
	if strings.HasPrefix(dest, "#") {
		if it != nil && it.mdView != nil {
			it.mdView.ScrollToAnchor(strings.TrimPrefix(dest, "#"))
		}
		return
	}
	if path, ok := a.localPathFromDest(dest); ok {
		a.previewLocalFile(path)
		return
	}
	if isWebLink(dest) {
		a.openExternalURL(dest)
	}
}

// linkPreview replaces the bare file URL in a link's tooltip with the
// file's name, location and size.
func (a *app) linkPreview(dest string) func(tip ui.Element) {
	path, ok := a.localPathFromDest(dest)
	if !ok {
		return nil
	}
	st, err := os.Stat(path)
	if err != nil {
		return nil
	}
	file := deliveredFile{Path: path, Size: st.Size()}
	return func(tip ui.Element) {
		tip.Style(
			s.Direction(s.Vertical), s.Gap(2), s.Padding(8, 10), s.Radius(8),
			s.MaxWidth(380), s.FontSize(11),
			s.Background(s.Palette.Inverse), s.TextColor(s.Palette.InverseText),
			s.Shadow(s.BoxShadow{Y: 2, Blur: 8, Color: s.RGBA(0, 0, 0, 0.2)}),
		)
		ui.Text(file.Name()).Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.SingleLine(true), s.MaxWidth(350))
		ui.Text(path).Style(s.MaxWidth(350))
		ui.Text(file.Meta() + " · 点击预览").Style(s.Opacity(0.75))
	}
}

// linkMenu gives a link in an assistant reply the actions for a local file
// or a web page, keeping Copy and Select All.
func (a *app) linkMenu(m *ui.Menu, dest string) {
	if path, ok := a.localPathFromDest(dest); ok {
		a.fileMenu(m, path)
		m.Separator()
	} else if isWebLink(dest) {
		m.Item("在浏览器中打开").OnClick(func() { a.openExternalURL(dest) })
		m.Item("复制链接").OnClick(func() { a.copyText(dest) })
		m.Separator()
	}
	m.EditItems()
}

// fileMenu fills the actions on a local file: preview, open, reveal, copy.
func (a *app) fileMenu(m *ui.Menu, path string) {
	m.Item("预览").OnClick(func() { a.previewLocalFile(path) })
	m.Item("用默认应用打开").OnClick(func() { a.openLocalFile(path) })
	m.Item("在访达中显示").OnClick(func() { a.revealLocalFile(path) })
	m.Item("复制路径").OnClick(func() { a.copyText(path) })
}

// previewLocalFile shows a file in the system preview (Quick Look on
// macOS). Where no preview is available, it opens with the default app.
func (a *app) previewLocalFile(path string) {
	if _, err := os.Stat(path); err != nil {
		a.toast("文件不存在或已被移动：" + path)
		return
	}
	if a.previewFileHook != nil {
		if err := a.previewFileHook(path); err == nil {
			return
		}
	}
	a.openLocalFile(path)
}

func (a *app) openLocalFile(path string) {
	if _, err := os.Stat(path); err != nil {
		a.toast("文件不存在或已被移动：" + path)
		return
	}
	if a.openFileHook == nil {
		return
	}
	if err := a.openFileHook(path); err != nil {
		a.toast("打开文件失败：" + err.Error())
	}
}

func (a *app) revealLocalFile(path string) {
	if a.revealFileHook != nil {
		a.revealFileHook(path)
	}
}

// openExternalURL opens a web link in the browser without blocking the
// frame.
func (a *app) openExternalURL(dest string) {
	hook := a.openExternalHook
	if hook == nil {
		return
	}
	go func() {
		if err := hook(dest); err != nil {
			a.toast("打开链接失败：" + err.Error())
		}
	}()
}

// deliveredFilesRow lists the document deliverables an assistant reply
// points to.
func (a *app) deliveredFilesRow(it *chatItem) {
	files := it.Files.Get()
	if len(files) == 0 {
		return
	}
	ui.Column().Style(s.Padding(10, 0, 2, 0), s.Gap(6)).Children(func() {
		ui.Row().Style(s.Gap(5), s.Align(s.Center)).Children(func() {
			ui.Icon(iconFile).Style(s.Width(13), s.Height(13), mutedStyle)
			ui.Text(fmt.Sprintf("交付文件 · %d", len(files))).
				Style(tinyStyle, s.FontWeight(s.Medium))
		})
		ui.Row().Style(s.Gap(8), s.Wrap(true), s.MinWidth(0)).Children(func() {
			for _, file := range files {
				a.deliveredFileCard(file)
			}
		})
	})
}

func (a *app) deliveredFileCard(file deliveredFile) {
	ui.Button("").Label("预览 " + file.Name()).
		Tooltip(file.Path + "\n点击预览，右键可打开或在访达中显示").
		Style(deliverableStyle).
		OnClick(func() { a.previewLocalFile(file.Path) }).
		ContextMenu(func(m *ui.Menu) {
			a.fileMenu(m, file.Path)
			m.Separator()
			m.EditItems()
		}).
		Children(func() {
			ui.Icon(iconFile).Style(s.Width(15), s.Height(15), s.TextColor(s.Palette.Accent))
			ui.Column().Style(s.MinWidth(0), s.Gap(1), s.Align(s.Start)).Children(func() {
				ui.Text(file.Name()).
					Style(s.FontSize(12.5), s.FontWeight(s.Medium), s.SingleLine(true), s.MaxWidth(220)).Unselectable()
				ui.Text(file.Meta()).Style(tinyStyle, s.SingleLine(true)).Unselectable()
			})
			ui.Icon(iconChevron).Style(s.Width(12), s.Height(12), mutedStyle)
		})
}

// deliverableExts are the document extensions that count as delivered
// files: Office documents, PDF and Markdown. Source code, config and data
// files a reply mentions stay ordinary links, not 交付文件.
var deliverableExts = map[string]bool{
	"doc": true, "docx": true, "docm": true, "dotx": true, "dotm": true, "odt": true, "rtf": true,
	"xls": true, "xlsx": true, "xlsm": true, "xltx": true, "xltm": true, "ods": true,
	"ppt": true, "pptx": true, "pptm": true, "potx": true, "potm": true, "ppsx": true, "ppsm": true, "odp": true,
	"pdf": true, "md": true, "markdown": true,
}

func isDeliverableFile(path string) bool {
	return deliverableExts[strings.ToLower(strings.TrimPrefix(filepath.Ext(path), "."))]
}

// deliveredFiles finds the existing document deliverables an assistant
// reply names, in the order they appear: inline code spans, Markdown link
// destinations, bare absolute or ~ paths, and workspace-relative file
// names. Fenced code blocks are ignored, only Office documents, PDF and
// Markdown count, and duplicates are removed.
func deliveredFiles(workspace, text string) []deliveredFile {
	if strings.TrimSpace(text) == "" {
		return nil
	}
	masked := blankFencedCode(text)
	spans := inlineCodeSpans(masked)
	var found []foundFile
	for _, sp := range spans {
		raw := strings.TrimSpace(text[sp.start:sp.end])
		if path, size, ok := existingFile(workspace, raw); ok {
			found = append(found, foundFile{sp.start, deliveredFile{path, size}})
		}
	}
	for _, m := range markdownLinkRe.FindAllStringSubmatchIndex(masked, -1) {
		if len(m) < 4 {
			continue
		}
		raw := cleanLinkDestination(masked[m[2]:m[3]])
		if path, size, ok := existingFile(workspace, raw); ok {
			found = append(found, foundFile{m[2], deliveredFile{path, size}})
		}
	}
	bare := []byte(masked)
	for _, sp := range spans {
		for i := sp.start; i < sp.end && i < len(bare); i++ {
			bare[i] = ' '
		}
	}
	bareText := string(bare)
	found = append(found, bareAbsoluteFiles(workspace, bareText)...)
	found = append(found, bareRelativeFiles(workspace, bareText)...)
	sort.SliceStable(found, func(i, j int) bool { return found[i].pos < found[j].pos })
	files := make([]deliveredFile, 0, min(len(found), maxDeliveredFiles))
	seen := make(map[string]bool, len(found))
	for _, f := range found {
		if !isDeliverableFile(f.file.Path) || seen[f.file.Path] {
			continue
		}
		seen[f.file.Path] = true
		files = append(files, f.file)
		if len(files) == maxDeliveredFiles {
			break
		}
	}
	return files
}

type foundFile struct {
	pos  int
	file deliveredFile
}

type textRange struct {
	start, end int
}

var markdownLinkRe = regexp.MustCompile("!?\\[[^\\]\\n]*\\]\\(([^)\\n]+)\\)")

// markdownFileRe matches a workspace-relative deliverable file name: an
// Office document, PDF or Markdown file. Names may be non-ASCII, as in
// 报告.docx.
var markdownFileRe = regexp.MustCompile(`(?i)(?:\.{1,2}/)?(?:[\p{L}\p{N}_.\-]+/)*[\p{L}\p{N}_\-][\p{L}\p{N}_.\-]*\.(?:docx?|docm|dotx|dotm|odt|rtf|xlsx?|xlsm|xltx|xltm|ods|pptx?|pptm|potx|potm|ppsx|ppsm|odp|pdf|md|markdown)`)

func cleanLinkDestination(inner string) string {
	inner = strings.TrimSpace(inner)
	if strings.HasPrefix(inner, "<") {
		if k := strings.IndexByte(inner, '>'); k > 0 {
			return inner[1:k]
		}
	}
	if k := strings.Index(inner, ` "`); k >= 0 {
		inner = inner[:k]
	}
	if k := strings.Index(inner, ` '`); k >= 0 {
		inner = inner[:k]
	}
	return strings.TrimSpace(inner)
}

// blankFencedCode replaces fenced code blocks with spaces, preserving
// byte offsets. A path in a code sample is not a delivered file.
func blankFencedCode(text string) string {
	b := []byte(text)
	inFence := false
	var fenceChar byte
	fenceLen := 0
	for lineStart := 0; lineStart < len(text); {
		lineEnd := strings.IndexByte(text[lineStart:], '\n')
		next := len(text)
		if lineEnd < 0 {
			lineEnd = len(text)
		} else {
			lineEnd += lineStart
			next = lineEnd + 1
		}
		line := strings.TrimLeft(text[lineStart:lineEnd], " \t")
		blank := inFence
		if !inFence {
			if strings.HasPrefix(line, "```") || strings.HasPrefix(line, "~~~") {
				ch := line[0]
				n := 0
				for n < len(line) && line[n] == ch {
					n++
				}
				inFence = true
				fenceChar = ch
				fenceLen = n
				blank = true
			}
		} else if len(line) >= fenceLen && line[0] == fenceChar {
			n := 0
			for n < len(line) && line[n] == fenceChar {
				n++
			}
			if n >= fenceLen && strings.TrimSpace(line[n:]) == "" {
				inFence = false
				blank = false
			}
		}
		if blank {
			for i := lineStart; i < lineEnd; i++ {
				b[i] = ' '
			}
		}
		lineStart = next
	}
	return string(b)
}

// inlineCodeSpans lists the contents of inline code spans, as CommonMark
// pairs backtick runs of the same length within a paragraph.
func inlineCodeSpans(s string) []textRange {
	var spans []textRange
	for i := 0; i < len(s); {
		if s[i] != '`' {
			i++
			continue
		}
		j := i
		for j < len(s) && s[j] == '`' {
			j++
		}
		n := j - i
		k := j
		closed := -1
		for k < len(s) {
			if s[k] == '\n' && k+1 < len(s) && s[k+1] == '\n' {
				break
			}
			if s[k] != '`' {
				k++
				continue
			}
			m := k
			for m < len(s) && s[m] == '`' {
				m++
			}
			if m-k == n {
				closed = k
				k = m
				break
			}
			k = m
		}
		if closed < 0 {
			i = j
			continue
		}
		start, end := j, closed
		content := s[start:end]
		if len(content) >= 2 && content[0] == ' ' && content[len(content)-1] == ' ' && strings.TrimSpace(content) != "" {
			start++
			end--
		}
		spans = append(spans, textRange{start, end})
		i = k
	}
	return spans
}

// bareAbsoluteFiles finds absolute paths (and ~/ paths) written in prose.
// Paths may contain spaces and non-ASCII names, so the longest prefix that
// is an existing file wins and trailing prose is trimmed off.
func bareAbsoluteFiles(workspace, s string) []foundFile {
	var out []foundFile
	for i := 0; i < len(s); {
		c := s[i]
		if c != '/' && c != '~' {
			i++
			continue
		}
		if c == '~' && (i+1 >= len(s) || s[i+1] != '/') {
			i++
			continue
		}
		if c == '/' && i+1 < len(s) && s[i+1] == '/' {
			i++
			continue
		}
		if !pathStartBoundary(s, i) {
			i++
			continue
		}
		end := i
		for end < len(s) && end-i < maxBarePathBytes {
			r, size := utf8.DecodeRuneInString(s[end:])
			if r == utf8.RuneError && size == 1 {
				break
			}
			if isPathStop(r) {
				break
			}
			end += size
		}
		raw := strings.TrimRight(s[i:end], " \t")
		if raw == "" || raw == "/" || raw == "~/" {
			i++
			continue
		}
		if path, size, matched, ok := matchBarePath(workspace, raw); ok {
			out = append(out, foundFile{i, deliveredFile{path, size}})
			i += matched
			continue
		}
		i++
	}
	return out
}

func matchBarePath(workspace, raw string) (string, int64, int, bool) {
	for _, prefix := range pathPrefixes(raw) {
		if path, size, ok := existingFile(workspace, prefix); ok {
			return path, size, len(prefix), true
		}
	}
	return "", 0, 0, false
}

// pathPrefixes lists the prefixes of a bare path candidate, longest
// first, so trailing prose can be removed: whole words first, then a
// suffix glued to the last word (as in "report.docx已生成").
func pathPrefixes(raw string) []string {
	raw = strings.TrimRight(raw, " \t")
	if raw == "" {
		return nil
	}
	var out []string
	add := func(s string) {
		if s != "" {
			out = append(out, s)
		}
	}
	add(raw)
	trimmedPunct := strings.TrimRight(raw, ".,;:!?")
	add(trimmedPunct)
	// Detach prose glued to the end of the file name.
	tail := raw
	for i := 0; i < 128 && len(tail) > 0; i++ {
		r, size := utf8.DecodeLastRuneInString(tail)
		if unicode.IsSpace(r) || size == 0 {
			break
		}
		tail = tail[:len(tail)-size]
		add(tail)
	}
	// Drop prose that follows the path word by word.
	cur := raw
	for {
		k := strings.LastIndexAny(cur, " \t")
		if k <= 0 {
			break
		}
		cur = strings.TrimRight(cur[:k], " \t")
		add(cur)
		add(strings.TrimRight(cur, ".,;:!?"))
	}
	return out
}

func pathStartBoundary(s string, i int) bool {
	if i == 0 {
		return true
	}
	r, _ := utf8.DecodeLastRuneInString(s[:i])
	if unicode.IsLetter(r) || unicode.IsDigit(r) {
		return false
	}
	switch r {
	case '_', '-', '.', '/', '~', '\\', '%':
		return false
	}
	return true
}

func isPathStop(r rune) bool {
	switch r {
	case '\n', '\r', '\t', '`', '"', '\'', '“', '”', '‘', '’', '「', '」', '『', '』',
		'(', ')', '（', '）', '[', ']', '【', '】', '{', '}', '<', '>', '|', '*', '?',
		';', '；', ',', '，', '。', '！', '？', '、', '：':
		return true
	}
	return false
}

// bareRelativeFiles finds workspace-relative file names written in prose,
// limited to deliverable-like extensions so ordinary words stay text.
func bareRelativeFiles(workspace, s string) []foundFile {
	if workspace == "" {
		return nil
	}
	var out []foundFile
	for _, m := range markdownFileRe.FindAllStringIndex(s, -1) {
		start, end := m[0], m[1]
		if !relativeTokenBoundary(s, start, end) {
			continue
		}
		raw := s[start:end]
		if path, size, ok := existingFile(workspace, raw); ok {
			out = append(out, foundFile{start, deliveredFile{path, size}})
		}
	}
	return out
}

// relativeTokenBoundary rejects a file name that is part of a larger word,
// a URL or a path segment. Non-ASCII punctuation such as （ or ： may
// border a file name, while a letter from any script does not.
func relativeTokenBoundary(s string, start, end int) bool {
	isWord := func(r rune) bool {
		return unicode.IsLetter(r) || unicode.IsDigit(r) || unicode.IsMark(r)
	}
	if start > 0 {
		r, _ := utf8.DecodeLastRuneInString(s[:start])
		switch r {
		case '_', '-', '.', '/', '%', '~':
			return false
		}
		if isWord(r) {
			return false
		}
	}
	if end < len(s) {
		r, _ := utf8.DecodeRuneInString(s[end:])
		switch r {
		case '_', '-', '.', '/':
			return false
		}
		if isWord(r) {
			return false
		}
	}
	return true
}
