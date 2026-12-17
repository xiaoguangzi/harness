package main

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"time"

	"github.com/egoist/mygo"
)

// taskKey identifies a task within one project (or the default connection
// used by tests, whose project key is empty).
type taskKey struct {
	project string
	task    int64
}

type notificationNotice struct {
	Project  string
	TaskID   int64
	EventSeq int64
	Kind     string
	Title    string
	Body     string
}

type notificationWatcher struct {
	key         taskKey
	project     *project
	cancel      context.CancelFunc
	task        TaskSummary
	lastSeq     int64
	permissions map[int64]bool
	questions   map[int64]bool
	stopped     bool
	streamID    uint64
}

// notificationDelivery tracks a system notification waiting for authorization.
type notificationDelivery struct {
	cancel context.CancelFunc
	notice *mygo.Notification
	ctx    context.Context
}

// syncProjectNotificationWatchers keeps one project's watchers in step with
// its task list. Other projects' watchers are left alone.
func (a *app) syncProjectNotificationWatchers(p *project, tasks []TaskSummary) {
	key := ""
	selected := a.selected.Peek()
	if p != nil {
		key = p.key
		if a.activeProject() != p {
			selected = p.state.selected
		}
	}
	a.syncNotificationWatchersScope(p, key, tasks, selected)
}

// syncNotificationWatchers is the default-connection form used by tests and
// the active project when called without a project handle.
func (a *app) syncNotificationWatchers(tasks []TaskSummary) {
	a.syncNotificationWatchersScope(nil, "", tasks, a.selected.Peek())
}

func (a *app) syncNotificationWatchersScope(p *project, projectKey string, tasks []TaskSummary, selectedID int64) {
	present, exists, needsCatchUp := map[int64]bool{}, map[int64]bool{}, map[int64]bool{}
	summaries := make(map[int64]TaskSummary, len(tasks))
	for _, task := range tasks {
		exists[task.ID] = true
		summaries[task.ID] = task
		if taskActive(task) || task.ID == selectedID {
			present[task.ID] = true
		}
	}
	var removed []int64
	a.notificationMu.Lock()
	for key, watcher := range a.notificationWatchers {
		if key.project != projectKey {
			continue
		}
		id := key.task
		if !exists[id] {
			watcher.cancel()
			delete(a.notificationWatchers, key)
			removed = append(removed, id)
			continue
		}
		if !present[id] && !watcher.stopped {
			if summary, ok := summaries[id]; ok && !taskActive(summary) && watcher.lastSeq >= summary.EventSeq {
				// We have read the task's final status event. Close the live SSE
				// connection and let the next poll retire this watcher.
				watcher.cancel()
				watcher.stopped = true
				continue
			}
		}
		if !present[id] && watcher.stopped {
			if summary, ok := summaries[id]; ok && watcher.lastSeq < summary.EventSeq {
				needsCatchUp[id] = true
			} else {
				// Finished tasks keep their notification in the system and in the
				// pending map. Their watcher can be recreated if selected again.
				delete(a.notificationWatchers, key)
			}
			continue
		}
		if !present[id] && !watcher.stopped {
			// A selected task stream may have stopped at its terminal event. Its
			// watcher will catch up that event, then becomes stoppable as well.
			continue
		}
	}
	a.notificationMu.Unlock()
	for _, id := range removed {
		a.clearTaskNotificationsIn(projectKey, id)
	}
	for id := range needsCatchUp {
		if summary, ok := summaries[id]; ok {
			a.watchTaskNotificationsForKey(p, projectKey, summary)
		}
	}
	for _, task := range tasks {
		if !taskActive(task) && task.ID != selectedID && !needsCatchUp[task.ID] {
			continue
		}
		a.watchTaskNotificationsForKey(p, projectKey, task)
		a.notificationMu.Lock()
		if watcher := a.notificationWatchers[taskKey{project: projectKey, task: task.ID}]; watcher != nil {
			watcher.task.Title = task.Title
			watcher.task.Status = task.Status
			watcher.task.Active = task.Active
			watcher.task.PendingTasks = task.PendingTasks
		}
		a.notificationMu.Unlock()
	}
}

