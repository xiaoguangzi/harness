package main

import (
	"fmt"
	"time"

	"github.com/egoist/mygo/ui"
)

// formatElapsed formats a running task's duration for the status line,
// header and sidebar: "12 秒", "1 分 05 秒", "1 小时 02 分".
func formatElapsed(seconds int64) string {
	if seconds < 0 {
		seconds = 0
	}
	switch {
	case seconds < 60:
		return fmt.Sprintf("%d 秒", seconds)
	case seconds < 3600:
		return fmt.Sprintf("%d 分 %02d 秒", seconds/60, seconds%60)
	default:
		return fmt.Sprintf("%d 小时 %02d 分", seconds/3600, (seconds%3600)/60)
	}
}

// elapsedSince returns how long ago unix started, in the format the
// labels use, or "" when the task has no active start. Reading clock
// makes the label follow the once-a-second tick.
func (a *app) elapsedSince(started int64) string {
	if started <= 0 {
		return ""
	}
	now := a.clock.Get()
	if now <= 0 {
		return ""
	}
	return formatElapsed(now - started)
}

// runningElapsed is the selected task's elapsed time while it is running
// or waiting.
func (a *app) runningElapsed() string {
	st := a.status.Get()
	if st.Status != "running" && st.Status != "waiting" {
		return ""
	}
	return a.elapsedSince(st.Started)
}

// clockNeeded reports whether any task shown in the window has a running
// timer: the selected conversation or a row in a project's lists.
func (a *app) clockNeeded() bool {
	st := a.status.Get()
	if (st.Status == "running" || st.Status == "waiting") && st.Started > 0 {
		return true
	}
	for _, t := range a.tasks.Get() {
		if taskActive(t) && t.Started > 0 {
			return true
		}
	}
	for _, p := range a.projectList.Get() {
		for _, t := range p.lists.Get().tasks {
			if taskActive(t) && t.Started > 0 {
				return true
			}
		}
	}
	return false
}

// runClock keeps clock at the current Unix second while an active task is
// on screen, so elapsed labels update without polling. The timer stops
// as soon as no displayed task is running or waiting.
func (a *app) runClock() {
	c := ui.Current()
	ui.Watch(a.clockNeeded, func(on, _ bool) {
		if !on {
			return
		}
		var cancel func()
		ui.OnCleanup(func() {
			if cancel != nil {
				cancel()
			}
		})
		var tick func()
		tick = func() {
			a.clock.Set(c.Now().Unix())
			cancel = c.After(time.Second, tick)
		}
		tick()
	})
}
