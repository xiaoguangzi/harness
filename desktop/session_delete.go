package main

import (
	"context"
	"fmt"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/egoist/mygo/ui"
)

// sessionDeletion is one session picked for batch deletion. A session an
// open task still holds is deleted through that task; the server removes
// a held session no other way.
type sessionDeletion struct {
	ID    string
	Title string
	Task  int64
	Held  bool
}

// pickedSessions resolves the picked session IDs to what deleting them
// takes, in the order they were picked. A held session is titled after
// its task, as deleting it offers to delete the task; an ID the list no
// longer has is skipped.
func pickedSessions(picked []string, sessions []SessionSummary, tasks []TaskSummary) []sessionDeletion {
	byID := make(map[string]SessionSummary, len(sessions))
	for _, x := range sessions {
		byID[x.ID] = x
	}
	taskTitles := make(map[int64]string, len(tasks))
	for _, t := range tasks {
		taskTitles[t.ID] = t.Title
	}
	out := make([]sessionDeletion, 0, len(picked))
	for _, id := range picked {
		x, ok := byID[id]
		if !ok {
			continue
		}
		item := sessionDeletion{ID: x.ID, Title: x.Title}
		if x.Task != nil {
			item.Held, item.Task = true, *x.Task
			item.Title = taskTitles[*x.Task]
			if item.Title == "" {
				item.Title = x.Title
			}
			if item.Title == "" {
				item.Title = "未命名任务"
			}
		} else if item.Title == "" {
			item.Title = "未命名会话"
		}
		out = append(out, item)
	}
	return out
}

func sessionPickedContains(picked []string, id string) bool {
	return slices.Contains(picked, id)
}

// allVisibleSessionsPicked reports whether every visible session is
// picked, for 全选 to become 取消全选.
func allVisibleSessionsPicked(picked []string, visible []SessionSummary) bool {
	if len(visible) == 0 {
		return false
	}
	for _, x := range visible {
		if !slices.Contains(picked, x.ID) {
			return false
		}
	}
	return true
}

// batchDeleteTitle is the confirmation's title: the single-session
// dialogs' wording for one, and the count for several.
func batchDeleteTitle(items []sessionDeletion) string {
	if len(items) == 1 {
		if items[0].Held {
			return "删除任务？"
		}
		return "删除会话？"
	}
	return fmt.Sprintf("删除 %d 个会话？", len(items))
}

// batchDeleteMessage names what the confirmation deletes: the whole
// warning for one session, and the first few titles for several.
func batchDeleteMessage(items []sessionDeletion) string {
	if len(items) == 1 {
		if items[0].Held {
			return "任务「" + items[0].Title + "」会被删除，它已保存的对话也会一并移除。"
		}
		return "已保存的对话「" + items[0].Title + "」会被删除，无法恢复。"
	}
	shown := min(len(items), 5)
	names := make([]string, 0, shown)
	for _, item := range items[:shown] {
		names = append(names, "「"+item.Title+"」")
	}
	msg := fmt.Sprintf("将删除选中的 %d 个会话，无法恢复：%s。", len(items), strings.Join(names, "、"))
	if len(items) > shown {
		msg = fmt.Sprintf("将删除选中的 %d 个会话，无法恢复，其中包括：%s 等。", len(items), strings.Join(names, "、"))
	}
	for _, item := range items {
		if item.Held {
			msg += "\n任务持有的会话会连同任务一起删除。"
			break
		}
	}
	return msg
}

func (a *app) pickedSessionItems() []sessionDeletion {
	return pickedSessions(a.sessionPicked.Peek(), a.sessions.Peek(), a.tasks.Peek())
}

func (a *app) enterSessionSelect() {
	a.sessionSelecting.Set(true)
	a.sessionPicked.Set(nil)
	a.sessionAnchor = ""
}

func (a *app) exitSessionSelect() {
	a.sessionSelecting.Set(false)
	a.sessionPicked.Set(nil)
	a.sessionAnchor = ""
}

// toggleSessionPick adds or removes one session, and makes it the anchor
// a Shift-click extends from when it is added.
func (a *app) toggleSessionPick(id string) {
	picked := slices.Clone(a.sessionPicked.Peek())
	if i := slices.Index(picked, id); i >= 0 {
		picked = slices.Delete(picked, i, i+1)
		if a.sessionAnchor == id {
			a.sessionAnchor = ""
		}
	} else {
		picked = append(picked, id)
		a.sessionAnchor = id
	}
	a.sessionPicked.Set(picked)
}

// pickSessionRange adds the visible sessions from the anchor to id, as a
// Shift-click extends a choice.
func (a *app) pickSessionRange(id string) {
	visible := a.filteredSessions()
	from, to := -1, -1
	for i, x := range visible {
		if x.ID == a.sessionAnchor {
			from = i
		}
		if x.ID == id {
			to = i
		}
	}
	if from < 0 || to < 0 {
		a.toggleSessionPick(id)
		return
	}
	if from > to {
		from, to = to, from
	}
	picked := slices.Clone(a.sessionPicked.Peek())
	for _, x := range visible[from : to+1] {
		if !slices.Contains(picked, x.ID) {
			picked = append(picked, x.ID)
		}
	}
	a.sessionPicked.Set(picked)
	a.sessionAnchor = id
}

