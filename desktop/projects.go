package main

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/egoist/mygo/ui"
)

// projectState is the window state kept for a project while another one is
// active: its last task and session lists, the open conversation, drafts,
// picker choices, and the server details shown in the header.
type projectState struct {
	tasks          []TaskSummary
	sessions       []SessionSummary
	selected       int64
	status         statusInfo
	query          string
	modelChoice    string
	modeChoice     string
	effortChoice   string
	subagentChoice string
	worktreeChoice bool
	git            gitState
	gitIndex       []string
	gitFromGit     bool
	info           *Info
	models         []string
	configErr      string
	configPath     string
	drafts         map[int64]conversationDraft
}

// project is one open workspace. Each project runs its own harness server
// and keeps its own window state, so switching never stops its tasks.
type project struct {
	id  int
	key string // stable within this run; scopes notifications and watchers
	be  *backend

	// Per-row bindings for the sidebar.
	dirSig     *ui.Signal[string]
	phaseSig   *ui.Signal[string]
	runningSig *ui.Signal[int]
	waitingSig *ui.Signal[int]

	mu       sync.Mutex
	dir      string
	cl       *client
	phase    string // "", "starting", "ready" or "error"
	err      string
	starting bool
	startGen int

	// state changes on the UI thread alone.
	state projectState
}

func (p *project) dirValue() string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.dir
}

func (p *project) setDirValue(dir string) {
	p.mu.Lock()
	p.dir = dir
	p.mu.Unlock()
}

func (p *project) client() *client {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.cl
}

func (p *project) phaseValue() string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.phase
}

func (p *project) errValue() string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.err
}

func (p *project) isStarting() bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.starting
}

func (a *app) activeProject() *project {
	a.projectsMu.Lock()
	defer a.projectsMu.Unlock()
	return a.currentProject
}

func (a *app) setActiveProject(p *project) {
	a.projectsMu.Lock()
	a.currentProject = p
	a.projectsMu.Unlock()
}

func (a *app) activeProjectKey() string {
	if p := a.activeProject(); p != nil {
		return p.key
	}
	return ""
}

func (a *app) allProjects() []*project {
	a.projectsMu.Lock()
	defer a.projectsMu.Unlock()
	return append([]*project(nil), a.projects...)
}

func (a *app) findProject(key string) *project {
	if key == "" {
		return nil
	}
	a.projectsMu.Lock()
	defer a.projectsMu.Unlock()
	for _, p := range a.projects {
		if p.key == key {
			return p
		}
	}
	return nil
}

func (a *app) findProjectByDir(dir string) *project {
	a.projectsMu.Lock()
	defer a.projectsMu.Unlock()
	for _, p := range a.projects {
		if p.dirValue() == dir {
			return p
		}
	}
	return nil
}

func (a *app) setProjects(list []*project) {
	a.projectsMu.Lock()
	a.projects = list
	a.projectsMu.Unlock()
	a.projectList.Set(append([]*project(nil), list...))
}

func cleanProjectDir(dir string) string {
	dir = strings.TrimSpace(dir)
	if dir == "" {
		return ""
	}
	if abs, err := filepath.Abs(dir); err == nil {
		dir = abs
	}
	return filepath.Clean(dir)
}

// newProject creates the project and its own backend; the server starts
// only when the project becomes active or ready to restore.
func (a *app) newProject(dir string) *project {
	dir = cleanProjectDir(dir)
	a.nextProjectID++
	opts := backendOptions{Workspace: dir, HarnessBin: a.opts.HarnessBin}
	if a.opts.ServerURL != "" && !a.attachUsed {
		// The attached server belongs to the workspace the app started with;
		// projects opened later start a local server of their own.
		opts.ServerURL, opts.Token = a.opts.ServerURL, a.opts.Token
		a.attachUsed = true
	}
	p := &project{
		id:         a.nextProjectID,
		key:        fmt.Sprintf("p%d", a.nextProjectID),
		be:         newBackend(opts),
		dir:        dir,
		dirSig:     ui.NewSignal(dir),
		phaseSig:   ui.NewSignal(""),
		runningSig: ui.NewSignal(0),
		waitingSig: ui.NewSignal(0),
	}
	return p
}