func (a *app) watchTaskNotifications(task TaskSummary) {
	a.watchTaskNotificationsForKey(nil, "", task)
}

func (a *app) watchTaskNotificationsForKey(p *project, projectKey string, task TaskSummary) {
	if task.ID == 0 {
		return
	}
	key := taskKey{project: projectKey, task: task.ID}
	a.notificationMu.Lock()
	if watcher := a.notificationWatchers[key]; watcher != nil {
		if watcher.stopped && (task.EventSeq > watcher.lastSeq || taskActive(task)) {
			// Keep the next unread sequence from the previous stream. A summary
			// poll can see a completed task before its final SSE event is read.
			watcher.task = task
			watcher.stopped = false
			watcher.permissions = make(map[int64]bool)
			watcher.questions = make(map[int64]bool)
			for _, id := range task.PendingPermissionIDs {
				watcher.permissions[id] = true
			}
			for _, id := range task.PendingQuestionIDs {
				watcher.questions[id] = true
			}
			if len(watcher.permissions) == 0 {
				for i := 0; i < task.PendingPermissions; i++ {
					watcher.permissions[-int64(i+1)] = true
				}
			}
			if len(watcher.questions) == 0 {
				for i := 0; i < task.PendingQuestions; i++ {
					watcher.questions[-int64(i+1)] = true
				}
			}
			watcher.task.PendingPermissions = len(watcher.permissions)
			watcher.task.PendingQuestions = len(watcher.questions)
			currentTask := watcher.task
			// Mark this watcher live before releasing the lock.
			watcher.streamID++
			streamID := watcher.streamID
			ctx, cancel := context.WithCancel(context.Background())
			watcher.cancel = cancel
			a.notificationMu.Unlock()
			a.syncTaskNotificationStateFor(key, currentTask)
			go a.notificationStream(ctx, task, watcher, streamID)
			return
		}
		if !watcher.stopped {
			watcher.task.Title = task.Title
			watcher.task.Status = task.Status
			watcher.task.Active = task.Active
			watcher.task.PendingTasks = task.PendingTasks
			watcher.task.EventSeq = task.EventSeq
			watcher.task.PendingPermissions = len(watcher.permissions)
			watcher.task.PendingQuestions = len(watcher.questions)
		}
		a.notificationMu.Unlock()
		return
	}
	ctx, cancel := context.WithCancel(context.Background())
	watcher := &notificationWatcher{key: key, project: p, cancel: cancel, task: task, lastSeq: task.EventSeq, streamID: 1, permissions: map[int64]bool{}, questions: map[int64]bool{}}
	for _, id := range task.PendingPermissionIDs {
		watcher.permissions[id] = true
	}
	for _, id := range task.PendingQuestionIDs {
		watcher.questions[id] = true
	}
	if len(watcher.permissions) == 0 {
		for i := 0; i < task.PendingPermissions; i++ {
			watcher.permissions[-int64(i+1)] = true
		}
	}
	if len(watcher.questions) == 0 {
		for i := 0; i < task.PendingQuestions; i++ {
			watcher.questions[-int64(i+1)] = true
		}
	}
	watcher.task.PendingPermissions = len(watcher.permissions)
	watcher.task.PendingQuestions = len(watcher.questions)
	currentTask := watcher.task
	streamID := watcher.streamID
	a.notificationWatchers[key] = watcher
	a.notificationMu.Unlock()
	a.syncTaskNotificationStateFor(key, currentTask)
	go a.notificationStream(ctx, task, watcher, streamID)
}

func (a *app) stopNotificationWatchers() {
	a.notificationMu.Lock()
	for key, watcher := range a.notificationWatchers {
		watcher.cancel()
		delete(a.notificationWatchers, key)
	}
	a.notificationMu.Unlock()
}

