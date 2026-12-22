package main

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

// readyTestProject creates a project whose server connection is ready but
// points at a server that answers 404, so switching exercises the project
// state code without starting a harness process.
func readyTestProject(t *testing.T, a *app, dir string) *project {
	t.Helper()
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	srv := httptest.NewServer(http.NotFoundHandler())
	t.Cleanup(srv.Close)
	p := a.newProject(dir)
	p.mu.Lock()
	p.phase = "ready"
	p.cl = newClient(srv.URL, "")
	p.mu.Unlock()
	return p
}

func TestSwitchProjectSavesAndRestoresIndependentState(t *testing.T) {
	a := testApp()
	a.desktopPrefPath = filepath.Join(t.TempDir(), "preferences.json")
	root := t.TempDir()
	d1 := filepath.Join(root, "alpha")
	d2 := filepath.Join(root, "beta")
	p1 := readyTestProject(t, a, d1)
	p2 := readyTestProject(t, a, d2)
	a.setProjects([]*project{p1, p2})
	a.setActiveProject(p1)
	a.activeProjectKeySig.Set(p1.key)
	a.restoreProjectState(p1)
	a.phase.Set("ready")

	// Project one is active, with a draft and a draft for another task.
	a.workspace.Set(d1)
	a.tasks.Set([]TaskSummary{{ID: 1, Title: "alpha task", Status: "running"}})
	a.sessions.Set([]SessionSummary{{ID: "s-alpha", Title: "alpha history"}})
	a.query.Set("alpha")
	a.modelChoice.Set("m-alpha")
	a.effortChoice.Set("high")
	a.git.Set(gitState{Branch: "main"})
	a.draft.Set("alpha draft")
	a.drafts[77] = conversationDraft{text: "other alpha draft"}

	// Project two has its own saved state.
	p2.lists.Set(projectLists{
		tasks:    []TaskSummary{{ID: 2, Title: "beta task", Status: "idle"}},
		sessions: []SessionSummary{{ID: "s-beta", Title: "beta history"}},
	})
	p2.state = projectState{
		selected:     0,
		status:       statusInfo{},
		query:        "beta",
		modelChoice:  "m-beta",
		effortChoice: "low",
		git:          gitState{Branch: "dev"},
		drafts:       map[int64]conversationDraft{0: {text: "beta draft"}},
	}

	if !a.switchProject(p2) {
		t.Fatal("switch to beta refused")
	}
	if got := a.activeProject(); got != p2 {
		t.Fatalf("active project %v, want beta", got)
	}
	if got := a.activeProjectKeySig.Peek(); got != p2.key {
		t.Fatalf("active key %q, want %q", got, p2.key)
	}
	if got := a.workspace.Peek(); got != d2 {
		t.Fatalf("workspace %q, want %q", got, d2)
	}
	if got := a.draft.Peek(); got != "beta draft" {
		t.Fatalf("beta draft %q", got)
	}
	if got := a.query.Peek(); got != "beta" {
		t.Fatalf("beta query %q", got)
	}
	if got := a.modelChoice.Peek(); got != "m-beta" {
		t.Fatalf("beta model %q", got)
	}
	if got := a.tasks.Peek(); len(got) != 1 || got[0].Title != "beta task" {
		t.Fatalf("beta tasks %#v", got)
	}
	if got := a.git.Peek().Branch; got != "dev" {
		t.Fatalf("beta branch %q", got)
	}

	// Editing beta's draft, then switching back, keeps both projects apart.
	a.draft.Set("beta draft edited")
	if !a.switchProject(p1) {
		t.Fatal("switch back to alpha refused")
	}
	if got := a.workspace.Peek(); got != d1 {
		t.Fatalf("workspace %q, want %q", got, d1)
	}
	if got := a.draft.Peek(); got != "alpha draft" {
		t.Fatalf("alpha draft %q", got)
	}
	if got := a.query.Peek(); got != "alpha" {
		t.Fatalf("alpha query %q", got)
	}
	if got := a.modelChoice.Peek(); got != "m-alpha" {
		t.Fatalf("alpha model %q", got)
	}
	if got := a.tasks.Peek(); len(got) != 1 || got[0].Title != "alpha task" {
		t.Fatalf("alpha tasks %#v", got)
	}
	if got := a.git.Peek().Branch; got != "main" {
		t.Fatalf("alpha branch %q", got)
	}
	if got := a.drafts[77].text; got != "other alpha draft" {
		t.Fatalf("alpha other draft %q", got)
	}
	if got := p2.state.drafts[0].text; got != "beta draft edited" {
		t.Fatalf("beta saved draft %q", got)
	}

	// The open projects and active one are remembered locally.
	data, err := os.ReadFile(a.desktopPrefPath)
	if err != nil {
		t.Fatal(err)
	}
	var pref desktopPreferences
	if err := json.Unmarshal(data, &pref); err != nil {
		t.Fatal(err)
	}
	if len(pref.Projects) != 2 || pref.Projects[0] != d1 || pref.Projects[1] != d2 {
		t.Fatalf("saved projects %v, want [%s %s]", pref.Projects, d1, d2)
	}
	if pref.ActiveProject != d1 {
		t.Fatalf("saved active project %q, want %q", pref.ActiveProject, d1)
	}
}