// initProjects builds the open project list at boot. Saved projects come
// back on any launch; an explicit --dir is added and selected; otherwise
// the workspace the app was started in is the first project.
func (a *app) initProjects() {
	if a.opts.ServerURL != "" {
		p := a.newProject(resolveWorkspace(a.opts.Workspace))
		a.setActiveProject(p)
		a.setProjects([]*project{p})
		return
	}
	seen := map[string]bool{}
	var list []*project
	for _, dir := range a.savedProjects {
		dir = cleanProjectDir(dir)
		if dir == "" || seen[dir] {
			continue
		}
		if info, err := os.Stat(dir); err != nil || !info.IsDir() {
			continue
		}
		seen[dir] = true
		list = append(list, a.newProject(dir))
	}
	activeDir := ""
	if explicit := strings.TrimSpace(a.opts.Workspace); explicit != "" {
		dir := cleanProjectDir(explicit)
		if dir != "" && !seen[dir] {
			seen[dir] = true
			list = append(list, a.newProject(dir))
		}
		activeDir = dir
	} else if len(list) > 0 {
		activeDir = cleanProjectDir(a.savedActiveProject)
	} else {
		dir := cleanProjectDir(resolveWorkspace(""))
		if dir != "" {
			list = append(list, a.newProject(dir))
			activeDir = dir
		}
	}
	var active *project
	for _, p := range list {
		if p.dirValue() == activeDir {
			active = p
			break
		}
	}
	if active == nil && len(list) > 0 {
		active = list[0]
	}
	a.setActiveProject(active)
	a.setProjects(list)
}

// openProjectDir opens a workspace as a project, or switches to it when it
// is already open.
func (a *app) openProjectDir(dir string) {
	dir = cleanProjectDir(dir)
	if dir == "" {
		return
	}
	if p := a.findProjectByDir(dir); p != nil {
		a.switchProject(p)
		return
	}
	p := a.newProject(dir)
	a.setProjects(append(a.allProjects(), p))
	a.switchProject(p)
}

// saveProjectState copies the active project's window state into its
// project. The drafts map is moved, not copied, so the active project can
// adopt the next project's drafts directly.
func (a *app) saveProjectState(p *project) {
	if p == nil {
		return
	}
	a.saveDraft()
	st := &p.state
	st.tasks = a.tasks.Peek()
	st.sessions = a.sessions.Peek()
	st.selected = a.selected.Peek()
	st.status = a.status.Peek()
	st.query = a.query.Peek()
	st.modelChoice = a.modelChoice.Peek()
	st.modeChoice = a.modeChoice.Peek()
	st.effortChoice = a.effortChoice.Peek()
	st.subagentChoice = a.subagentChoice.Peek()
	st.worktreeChoice = a.worktreeChoice.Peek()
	st.git = a.git.Peek()
	st.gitIndex = a.gitIndex.Peek()
	st.gitFromGit = a.gitFromGit.Peek()
	st.info = a.info.Peek()
	st.models = a.models.Peek()
	st.configErr = a.configErr.Peek()
	st.configPath = a.configPath.Peek()
	st.drafts = a.drafts
	a.drafts = map[int64]conversationDraft{}
}

// restoreProjectState loads a project's saved window state into the view.
// The selected task's transcript is reloaded by openProjectLanding once the
// server is ready.
func (a *app) restoreProjectState(p *project) {
	st := &p.state
	a.workspace.Set(p.dirValue())
	a.tasks.Set(st.tasks)
	a.sessions.Set(st.sessions)
	a.selected.Set(st.selected)
	a.status.Set(st.status)
	a.query.Set(st.query)
	a.modelChoice.Set(st.modelChoice)
	a.modeChoice.Set(st.modeChoice)
	a.effortChoice.Set(st.effortChoice)
	a.subagentChoice.Set(st.subagentChoice)
	a.worktreeChoice.Set(st.worktreeChoice)
	a.git.Set(st.git)
	a.gitIndex.Set(st.gitIndex)
	a.gitFromGit.Set(st.gitFromGit)
	a.info.Set(st.info)
	a.models.Set(st.models)
	a.configErr.Set(st.configErr)
	a.configPath.Set(st.configPath)
	a.banner.Set(p.errValue())
	a.phase.Set(orDefault(p.phaseValue(), "starting"))
	a.drafts = st.drafts
	if a.drafts == nil {
		a.drafts = map[int64]conversationDraft{}
	}
	st.drafts = nil
	a.resetTranscript()
	a.restoreDraft(st.selected)
	a.draftEditor.Update(func(key uint64) uint64 { return key + 1 })
	a.loadingChat.Set(st.selected != 0)
	a.opening.Set(false)
	a.busy.Set(false)
	a.mu.Lock()
	a.lastSeq = -1
	a.streamTask = 0
	a.mu.Unlock()
}