// stopProjectWatchers stops only one project's watchers.
func (a *app) stopProjectWatchers(p *project) {
	if p == nil {
		return
	}
	a.notificationMu.Lock()
	for key, watcher := range a.notificationWatchers {
		if key.project == p.key {
			watcher.cancel()
			delete(a.notificationWatchers, key)
		}
	}
	a.notificationMu.Unlock()
}

// notificationClient resolves the server connection a watcher follows.
func (a *app) notificationClient(watcher *notificationWatcher) *client {
	if watcher != nil && watcher.project != nil {
		return watcher.project.client()
	}
	return a.client()
}

func (a *app) updatePendingInput(taskID int64, kind string, id int64, add bool, streamIDs ...uint64) {
	a.updatePendingInputFor(taskKey{task: taskID}, kind, id, add, streamIDs...)
}

func (a *app) updatePendingInputFor(key taskKey, kind string, id int64, add bool, streamIDs ...uint64) {
	a.notificationMu.Lock()
	watcher := a.notificationWatchers[key]
	if watcher == nil || len(streamIDs) > 0 && watcher.streamID != streamIDs[0] {
		a.notificationMu.Unlock()
		return
	}
	pending := watcher.permissions
	if kind == "question" {
		pending = watcher.questions
	}
	_, existed := pending[id]
	if add {
		pending[id] = true
	} else {
		delete(pending, id)
	}
	changed := (add && !existed) || (!add && existed)
	watcher.task.PendingPermissions = len(watcher.permissions)
	watcher.task.PendingQuestions = len(watcher.questions)
	task := watcher.task
	a.notificationMu.Unlock()
	if !changed {
		return
	}
	if (kind == "permission" && task.PendingPermissions > 0) || (kind == "question" && task.PendingQuestions > 0) {
		a.syncTaskNotificationKindFor(key, task, kind)
	} else {
		a.clearTaskNotificationsIn(key.project, key.task, kind)
	}
}

func (a *app) syncTaskNotificationState(task TaskSummary) {
	a.syncTaskNotificationStateFor(taskKey{task: task.ID}, task)
}

func (a *app) syncTaskNotificationStateFor(key taskKey, task TaskSummary) {
	if task.PendingPermissions > 0 {
		a.syncTaskNotificationKindFor(key, task, "permission")
	} else {
		a.clearTaskNotificationsIn(key.project, task.ID, "permission")
	}
	if task.PendingQuestions > 0 {
		a.syncTaskNotificationKindFor(key, task, "question")
	} else {
		a.clearTaskNotificationsIn(key.project, task.ID, "question")
	}
}

// notifyPendingRequests revisits requests that were already waiting while the
// user was looking at the app. A later app switch or conversation change can
// now notify them without waiting for another server event. Requests in
// background projects keep notifying too.
func (a *app) notifyPendingRequests() {
	type pendingTask struct {
		key  taskKey
		task TaskSummary
	}
	a.notificationMu.Lock()
	var pending []pendingTask
	for key, watcher := range a.notificationWatchers {
		if watcher.task.PendingPermissions > 0 || watcher.task.PendingQuestions > 0 {
			pending = append(pending, pendingTask{key: key, task: watcher.task})
		}
	}
	a.notificationMu.Unlock()
	for _, pending := range pending {
		a.syncTaskNotificationStateFor(pending.key, pending.task)
	}
}

func (a *app) syncTaskNotificationKind(task TaskSummary, kind string) {
	a.syncTaskNotificationKindFor(taskKey{task: task.ID}, task, kind)
}