// toggleAllSessionPicks picks every visible session, or unpicks them when
// they all are already.
func (a *app) toggleAllSessionPicks() {
	visible := a.filteredSessions()
	picked := slices.Clone(a.sessionPicked.Peek())
	if allVisibleSessionsPicked(picked, visible) {
		visibleIDs := make(map[string]bool, len(visible))
		for _, x := range visible {
			visibleIDs[x.ID] = true
		}
		picked = slices.DeleteFunc(picked, func(id string) bool { return visibleIDs[id] })
	} else {
		for _, x := range visible {
			if !slices.Contains(picked, x.ID) {
				picked = append(picked, x.ID)
			}
		}
	}
	a.sessionPicked.Set(picked)
	a.sessionAnchor = ""
}

// pruneSessionPicks drops picked sessions the server no longer lists,
// leaving the mode once nothing is left to pick.
func (a *app) pruneSessionPicks(sessions []SessionSummary) {
	if !a.sessionSelecting.Peek() {
		return
	}
	if len(sessions) == 0 {
		a.exitSessionSelect()
		return
	}
	keep := make(map[string]bool, len(sessions))
	for _, x := range sessions {
		keep[x.ID] = true
	}
	if a.sessionAnchor != "" && !keep[a.sessionAnchor] {
		a.sessionAnchor = ""
	}
	picked := a.sessionPicked.Peek()
	if len(picked) == 0 {
		return
	}
	kept := make([]string, 0, len(picked))
	for _, id := range picked {
		if keep[id] {
			kept = append(kept, id)
		}
	}
	if len(kept) != len(picked) {
		a.sessionPicked.Set(kept)
	}
}

// clickSessionRow is a click on a history row: while selecting it picks
// the session (Shift extends from the last pick), Cmd- or Shift-clicking
// outside the mode starts it with the session picked, and otherwise the
// row resumes the conversation.
func (a *app) clickSessionRow(x SessionSummary) {
	mods := ui.Current().Modifiers()
	if a.sessionSelecting.Peek() {
		if mods&ui.Shift != 0 && a.sessionAnchor != "" {
			a.pickSessionRange(x.ID)
			return
		}
		a.toggleSessionPick(x.ID)
		return
	}
	if mods&(ui.Cmd|ui.Shift) != 0 {
		a.enterSessionSelect()
		a.toggleSessionPick(x.ID)
		return
	}
	a.resumeSession(x.ID)
}

// askDeletePicked opens the confirmation for the picked sessions.
func (a *app) askDeletePicked() {
	items := a.pickedSessionItems()
	if len(items) == 0 {
		a.toast("先选择要删除的会话")
		return
	}
	a.batchItems.Set(items)
	a.batchAsk.Set(true)
}

// deletePicked deletes every session the confirmation names. A session
// an open task holds goes through its task; the rest through the
// sessions endpoint, all at once.
func (a *app) deletePicked() {
	a.batchAsk.Set(false)
	items := slices.Clone(a.batchItems.Peek())
	a.batchItems.Set(nil)
	if len(items) == 0 {
		return
	}
	cl := a.client()
	if cl == nil {
		return
	}
	selected := a.selected.Peek()
	for _, item := range items {
		if item.Held && item.Task == selected {
			a.newConversation()
			break
		}
	}
	var wg sync.WaitGroup
	var mu sync.Mutex
	var errs []error
	deletedTasks := map[int64]bool{}
	for _, item := range items {
		if item.Held {
			if deletedTasks[item.Task] {
				continue
			}
			deletedTasks[item.Task] = true
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
			defer cancel()
			var err error
			if item.Held {
				err = cl.deleteTask(ctx, item.Task)
			} else {
				err = cl.deleteSession(ctx, item.ID)
			}
			if err != nil {
				mu.Lock()
				errs = append(errs, err)
				mu.Unlock()
			}
		}()
	}
	wg.Wait()
	a.post(func() {
		a.exitSessionSelect()
		a.refresh()
		if len(errs) > 0 {
			a.toast(fmt.Sprintf("%d 个会话删除失败：%s", len(errs), errs[0].Error()))
		} else {
			a.toast(fmt.Sprintf("已删除 %d 个会话", len(items)))
		}
	})
}

// confirmOpenDelete confirms whichever delete confirmation is open, if
// one is.
func (a *app) confirmOpenDelete() bool {
	switch {
	case a.deleteAsk.Peek():
		a.deleteTask()
	case a.sessionAsk.Peek():
		a.deleteSession()
	case a.batchAsk.Peek():
		a.deletePicked()
	default:
		return false
	}
	return true
}

// deleteShortcut is the delete key's action: on an open confirmation it
// confirms, in multi-select it deletes the picks, and otherwise it asks
// to delete the selected task.
func (a *app) deleteShortcut() {
	if a.confirmOpenDelete() {
		return
	}
	if a.sessionSelecting.Peek() {
		a.askDeletePicked()
		return
	}
	a.askDeleteSelected()
}

// batchDeleteShortcut starts picking sessions, or confirms the picked
// ones when there are any.
func (a *app) batchDeleteShortcut() {
	if a.confirmOpenDelete() {
		return
	}
	if a.sessionSelecting.Peek() {
		a.askDeletePicked()
		return
	}
	if len(a.filteredSessions()) == 0 {
		a.toast("没有可删除的会话")
		return
	}
	a.enterSessionSelect()
	a.toast("点击会话进行多选，再按 " + deleteKeyLabel() + " 删除")
}