// leaveProjectUI drops transient window state that belongs to the project
// being left: dialogs, search selection, transcript and draft bindings.
func (a *app) leaveProjectUI() {
	a.cancelStream()
	a.mu.Lock()
	a.lastSeq = -1
	a.streamTask = 0
	a.mu.Unlock()
	a.navigateSeq++
	a.opening.Set(false)
	a.loadingChat.Set(false)
	a.busy.Set(false)
	a.closeTransientDialogs()
	a.exitSessionSelect()
	a.resetTranscript()
	a.status.Set(statusInfo{})
	a.selected.Set(0)
	a.draft.Set("")
	a.sendError.Set("")
	a.imgSeq = 0
	a.imgData = map[int]pastedImage{}
	a.draftEditor.Update(func(key uint64) uint64 { return key + 1 })
	a.checkpoints.Set(nil)
	a.compSel.Set("")
	a.compDismissed.Set(false)
}

func (a *app) closeTransientDialogs() {
	a.modelAsk.Set(false)
	a.settingsAsk.Set(false)
	a.listAsk.Set(false)
	a.deleteAsk.Set(false)
	a.sessionAsk.Set(false)
	a.batchAsk.Set(false)
	a.rewindAsk.Set(false)
	a.pluginAsk.Set(false)
	a.pluginUninstallAsk.Set(false)
	a.pluginMarketAsk.Set(false)
	a.mcpAddAsk.Set(false)
	a.providerAsk.Set(false)
	a.providerPickAsk.Set(false)
	a.mcpAsk.Set(false)
}

// clearProjectUI resets the window to the no-project state.
func (a *app) clearProjectUI() {
	a.leaveProjectUI()
	a.setClient(nil)
	a.workspace.Set("")
	a.tasks.Set(nil)
	a.sessions.Set(nil)
	a.git.Set(gitState{})
	a.gitIndex.Set(nil)
	a.gitFromGit.Set(false)
	a.query.Set("")
	a.phase.Set("empty")
	a.banner.Set("")
	a.configErr.Set("")
	a.configPath.Set("")
	a.info.Set(nil)
	a.models.Set(nil)
	a.modelChoice.Set("")
	a.modeChoice.Set("")
	a.effortChoice.Set("")
	a.subagentChoice.Set("")
	a.worktreeChoice.Set(false)
	a.drafts = map[int64]conversationDraft{}
}

// switchProject saves the current project, loads the target's state, and
// resumes or starts its server. It returns false when the switch was
// refused, such as while a message is being sent.
func (a *app) switchProject(p *project) bool {
	if a.busy.Peek() {
		a.toast("消息正在发送，请稍候再切换项目")
		return false
	}
	cur := a.activeProject()
	if p == cur {
		return true
	}
	if p != nil && a.findProject(p.key) != p {
		return false
	}
	if cur != nil {
		a.saveProjectState(cur)
	}
	a.leaveProjectUI()
	if key, id, _ := a.pendingNotification(); id != 0 && p != nil && key != p.key {
		// A clicked notification belongs to the project the user is leaving;
		// switching elsewhere quietly drops it.
		if key != "" {
			a.clearPendingNotification()
		}
	}
	a.setActiveProject(p)
	if p == nil {
		a.activeProjectKeySig.Set("")
		a.clearProjectUI()
		a.persistPreferences()
		return true
	}
	a.activeProjectKeySig.Set(p.key)
	a.restoreProjectState(p)
	cl := p.client()
	phase := p.phaseValue()
	if phase == "ready" && cl != nil {
		a.setClient(cl)
		a.phase.Set("ready")
		a.refreshGit()
		a.refreshGitIndex()
		a.refreshProjectInfo(p, cl)
		a.openProjectLanding(p)
		a.refresh()
	} else if p.isStarting() {
		a.setClient(nil)
		a.phase.Set("starting")
	} else {
		a.setClient(nil)
		a.startProject(p)
	}
	a.persistPreferences()
	return true
}