func (a *app) syncTaskNotificationKindFor(key taskKey, task TaskSummary, kind string) {
	if a.notificationSuppressedFor(key.project, task.ID) {
		return
	}
	a.notificationMu.Lock()
	watcher := a.notificationWatchers[key]
	if watcher == nil {
		a.notificationMu.Unlock()
		return
	}
	permissionCount := len(watcher.permissions)
	questionCount := len(watcher.questions)
	task.PendingPermissions = len(watcher.permissions)
	task.PendingQuestions = len(watcher.questions)
	a.notificationMu.Unlock()
	if task.Title == "" {
		task.Title = "未命名任务"
	}
	if kind == "permission" && task.PendingPermissions > 0 {
		a.deliverNotification(notificationNotice{Project: key.project, TaskID: task.ID, EventSeq: -1, Kind: kind, Title: "需要你批准操作", Body: fmt.Sprintf("%s · %d 项操作正在等待批准", task.Title, permissionCount)})
	}
	if kind == "question" && task.PendingQuestions > 0 {
		a.deliverNotification(notificationNotice{Project: key.project, TaskID: task.ID, EventSeq: -1, Kind: kind, Title: "模型在等你的回答", Body: fmt.Sprintf("%s · %d 个问题等待回答", task.Title, questionCount)})
	}
}

func (a *app) notificationStream(ctx context.Context, task TaskSummary, watcher *notificationWatcher, streamID uint64) {
	defer func() {
		a.notificationMu.Lock()
		if current := a.notificationWatchers[watcher.key]; current == watcher && current.streamID == streamID {
			watcher.stopped = true
		}
		a.notificationMu.Unlock()
	}()
	a.notificationMu.Lock()
	after := watcher.lastSeq - 1
	a.notificationMu.Unlock()
	for ctx.Err() == nil {
		cl := a.notificationClient(watcher)
		if cl == nil {
			return
		}
		finished := false
		err := cl.eventsAfter(ctx, task.ID, after, func(seq int64, data []byte) {
			if ctx.Err() != nil {
				return
			}
			after = seq
			a.notificationMu.Lock()
			if current := a.notificationWatchers[watcher.key]; current == watcher && current.streamID == streamID {
				current.lastSeq = max(current.lastSeq, seq+1)
			} else {
				a.notificationMu.Unlock()
				return
			}
			a.notificationMu.Unlock()
			var event map[string]any
			if json.Unmarshal(data, &event) != nil {
				return
			}
			typ := asString(event["type"])
			switch typ {
			case "permission":
				a.updatePendingInputFor(watcher.key, "permission", asInt64(event["id"]), true, streamID)
			case "user_question":
				a.updatePendingInputFor(watcher.key, "question", asInt64(event["id"]), true, streamID)
			case "permission_answered":
				a.updatePendingInputFor(watcher.key, "permission", asInt64(event["id"]), false, streamID)
			case "user_question_answered":
				a.updatePendingInputFor(watcher.key, "question", asInt64(event["id"]), false, streamID)
			}
			currentTask := task
			a.notificationMu.Lock()
			if current := a.notificationWatchers[watcher.key]; current == watcher && current.streamID == streamID {
				currentTask = watcher.task
			} else {
				a.notificationMu.Unlock()
				return
			}
			a.notificationMu.Unlock()
			if currentTask.Title == "" {
				currentTask.Title = task.Title
			}
			if notice, ok := notificationForEvent(currentTask, seq, event); ok {
				notice.Project = watcher.key.project
				a.deliverNotificationFromStream(notice, watcher, streamID)
			}
			switch typ {
			case "done", "error", "cancelled":
				a.notificationMu.Lock()
				if current := a.notificationWatchers[watcher.key]; current != watcher || current.streamID != streamID {
					a.notificationMu.Unlock()
					return
				}
				finished = true
				watcher.cancel()
				a.notificationMu.Unlock()
			}
		})
		if finished || ctx.Err() != nil || (err != nil && isFatal(err)) {
			return
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(time.Second):
		}
	}
}

func (a *app) notificationSuppressed(taskID int64) bool {
	if !a.appActive.Load() || a.win == nil || a.selected.Peek() != taskID {
		return false
	}
	return a.win.IsVisible() && a.win.IsFocused() && !a.win.IsMinimized()
}

// notificationSuppressedFor applies the focused-window suppression only to
// the active project; tasks in background projects always notify.
func (a *app) notificationSuppressedFor(projectKey string, taskID int64) bool {
	if projectKey != a.activeProjectKey() {
		return false
	}
	return a.notificationSuppressed(taskID)
}

