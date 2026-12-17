package main

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/egoist/mygo/ui"
)

func TestTaskPendingLabel(t *testing.T) {
	cases := []struct {
		task TaskSummary
		want string
	}{
		{TaskSummary{PendingPermissions: 1}, "1 项待批准"},
		{TaskSummary{PendingQuestions: 2}, "2 个问题待回答"},
		{TaskSummary{PendingPermissions: 3, PendingQuestions: 4}, "3 项待批准 · 4 个问题待回答"},
	}
	for _, tc := range cases {
		if got := taskPendingLabel(tc.task); got != tc.want {
			t.Errorf("taskPendingLabel(%+v) = %q, want %q", tc.task, got, tc.want)
		}
	}
}

func TestPrepareStreamStartsAtTheTaskBeginning(t *testing.T) {
	a := testApp()
	a.gen = 4
	a.streamTask = 11
	a.lastSeq = 8
	if !a.prepareStream(4, 12) {
		t.Fatal("current stream was rejected")
	}
	if got := a.lastSeqFor(4); got != -1 {
		t.Fatalf("initial cursor %d, want -1", got)
	}
	a.recordSeq(4, 0)
	if got := a.lastSeqFor(4); got != 0 {
		t.Fatalf("recorded cursor %d, want 0", got)
	}
	if a.prepareStream(3, 13) {
		t.Fatal("stale stream generation was accepted")
	}
}

func TestNotificationForTaskEvents(t *testing.T) {
	task := TaskSummary{ID: 17, Title: "检查支付流程"}
	tests := []struct {
		event map[string]any
		title string
		kind  string
	}{
		{map[string]any{"type": "done"}, "任务已完成", "done"},
		{map[string]any{"type": "error", "message": "模型请求失败"}, "任务遇到错误", "error"},
	}
	for i, tt := range tests {
		notice, ok := notificationForEvent(task, int64(i+1), tt.event)
		if !ok {
			t.Fatalf("event %v did not create a notification", tt.event)
		}
		if notice.Title != tt.title || notice.Kind != tt.kind || notice.TaskID != task.ID {
			t.Errorf("notification = %+v", notice)
		}
		if !strings.Contains(notice.Body, task.Title) {
			t.Errorf("body %q omits task title", notice.Body)
		}
	}
	for _, eventType := range []string{"permission", "user_question", "text", "cancelled", "waiting"} {
		if _, ok := notificationForEvent(task, 10, map[string]any{"type": eventType}); ok {
			t.Errorf("event %s should not generate an event notice", eventType)
		}
	}
	if _, ok := notificationForEvent(task, 5, map[string]any{"type": "text", "text": "hello"}); ok {
		t.Fatal("ordinary stream event created a notification")
	}
}

func TestNotificationIDsAndTaskParsing(t *testing.T) {
	waiting := notificationNotice{TaskID: 42, Kind: "question", EventSeq: 18}
	if got, want := notificationID(waiting), "harness-task-42-event-pending-question"; got != want {
		t.Fatalf("waiting ID %q, want %q", got, want)
	}
	waiting.EventSeq = -9
	if got, want := notificationID(waiting), "harness-task-42-event-pending-question"; got != want {
		t.Fatalf("per-question waiting ID %q, want stable task-level ID %q", got, want)
	}
	completed := notificationNotice{TaskID: 42, Kind: "done", EventSeq: 19}
	if got, want := notificationID(completed), "harness-task-42-event-19"; got != want {
		t.Fatalf("done ID %q, want %q", got, want)
	}
	for _, id := range []string{notificationID(waiting), notificationID(completed), "harness-task-42-event-pending-permission"} {
		if taskID, ok := parseNotificationTaskID(id); !ok || taskID != 42 {
			t.Errorf("parse %q = %d, %v", id, taskID, ok)
		}
	}
	for _, id := range []string{"other-42", "harness-task-x-event-1", "harness-task-0-event-1", "harness-task-42-event", "harness-task-42-event-"} {
		if _, ok := parseNotificationTaskID(id); ok {
			t.Errorf("accepted invalid notification ID %q", id)
		}
	}
}

func TestEventsAfterUsesSequenceAndInitialReplay(t *testing.T) {
	tests := []struct {
		after int64
		want  string
	}{
		{-1, "/api/tasks/5/events"},
		{0, "/api/tasks/5/events?after=0"},
		{8, "/api/tasks/5/events?after=8"},
	}
	for _, tc := range tests {
		t.Run(tc.want, func(t *testing.T) {
			gotPath := ""
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				gotPath = r.URL.RequestURI()
				w.Header().Set("Content-Type", "text/event-stream")
				w.WriteHeader(http.StatusOK)
			}))
			defer srv.Close()
			cl := newClient(srv.URL, "token")
			_ = cl.eventsAfter(context.Background(), 5, tc.after, func(int64, []byte) {})
			if gotPath != tc.want {
				t.Fatalf("request path %q, want %q", gotPath, tc.want)
			}
		})
	}
}