// startProject launches the project's harness server and, when it is
// active, applies its info and reopens the saved conversation.
func (a *app) startProject(p *project) {
	if p == nil {
		return
	}
	p.mu.Lock()
	if p.starting || (p.phase == "ready" && p.cl != nil) {
		p.mu.Unlock()
		return
	}
	p.starting = true
	p.startGen++
	gen := p.startGen
	p.phase = "starting"
	p.err = ""
	be := p.be
	p.mu.Unlock()

	p.phaseSig.Set("starting")
	if a.activeProject() == p {
		a.phase.Set("starting")
		a.banner.Set("")
		a.configErr.Set("")
	}
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 95*time.Second)
		defer cancel()
		err := be.start(ctx)
		var cl *client
		var info *Info
		if err == nil {
			cl = be.client()
			if cl == nil {
				err = fmt.Errorf("harness: no server address")
			} else {
				info, err = cl.info(ctx)
			}
		}
		if err != nil {
			p.mu.Lock()
			if p.startGen != gen {
				p.mu.Unlock()
				return
			}
			p.starting = false
			p.cl = nil
			p.phase = "error"
			p.err = err.Error()
			p.mu.Unlock()
			a.post(func() {
				if p.startGen != gen {
					return
				}
				p.phaseSig.Set("error")
				if a.activeProject() == p {
					a.phase.Set("error")
					a.banner.Set(err.Error())
					a.setClient(nil)
				}
			})
			return
		}
		p.mu.Lock()
		if p.startGen != gen {
			p.mu.Unlock()
			// The project was closed or restarted while its server started.
			go be.stop()
			return
		}
		p.starting = false
		p.cl = cl
		p.phase = "ready"
		p.err = ""
		if info.CWD != "" {
			p.dir = cleanProjectDir(info.CWD)
		}
		dir := p.dir
		p.mu.Unlock()
		a.post(func() {
			if p.startGen != gen {
				return
			}
			p.phaseSig.Set("ready")
			p.dirSig.Set(dir)
			a.storeProjectInfo(p, info)
			if a.activeProject() == p {
				a.setClient(cl)
				a.applyProjectInfo(info)
				a.phase.Set("ready")
				a.banner.Set("")
				a.openProjectLanding(p)
				a.refresh()
				a.refreshGit()
				a.refreshGitIndex()
			}
			a.persistPreferences()
		})
	}()
}

// storeProjectInfo saves the server details on the project so switching
// back shows them even when the project was not active at startup.
func (a *app) storeProjectInfo(p *project, info *Info) {
	if info == nil {
		return
	}
	p.state.info = info
	p.state.configErr = info.Config.Error
	p.state.configPath = info.Config.Path
	if active := info.Config.Active; active != nil {
		p.state.models = active.Models
	}
}

// applyProjectInfo puts a server's info into the active project's view.
func (a *app) applyProjectInfo(info *Info) {
	if info == nil {
		return
	}
	if dir := cleanProjectDir(info.CWD); dir != "" {
		a.workspace.Set(dir)
	}
	a.configErr.Set(info.Config.Error)
	a.configPath.Set(info.Config.Path)
	a.info.Set(info)
	if active := info.Config.Active; active != nil {
		a.models.Set(active.Models)
		if a.modelChoice.Peek() == "" && active.DefaultModel != "" {
			a.modelChoice.Set(active.DefaultModel)
		}
		// With no task open, the composer follows the configured subagent
		// model; an open task keeps its own.
		if a.selected.Peek() == 0 {
			a.subagentChoice.Set(active.SubagentModel)
		}
	}
}