func (a *app) deliverNotification(notice notificationNotice) {
	a.deliverNotificationFromStream(notice, nil, 0)
}

func (a *app) deliverNotificationFromStream(notice notificationNotice, watcher *notificationWatcher, streamID uint64) {
	if !a.notificationsEnabled.Load() || a.notificationSuppressedFor(notice.Project, notice.TaskID) {
		return
	}
	id := notificationID(notice)
	a.notificationMu.Lock()
	if watcher != nil {
		if current := a.notificationWatchers[watcher.key]; current != watcher || current.streamID != streamID {
			a.notificationMu.Unlock()
			return
		}
	}
	if a.pendingNotices == nil {
		a.pendingNotices = make(map[string]notificationNotice)
	}
	previous, exists := a.pendingNotices[id]
	if exists && previous.Title == notice.Title && previous.Body == notice.Body {
		a.notificationMu.Unlock()
		return
	}
	a.pendingNotices[id] = notice
	count := len(a.pendingNotices)
	a.notificationMu.Unlock()
	if a.notificationBadgeSink != nil {
		a.notificationBadgeSink(count)
	}
	if a.notificationSink != nil {
		a.notificationSink(notice)
	}
}

func (a *app) notifyAttention(notice notificationNotice) {
	if a.notificationFallbackSink != nil {
		a.notificationFallbackSink(notice)
	}
}

func (a *app) clearTaskNotifications(taskID int64, kinds ...string) {
	a.clearTaskNotificationsIn(a.activeProjectKey(), taskID, kinds...)
}

func (a *app) clearTaskNotificationsIn(projectKey string, taskID int64, kinds ...string) {
	wanted := map[string]bool{}
	for _, kind := range kinds {
		wanted[kind] = true
	}
	a.notificationMu.Lock()
	var closed []notificationNotice
	for id, notice := range a.pendingNotices {
		if notice.TaskID == taskID && notice.Project == projectKey && (len(wanted) == 0 || wanted[notice.Kind]) {
			delete(a.pendingNotices, id)
			closed = append(closed, notice)
		}
	}
	count := len(a.pendingNotices)
	a.notificationMu.Unlock()
	if a.notificationBadgeSink != nil {
		a.notificationBadgeSink(count)
	}
	if a.notificationCloseSink != nil {
		closedIDs := map[string]bool{}
		for _, notice := range closed {
			id := notificationID(notice)
			if !closedIDs[id] {
				a.notificationCloseSink(notice)
				closedIDs[id] = true
			}
		}
		// The close sink also cancels deliveries still waiting for permission.
		// Close the stable waiting IDs even when the local pending map is empty.
		stableKinds := kinds
		if len(stableKinds) == 0 {
			stableKinds = []string{"permission", "question"}
		}
		for _, kind := range stableKinds {
			notice := notificationNotice{Project: projectKey, TaskID: taskID, EventSeq: -1, Kind: kind}
			id := notificationID(notice)
			if !closedIDs[id] {
				a.notificationCloseSink(notice)
				closedIDs[id] = true
			}
		}
	}
}

// clearProjectNotifications dismisses every notification that belongs to
// one project, used when it is closed or restarted.
func (a *app) clearProjectNotifications(p *project) {
	if p == nil {
		return
	}
	a.notificationMu.Lock()
	var closed []notificationNotice
	for id, notice := range a.pendingNotices {
		if notice.Project == p.key {
			delete(a.pendingNotices, id)
			closed = append(closed, notice)
		}
	}
	count := len(a.pendingNotices)
	a.notificationMu.Unlock()
	if a.notificationBadgeSink != nil {
		a.notificationBadgeSink(count)
	}
	if a.notificationCloseSink != nil {
		for _, notice := range closed {
			a.notificationCloseSink(notice)
		}
	}
}