func TestNotificationDedupeAndClear(t *testing.T) {
	a := testApp()
	delivered := 0
	closed := 0
	a.notificationSink = func(notificationNotice) { delivered++ }
	a.notificationCloseSink = func(notificationNotice) { closed++ }
	n := notificationNotice{TaskID: 7, EventSeq: -1, Kind: "permission", Title: "需要批准"}
	a.deliverNotification(n)
	a.deliverNotification(n)
	if delivered != 1 {
		t.Fatalf("delivered %d notifications, want one", delivered)
	}
	a.clearTaskNotifications(7, "permission")
	if closed != 1 || len(a.pendingNotices) != 0 {
		t.Fatalf("closed %d notifications, pending %d", closed, len(a.pendingNotices))
	}
}

func TestNotificationPendingInputsAndResolveOne(t *testing.T) {
	a := testApp()
	task := TaskSummary{ID: 17, Title: "需要确认", EventSeq: 1, PendingPermissions: 2, PendingPermissionIDs: []int64{4, 5}}
	a.watchTaskNotifications(task)
	if got := len(a.pendingNotices); got != 1 {
		t.Fatalf("initial notices %d, want one grouped permission notice", got)
	}
	a.updatePendingInput(task.ID, "permission", 4, false)
	if got := len(a.pendingNotices); got != 1 {
		t.Fatalf("expected one updated grouped notice, pending %d", got)
	}
	for _, notice := range a.pendingNotices {
		if !strings.Contains(notice.Body, "1 项操作") {
			t.Fatalf("updated notice body = %q", notice.Body)
		}
	}
	if got := a.notificationWatchers[taskKey{task: task.ID}].task.PendingPermissions; got != 1 {
		t.Fatalf("pending count %d, want one", got)
	}
	a.updatePendingInput(task.ID, "permission", 5, false)
	if got := len(a.pendingNotices); got != 0 {
		t.Fatalf("resolved notice still pending, count %d", got)
	}
}

func TestStoppedNotificationWatcherResumesFromUnreadEvents(t *testing.T) {
	a := testApp()
	task := TaskSummary{ID: 27, Title: "后台任务", EventSeq: 9, Status: "idle", Active: false}
	watcher := &notificationWatcher{
		key: taskKey{task: task.ID}, cancel: func() {}, task: task, lastSeq: 3, stopped: true, streamID: 1,
		permissions: map[int64]bool{}, questions: map[int64]bool{},
	}
	a.notificationWatchers[taskKey{task: task.ID}] = watcher
	// With no client, the resumed reader exits immediately, leaving a stopped
	// watcher. The cursor must still be preserved for its next reconnect.
	a.watchTaskNotifications(task)
	if watcher.lastSeq != 3 {
		t.Fatalf("resume skipped unread events, lastSeq=%d", watcher.lastSeq)
	}
	if watcher.streamID != 2 {
		t.Fatalf("stream ID %d, want 2", watcher.streamID)
	}

	// When polling sees the task is finished, keep it until the terminal
	// event has been replayed from the last consumed sequence.
	a.syncNotificationWatchers([]TaskSummary{task})
	if a.notificationWatchers[taskKey{task: task.ID}] == nil {
		t.Fatal("watcher dropped before its unread terminal event was replayed")
	}
}

func TestSyncNotificationWatchersDropsDeletedTasks(t *testing.T) {
	a := testApp()
	a.notificationWatchers[taskKey{task: 19}] = &notificationWatcher{key: taskKey{task: 19}, cancel: func() {}}
	a.pendingNotices["harness-task-19-event-4"] = notificationNotice{TaskID: 19, EventSeq: 4, Kind: "done"}
	closed := 0
	a.notificationCloseSink = func(notificationNotice) { closed++ }
	a.syncNotificationWatchers(nil)
	if len(a.notificationWatchers) != 0 {
		t.Fatalf("deleted task watcher remained")
	}
	if len(a.pendingNotices) != 0 {
		t.Fatalf("deleted task has %d pending notices", len(a.pendingNotices))
	}
	if closed != 3 {
		t.Fatalf("closed %d notifications, want the event and two grouped reminders", closed)
	}
}

