package main

import (
	"runtime"
	"strings"

	"github.com/egoist/mygo/ui"
)

// Drafts belong to task IDs on this connection. ID zero is the unsent new
// chat. Navigation swaps the binding's state and remounts the editor so
// Undo cannot bring text back from the previous conversation.
type conversationDraft struct {
	text   string
	seq    int
	images map[int]pastedImage
	busy   bool
	err    string
}

func (a *app) saveDraft() {
	id := a.selected.Peek()
	d := conversationDraft{a.draft.Peek(), a.imgSeq, a.imgData, a.busy.Peek(), a.sendError.Peek()}
	if d.text == "" && d.seq == 0 && !d.busy && d.err == "" {
		delete(a.drafts, id)
		return
	}
	a.drafts[id] = d
}

func (a *app) restoreDraft(id int64) {
	d := a.drafts[id]
	delete(a.drafts, id)
	a.imgSeq, a.imgData = d.seq, d.images
	if a.imgData == nil {
		a.imgData = map[int]pastedImage{}
	}
	a.draft.Set(d.text)
	a.busy.Set(d.busy)
	a.sendError.Set(d.err)
	a.compSel.Set("")
	a.compDismissed.Set(false)
}

func (a *app) focusComposer() {
	if a.composerEl != nil && a.composerEl.Valid() {
		a.composerEl.Focus(ui.FocusOptions{PreventScroll: true})
	}
}

func (a *app) startConversation() {
	changed := a.selected.Peek() != 0
	if changed {
		a.focusDraftOnMount = true
	}
	a.newConversation()
	if !changed {
		a.focusComposer()
	}
}

func (a *app) focusSearch() {
	if !a.sidebarOpen.Peek() {
		a.focusSearchOnMount = true
		a.sidebarOpen.Set(true)
		return
	}
	if a.searchEl.Valid() {
		a.searchEl.Focus()
	}
}

func shortcutLabel(key string) string {
	if runtime.GOOS == "darwin" {
		return "⌘" + key
	}
	return "Ctrl+" + key
}

// deleteKeyLabel names the shortcut that deletes the selected task or
// the picked sessions.
func deleteKeyLabel() string {
	if runtime.GOOS == "darwin" {
		return "⌘⌫"
	}
	return "Ctrl+Backspace"
}

// batchDeleteLabel names the shortcut that starts or confirms batch
// deletion.
func batchDeleteLabel() string {
	if runtime.GOOS == "darwin" {
		return "⌘⇧⌫"
	}
	return "Ctrl+Shift+Backspace"
}

// completeSend changes only the draft that submitted this request. If its
// text was edited in flight, leave it (and any images it still uses) alone.
func (a *app) completeSend(id int64, original string, err error) {
	current := a.selected.Peek() == id
	if current {
		a.saveDraft()
	}
	completeDraftSend(a.drafts, id, original, err)
	if current {
		a.restoreDraft(id)
	}
}

func completeDraftSend(drafts map[int64]conversationDraft, id int64, original string, err error) {
	d := drafts[id]
	d.busy = false
	if err != nil {
		d.err = err.Error()
	} else {
		d.err = ""
		if d.text == original {
			d.text = ""
		}
		for n := range d.images {
			if !strings.Contains(d.text, imagePlaceholder(n)) {
				delete(d.images, n)
			}
		}
	}
	drafts[id] = d
}