func (a *app) clearAllNotifications() {
	a.notificationMu.Lock()
	var closed []notificationNotice
	for id, notice := range a.pendingNotices {
		delete(a.pendingNotices, id)
		closed = append(closed, notice)
	}
	a.notificationMu.Unlock()
	if a.notificationBadgeSink != nil {
		a.notificationBadgeSink(0)
	}
	if a.notificationCloseSink != nil {
		for _, notice := range closed {
			a.notificationCloseSink(notice)
		}
		if a.notificationClearAllSink != nil {
			a.notificationClearAllSink()
		}
	}
}

func notificationForEvent(task TaskSummary, seq int64, event map[string]any) (notificationNotice, bool) {
	title := strings.TrimSpace(task.Title)
	if title == "" {
		title = "未命名任务"
	}
	var heading, detail, kind string
	switch asString(event["type"]) {
	case "done":
		heading, kind, detail = "任务已完成", "done", "模型已经完成本轮任务"
	case "error":
		heading, kind, detail = "任务遇到错误", "error", strings.TrimSpace(asString(event["message"]))
	default:
		return notificationNotice{}, false
	}
	if detail == "" {
		detail = heading
	}
	return notificationNotice{TaskID: task.ID, EventSeq: seq, Kind: kind, Title: heading, Body: fmt.Sprintf("%s · %s", title, truncate(detail, 180))}, true
}

func notificationID(notice notificationNotice) string {
	prefix := fmt.Sprintf("harness-task-%d", notice.TaskID)
	if notice.Project != "" {
		prefix = fmt.Sprintf("harness-project-%s-task-%d", notice.Project, notice.TaskID)
	}
	if notice.Kind == "permission" || notice.Kind == "question" || notice.EventSeq < 0 {
		return prefix + "-event-pending-" + notice.Kind
	}
	return fmt.Sprintf("%s-event-%d", prefix, notice.EventSeq)
}

// parseNotificationID splits a notification ID into the project key (empty
// for legacy unscoped IDs) and the task ID.
func parseNotificationID(id string) (string, int64, bool) {
	projectKey := ""
	rest := ""
	if strings.HasPrefix(id, "harness-project-") {
		key, after, ok := strings.Cut(strings.TrimPrefix(id, "harness-project-"), "-task-")
		if !ok || key == "" || after == "" {
			return "", 0, false
		}
		projectKey = key
		rest = after
	} else if strings.HasPrefix(id, "harness-task-") {
		rest = strings.TrimPrefix(id, "harness-task-")
	} else {
		return "", 0, false
	}
	task, event, ok := strings.Cut(rest, "-event-")
	if !ok || event == "" {
		return "", 0, false
	}
	taskID, err := strconv.ParseInt(task, 10, 64)
	return projectKey, taskID, err == nil && taskID > 0
}

func parseNotificationTaskID(id string) (int64, bool) {
	_, taskID, ok := parseNotificationID(id)
	return taskID, ok
}

// desktopPreferences is the desktop app's own local settings, kept apart
// from the harness server's settings.json.
type desktopPreferences struct {
	NotificationsEnabled *bool    `json:"notifications_enabled,omitempty"`
	Projects             []string `json:"projects,omitempty"`
	ActiveProject        string   `json:"active_project,omitempty"`
}

// loadDesktopPreferences reads the local preference file. A missing or
// unreadable file leaves notifications enabled, the default.
func (a *app) loadDesktopPreferences() {
	if a.desktopPrefPath == "" {
		return
	}
	data, err := os.ReadFile(a.desktopPrefPath)
	if err != nil {
		return
	}
	var pref desktopPreferences
	if json.Unmarshal(data, &pref) != nil {
		return
	}
	enabled := pref.NotificationsEnabled == nil || *pref.NotificationsEnabled
	a.notificationEnabled.Set(enabled)
	a.notificationsEnabled.Store(enabled)
	a.savedProjects = append([]string(nil), pref.Projects...)
	a.savedActiveProject = pref.ActiveProject
}