// Pump asynchronous server replies on the same thread as the UI.
func projectUpdates(t *testing.T, a *app) func(func() bool) {
	t.Helper()
	updates := make(chan func(), 256)
	a.postTest = func(fn func()) { updates <- fn }
	return func(done func() bool) {
		t.Helper()
		timeout := time.After(10 * time.Second)
		for !done() {
			select {
			case fn := <-updates:
				fn()
			case <-timeout:
				t.Fatalf("timed out in %s: phase=%s, status=%+v, error=%s",
					a.workspace.Peek(), a.phase.Peek(), a.status.Peek(), a.sendError.Peek())
			}
		}
	}
}

func TestConcurrentProjectSends(t *testing.T) {
	a := testApp()
	pump := projectUpdates(t, a)
	defer a.shutdown()
	root := t.TempDir()
	var projects []*project
	received := make(chan string, 4)
	var replies []chan struct{}
	for _, name := range []string{"alpha", "beta", "gamma"} {
		reply := make(chan struct{}, 1)
		replies = append(replies, reply)
		summary := TaskSummary{ID: 1, Title: name + " chat", Status: "idle", SessionID: name}
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			switch {
			case r.Method == "POST" && r.URL.Path == "/api/tasks":
				var body struct{ Prompt string }
				if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
					t.Error(err)
				}
				received <- name + ":" + body.Prompt
				<-reply
				if name == "beta" {
					http.Error(w, "beta failed", http.StatusBadRequest)
					return
				}
				_ = json.NewEncoder(w).Encode(summary)
			case r.URL.Path == "/api/tasks/1":
				_ = json.NewEncoder(w).Encode(summary)
			default:
				http.NotFound(w, r)
			}
		}))
		t.Cleanup(srv.Close)
		t.Cleanup(func() { close(reply) })
		p := a.newProject(filepath.Join(root, name))
		p.phase, p.cl = "ready", newClient(srv.URL, "")
		projects = append(projects, p)
	}
	a.setProjects(projects)
	a.switchProject(projects[0])
	tt := ui.NewTester(a.view, 1100, 760)
	click := func(label string) {
		t.Helper()
		if err := tt.Click(label); err != nil {
			t.Fatal(err)
		}
		tt.Frame()
	}
	// No server may acknowledge a request until all three have received one.
	for i, name := range []string{"alpha", "beta", "gamma"} {
		if i != 0 {
			click(name)
		}
		if err := tt.Focus("消息输入框"); err != nil {
			t.Fatal(err)
		}
		tt.Type("ask " + name)
		tt.Key(0, ui.KeyEnter)
		select {
		case got := <-received:
			if got != name+":ask "+name {
				t.Fatalf("sent %q", got)
			}
		case <-time.After(3 * time.Second):
			t.Fatalf("could not submit %s while other projects were sending", name)
		}
		if !tt.HasText("发送中") || projects[i].sendingSig.Peek() != 1 {
			t.Fatalf("missing pending send for %s", name)
		}
		if i == 0 {
			a.draft.Set("next alpha message")
		}
	}
	click("alpha")
	if !a.busy.Peek() || a.draft.Peek() != "next alpha message" {
		t.Fatal("switching lost the pending send or subsequent edits")
	}
	a.sendText("duplicate")
	if projects[0].sendingSig.Peek() != 1 {
		t.Fatal("duplicate send allowed")
	}
	// A background failure preserves its own draft. A background success
	// selects the created chat there, without navigating the visible window.
	replies[1] <- struct{}{}
	replies[2] <- struct{}{}
	pump(func() bool { return projects[1].sendingSig.Peek() == 0 && projects[2].sendingSig.Peek() == 0 })
	if a.activeProject() != projects[0] || !a.busy.Peek() || a.selected.Peek() != 0 || a.sendError.Peek() != "" {
		t.Fatal("a background callback changed the visible composer")
	}
	replies[0] <- struct{}{}
	pump(func() bool { return !a.busy.Peek() })
	if a.status.Peek().Title != "alpha chat" || a.draft.Peek() != "next alpha message" {
		t.Fatal("returning before the response lost the new chat or later typing")
	}
	click("beta")
	if a.busy.Peek() || a.draft.Peek() != "ask beta" || !strings.Contains(a.sendError.Peek(), "beta failed") {
		t.Fatalf("wrong failed draft: %q %q", a.draft.Peek(), a.sendError.Peek())
	}
	click("gamma")
	if a.selected.Peek() != 1 || a.status.Peek().Title != "gamma chat" || a.draft.Peek() != "" || a.sendError.Peek() != "" {
		t.Fatal("wrong background conversation restored")
	}
}