// refreshProjectInfo asks a ready server for its current info; the result
// applies only while that project is still active.
func (a *app) refreshProjectInfo(p *project, cl *client) {
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		info, err := cl.info(ctx)
		if err != nil {
			return
		}
		a.post(func() {
			if p.client() != cl || a.findProject(p.key) != p {
				return
			}
			a.storeProjectInfo(p, info)
			if a.activeProject() == p && a.client() == cl {
				a.applyProjectInfo(info)
			}
		})
	}()
}

// pendingNotification reports the task a clicked notification points at,
// scoped to the project it belongs to. A pending task without a project
// key is treated as belonging to the active project.
func (a *app) pendingNotification() (projectKey string, taskID, seq int64) {
	id := a.pendingNotificationTask.Load()
	if id == 0 {
		return "", 0, 0
	}
	return a.pendingNotificationProjectKey(), id, a.pendingNotificationSeq.Load()
}

func (a *app) pendingNotificationProjectKey() string {
	if a.pendingNotificationTask.Load() == 0 {
		return ""
	}
	key, _ := a.pendingNotificationProject.Load().(string)
	if key == "" {
		return a.activeProjectKey()
	}
	return key
}

func (a *app) setPendingNotification(projectKey string, taskID int64) {
	if projectKey == "" {
		projectKey = a.activeProjectKey()
	}
	a.pendingNotificationProject.Store(projectKey)
	a.pendingNotificationTask.Store(taskID)
}

func (a *app) clearPendingNotification() {
	a.pendingNotificationTask.Store(0)
	a.pendingNotificationProject.Store("")
	a.pendingNotificationSeq.Store(0)
}

func (a *app) pendingNotificationForActive(taskID int64) bool {
	id := a.pendingNotificationTask.Load()
	return id != 0 && id == taskID && a.pendingNotificationProjectKey() == a.activeProjectKey()
}

// openProjectLanding opens the clicked notification's task when one is
// waiting, otherwise the conversation that was open before the switch.
func (a *app) openProjectLanding(p *project) {
	if p == nil || a.activeProject() != p {
		return
	}
	if key, id, _ := a.pendingNotification(); id != 0 && key == p.key {
		if id == a.selected.Peek() {
			// The restored conversation is already this task, but its
			// transcript has not been reloaded yet.
			a.clearPendingNotification()
			a.openRestoredTask()
			if a.chatList != nil {
				a.chatList.ScrollToEnd()
			}
			return
		}
		a.openNotificationTask(id)
		return
	}
	a.openRestoredTask()
}

// openRestoredTask reloads the transcript of the conversation that was
// open when the project was left. It runs after the project's server is
// ready.
func (a *app) openRestoredTask() {
	id := a.selected.Peek()
	if id == 0 {
		a.loadingChat.Set(false)
		return
	}
	cl := a.client()
	if cl == nil || a.phase.Peek() != "ready" {
		return
	}
	for _, t := range a.tasks.Peek() {
		if t.ID == id {
			a.showTaskSummary(t)
			return
		}
	}
	seq := a.navigateSeq
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		t, err := cl.getTask(ctx, id)
		a.post(func() {
			if a.client() != cl || a.navigateSeq != seq || a.selected.Peek() != id {
				return
			}
			if err != nil {
				a.restoreTaskMissing(err)
				return
			}
			a.showTaskSummary(*t)
		})
	}()
}

// restoreTaskMissing returns to an empty conversation when the task saved
// for this project no longer exists on its server.
func (a *app) restoreTaskMissing(err error) {
	a.saveDraft()
	a.selected.Set(0)
	a.status.Set(statusInfo{})
	a.loadingChat.Set(false)
	a.resetTranscript()
	a.restoreDraft(0)
	a.draftEditor.Update(func(key uint64) uint64 { return key + 1 })
	if err != nil {
		a.toast(err.Error())
	}
}