func (a *app) saveDesktopPreferences() error {
	if a.desktopPrefPath == "" {
		return nil
	}
	enabled := a.notificationsEnabled.Load()
	projects := a.allProjects()
	dirs := make([]string, 0, len(projects))
	for _, p := range projects {
		if dir := p.dirValue(); dir != "" {
			dirs = append(dirs, dir)
		}
	}
	active := ""
	if p := a.activeProject(); p != nil {
		active = p.dirValue()
	}
	pref := desktopPreferences{
		NotificationsEnabled: &enabled,
		Projects:             dirs,
		ActiveProject:        active,
	}
	data, err := json.MarshalIndent(pref, "", "  ")
	if err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Dir(a.desktopPrefPath), 0o755); err != nil {
		return err
	}
	return os.WriteFile(a.desktopPrefPath, append(data, '\n'), 0o644)
}

// persistPreferences writes the open project list and active project,
// ignoring errors when the app has no preference path yet.
func (a *app) persistPreferences() {
	if a.desktopPrefPath == "" {
		return
	}
	if err := a.saveDesktopPreferences(); err != nil {
		a.toast("无法保存偏好设置：" + err.Error())
	}
}

// setNotificationsEnabled turns desktop notifications on or off, clears
// outstanding ones when turned off, and remembers the choice locally.
func (a *app) setNotificationsEnabled(enabled bool) {
	if a.notificationEnabled.Peek() != enabled {
		a.notificationEnabled.Set(enabled)
	}
	a.notificationsEnabled.Store(enabled)
	if !enabled {
		a.clearAllNotifications()
	} else {
		a.notifyPendingRequests()
	}
	if err := a.saveDesktopPreferences(); err != nil {
		a.toast("无法保存通知设置：" + err.Error())
	}
}

func (a *app) systemNotificationsSupported() bool {
	return a.notificationSupportCheck != nil && a.notificationSupportCheck()
}

// setNotificationDenied records whether the system refused notifications,
// so the settings pane can explain the state without blocking later
// attempts after the user changes System Settings.
func (a *app) setNotificationDenied(denied bool) {
	set := func() {
		if a.notificationDenied.Peek() != denied {
			a.notificationDenied.Set(denied)
		}
	}
	if a.win == nil {
		set()
		return
	}
	a.post(set)
}

func (a *app) notificationStatusText() string {
	if !a.notificationEnabled.Get() {
		return "桌面通知已关闭：任务完成、出错或等待你处理时不再提醒。"
	}
	if !a.systemNotificationsSupported() {
		if runtime.GOOS == "darwin" {
			return "系统通知不可用：当前不是打包后的 Harness.app。请运行 Harness.app；在此之前会改用窗口内提示并闪烁 Dock。"
		}
		return "系统通知不可用：当前运行环境不支持系统通知，会改用窗口内提示。"
	}
	if a.notificationDenied.Get() {
		return "系统通知未获允许。请在系统设置 → 通知 → Harness 中允许通知，再点“发送测试通知”重试。"
	}
	return "系统通知已启用。首次发送通知时，macOS 会询问是否允许 Harness 发送通知。"
}

const darwinNotificationSettingsURL = "x-apple.systempreferences:com.apple.Notifications-Settings.extension"

func (a *app) openSystemNotificationSettings() {
	if a.openSystemSettings == nil {
		a.toast("请手动打开系统设置 → 通知 → Harness")
		return
	}
	if err := a.openSystemSettings(); err != nil {
		a.toast("无法打开系统设置：" + err.Error())
	}
}

func (a *app) sendTestNotification() {
	if !a.notificationsEnabled.Load() {
		return
	}
	notice := notificationNotice{
		TaskID: 0, EventSeq: time.Now().UnixNano(), Kind: "test",
		Title: "Harness 通知测试", Body: "桌面通知工作正常；任务完成或需要你处理时会这样提醒。",
	}
	if a.notificationSink != nil {
		a.notificationSink(notice)
		return
	}
	a.notifyAttention(notice)
}