func TestCloseProjectMovesToNeighbourAndClearsLastProject(t *testing.T) {
	a := testApp()
	root := t.TempDir()
	d1, d2, d3 := filepath.Join(root, "one"), filepath.Join(root, "two"), filepath.Join(root, "three")
	p1 := readyTestProject(t, a, d1)
	p2 := readyTestProject(t, a, d2)
	p3 := readyTestProject(t, a, d3)
	a.setProjects([]*project{p1, p2, p3})
	a.setActiveProject(p1)
	a.activeProjectKeySig.Set(p1.key)
	a.restoreProjectState(p1)
	a.phase.Set("ready")

	a.closeProject(p2)
	if got := len(a.allProjects()); got != 2 {
		t.Fatalf("projects after closing background project %d, want 2", got)
	}
	if a.findProject(p2.key) != nil {
		t.Fatal("closed project is still listed")
	}

	a.closeProject(p1)
	if got := a.activeProject(); got != p3 {
		t.Fatalf("active project %v after closing active one, want the neighbour", got)
	}
	if got := a.activeProjectKeySig.Peek(); got != p3.key {
		t.Fatalf("active key %q, want %q", got, p3.key)
	}
	if got := a.workspace.Peek(); got != d3 {
		t.Fatalf("workspace %q, want %q", got, d3)
	}

	a.closeProject(p3)
	if got := a.activeProject(); got != nil {
		t.Fatalf("active project %v after closing last project, want nil", got)
	}
	if got := len(a.allProjects()); got != 0 {
		t.Fatalf("projects left %d, want 0", got)
	}
	if got := a.phase.Peek(); got != "empty" {
		t.Fatalf("phase %q after closing last project, want empty", got)
	}
	if a.client() != nil {
		t.Fatal("client remained after closing last project")
	}
	if got := a.workspace.Peek(); got != "" {
		t.Fatalf("workspace %q after closing last project, want empty", got)
	}
}

func TestInitProjectsRestoresSavedProjects(t *testing.T) {
	root := t.TempDir()
	d1, d2, d3 := filepath.Join(root, "one"), filepath.Join(root, "two"), filepath.Join(root, "three")
	for _, d := range []string{d1, d2, d3} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatal(err)
		}
	}
	prefPath := filepath.Join(root, "preferences.json")
	data, err := json.Marshal(desktopPreferences{Projects: []string{d1, d2}, ActiveProject: d2})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(prefPath, data, 0o644); err != nil {
		t.Fatal(err)
	}

	a := testApp()
	a.opts.Workspace = ""
	a.desktopPrefPath = prefPath
	a.loadDesktopPreferences()
	a.initProjects()
	if got := len(a.allProjects()); got != 2 {
		t.Fatalf("restored %d projects, want 2", got)
	}
	if got := a.activeProject(); got == nil || got.dirValue() != d2 {
		t.Fatalf("active project %v, want %s", got, d2)
	}

	// An explicit --dir keeps the saved projects open and selects the new one.
	b := testApp()
	b.opts.Workspace = d3
	b.desktopPrefPath = prefPath
	b.loadDesktopPreferences()
	b.initProjects()
	if got := len(b.allProjects()); got != 3 {
		t.Fatalf("projects with explicit dir %d, want 3", got)
	}
	if got := b.activeProject(); got == nil || got.dirValue() != d3 {
		t.Fatalf("active project %v, want explicit %s", got, d3)
	}
}