// invalidateProjectBackend cancels any in-flight start and drops the
// project's client so a restart or close can stop its process.
func (a *app) invalidateProjectBackend(p *project) {
	p.mu.Lock()
	p.startGen++
	p.starting = false
	p.cl = nil
	p.phase = ""
	p.err = ""
	p.mu.Unlock()
	p.phaseSig.Set("")
}

// restartProject stops one project's server and starts it again. Its
// tasks and transcripts live on that server, so they are cleared too.
func (a *app) restartProject(p *project) {
	if p == nil || a.findProject(p.key) != p {
		return
	}
	if p.isStarting() {
		return
	}
	a.stopProjectWatchers(p)
	a.clearProjectNotifications(p)
	p.state = projectState{}
	// Keep the project marked as starting while the old process stops, so a
	// quick switch back cannot launch a second server alongside it.
	p.mu.Lock()
	p.startGen++
	p.starting = true
	p.cl = nil
	p.phase = "starting"
	p.err = ""
	p.mu.Unlock()
	p.phaseSig.Set("starting")
	if a.activeProject() == p {
		a.resetWorkspaceConversation()
		a.clearPendingNotification()
		a.exitSessionSelect()
		a.batchAsk.Set(false)
		a.batchItems.Set(nil)
		a.tasks.Set(nil)
		a.sessions.Set(nil)
		a.gitIndex.Set(nil)
		a.git.Set(gitState{})
		a.query.Set("")
		a.phase.Set("starting")
		a.banner.Set("")
		a.setClient(nil)
	}
	go func() {
		p.be.stop()
		a.post(func() {
			if a.findProject(p.key) != p {
				return
			}
			p.mu.Lock()
			p.starting = false
			p.mu.Unlock()
			a.startProject(p)
		})
	}()
}

func (a *app) restartActiveProject() {
	a.restartProject(a.activeProject())
}

// closeProject stops a project's server and removes it from the open
// list. Closing the active project moves to its neighbour, or to the
// empty-project welcome screen when none remain.
func (a *app) closeProject(p *project) {
	if p == nil || a.findProject(p.key) != p {
		return
	}
	isActive := a.activeProject() == p
	if isActive && a.busy.Peek() {
		a.toast("消息正在发送，请稍候再关闭项目")
		return
	}
	list := a.allProjects()
	idx := -1
	remaining := make([]*project, 0, len(list))
	for i, q := range list {
		if q == p {
			idx = i
			continue
		}
		remaining = append(remaining, q)
	}
	a.stopProjectWatchers(p)
	a.clearProjectNotifications(p)
	a.invalidateProjectBackend(p)
	if isActive {
		key, id, _ := a.pendingNotification()
		if id != 0 && (key == "" || key == p.key) {
			a.clearPendingNotification()
		}
		a.leaveProjectUI()
		a.setActiveProject(nil)
		a.activeProjectKeySig.Set("")
		a.clearProjectUI()
		a.setProjects(remaining)
		var next *project
		if len(remaining) > 0 {
			if idx >= len(remaining) {
				idx = len(remaining) - 1
			}
			next = remaining[idx]
		}
		if next != nil {
			a.switchProject(next)
		} else {
			a.persistPreferences()
		}
	} else {
		a.setProjects(remaining)
		a.persistPreferences()
	}
	go p.be.stop()
}

// updateProjectCounts refreshes the sidebar row's running and waiting
// task counts.
func (a *app) updateProjectCounts(p *project, tasks []TaskSummary) {
	running, waiting := 0, 0
	for _, t := range tasks {
		if taskActive(t) {
			running++
		}
		if t.PendingPermissions > 0 || t.PendingQuestions > 0 {
			waiting++
		}
	}
	if p.runningSig.Peek() != running {
		p.runningSig.Set(running)
	}
	if p.waitingSig.Peek() != waiting {
		p.waitingSig.Set(waiting)
	}
}

// shutdown stops every open project's server.
func (a *app) shutdownProjects() {
	a.cancelStream()
	a.stopNotificationWatchers()
	projects := a.allProjects()
	var wg sync.WaitGroup
	for _, p := range projects {
		wg.Add(1)
		go func(p *project) {
			defer wg.Done()
			p.be.stop()
		}(p)
	}
	wg.Wait()
}
