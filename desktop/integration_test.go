package main

import (
	"context"
	"encoding/json"
	"os"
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