func TestNotificationIDsAndWatchersAreProjectScoped(t *testing.T) {
	a := testApp()
	p1 := a.newProject(t.TempDir())
	p2 := a.newProject(t.TempDir())

	notice := notificationNotice{Project: p1.key, TaskID: 5, EventSeq: 3, Kind: "done", Title: "完成", Body: "任务"}
	id := notificationID(notice)
	wantID := fmt.Sprintf("harness-project-%s-task-5-event-3", p1.key)
	if id != wantID {
		t.Fatalf("notification ID %q, want %q", id, wantID)
	}
	projectKey, taskID, ok := parseNotificationID(id)
	if !ok || projectKey != p1.key || taskID != 5 {
		t.Fatalf("parsed (%q, %d, %v), want (%q, 5, true)", projectKey, taskID, ok, p1.key)
	}
	if taskID, ok := parseNotificationTaskID(id); !ok || taskID != 5 {
		t.Fatalf("legacy parser got (%d, %v)", taskID, ok)
	}
	legacy := notificationNotice{TaskID: 5, EventSeq: 3, Kind: "done"}
	if got := notificationID(legacy); got != "harness-task-5-event-3" {
		t.Fatalf("legacy notification ID %q", got)
	}
	if projectKey, taskID, ok := parseNotificationID(legacyID(legacy)); !ok || projectKey != "" || taskID != 5 {
		t.Fatalf("legacy parse (%q, %d, %v)", projectKey, taskID, ok)
	}

	var delivered []notificationNotice
	a.notificationSink = func(n notificationNotice) { delivered = append(delivered, n) }
	var closed []notificationNotice
	a.notificationCloseSink = func(n notificationNotice) { closed = append(closed, n) }

	// The same task ID in two projects has separate watchers and notices.
	t1 := TaskSummary{ID: 5, Title: "项目一任务", EventSeq: 2, PendingPermissions: 1, PendingPermissionIDs: []int64{1}}
	t2 := TaskSummary{ID: 5, Title: "项目二任务", EventSeq: 2, PendingQuestions: 1, PendingQuestionIDs: []int64{2}}
	a.watchTaskNotificationsForKey(p1, p1.key, t1)
	a.watchTaskNotificationsForKey(p2, p2.key, t2)
	a.stopProjectWatchers(p1)
	a.stopProjectWatchers(p2)
	if len(delivered) != 2 {
		t.Fatalf("delivered %d notices, want 2 (same task ID in two projects)", len(delivered))
	}
	if len(a.pendingNotices) != 2 {
		t.Fatalf("pending notices %d, want 2", len(a.pendingNotices))
	}
	seenProjects := map[string]bool{}
	for _, n := range delivered {
		seenProjects[n.Project] = true
	}
	if !seenProjects[p1.key] || !seenProjects[p2.key] {
		t.Fatalf("notice projects %v, want %q and %q", seenProjects, p1.key, p2.key)
	}

	// Clearing one project's task notices leaves the other project's alone.
	closed = nil
	a.clearTaskNotificationsIn(p1.key, 5)
	if len(a.pendingNotices) != 1 {
		t.Fatalf("pending notices after clearing project one %d, want 1", len(a.pendingNotices))
	}
	if len(closed) == 0 {
		t.Fatal("clearing project one notified no close sink")
	}
	for _, n := range closed {
		if n.Project != p1.key {
			t.Fatalf("closed notice from project %q, want %q", n.Project, p1.key)
		}
	}
	a.clearProjectNotifications(p2)
	if len(a.pendingNotices) != 0 {
		t.Fatalf("pending notices after clearing project two %d, want 0", len(a.pendingNotices))
	}
}

func legacyID(notice notificationNotice) string {
	notice.Project = ""
	return notificationID(notice)
}

func TestOpenNotificationTaskSwitchesProject(t *testing.T) {
	a := testApp()
	root := t.TempDir()
	p1 := readyTestProject(t, a, filepath.Join(root, "one"))
	p2 := readyTestProject(t, a, filepath.Join(root, "two"))
	a.setProjects([]*project{p1, p2})
	a.setActiveProject(p1)
	a.activeProjectKeySig.Set(p1.key)
	a.restoreProjectState(p1)
	a.phase.Set("ready")

	a.setPendingNotification(p2.key, 9)
	a.openNotificationTask(9)
	if got := a.activeProject(); got != p2 {
		t.Fatalf("active project %v, want notification's project", got)
	}
	if got := a.activeProjectKeySig.Peek(); got != p2.key {
		t.Fatalf("active key %q, want %q", got, p2.key)
	}
	key, id, _ := a.pendingNotification()
	if key != p2.key || id != 9 {
		t.Fatalf("pending notification (%q, %d), want (%q, 9)", key, id, p2.key)
	}
	if !a.opening.Peek() {
		t.Fatal("opening flag not set while fetching the notified task")
	}

	// A notification from a project that is no longer open is dropped.
	a.setPendingNotification("gone", 3)
	a.openNotificationTask(3)
	if key, id, _ := a.pendingNotification(); id != 0 {
		t.Fatalf("stale notification kept (%q, %d)", key, id)
	}
}

