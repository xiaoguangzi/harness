package main

import (
	"errors"
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

func writeTestFile(t *testing.T, path string, size int) string {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	content := strings.Repeat("x", size)
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestExistingFileResolvesPaths(t *testing.T) {
	dir := t.TempDir()
	ws := filepath.Join(dir, "ws")
	report := writeTestFile(t, filepath.Join(ws, "report final.docx"), 128)
	deck := writeTestFile(t, filepath.Join(ws, "outputs", "deck.pptx"), 32)
	abs := writeTestFile(t, filepath.Join(dir, "elsewhere", "2026年LLM调研.docx"), 10)
	home := filepath.Join(dir, "home")
	t.Setenv("HOME", home)
	homeFile := writeTestFile(t, filepath.Join(home, "Desktop", "图.png"), 7)
	if err := os.MkdirAll(filepath.Join(ws, "folder"), 0o755); err != nil {
		t.Fatal(err)
	}

	cases := []struct {
		ws, raw, want string
		size          int64
	}{
		{ws, "report final.docx", report, 128},
		{ws, "./report final.docx", report, 128},
		{ws, `"outputs/deck.pptx"`, deck, 32},
		{ws, "outputs/deck.pptx:12", deck, 32},
		{ws, "outputs/deck.pptx:12:4", deck, 32},
		{"", abs, abs, 10},
		{ws, "report%20final.docx", report, 128},
		{ws, "~/Desktop/图.png", homeFile, 7},
		{ws, "file://" + (&url.URL{Path: abs}).EscapedPath(), abs, 10},
	}
	for _, tc := range cases {
		got, size, ok := existingFile(tc.ws, tc.raw)
		if !ok || got != tc.want || size != tc.size {
			t.Errorf("existingFile(%q, %q) = %q, %d, %v; want %q, %d, true", tc.ws, tc.raw, got, size, ok, tc.want, tc.size)
		}
	}
	for _, raw := range []string{"", "missing.docx", "folder", ".", "https://example.com/report.docx", "javascript:alert(1)"} {
		if path, _, ok := existingFile(ws, raw); ok {
			t.Errorf("existingFile(%q) = %q, want none", raw, path)
		}
	}
	if got := fileLinkURL(report); !strings.HasPrefix(got, "file://") {
		t.Errorf("fileLinkURL(%q) = %q", report, got)
	} else if got, _, ok := existingFile("", got); !ok || got != report {
		t.Errorf("fileLinkURL round trip = %q, %v", got, ok)
	}
}

func TestDeliveredFilesFindsDocumentsInReply(t *testing.T) {
	dir := t.TempDir()
	ws := filepath.Join(dir, "ws")
	docx := writeTestFile(t, filepath.Join(dir, "independent", "2026年LLM注意力机制改进调研.docx"), 2048)
	glued := writeTestFile(t, filepath.Join(dir, "independent", "report.docx"), 100)
	md := writeTestFile(t, filepath.Join(ws, "notes.md"), 5)
	slides := writeTestFile(t, filepath.Join(dir, "sample.pptx"), 3)
	insideFence := writeTestFile(t, filepath.Join(dir, "fenced.md"), 3)
	// Code and config files a reply mentions are not document deliverables.
	goMod := writeTestFile(t, filepath.Join(ws, "go.mod"), 20)
	source := writeTestFile(t, filepath.Join(ws, "main.go"), 20)
	data := writeTestFile(t, filepath.Join(ws, "data.csv"), 5)

	text := fmt.Sprintf(`已完成调研，并交付 Word 报告：

%s

已生成：%s已保存。

另见 `+"`notes.md`"+`、[笔记](notes.md) 和 `+"`%s`"+`。
重复 %s，改了 `+"`go.mod`"+`、`+"`main.go`"+` 和 `+"`data.csv`"+`，也见 %s。
忽略 `+"`missing.docx`"+` 与 https://example.com/a.pdf 。

`+"```sh"+`
cat %s
`+"```"+`
	`, docx, glued, slides, docx, goMod, insideFence)

	files := deliveredFiles(ws, text)
	want := []string{docx, glued, md, slides}
	if len(files) != len(want) {
		t.Fatalf("got %d files %+v, want %d (%v)", len(files), files, len(want), want)
	}
	for i, path := range want {
		if files[i].Path != path {
			t.Errorf("file %d = %q, want %q", i, files[i].Path, path)
		}
	}
	if files[0].Size != 2048 || files[0].Meta() != "DOCX · 2 KB" || files[0].Name() != "2026年LLM注意力机制改进调研.docx" {
		t.Errorf("file metadata = %+v (%q, %q)", files[0], files[0].Name(), files[0].Meta())
	}
	// A directory, bare words and non-document files are not deliverables.
	if got := deliveredFiles(ws, "see workspace and . for more"); len(got) != 0 {
		t.Errorf("prose produced %+v", got)
	}
	for _, path := range []string{goMod, source, data} {
		if got := deliveredFiles(ws, "`"+path+"`"); len(got) != 0 {
			t.Errorf("non-document %q produced %+v", path, got)
		}
	}
	for path, want := range map[string]bool{
		"report.docx": true, "deck.PPTX": true, "notes.md": true, "paper.pdf": true,
		"sheet.xlsx": true, "doc.odt": true, "slides.odp": true, "readme.markdown": true,
		"go.mod": false, "main.go": false, "data.csv": false, "shot.png": false, "archive.zip": false,
	} {
		if got := isDeliverableFile(path); got != want {
			t.Errorf("isDeliverableFile(%q) = %v, want %v", path, got, want)
		}
	}
}

func TestDeliveredFilesFindsNonASCIIBareNames(t *testing.T) {
	ws := t.TempDir()
	docx := writeTestFile(t, filepath.Join(ws, "国内办公Agent现状梳理.docx"), 100)
	pdf := writeTestFile(t, filepath.Join(ws, "报告.pdf"), 100)
	text := "整理完成，两个文件已生成：\n\n" +
		"- **国内办公Agent现状梳理.docx**（可编辑）\n" +
		"- 报告.pdf（5页）\n"
	files := deliveredFiles(ws, text)
	if len(files) != 2 || files[0].Path != docx || files[1].Path != pdf {
		t.Fatalf("got %+v, want %q and %q", files, docx, pdf)
	}
	if got := deliveredFiles(ws, "- not报告.docx"); len(got) != 0 {
		t.Errorf("name glued to Latin word produced %+v", got)
	}
}

func TestDeliveredFileCardPreview(t *testing.T) {
	a := testApp()
	ws := t.TempDir()
	report := writeTestFile(t, filepath.Join(ws, "报告.docx"), 4096)
	a.workspace.Set(ws)
	a.selected.Set(1)
	var previewed []string
	a.previewFileHook = func(path string) error {
		previewed = append(previewed, path)
		return nil
	}

	a.applyEvent(0, map[string]any{"type": "user", "text": "做份报告"})
	a.applyEvent(0, map[string]any{"type": "text", "text": "已完成：" + "`" + report + "`"})
	a.applyEvent(0, map[string]any{"type": "text_end"})

	tt := ui.NewTester(a.view, 960, 680)
	tt.Advance(300 * time.Millisecond)
	tt.Frame()
	if !tt.HasText("交付文件 · 1") || !tt.HasText("报告.docx") || !tt.HasText("DOCX · 4 KB") {
		t.Fatalf("delivered file row missing: %v", tt.Texts())
	}
	if err := tt.Click("预览 报告.docx"); err != nil {
		t.Fatal(err)
	}
	if len(previewed) != 1 || previewed[0] != report {
		t.Fatalf("previewed %v, want %q", previewed, report)
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Fatal(u)
	}

	// The card previews the file again on every click.
	if err := tt.Click("预览 报告.docx"); err != nil {
		t.Fatal(err)
	}
	if len(previewed) != 2 {
		t.Fatalf("previewed %v after second click", previewed)
	}
}

func TestAssistantMarkdownFileLinks(t *testing.T) {
	a := testApp()
	ws := t.TempDir()
	out := writeTestFile(t, filepath.Join(ws, "out.md"), 12)
	abs := writeTestFile(t, filepath.Join(t.TempDir(), "result.pdf"), 64)
	a.workspace.Set(ws)
	a.selected.Set(1)
	var previewed []string
	a.previewFileHook = func(path string) error {
		previewed = append(previewed, path)
		return nil
	}
	external := make(chan string, 1)
	a.openExternalHook = func(dest string) error {
		external <- dest
		return nil
	}

	a.applyEvent(0, map[string]any{"type": "user", "text": "看看"})
	a.applyEvent(0, map[string]any{"type": "text", "text": "见 `out.md` 和 `" + abs + "`，以及 [网页](https://example.com/docs) 和 `fmt.Println()`。"})
	a.applyEvent(0, map[string]any{"type": "text_end"})
	tt := ui.NewTester(a.view, 960, 680)
	tt.Advance(400 * time.Millisecond)
	tt.Frame()
	it := a.items.Peek()[1]
	if it.md == nil {
		t.Fatal("assistant row has no markdown options")
	}

	dest, ok := it.md.CodeLink("out.md")
	if !ok || dest != fileLinkURL(out) {
		t.Fatalf("CodeLink(out.md) = %q, %v; want %q", dest, ok, fileLinkURL(out))
	}
	if dest, ok := it.md.CodeLink(abs); !ok || dest != fileLinkURL(abs) {
		t.Fatalf("CodeLink(abs) = %q, %v", dest, ok)
	}
	for _, code := range []string{"fmt.Println()", "missing.md", "package main", "https://example.com/a.md"} {
		if dest, ok := it.md.CodeLink(code); ok {
			t.Errorf("CodeLink(%q) = %q, want no link", code, dest)
		}
	}

	link, ok := tt.AccessByRole(ui.RoleLink, "out.md")
	if !ok || link.Bounds.W == 0 || link.Bounds.H == 0 {
		t.Fatalf("inline code file link missing: %+v, %v (%v)", link, ok, tt.Texts())
	}
	tt.ClickAt(ui.Point{X: link.Bounds.X + link.Bounds.W/2, Y: link.Bounds.Y + link.Bounds.H/2})
	if len(previewed) != 1 || previewed[0] != out {
		t.Fatalf("clicking the file link previewed %v, want %q", previewed, out)
	}

	it.md.OnLink("https://example.com/docs")
	select {
	case got := <-external:
		if got != "https://example.com/docs" {
			t.Errorf("external link opened %q", got)
		}
	case <-time.After(time.Second):
		t.Fatal("web link did not reach the browser opener")
	}

	// A markdown link to a local file also previews it.
	a.openLink(it, "file://"+filepath.ToSlash(abs))
	if len(previewed) != 2 || previewed[1] != abs {
		t.Fatalf("markdown file link previewed %v", previewed)
	}
}

func TestPreviewFileFallsBackAndMissingFiles(t *testing.T) {
	a := testApp()
	file := writeTestFile(t, filepath.Join(t.TempDir(), "report.pdf"), 10)
	var previewed, opened []string
	var revealed []string
	a.previewFileHook = func(path string) error {
		previewed = append(previewed, path)
		return errors.New("no preview")
	}
	a.openFileHook = func(path string) error {
		opened = append(opened, path)
		return nil
	}
	a.revealFileHook = func(path string) { revealed = append(revealed, path) }

	a.previewLocalFile(file)
	if len(previewed) != 1 || len(opened) != 1 || opened[0] != file {
		t.Fatalf("preview fallback: previewed %v, opened %v", previewed, opened)
	}
	a.revealLocalFile(file)
	if len(revealed) != 1 || revealed[0] != file {
		t.Fatalf("revealed %v", revealed)
	}

	missing := filepath.Join(t.TempDir(), "gone.docx")
	a.previewLocalFile(missing)
	a.openLocalFile(missing)
	if len(previewed) != 1 || len(opened) != 1 {
		t.Fatalf("missing file reached a hook: previewed %v, opened %v", previewed, opened)
	}
}

func TestFileChangeCardPreviewButton(t *testing.T) {
	a := testApp()
	ws := t.TempDir()
	file := writeTestFile(t, filepath.Join(ws, "notes.md"), 14)
	a.workspace.Set(ws)
	a.selected.Set(1)
	var previewed []string
	a.previewFileHook = func(path string) error {
		previewed = append(previewed, path)
		return nil
	}

	a.applyEvent(0, map[string]any{"type": "user", "text": "写个笔记"})
	a.applyEvent(0, map[string]any{"type": "tool_call", "id": "w1", "name": "write",
		"input": map[string]any{"path": file, "content": "# Notes\nline two\n"}})
	a.applyEvent(0, map[string]any{"type": "tool_result", "id": "w1", "name": "write",
		"content": "Created " + file + " (2 lines)"})

	tt := ui.NewTester(a.view, 960, 680)
	tt.Advance(200 * time.Millisecond)
	tt.Frame()
	if err := tt.Click("预览"); err != nil {
		t.Fatal(err)
	}
	if len(previewed) != 1 || previewed[0] != file {
		t.Fatalf("previewed %v, want %q", previewed, file)
	}
}
