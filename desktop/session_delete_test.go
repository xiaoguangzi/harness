package main

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

// TestPickedSessions resolves picked IDs to the session or task each
// deletion goes through, in the order picked, with fallback titles.
func TestPickedSessions(t *testing.T) {
	held := int64(7)
	sessions := []SessionSummary{
		{ID: "a", Title: "会话甲", Updated: 3},
		{ID: "b", Title: "", Updated: 2, Task: &held},
		{ID: "c", Title: "", Updated: 1},
	}
	tasks := []TaskSummary{{ID: 7, Title: "持有会话的任务"}}
	got := pickedSessions([]string{"c", "b", "a", "gone"}, sessions, tasks)
	want := []sessionDeletion{
		{ID: "c", Title: "未命名会话"},
		{ID: "b", Title: "持有会话的任务", Task: 7, Held: true},
		{ID: "a", Title: "会话甲"},
	}
	if !slices.Equal(got, want) {
		t.Errorf("pickedSessions = %+v, want %+v", got, want)
	}

	// Without the task in the list, a held session falls back to its own
	// title and then to unnamed.
	got = pickedSessions([]string{"b"}, sessions, nil)
	if len(got) != 1 || !got[0].Held || got[0].Task != 7 || got[0].Title != "未命名任务" {
		t.Errorf("held fallback = %+v", got)
	}
}

// TestBatchDeleteMessage checks the batch confirmation's wording for one
// session and for several.
func TestBatchDeleteMessage(t *testing.T) {
	if got := batchDeleteMessage([]sessionDeletion{{ID: "a", Title: "旧会话"}}); got != "已保存的对话「旧会话」会被删除，无法恢复。" {
		t.Errorf("single message %q", got)
	}
	if got := batchDeleteMessage([]sessionDeletion{{ID: "a", Title: "任务甲", Held: true, Task: 1}}); got != "任务「任务甲」会被删除，它已保存的对话也会一并移除。" {
		t.Errorf("single held message %q", got)
	}
	if got := batchDeleteTitle([]sessionDeletion{{Held: true}}); got != "删除任务？" {
		t.Errorf("held title %q", got)
	}
	if got := batchDeleteTitle([]sessionDeletion{{}}); got != "删除会话？" {
		t.Errorf("single title %q", got)
	}
	if got := batchDeleteTitle([]sessionDeletion{{}, {}}); got != "删除 2 个会话？" {
		t.Errorf("batch title %q", got)
	}

	var many []sessionDeletion
	for _, title := range []string{"甲", "乙", "丙", "丁", "戊", "己"} {
		many = append(many, sessionDeletion{ID: title, Title: title})
	}
	msg := batchDeleteMessage(many)
	if !strings.Contains(msg, "6 个会话") || !strings.Contains(msg, "「戊」") ||
		strings.Contains(msg, "「己」") || !strings.Contains(msg, "等。") {
		t.Errorf("many-session message %q", msg)
	}
	mixed := batchDeleteMessage([]sessionDeletion{{Title: "a"}, {Title: "b", Held: true, Task: 2}})
	if !strings.Contains(mixed, "「a」、「b」") || !strings.Contains(mixed, "任务持有的会话会连同任务一起删除") {
		t.Errorf("held batch message %q", mixed)
	}
}