func TestRefreshProjectUpdatesBackgroundProjectAndNotifies(t *testing.T) {
	a := testApp()
	a.postTest = func(fn func()) { fn() }
	dir := filepath.Join(t.TempDir(), "bg")
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	tasks := []TaskSummary{{ID: 5, Title: "后台任务", Status: "waiting", EventSeq: 3, PendingQuestions: 1, PendingQuestionIDs: []int64{2}}}
	sessions := []SessionSummary{{ID: "s-bg", Title: "后台会话"}}
	eventsReq := make(chan string, 4)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.URL.Path == "/api/tasks":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(tasks)
		case r.URL.Path == "/api/sessions":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(sessions)
		case r.URL.Path == "/api/tasks/5/events":
			eventsReq <- r.URL.RawQuery
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	p := a.newProject(dir)
	p.mu.Lock()
	p.phase = "ready"
	p.cl = newClient(srv.URL, "")
	p.mu.Unlock()
	// The project is open but another one (none, here) is active.
	a.setProjects([]*project{p})

	delivered := make(chan notificationNotice, 4)
	a.notificationSink = func(n notificationNotice) { delivered <- n }

	a.refreshProject(p)
	var notice notificationNotice
	select {
	case notice = <-delivered:
	case <-time.After(3 * time.Second):
		t.Fatal("background project's waiting task did not notify")
	}
	a.stopProjectWatchers(p)
	if notice.Project != p.key || notice.TaskID != 5 || notice.Kind != "question" {
		t.Fatalf("notice %#v, want question for %s/5", notice, p.key)
	}
	if key, id, ok := parseNotificationID(notificationID(notice)); !ok || key != p.key || id != 5 {
		t.Fatalf("notice parse (%q, %d, %v)", key, id, ok)
	}
	if got := p.lists.Peek().tasks; len(got) != 1 || got[0].Title != "后台任务" {
		t.Fatalf("saved background tasks %#v", got)
	}
	if got := p.lists.Peek().sessions; len(got) != 1 || got[0].ID != "s-bg" {
		t.Fatalf("saved background sessions %#v", got)
	}
	if got := p.waitingSig.Peek(); got != 1 {
		t.Fatalf("waiting count %d, want 1", got)
	}
	if got := p.runningSig.Peek(); got != 1 {
		t.Fatalf("running count %d, want 1 (waiting tasks are still active)", got)
	}
	select {
	case q := <-eventsReq:
		if q == "" {
			t.Fatal("notification watcher requested events without a cursor")
		}
	default:
	}
}

func TestSwitchProjectReloadsSelectedConversationAndDraft(t *testing.T) {
	a := testApp()
	dir := filepath.Join(t.TempDir(), "saved")
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	eventRequests := make(chan string, 4)
	task := TaskSummary{ID: 7, Title: "保存的对话", Status: "idle", EventSeq: 2}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/api/tasks":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode([]TaskSummary{task})
		case "/api/sessions":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode([]SessionSummary{})
		case "/api/tasks/7/events":
			eventRequests <- r.URL.RawQuery
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
		case "/api/tasks/7/subagents":
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte("[]"))
		case "/api/info":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(Info{CWD: dir})
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	p := a.newProject(dir)
	p.mu.Lock()
	p.phase = "ready"
	p.cl = newClient(srv.URL, "")
	p.mu.Unlock()
	p.lists.Set(projectLists{tasks: []TaskSummary{task}})
	p.state = projectState{
		selected: 7,
		status:   statusInfo{ID: 7, Title: "保存的对话"},
		drafts:   map[int64]conversationDraft{7: {text: "unsent while away"}},
	}
	a.setProjects([]*project{p})
	if !a.switchProject(p) {
		t.Fatal("switch refused")
	}
	if got := a.selected.Peek(); got != 7 {
		t.Fatalf("selected %d, want restored task 7", got)
	}
	if got := a.status.Peek().ID; got != 7 {
		t.Fatalf("status task %d, want 7", got)
	}
	if got := a.draft.Peek(); got != "unsent while away" {
		t.Fatalf("restored draft %q", got)
	}
	select {
	case q := <-eventRequests:
		if q != "" {
			t.Fatalf("transcript stream resumed with query %q, want full reload", q)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("selected task transcript was not reloaded after switching")
	}
	a.cancelStream()
}

func TestProjectSidebarShowsAndSwitchesProjects(t *testing.T) {
	a := testApp()
	root := t.TempDir()
	d1 := filepath.Join(root, "alpha")
	d2 := filepath.Join(root, "beta")
	p1 := readyTestProject(t, a, d1)
	p2 := readyTestProject(t, a, d2)
	a.setProjects([]*project{p1, p2})
	a.setActiveProject(p1)
	a.activeProjectKeySig.Set(p1.key)
	a.restoreProjectState(p1)
	a.phase.Set("ready")
	p1.waitingSig.Set(1)

	tt := ui.NewTester(a.view, 1100, 760)
	for _, want := range []string{"项目", "alpha", "beta", "打开项目…", "1 待处理"} {
		if !tt.HasText(want) {
			t.Fatalf("sidebar missing %q; texts %v", want, tt.Texts())
		}
	}
	if err := tt.Click("beta"); err != nil {
		t.Fatal(err)
	}
	if got := a.activeProject(); got != p2 {
		t.Fatalf("active project %v after clicking beta", got)
	}
	if got := a.workspace.Peek(); got != d2 {
		t.Fatalf("workspace %q after clicking beta, want %q", got, d2)
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read once, outside any binding, at %v", u)
	}
}

