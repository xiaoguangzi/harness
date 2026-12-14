package main

import (
	"errors"
	"runtime"
	"testing"

	"github.com/egoist/mygo/ui"
)

func TestDraftFollowsConversation(t *testing.T) {
	a := testApp()
	t.Cleanup(a.cancelStream)
	a.draft.Set("new chat " + imagePlaceholder(1))
	a.imgSeq = 1
	a.imgData[1] = pastedImage{mediaType: "image/png", data: []byte{1, 2, 3}}
	a.openTaskSummary(TaskSummary{ID: 11, Title: "Existing chat"})
	if a.draft.Peek() != "" || len(a.takeImages(imagePlaceholder(1))) != 0 {
		t.Fatal("new-chat draft leaked into the existing chat")
	}
	a.draft.Set("existing chat draft")
	a.newConversation()
	if got := a.draft.Peek(); got != "new chat "+imagePlaceholder(1) {
		t.Fatalf("new-chat draft: %q", got)
	}
	if got := a.takeImages(a.draft.Peek()); len(got) != 1 || got[0].Data != "AQID" {
		t.Fatalf("restored attachments: %+v", got)
	}
	a.openTaskSummary(TaskSummary{ID: 11})
	if got := a.draft.Peek(); got != "existing chat draft" {
		t.Fatalf("existing-chat draft: %q", got)
	}
	a.resetWorkspaceConversation()
	if a.draft.Peek() != "" || len(a.imgData) != 0 || len(a.drafts) != 0 {
		t.Fatal("drafts leaked into a different server connection")
	}
}

func TestSendCompletionOnlyChangesSubmittingDraft(t *testing.T) {
	a := testApp()
	t.Cleanup(a.cancelStream)
	a.draft.Set("send this")
	a.busy.Set(true)
	a.openTaskSummary(TaskSummary{ID: 42})
	a.draft.Set("unrelated draft")
	a.completeSend(0, "send this", errors.New("request failed"))
	if a.draft.Peek() != "unrelated draft" || a.sendError.Peek() != "" {
		t.Fatal("send failure changed another chat's composer")
	}
	a.newConversation()
	if a.draft.Peek() != "send this" || a.sendError.Peek() != "request failed" || a.busy.Peek() {
		t.Fatal("failed send did not restore its draft and error")
	}
	a.draft.Set("new text while waiting")
	a.completeSend(0, "send this", nil)
	if a.draft.Peek() != "new text while waiting" || a.sendError.Peek() != "" {
		t.Fatal("successful send discarded later typing")
	}
	a.completeSend(0, "new text while waiting", nil)
	if a.draft.Peek() != "" {
		t.Fatal("successful send should clear the submitted text")
	}
}

func TestComposerPreservesDraftWhenEnterCannotSend(t *testing.T) {
	a := testApp()
	tt := ui.NewTester(a.view, 950, 630)
	if err := tt.Focus("消息输入框"); err != nil {
		t.Fatal(err)
	}
	tt.Type("keep this text")
	tt.Key(0, ui.KeyEnter)
	if got := a.draft.Peek(); got != "keep this text" {
		t.Fatalf("offline Enter changed draft to %q", got)
	}
}

func TestComposerRemovesImageFromDraft(t *testing.T) {
	a := testApp()
	a.imgSeq = 1
	a.imgData[1] = pastedImage{mediaType: "image/png", data: []byte{1, 2, 3}}
	a.draft.Set("看看这张图 " + imagePlaceholder(1))
	tt := ui.NewTester(a.view, 950, 630)
	if err := tt.Click("移除图片 1"); err != nil {
		t.Fatal(err)
	}
	if a.draft.Peek() != "看看这张图 " || len(a.takeImages(a.draft.Peek())) != 0 || tt.HasText("移除图片 1") {
		t.Fatalf("image is still attached to %q", a.draft.Peek())
	}
}

func TestComposerUndoDoesNotCrossConversations(t *testing.T) {
	a := testApp()
	a.selected.Set(4)
	tt := ui.NewTester(a.view, 950, 630)
	if err := tt.Focus("消息输入框"); err != nil {
		t.Fatal(err)
	}
	tt.Type("other conversation text")
	a.startConversation()
	tt.Frame()
	if !tt.Focused("消息输入框") {
		t.Fatal("new conversation did not focus the composer")
	}
	mod := ui.Ctrl
	if runtime.GOOS == "darwin" {
		mod = ui.Cmd
	}
	tt.Key(mod, ui.KeyZ)
	if got := a.draft.Peek(); got != "" {
		t.Fatalf("undo recovered text from another chat: %q", got)
	}
}