// TestSessionSelection covers the multi-select state: entering, toggling,
// Shift ranges, select all over the filtered list, and pruning.
func TestSessionSelection(t *testing.T) {
	a := testApp()
	const now = int64(1000)
	a.sessions.Set([]SessionSummary{
		{ID: "s1", Title: "一", Updated: now},
		{ID: "s2", Title: "二", Updated: now - 1},
		{ID: "s3", Title: "三", Updated: now - 2},
		{ID: "s4", Title: "四", Updated: now - 3},
	})

	a.enterSessionSelect()
	if !a.sessionSelecting.Peek() || len(a.sessionPicked.Peek()) != 0 {
		t.Fatalf("after enter: selecting %v, picked %v", a.sessionSelecting.Peek(), a.sessionPicked.Peek())
	}
	a.toggleSessionPick("s2")
	a.toggleSessionPick("s4")
	if !slices.Equal(a.sessionPicked.Peek(), []string{"s2", "s4"}) {
		t.Fatalf("toggled picks %v", a.sessionPicked.Peek())
	}
	// A Shift range from s4 to s1 adds the rows between and keeps the picks.
	a.pickSessionRange("s1")
	if len(a.sessionPicked.Peek()) != 4 || !sessionPickedContains(a.sessionPicked.Peek(), "s1") ||
		!sessionPickedContains(a.sessionPicked.Peek(), "s3") {
		t.Fatalf("range picks %v", a.sessionPicked.Peek())
	}
	a.toggleSessionPick("s2")
	if len(a.sessionPicked.Peek()) != 3 || sessionPickedContains(a.sessionPicked.Peek(), "s2") {
		t.Fatalf("after unpick %v", a.sessionPicked.Peek())
	}

	// 全选 picks the missing visible row; again unpicks all of them.
	a.toggleAllSessionPicks()
	if len(a.sessionPicked.Peek()) != 4 || !allVisibleSessionsPicked(a.sessionPicked.Peek(), a.filteredSessions()) {
		t.Fatalf("select all picked %v", a.sessionPicked.Peek())
	}
	a.toggleAllSessionPicks()
	if len(a.sessionPicked.Peek()) != 0 {
		t.Fatalf("unselect all left %v", a.sessionPicked.Peek())
	}

	// 全选 applies to what the search shows.
	a.query.Set("一")
	a.toggleAllSessionPicks()
	if !slices.Equal(a.sessionPicked.Peek(), []string{"s1"}) {
		t.Fatalf("filtered select all picked %v", a.sessionPicked.Peek())
	}
	a.query.Set("")

	// A refresh drops picks whose session is gone, and leaves the mode
	// when no session remains.
	a.enterSessionSelect()
	a.toggleSessionPick("s1")
	a.toggleSessionPick("s3")
	a.sessions.Set([]SessionSummary{{ID: "s1", Updated: now}})
	a.pruneSessionPicks(a.sessions.Peek())
	if !slices.Equal(a.sessionPicked.Peek(), []string{"s1"}) {
		t.Fatalf("after prune %v", a.sessionPicked.Peek())
	}
	a.pruneSessionPicks(nil)
	if a.sessionSelecting.Peek() || len(a.sessionPicked.Peek()) != 0 {
		t.Fatalf("empty refresh kept selecting %v picks %v", a.sessionSelecting.Peek(), a.sessionPicked.Peek())
	}

	// Clicking a row while selecting picks it instead of resuming it; a
	// plain click outside the mode leaves selection to the server.
	a.enterSessionSelect()
	a.toggleSessionPick("s1")
	a.exitSessionSelect()
	if a.sessionSelecting.Peek() || len(a.sessionPicked.Peek()) != 0 || a.sessionAnchor != "" {
		t.Fatalf("exit left selecting %v picks %v anchor %q", a.sessionSelecting.Peek(), a.sessionPicked.Peek(), a.sessionAnchor)
	}
}