// TestSidebarProjectRowNewChatButton checks every project row starts a new
// conversation in its own project, without folding the row it sits on.
func TestSidebarProjectRowNewChatButton(t *testing.T) {
	a := testApp()
	root := t.TempDir()
	p1 := readyTestProject(t, a, filepath.Join(root, "alpha"))
	p2 := readyTestProject(t, a, filepath.Join(root, "beta"))
	a.setProjects([]*project{p1, p2})
	a.switchProject(p1)
	defer a.cancelStream()
	a.selected.Set(1)
	a.status.Set(statusInfo{ID: 1, Title: "alpha task", Status: "idle"})

	tt := ui.NewTester(a.view, 1200, 800)
	if !tt.HasText("在 beta 中新对话") || !tt.HasText("在 alpha 中新对话") {
		t.Fatalf("project rows missing new-chat buttons: %v", tt.Texts())
	}
	if err := tt.Click("在 beta 中新对话"); err != nil {
		t.Fatal(err)
	}
	tt.Frame()
	if a.activeProject() != p2 || a.activeProjectKeySig.Peek() != p2.key {
		t.Fatalf("new chat in beta left active project %v", a.activeProject())
	}
	if a.selected.Peek() != 0 || a.draft.Peek() != "" {
		t.Fatalf("new chat in beta selected %d draft %q", a.selected.Peek(), a.draft.Peek())
	}
	if p1.collapsed.Peek() {
		t.Fatal("new-chat button folded the source project row")
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read once, outside any binding, at %v", u)
	}
}

// TestComposerProjectPickerStartsNewChatAndCarriesDraft checks the project
// picker beside the composer's model menu: a new conversation lands on a new
// chat in the picked project with the unsent draft, not its saved task.
func TestComposerProjectPickerStartsNewChatAndCarriesDraft(t *testing.T) {
	a := testApp()
	root := t.TempDir()
	p1 := readyTestProject(t, a, filepath.Join(root, "alpha"))
	p2 := readyTestProject(t, a, filepath.Join(root, "beta"))
	a.setProjects([]*project{p1, p2})
	a.switchProject(p1)
	defer a.cancelStream()
	a.phase.Set("ready")
	a.selected.Set(0)
	a.draft.Set("检查这个仓库")
	p2.state = projectState{
		selected: 5,
		status:   statusInfo{ID: 5, Title: "beta old task"},
	}

	tt := ui.NewTester(a.view, 1200, 800)
	if !tt.HasText("当前项目") {
		t.Fatalf("composer missing project picker: %v", tt.Texts())
	}
	if err := tt.Click("当前项目"); err != nil {
		t.Fatal(err)
	}
	tt.Frame()
	for _, want := range []string{"alpha", "beta", "打开项目…", "独立会话"} {
		if !tt.HasText(want) {
			t.Fatalf("project menu missing %q: %v", want, tt.Texts())
		}
	}
	if err := tt.Click("beta"); err != nil {
		t.Fatal(err)
	}
	tt.Frame()
	if a.activeProject() != p2 || a.activeProjectKeySig.Peek() != p2.key {
		t.Fatalf("picking beta left active project %v", a.activeProject())
	}
	if a.selected.Peek() != 0 || a.status.Peek().ID != 0 {
		t.Fatalf("picking beta resumed task %d instead of a new chat", a.selected.Peek())
	}
	if got := a.draft.Peek(); got != "检查这个仓库" {
		t.Fatalf("picked project lost the draft: %q", got)
	}
	if err := tt.Click("alpha"); err != nil {
		t.Fatal(err)
	}
	tt.Frame()
	if a.activeProject() != p1 || a.draft.Peek() != "" {
		t.Fatalf("carried draft left a copy in alpha: %q", a.draft.Peek())
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read once, outside any binding, at %v", u)
	}
}

// TestComposerProjectPickerKeepsTargetDraft checks a project's own
// new-conversation draft is not overwritten when picked from another project.
func TestComposerProjectPickerKeepsTargetDraft(t *testing.T) {
	a := testApp()
	root := t.TempDir()
	p1 := readyTestProject(t, a, filepath.Join(root, "alpha"))
	p2 := readyTestProject(t, a, filepath.Join(root, "beta"))
	a.setProjects([]*project{p1, p2})
	a.switchProject(p1)
	defer a.cancelStream()
	a.phase.Set("ready")
	a.selected.Set(0)
	a.draft.Set("alpha draft")
	p2.state = projectState{drafts: map[int64]conversationDraft{0: {text: "beta draft"}}}

	tt := ui.NewTester(a.view, 1200, 800)
	if err := tt.Click("当前项目"); err != nil {
		t.Fatal(err)
	}
	tt.Frame()
	if err := tt.Click("beta"); err != nil {
		t.Fatal(err)
	}
	tt.Frame()
	if a.activeProject() != p2 || a.selected.Peek() != 0 || a.draft.Peek() != "beta draft" {
		t.Fatalf("beta draft %q, active %v", a.draft.Peek(), a.activeProject())
	}
	if err := tt.Click("alpha"); err != nil {
		t.Fatal(err)
	}
	tt.Frame()
	if a.activeProject() != p1 || a.draft.Peek() != "alpha draft" {
		t.Fatalf("alpha draft %q, active %v", a.draft.Peek(), a.activeProject())
	}
}

