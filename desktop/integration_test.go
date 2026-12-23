package main

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// TestBackendWithHarness starts a real harness web server and reads what
// it says. Set HARNESS_TEST_BIN to the harness program to run it:
//
//	HARNESS_TEST_BIN=$PWD/target/release/harness go test -run TestBackendWithHarness
func TestBackendWithHarness(t *testing.T) {
	bin := os.Getenv("HARNESS_TEST_BIN")
	if bin == "" {
		t.Skip("set HARNESS_TEST_BIN to a built harness program")
	}
	wd := resolveWorkspace("")
	if wd == "" {
		t.Fatal("no workspace")
	}
	// The test process itself may run inside a sandbox, where harness's
	// own sandbox probe cannot start another one.
	t.Setenv("HARNESS_SANDBOX", "0")
	b := newBackend(backendOptions{Workspace: wd, HarnessBin: bin})
	ctx, cancel := context.WithTimeout(context.Background(), 90*time.Second)
	defer cancel()
	if err := b.start(ctx); err != nil {
		t.Fatal(err)
	}
	defer b.stop()

	cl := b.client()
	if cl == nil {
		t.Fatal("no client after start")
	}
	info, err := cl.info(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if info.CWD == "" {
		t.Error("info has no working directory")
	}
	tasks, err := cl.listTasks(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if len(tasks) != 0 {
		t.Logf("%d tasks already open", len(tasks))
	}
	sessions, err := cl.listSessions(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if len(sessions) == 0 {
		t.Skip("no saved sessions to resume")
	}

	summary, err := cl.resumeSession(ctx, sessions[0].ID)
	if err != nil {
		t.Fatal(err)
	}
	if summary.ID == 0 {
		t.Fatal("resumed task has no id")
	}

	streamCtx, stop := context.WithTimeout(context.Background(), 3*time.Second)
	defer stop()
	types := map[string]int{}
	total := 0
	err = cl.events(streamCtx, summary.ID, -1, func(seq int64, data []byte) {
		var ev map[string]any
		if err := json.Unmarshal(data, &ev); err != nil {
			t.Errorf("event %d is not JSON: %v", seq, err)
			return
		}
		types[asString(ev["type"])]++
		total++
	})
	if err != nil && isFatal(err) {
		t.Fatalf("events: %v", err)
	}
	if total == 0 {
		t.Fatal("no events replayed")
	}
	if types["tool_call"] == 0 && types["text"] == 0 {
		t.Errorf("history events %v", types)
	}
	t.Logf("replayed %d events of types %v", total, types)
}

// TestMultipleProjectServers exercises the picker and the next launch
// against two independent servers, without using the user's session store.
func TestMultipleProjectServers(t *testing.T) {
	bin := os.Getenv("HARNESS_TEST_BIN")
	if bin == "" {
		t.Skip("set HARNESS_TEST_BIN to a built harness program")
	}
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("HOME", root)
	t.Setenv("HARNESS_SANDBOX", "0")
	store := filepath.Join(root, ".harness", "sessions")
	if err := os.MkdirAll(store, 0o700); err != nil {
		t.Fatal(err)
	}
	var dirs []string
	for _, name := range []string{"alpha", "beta"} {
		dir := filepath.Join(root, name)
		dirs = append(dirs, dir)
		if err := os.Mkdir(dir, 0o700); err != nil {
			t.Fatal(err)
		}
		header, err := json.Marshal(map[string]any{
			"version": 1, "id": name, "cwd": dir, "title": name + " history",
			"created": 1, "updated": 2, "messages": 1, "model": "test",
		})
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(store, name+".jsonl"), append(header, '\n'), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	for _, launch := range []string{"picker", "restore"} {
		t.Run(launch, func(t *testing.T) {
			a := newApp(backendOptions{HarnessBin: bin})
			defer a.shutdown()
			updates := make(chan func(), 32)
			a.postTest = func(fn func()) { updates <- fn }
			a.desktopPrefPath = filepath.Join(root, "preferences.json")
			if launch == "picker" {
				a.openProjectDirs([]string{dirs[0], dirs[1], dirs[0] + "/."})
			} else {
				a.loadDesktopPreferences()
				a.restoreProjects()
			}
			list := a.allProjects()
			if len(list) != 2 || a.activeProject() != list[0] {
				t.Fatalf("unexpected open projects: %v", list)
			}
			timeout := time.After(15 * time.Second)
			for _, p := range list {
				for len(p.lists.Peek().sessions) == 0 {
					if p.phaseSig.Peek() == "error" {
						t.Fatal(p.errValue())
					}
					select {
					case fn := <-updates:
						fn()
					case <-timeout:
						t.Fatalf("timed out loading %s (%s)", p.dirValue(), p.phaseValue())
					}
				}
				sessions := p.lists.Peek().sessions
				if len(sessions) != 1 || sessions[0].CWD != p.dirValue() || sessions[0].ID != filepath.Base(p.dirValue()) {
					t.Fatalf("wrong sessions in %s: %#v", p.dirValue(), sessions)
				}
			}
			if list[0].client().baseURL == list[1].client().baseURL || a.sessions.Peek()[0].ID != "alpha" {
				t.Fatal("projects did not keep separate servers and histories")
			}
		})
	}
}

// Both real harness processes must reach the model before either gets a
// response. The local gateway echoes a unique marker for transcript checks.
func TestConcurrentHarnessConversations(t *testing.T) {
	bin := os.Getenv("HARNESS_TEST_BIN")
	if bin == "" {
		t.Skip("set HARNESS_TEST_BIN to a built harness program")
	}
	arrived := make(chan string, 4)
	release := make(chan struct{})
	finish := make(chan struct{})
	gateway := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct{ Messages json.RawMessage }
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			t.Error(err)
			return
		}
		name := ""
		for _, project := range []string{"alpha", "beta"} {
			if strings.Contains(string(req.Messages), "ask-"+project) {
				name = project
			}
		}
		if name == "" {
			http.Error(w, "missing prompt", http.StatusBadRequest)
			return
		}
		arrived <- name
		select {
		case <-release:
		case <-r.Context().Done():
			return
		}
		w.Header().Set("Content-Type", "text/event-stream")
		fmt.Fprint(w, `data: {"type":"message_start","message":{"content":[],"usage":{"input_tokens":5,"output_tokens":0}}}

data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Checking "}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"the result"}}

`)
		w.(http.Flusher).Flush()
		select {
		case <-finish:
		case <-r.Context().Done():
			return
		}
		fmt.Fprintf(w, `data: {"type":"content_block_stop","index":0}

data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}

data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"reply-%s"}}

data: {"type":"content_block_stop","index":1}

data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}

data: {"type":"message_stop"}

`, name)
	}))
	defer gateway.Close()
	root := t.TempDir()
	t.Setenv("HOME", root)
	t.Setenv("HARNESS_SANDBOX", "0")
	settings := filepath.Join(root, "settings.json")
	t.Setenv("HARNESS_SETTINGS", settings)
	config := fmt.Sprintf(`{"model":"mock/main","providers":{"mock":{"protocol":"anthropic","base_url":%q,"api_key":"test","models":{"main":{}}}}}`, gateway.URL)
	if err := os.WriteFile(settings, []byte(config), 0o600); err != nil {
		t.Fatal(err)
	}
	a := newApp(backendOptions{HarnessBin: bin})
	a.notificationsEnabled.Store(false)
	defer a.shutdown()
	pump := projectUpdates(t, a)
	a.openProjectDirs([]string{t.TempDir(), t.TempDir()})
	list := a.allProjects()
	pump(func() bool { return list[0].phaseSig.Peek() == "ready" && list[1].phaseSig.Peek() == "ready" })
	for i, name := range []string{"alpha", "beta"} {
		a.switchProject(list[i])
		if a.modelChoice.Peek() != "mock/main" {
			t.Fatalf("expected local model, got %q (%s)", a.modelChoice.Peek(), a.configErr.Peek())
		}
		a.draft.Set("ask-" + name)
		a.submitDraft(a.draft.Peek())
	}
	pump(func() bool { return list[0].sendingSig.Peek() == 0 && list[1].sendingSig.Peek() == 0 })
	seen := map[string]bool{}
	for len(seen) < 2 {
		select {
		case name := <-arrived:
			seen[name] = true
		case <-time.After(5 * time.Second):
			t.Fatalf("concurrent model requests from %v, expected both projects", seen)
		}
	}
	pump(func() bool { return a.status.Peek().Progress.phase == "waiting" })
	close(release)
	// No visible text yet. The desktop must update before the model finishes.
	pump(func() bool {
		return a.status.Peek().Progress.phase == "thinking" && a.thinking != nil && a.thinking.Text.Peek() == "Checking the result"
	})
	if a.status.Peek().Progress.received == 0 || a.assistant != nil {
		t.Fatal("missing byte count or premature assistant message")
	}
	close(finish)
	for i, name := range []string{"beta", "alpha"} {
		a.switchProject(list[1-i])
		pump(func() bool {
			for _, item := range a.items.Peek() {
				if item.Kind == "assistant" && item.Done.Peek() {
					if a.thinking != nil {
						t.Fatal("thinking was still active after the reply")
					}
					if got := item.Text.Peek(); got != "reply-"+name {
						t.Fatalf("%s received %q", name, got)
					}
					return true
				}
			}
			return false
		})
	}
	// The other project replays its backlog, including the folded summary.
	var summaries []string
	for _, item := range a.items.Peek() {
		if item.Kind == "thinking" && item.Done.Peek() && !item.Open.Peek() {
			summaries = append(summaries, item.Text.Peek())
		}
	}
	if len(summaries) != 1 || summaries[0] != "Checking the result" {
		t.Fatalf("replayed summaries: %q", summaries)
	}

	// A notification subscription sees the same task without thinking text.
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	gotReply := false
	err := a.client().eventsAfter(ctx, a.selected.Peek(), -1, func(_ int64, data []byte) {
		var event struct{ Type string }
		if err := json.Unmarshal(data, &event); err != nil {
			t.Fatal(err)
		}
		if event.Type == "thinking" {
			t.Fatal("notification stream included thinking")
		}
		if event.Type == "text" {
			gotReply = true
			cancel()
		}
	})
	if !gotReply {
		t.Fatalf("missing reply from notification subscription: %v", err)
	}
}