// TestConfirmDialogKeys checks the delete confirmation's keyboard: Enter
// on the focused delete button confirms, Escape cancels, ⌘Enter and ⌘⌫
// confirm, and Tab to 取消 makes Enter cancel.
func TestConfirmDialogKeys(t *testing.T) {
	open := ui.NewSignal(true)
	confirmed := 0
	tt := ui.NewTester(func() {
		confirmDialog(open,
			func() string { return "删除会话？" },
			func() string { return "已保存的对话「旧会话」会被删除，无法恢复。" },
			func() { confirmed++ },
		)
	}, 900, 600)
	tt.Frame()
	if !tt.HasText("删除会话？") || !tt.HasText("旧会话") || !tt.HasText("Esc") {
		t.Fatalf("dialog texts %v", tt.Texts())
	}
	if !tt.Focused("删除") {
		t.Fatal("the delete button is not focused when the dialog opens")
	}
	tt.Key(0, ui.KeyEnter)
	if open.Peek() || confirmed != 1 {
		t.Fatalf("Enter: open %v, confirmed %d", open.Peek(), confirmed)
	}

	open.Set(true)
	tt.Frame()
	tt.Key(0, ui.KeyEscape)
	if open.Peek() || confirmed != 1 {
		t.Fatalf("Escape: open %v, confirmed %d", open.Peek(), confirmed)
	}

	open.Set(true)
	tt.Frame()
	tt.Key(ui.Cmd, ui.KeyEnter)
	if open.Peek() || confirmed != 2 {
		t.Fatalf("Cmd+Enter: open %v, confirmed %d", open.Peek(), confirmed)
	}

	open.Set(true)
	tt.Frame()
	tt.Key(ui.Cmd, ui.KeyBackspace)
	if open.Peek() || confirmed != 3 {
		t.Fatalf("Cmd+Backspace: open %v, confirmed %d", open.Peek(), confirmed)
	}

	open.Set(true)
	tt.Frame()
	tt.Key(0, ui.KeyTab)
	if !tt.Focused("取消") {
		t.Fatal("Tab did not move the focus to 取消")
	}
	tt.Key(0, ui.KeyEnter)
	if open.Peek() || confirmed != 3 {
		t.Fatalf("Enter on 取消: open %v, confirmed %d", open.Peek(), confirmed)
	}

	open.Set(true)
	tt.Frame()
	if err := tt.Click("取消"); err != nil {
		t.Fatal(err)
	}
	if open.Peek() || confirmed != 3 {
		t.Fatalf("click 取消: open %v, confirmed %d", open.Peek(), confirmed)
	}

	open.Set(true)
	tt.Frame()
	if err := tt.Click("删除"); err != nil {
		t.Fatal(err)
	}
	if open.Peek() || confirmed != 4 {
		t.Fatalf("click 删除: open %v, confirmed %d", open.Peek(), confirmed)
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
	if w := tt.StoreWrites(); len(w) > 0 {
		t.Errorf("signals written outside setters at %v", w)
	}
}

// TestSessionDeleteShortcuts checks ⌘⌫ and ⌘⇧⌫: the latter enters
// multi-select and asks for confirmation once sessions are picked, and
// in multi-select ⌘⌫ confirms the picks instead of deleting the task.
func TestSessionDeleteShortcuts(t *testing.T) {
	a := testApp()
	a.sessions.Set([]SessionSummary{{ID: "s1", Title: "旧会话", Updated: 10}})
	a.selected.Set(3)
	a.status.Set(statusInfo{ID: 3, Title: "当前任务"})

	a.deleteShortcut()
	if !a.deleteAsk.Peek() || a.deleteID.Peek() != 3 || a.deleteTitle.Peek() != "当前任务" {
		t.Fatalf("delete shortcut: ask %v id %d title %q", a.deleteAsk.Peek(), a.deleteID.Peek(), a.deleteTitle.Peek())
	}
	a.deleteAsk.Set(false)

	a.batchDeleteShortcut()
	if !a.sessionSelecting.Peek() || len(a.sessionPicked.Peek()) != 0 {
		t.Fatalf("batch shortcut: selecting %v picked %v", a.sessionSelecting.Peek(), a.sessionPicked.Peek())
	}
	// With nothing picked, ⌘⌫ must not delete the selected task.
	a.deleteShortcut()
	if a.deleteAsk.Peek() || a.batchAsk.Peek() {
		t.Fatalf("empty selection opened a delete dialog: task %v batch %v", a.deleteAsk.Peek(), a.batchAsk.Peek())
	}
	a.toggleSessionPick("s1")
	a.batchDeleteShortcut()
	if !a.batchAsk.Peek() || len(a.batchItems.Peek()) != 1 || a.batchItems.Peek()[0].ID != "s1" {
		t.Fatalf("batch confirmation: ask %v items %+v", a.batchAsk.Peek(), a.batchItems.Peek())
	}
	// ⌘⌫ while the confirmation is open confirms it rather than task delete.
	a.deleteShortcut()
	if a.batchAsk.Peek() || a.deleteAsk.Peek() {
		t.Fatalf("confirming batch left dialogs open: task %v batch %v", a.deleteAsk.Peek(), a.batchAsk.Peek())
	}
}

// TestDeletePickedEndpoints checks that batch deletion deletes a plain
// session through the sessions endpoint and a held one through its task,
// without duplicates.
func TestDeletePickedEndpoints(t *testing.T) {
	var mu sync.Mutex
	deleted := map[string]int{}
	done := make(chan struct{}, 3)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodDelete {
			http.Error(w, "method", http.StatusMethodNotAllowed)
			return
		}
		mu.Lock()
		deleted[r.URL.Path]++
		mu.Unlock()
		done <- struct{}{}
		w.Header().Set("Content-Type", "application/json")
		json.NewEncoder(w).Encode(map[string]any{"ok": true})
	}))
	defer srv.Close()

	a := testApp()
	a.setClient(newClient(srv.URL, ""))
	held := int64(7)
	a.sessions.Set([]SessionSummary{
		{ID: "s1", Title: "旧会话", Updated: 2},
		{ID: "s2", Title: "任务会话", Updated: 1, Task: &held},
	})
	a.enterSessionSelect()
	a.toggleSessionPick("s1")
	a.toggleSessionPick("s2")
	a.askDeletePicked()
	if !a.batchAsk.Peek() || len(a.batchItems.Peek()) != 2 {
		t.Fatalf("batch confirmation: ask %v items %+v", a.batchAsk.Peek(), a.batchItems.Peek())
	}
	a.deletePicked()
	for range 2 {
		select {
		case <-done:
		case <-time.After(2 * time.Second):
			t.Fatal("batch delete did not reach the server")
		}
	}
	mu.Lock()
	defer mu.Unlock()
	if deleted["/api/sessions/s1"] != 1 || deleted["/api/tasks/7"] != 1 || len(deleted) != 2 {
		t.Errorf("deleted endpoints %v", deleted)
	}
}

