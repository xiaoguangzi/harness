package main

import (
	"testing"

	"github.com/egoist/mygo/ui"
)

func reviewFixture(a *app) {
	for _, call := range []struct {
		name   string
		input  map[string]any
		result string
	}{
		{"edit", map[string]any{"path": "src/payment.rs", "old_string": "const RETRIES: u32 = 5;\n", "new_string": "const RETRIES: u32 = 3;\n"}, "Edited src/payment.rs at line 1"},
		{"write", map[string]any{"path": "tests/retry.rs", "content": "#[test]\nfn rejects_invalid_request() {\n    assert!(!should_retry(400));\n}\n"}, "Created tests/retry.rs"},
		{"write", map[string]any{"path": "README.md", "content": "## Retry policy\n\nOnly retry transient failures.\n"}, "Updated README.md"},
		{"edit", map[string]any{"path": a.workspace.Peek() + "/src/payment.rs",
			"old_string": `impl PaymentClient {
    fn should_retry(&self, err: &Error) -> bool {
        match err {
            Error::Http(status) => *status >= 400,
            Error::Timeout => true,
            _ => false,
        }
    }
}`,
			"new_string": `impl PaymentClient {
    fn should_retry(&self, err: &Error) -> bool {
        match err {
            Error::Http(status) => {
                matches!(status, 502 | 503 | 504)
            }
            Error::Timeout => true,
            Error::ConnectionReset => true,
            _ => false,
        }
    }
}`}, "Edited src/payment.rs at line 37"},
	} {
		a.onToolCall(map[string]any{"name": call.name, "input": call.input})
		a.onToolResult(map[string]any{"name": call.name, "content": call.result})
	}
}

func TestReviewDialog(t *testing.T) {
	a := testApp()
	a.selected.Set(3)
	tt := ui.NewTester(a.view, 960, 640)
	reviewFixture(a)
	tt.Frame()
	click := func(s string) {
		t.Helper()
		if err := tt.Click(s); err != nil {
			t.Fatalf("%v: %v", err, tt.Texts())
		}
	}
	click("审阅文件改动")
	for _, want := range []string{"3 个文件 · 4 次操作", "编辑片段", "+4", "−1"} {
		if !tt.HasText(want) {
			t.Errorf("missing %q: %v", want, tt.Texts())
		}
	}
	if r, ok := tt.Find("片段对比"); !ok || r.H < 240 || r.W < 300 {
		t.Fatalf("diff collapsed: %+v", r)
	}
	click("左右对照")
	if !tt.HasText("统一视图") {
		t.Fatal(tt.Texts())
	}
	click("README.md 写入 · 第 1 次")
	if !tt.HasText("无写入前快照") || tt.HasText("左右对照") {
		t.Fatal(tt.Texts())
	}
	tt.Resize(720, 520)
	if r, ok := tt.Find("写入内容"); !ok || r.H < 200 || r.W < 260 {
		t.Fatalf("editor collapsed: %+v", r)
	}
	click("tests/retry.rs 新建 · 第 1 次")
	if !tt.HasText("新建文件 · 写入内容") {
		t.Fatal(tt.Texts())
	}
	click("src/payment.rs 编辑 · 第 1 次")
	if !tt.HasText("+1") || !tt.HasText("统一视图") {
		t.Fatal(tt.Texts())
	}
	tt.Key(0, ui.KeyEscape)
	if a.review.Peek() != nil {
		t.Fatal("review remained open")
	}
	click("审阅文件改动")
	a.resetTranscript()
	tt.Frame()
	if a.review.Peek() != nil || tt.HasText("审阅文件改动") {
		t.Fatal("stale review")
	}
	if refs := tt.Untracked(); len(refs) != 0 {
		t.Fatal(refs)
	}
}

func TestReviewFiltersToolResults(t *testing.T) {
	a := testApp()
	for _, id := range []string{"ok", "failed", "cancelled", ""} {
		a.onToolCall(map[string]any{"name": "write", "id": id, "input": map[string]any{"path": id + ".txt", "content": ""}})
	}
	a.onToolResult(map[string]any{"name": "write", "id": "failed", "is_error": true})
	a.onToolResult(map[string]any{"name": "write", "id": "ok"})
	a.onToolResult(map[string]any{"name": "write"})
	a.abandonPending()
	a.onToolResult(map[string]any{"name": "write", "id": "cancelled"})
	a.onToolCall(map[string]any{"name": "edit", "input": map[string]any{"path": "missing.txt"}})
	a.onToolResult(map[string]any{"name": "edit"})
	a.onToolCall(map[string]any{"name": "write", "input": map[string]any{"path": "pending.txt", "content": ""}})
	if got := a.changes.Peek(); len(got) != 2 || got[0].FilePath != "ok.txt" || got[1].CallID != "" {
		t.Fatalf("unexpected successful changes: %v", got)
	}
}