func TestNewIndependentWorkspaceReusesOneDirectory(t *testing.T) {
	a := testApp()
	base := t.TempDir()
	a.desktopPrefPath = filepath.Join(base, "preferences.json")

	a.newIndependentWorkspace()
	first := a.activeProject()
	if first == nil {
		t.Fatal("independent workspace did not become active")
	}
	firstDir := first.dirValue()
	if firstDir != filepath.Join(base, "independent") {
		t.Fatalf("independent workspace directory %q, want %q", firstDir, filepath.Join(base, "independent"))
	}
	if info, err := os.Stat(firstDir); err != nil || !info.IsDir() {
		t.Fatalf("independent workspace directory missing or not a directory: %v", err)
	}

	a.newIndependentWorkspace()
	second := a.activeProject()
	if second != first || second.dirValue() != firstDir || len(a.allProjects()) != 1 {
		t.Fatal("starting another independent session did not reuse the existing directory")
	}
}

func TestProjectSidebarWelcomeWhenNoProjects(t *testing.T) {
	a := testApp()
	a.opts.Workspace = ""
	a.phase.Set("empty")
	a.workspace.Set("")
	tt := ui.NewTester(a.view, 1100, 760)
	if !tt.HasText("打开项目…") || !tt.HasText("独立会话") || !tt.HasText("没有打开的项目") {
		t.Fatalf("empty project view texts %v", tt.Texts())
	}
	if !tt.HasText("选择项目，或创建一个独立会话") {
		t.Fatalf("welcome missing project-free session prompt; texts %v", tt.Texts())
	}
	if u := tt.Untracked(); len(u) > 0 {
		t.Errorf("signals read once, outside any binding, at %v", u)
	}
	if strings.Contains(strings.Join(tt.Texts(), " "), "服务未连接") {
		t.Fatal("empty project state should not read as a failed server")
	}
}

func TestProjectSidebarIndependentHistories(t *testing.T) {
	a := testApp()
	root := t.TempDir()
	one := readyTestProject(t, a, filepath.Join(root, "alpha"))
	two := readyTestProject(t, a, filepath.Join(root, "beta"))
	a.setProjects([]*project{one, two})
	a.switchProject(one)
	defer a.cancelStream()
	history := func(prefix string) []SessionSummary {
		var sessions []SessionSummary
		for i := 1; i <= 6; i++ {
			sessions = append(sessions, SessionSummary{
				ID: fmt.Sprint(i), Title: fmt.Sprintf("%s-%d", prefix, i), Updated: int64(7 - i),
			})
		}
		return sessions
	}
	a.sessions.Set(history("first"))
	tt := ui.NewTester(a.view, 1100, 800)
	two.lists.Set(projectLists{sessions: history("second")})
	tt.Frame()
	click := func(label string) {
		t.Helper()
		if err := tt.Click(label); err != nil {
			t.Fatal(err)
		}
		tt.Frame()
	}
	if !tt.HasText("first-5") || !tt.HasText("second-5") || tt.HasText("first-6") || tt.HasText("second-6") {
		t.Fatalf("unexpected recent rows %v", tt.Texts())
	}
	click("展开显示")
	if !tt.HasText("first-6") || tt.HasText("second-6") || a.activeProject() != one {
		t.Fatalf("expanding alpha changed beta: %v", tt.Texts())
	}
	if !tt.HasText("收起") {
		t.Fatalf("expanded project missing collapse action: %v", tt.Texts())
	}
	click("收起")
	if tt.HasText("first-6") || !tt.HasText("first-5") || a.projectCollapsed(one) {
		t.Fatalf("collapse action did not fold recent rows: %v", tt.Texts())
	}
	click("展开显示")
	click("alpha")
	if tt.HasText("first-1") || !tt.HasText("second-1") {
		t.Fatalf("collapsed group %v", tt.Texts())
	}
	a.query.Set("-6")
	tt.Frame()
	if !tt.HasText("first-6") || !tt.HasText("second-6") || tt.HasText("second-1") {
		t.Fatalf("search missed hidden conversations: %v", tt.Texts())
	}
	a.query.Set("")
	tt.Frame()
	tt.HoldModifiers(ui.Cmd)
	click("second-2")
	tt.HoldModifiers(0)
	if a.activeProject() != two || !a.sessionSelecting.Peek() || len(a.pickedSessionItems()) != 1 || a.pickedSessionItems()[0].Title != "second-2" {
		t.Fatalf("selection crossed projects: %v", a.pickedSessionItems())
	}
	click("全选")
	if len(a.pickedSessionItems()) != 6 {
		t.Fatalf("select all: %v", a.pickedSessionItems())
	}
	click("完成")
	click("alpha")
	if !tt.HasText("first-6") || tt.HasText("second-6") {
		t.Fatalf("per-project expansion lost after switch: %v", tt.Texts())
	}
	if u := tt.Untracked(); len(u) != 0 {
		t.Errorf("untracked signals %v", u)
	}
}