func TestSyncNotificationWatchersStopsAfterReadingFinalStatus(t *testing.T) {
	a := testApp()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	watcher := &notificationWatcher{
		key: taskKey{task: 29}, cancel: cancel, task: TaskSummary{ID: 29}, lastSeq: 10, streamID: 1,
		permissions: map[int64]bool{}, questions: map[int64]bool{},
	}
	a.notificationWatchers[taskKey{task: 29}] = watcher
	task := TaskSummary{ID: 29, EventSeq: 10, Status: "idle"}
	a.syncNotificationWatchers([]TaskSummary{task})
	if !watcher.stopped {
		t.Fatal("finished task watcher remained live after the final event")
	}
	select {
	case <-ctx.Done():
	default:
		t.Fatal("finished task SSE was not cancelled")
	}
}

func TestNotificationPreferencePersistsAndGatesDelivery(t *testing.T) {
	a := testApp()
	a.desktopPrefPath = filepath.Join(t.TempDir(), "preferences.json")
	a.loadDesktopPreferences()
	if !a.notificationsEnabled.Load() || !a.notificationEnabled.Peek() {
		t.Fatal("notifications should default to enabled")
	}
	delivered := 0
	a.notificationSink = func(notificationNotice) { delivered++ }
	a.deliverNotification(notificationNotice{TaskID: 7, EventSeq: 1, Kind: "done", Title: "完成", Body: "任务"})
	if delivered != 1 {
		t.Fatalf("enabled delivery count %d, want 1", delivered)
	}

	a.setNotificationsEnabled(false)
	a.deliverNotification(notificationNotice{TaskID: 7, EventSeq: 2, Kind: "done", Title: "完成", Body: "任务"})
	if delivered != 1 {
		t.Fatalf("disabled delivery count %d, want 1", delivered)
	}
	if a.notificationsEnabled.Load() || a.notificationEnabled.Peek() {
		t.Fatal("notification preference did not turn off")
	}
	data, err := os.ReadFile(a.desktopPrefPath)
	if err != nil {
		t.Fatal(err)
	}
	var pref desktopPreferences
	if err := json.Unmarshal(data, &pref); err != nil {
		t.Fatal(err)
	}
	if pref.NotificationsEnabled == nil || *pref.NotificationsEnabled {
		t.Fatalf("saved preference %s, want notifications off", data)
	}

	// A fresh app reading the same file stays off until the user turns it
	// back on, which saves the new choice too.
	b := testApp()
	b.desktopPrefPath = a.desktopPrefPath
	b.loadDesktopPreferences()
	if b.notificationsEnabled.Load() || b.notificationEnabled.Peek() {
		t.Fatal("saved off preference was not loaded")
	}
	b.setNotificationsEnabled(true)
	data, err = os.ReadFile(a.desktopPrefPath)
	if err != nil {
		t.Fatal(err)
	}
	pref = desktopPreferences{}
	if err := json.Unmarshal(data, &pref); err != nil {
		t.Fatal(err)
	}
	if pref.NotificationsEnabled == nil || !*pref.NotificationsEnabled {
		t.Fatalf("saved preference %s, want notifications on", data)
	}
}

func TestNotificationSettingsPane(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	var info Info
	info.Config.Text = `{}`
	a.loadSettings(&info)
	a.settingsAsk.Set(true)
	a.settingsTab.Set(settingsTabNotifications)
	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()

	if !tt.HasText("启用桌面通知") {
		t.Fatalf("notification switch missing; texts %v", tt.Texts())
	}
	if !tt.HasText("系统通知已启用") {
		t.Fatalf("enabled status missing; texts %v", tt.Texts())
	}
	sent := 0
	a.notificationSink = func(notificationNotice) { sent++ }
	if err := tt.Click("发送测试通知"); err != nil {
		t.Fatalf("发送测试通知 not clickable: %v", err)
	}
	if sent != 1 {
		t.Fatalf("sent %d test notifications, want 1", sent)
	}

	if err := tt.Click("启用桌面通知"); err != nil {
		t.Fatalf("启用桌面通知 not clickable: %v", err)
	}
	if a.notificationEnabled.Peek() || a.notificationsEnabled.Load() {
		t.Fatal("switch did not turn notifications off")
	}
	tt.Frame()
	if !tt.HasText("桌面通知已关闭") {
		t.Fatalf("disabled status missing; texts %v", tt.Texts())
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read outside bindings at %v", u)
	}
}

func TestNotificationSettingsFooterShowsLocalNote(t *testing.T) {
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set(t.TempDir())
	a.settingsAsk.Set(true)
	a.settingsTab.Set(settingsTabNotifications)
	tt := ui.NewTester(a.view, 1200, 800)
	tt.Frame()
	if !tt.HasText("桌面端偏好立即保存在本机") {
		t.Fatalf("local preference note missing; texts %v", tt.Texts())
	}
	if tt.HasText("保存并重启服务") {
		t.Fatal("server settings save actions should be hidden on the notification tab")
	}
}