// TestViewSessionMultiSelect drives the sidebar's multi-select from the
// 多选 button through picking a row, 全选 and the delete confirmation.
func TestViewSessionMultiSelect(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	now := time.Now().Unix()
	a.sessions.Set([]SessionSummary{
		{ID: "s1", Title: "会话一", Model: "openai/gpt-5-codex", Updated: now},
		{ID: "s2", Title: "会话二", Model: "openai/gpt-5-codex", Updated: now - 1},
	})
	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()
	if !tt.HasText("多选") || tt.HasText("已选") || tt.HasText("删除所选") {
		t.Fatalf("sidebar before selecting: %v", tt.Texts())
	}
	if err := tt.Click("多选"); err != nil {
		t.Fatal(err)
	}
	if !a.sessionSelecting.Peek() {
		t.Fatal("多选 did not enter selection mode")
	}
	tt.Frame()
	for _, want := range []string{"完成", "全选", "删除所选", "未选择会话", "删除"} {
		if !tt.HasText(want) {
			t.Errorf("selection bar missing %q; have %v", want, tt.Texts())
		}
	}

	if err := tt.Click("会话一"); err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(a.sessionPicked.Peek(), []string{"s1"}) || a.selected.Peek() != 0 {
		t.Fatalf("row click picked %v, selected task %d", a.sessionPicked.Peek(), a.selected.Peek())
	}
	tt.Frame()
	if !tt.HasText("已选 1 个会话") || !tt.HasText("删除 (1)") {
		t.Errorf("after picking one: %v", tt.Texts())
	}

	// Shift-click extends the range to the second row.
	tt.HoldModifiers(ui.Shift)
	if err := tt.Click("会话二"); err != nil {
		tt.HoldModifiers(0)
		t.Fatal(err)
	}
	tt.HoldModifiers(0)
	if len(a.sessionPicked.Peek()) != 2 {
		t.Fatalf("shift-click picked %v", a.sessionPicked.Peek())
	}
	tt.Frame()
	if !tt.HasText("已选 2 个会话") {
		t.Errorf("after shift-click: %v", tt.Texts())
	}

	// 取消全选 unpicks both, then 全选 picks both again.
	if err := tt.Click("取消全选"); err != nil {
		t.Fatal(err)
	}
	if len(a.sessionPicked.Peek()) != 0 {
		t.Fatalf("unselect all left %v", a.sessionPicked.Peek())
	}
	tt.Frame()
	if err := tt.Click("全选"); err != nil {
		t.Fatal(err)
	}
	if len(a.sessionPicked.Peek()) != 2 {
		t.Fatalf("select all picked %v", a.sessionPicked.Peek())
	}
	tt.Frame()

	// 删除所选 opens the batch confirmation with both titles.
	if err := tt.Click("删除所选"); err != nil {
		t.Fatal(err)
	}
	tt.Frame()
	if !a.batchAsk.Peek() {
		t.Fatal("删除所选 did not open the confirmation")
	}
	for _, want := range []string{"删除 2 个会话？", "会话一", "会话二", "Esc"} {
		if !tt.HasText(want) {
			t.Errorf("batch dialog missing %q; have %v", want, tt.Texts())
		}
	}
	// Escape closes it and leaves the picks in place.
	tt.Key(0, ui.KeyEscape)
	if a.batchAsk.Peek() || len(a.sessionPicked.Peek()) != 2 {
		t.Fatalf("Escape: ask %v picks %v", a.batchAsk.Peek(), a.sessionPicked.Peek())
	}
	tt.Frame()

	// 完成 leaves multi-select.
	if err := tt.Click("完成"); err != nil {
		t.Fatal(err)
	}
	if a.sessionSelecting.Peek() || len(a.sessionPicked.Peek()) != 0 {
		t.Fatalf("完成: selecting %v picks %v", a.sessionSelecting.Peek(), a.sessionPicked.Peek())
	}
	tt.Frame()
	if !tt.HasText("多选") || tt.HasText("已选") {
		t.Errorf("after 完成: %v", tt.Texts())
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
	if w := tt.StoreWrites(); len(w) > 0 {
		t.Errorf("signals written outside setters at %v", w)
	}
}