func TestSidebarRoutesMatchingTaskIDsToTheirOwnProjects(t *testing.T) {
	a := testApp()
	root := t.TempDir()
	one := readyTestProject(t, a, filepath.Join(root, "alpha"))
	two := readyTestProject(t, a, filepath.Join(root, "beta"))
	a.setProjects([]*project{one, two})
	id := int64(1)
	for _, p := range []*project{one, two} {
		name := filepath.Base(p.dirValue())
		p.lists.Set(projectLists{
			tasks:    []TaskSummary{{ID: id, Title: name + " task", Status: "running"}},
			sessions: []SessionSummary{{ID: "saved", Task: &id, Title: name + " duplicate"}},
		})
	}
	a.switchProject(one)
	defer a.cancelStream()
	a.selected.Set(id)
	a.draft.Set("unfinished")
	tt := ui.NewTester(a.view, 1100, 760)
	if tt.HasText("alpha duplicate") || tt.HasText("beta duplicate") {
		t.Fatalf("duplicated live conversations: %v", tt.Texts())
	}
	if err := tt.Click("beta task"); err != nil {
		t.Fatal(err)
	}
	if a.activeProject() != two || a.status.Peek().Title != "beta task" || a.client() != two.client() || a.draft.Peek() != "" {
		t.Fatalf("wrong project or task: %s, %#v", a.workspace.Peek(), a.status.Peek())
	}
	if err := tt.Click("alpha task"); err != nil {
		t.Fatal(err)
	}
	if a.activeProject() != one || a.status.Peek().Title != "alpha task" || a.draft.Peek() != "unfinished" {
		t.Fatal("failed to return to alpha's task and draft")
	}
}

func TestSecondInstanceProjectDirectory(t *testing.T) {
	t.Setenv("HARNESS_DESKTOP_URL", "")
	t.Setenv("HARNESS_DESKTOP_DIR", "/ignore")
	cwd := t.TempDir()
	if dir := secondInstanceDir([]string{"--dir", "other project"}, cwd); dir != filepath.Join(cwd, "other project") {
		t.Fatalf("relative project resolved to %q", dir)
	}
	if dir := secondInstanceDir([]string{"--dir=" + cwd}, "/"); dir != cwd {
		t.Fatalf("absolute project resolved to %q", dir)
	}
	if dir := secondInstanceDir(nil, cwd); dir != "" {
		t.Fatalf("reactivation should keep the current project, got %q", dir)
	}
}

func TestSidebarResumesHistoryOnItsOwnServer(t *testing.T) {
	a := testApp()
	root := t.TempDir()
	one := readyTestProject(t, a, filepath.Join(root, "alpha"))
	two := readyTestProject(t, a, filepath.Join(root, "beta"))
	requests := make(chan string, 1)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodPost {
			requests <- r.URL.Path
			_ = json.NewEncoder(w).Encode(TaskSummary{ID: 1, Title: "beta history", SessionID: "saved"})
			return
		}
		http.NotFound(w, r)
	}))
	defer server.Close()
	two.cl = newClient(server.URL, "")
	two.lists.Set(projectLists{sessions: []SessionSummary{{ID: "saved", Title: "beta history"}}})
	a.setProjects([]*project{one, two})
	a.setActiveProject(one)
	a.activeProjectKeySig.Set(one.key)
	a.restoreProjectState(one)
	a.setClient(one.client())
	a.status.Set(statusInfo{ID: 1, SessionID: "saved", Title: "alpha history"})
	a.selected.Set(1)
	updates := make(chan func(), 32)
	a.postTest = func(fn func()) { updates <- fn }
	defer a.cancelStream()
	tt := ui.NewTester(a.view, 1100, 760)
	if err := tt.Click("beta history"); err != nil {
		t.Fatal(err)
	}
	select {
	case path := <-requests:
		if path != "/api/sessions/saved/resume" {
			t.Fatalf("wrong resume request %s", path)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("beta did not receive the resume request")
	}
	timeout := time.After(3 * time.Second)
	for a.opening.Peek() {
		select {
		case fn := <-updates:
			fn()
		case <-timeout:
			t.Fatal("resume did not finish")
		}
	}
	if a.activeProject() != two || a.status.Peek().Title != "beta history" || a.selected.Peek() != 1 {
		t.Fatalf("wrong resumed conversation: %s, %#v", a.workspace.Peek(), a.status.Peek())
	}
}
