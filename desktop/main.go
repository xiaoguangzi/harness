package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"os"
	"path/filepath"
	"runtime"

	"github.com/egoist/mygo"
	"github.com/egoist/mygo/ui"
)

type flags struct {
	dir     string
	harness string
	server  string
	token   string
}

func (f *flags) bind(fs *flag.FlagSet) {
	fs.StringVar(&f.dir, "dir", os.Getenv("HARNESS_DESKTOP_DIR"), "workspace directory to run harness in")
	fs.StringVar(&f.harness, "harness", os.Getenv("HARNESS_BIN"), "path to the harness program")
	fs.StringVar(&f.server, "server", os.Getenv("HARNESS_DESKTOP_URL"), "attach to a running harness web server instead of starting one")
	fs.StringVar(&f.token, "token", os.Getenv("HARNESS_DESKTOP_TOKEN"), "token of the server given with --server")
}

func parseFlags() flags {
	var f flags
	f.bind(flag.CommandLine)
	flag.Parse()
	return f
}

// MyGo forwards the second launch's arguments without argv[0]. Only an
// explicit directory should change projects when reactivating the window.
func secondInstanceDir(args []string, cwd string) string {
	fs := flag.NewFlagSet("Harness", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	var f flags
	f.bind(fs)
	f.dir = ""
	if fs.Parse(args) != nil || f.dir == "" || f.server != "" {
		return ""
	}
	if !filepath.IsAbs(f.dir) {
		return filepath.Join(cwd, f.dir)
	}
	return f.dir
}

// independentWorkspaceDir is the persistent workspace for conversations
// that should not use any of the user's existing project folders.
func (a *app) independentWorkspaceDir() string {
	base := os.TempDir()
	if a.desktopPrefPath != "" {
		base = filepath.Dir(a.desktopPrefPath)
	}
	return filepath.Join(base, "independent")
}

func (a *app) newIndependentWorkspace() {
	dir := cleanProjectDir(a.independentWorkspaceDir())
	for _, p := range a.allProjects() {
		if p.independent || p.dirValue() == dir {
			p.independent = true
			a.sidebarOpen.Set(true)
			a.switchProject(p)
			return
		}
	}
	if err := os.MkdirAll(dir, 0o700); err != nil {
		a.toast("创建独立会话目录失败：" + err.Error())
		return
	}
	p := a.newProject(dir)
	p.independent = true
	a.setProjects(append(a.allProjects(), p))
	a.sidebarOpen.Set(true)
	a.switchProject(p)
}

func (a *app) chooseWorkspace() {
	go func() {
		paths, err := mygo.Dialog.Open(mygo.OpenDialogOptions{
			Parent:      a.win,
			Title:       "选择项目",
			ButtonLabel: "打开",
			Directory:   true,
			Multiple:    true,
			Message:     "可同时选择多个项目文件夹",
		})
		if err != nil {
			a.toast(err.Error())
			return
		}
		if len(paths) == 0 {
			return
		}
		a.post(func() { a.openProjectDirs(paths) })
	}()
}

func (a *app) menu() *mygo.Menu {
	return mygo.NewMenu([]*mygo.MenuItem{
		{Role: mygo.RoleAppMenu},
		{
			Label: "文件",
			Submenu: []*mygo.MenuItem{
				{
					Label:       "新对话",
					Accelerator: "CmdOrCtrl+N",
					Click: func(*mygo.MenuItem, *mygo.Window) {
						a.post(a.startConversation)
					},
				},
				{
					Label:       "切换侧栏",
					Accelerator: "CmdOrCtrl+B",
					Click: func(*mygo.MenuItem, *mygo.Window) {
						a.post(func() {
							a.sidebarOpen.Update(func(v bool) bool { return !v })
						})
					},
				},
				{
					Label:       "搜索会话",
					Accelerator: "CmdOrCtrl+K",
					Click:       func(*mygo.MenuItem, *mygo.Window) { a.post(a.focusSearch) },
				},
				{
					Label:       "打开项目…",
					Accelerator: "CmdOrCtrl+O",
					Click: func(*mygo.MenuItem, *mygo.Window) {
						a.chooseWorkspace()
					},
				},
				{
					Label: "关闭当前项目",
					Click: func(*mygo.MenuItem, *mygo.Window) {
						a.post(func() { a.closeProject(a.activeProject()) })
					},
				},
				{
					Label: "回退到检查点…",
					Click: func(*mygo.MenuItem, *mygo.Window) {
						a.openRewind()
					},
				},
				{
					Label:       "删除当前任务",
					Accelerator: "CmdOrCtrl+Backspace",
					Click: func(*mygo.MenuItem, *mygo.Window) {
						a.post(a.deleteShortcut)
					},
				},
				{
					Label:       "批量删除会话…",
					Accelerator: "CmdOrCtrl+Shift+Backspace",
					Click: func(*mygo.MenuItem, *mygo.Window) {
						a.post(a.batchDeleteShortcut)
					},
				},
				mygo.Separator(),
				{
					Label:       "设置…",
					Accelerator: "CmdOrCtrl+,",
					Click: func(*mygo.MenuItem, *mygo.Window) {
						a.openSettings()
					},
				},
				mygo.Separator(),
				{Role: mygo.RoleClose},
			},
		},
		{Role: mygo.RoleEditMenu},
		{Role: mygo.RoleWindowMenu},
	})
}

func main() {
	f := parseFlags()
	if f.harness == "" {
		exe, _ := os.Executable()
		f.harness = checkoutHarness(filepath.Dir(exe))
		if f.harness == "" && filepath.Base(exe) == "desktop" {
			cwd, _ := os.Getwd()
			f.harness = checkoutHarness(cwd)
		}
	}
	opts := backendOptions{
		Workspace:  f.dir,
		HarnessBin: f.harness,
		ServerURL:  f.server,
		Token:      f.token,
	}
	a := newApp(opts)

	mygo.App.SetName("Harness")
	if dir, err := mygo.App.Path(mygo.PathUserData); err == nil {
		a.desktopPrefPath = filepath.Join(dir, "preferences.json")
		a.loadDesktopPreferences()
	}
	mygo.App.OnNotificationClick(func(id string) {
		projectKey, taskID, ok := parseNotificationID(id)
		if !ok {
			return
		}
		if projectKey == "" {
			projectKey = a.activeProjectKey()
		}
		a.setPendingNotification(projectKey, taskID)
		a.clearTaskNotificationsIn(projectKey, taskID)
		a.post(func() {
			if a.win != nil {
				a.win.Show()
				a.win.Focus()
			}
			a.openNotificationTask(taskID)
		})
	})
	mygo.App.OnDidBecomeActive(func() {
		a.appActive.Store(true)
		a.clearAllNotifications()
		mygo.ClearNotifications()
	})
	mygo.App.OnDidResignActive(func() {
		a.appActive.Store(false)
		a.notifyPendingRequests()
	})
	if !mygo.App.RequestSingleInstanceLock() {
		return
	}
	mygo.App.OnSecondInstance(func(args []string, workingDir string) {
		dir := secondInstanceDir(args, workingDir)
		a.post(func() {
			if a.win != nil {
				a.win.Show()
				a.win.Focus()
			}
			if dir != "" {
				a.openProjectDirs([]string{dir})
			} else if _, id, _ := a.pendingNotification(); id != 0 {
				a.openNotificationTask(id)
			}
		})
	})
	mygo.App.WhenReady(func() {
		titleBar := mygo.TitleBarDefault
		if runtime.GOOS == "darwin" {
			titleBar = mygo.TitleBarHiddenInset
		}
		a.win = mygo.NewWindow(mygo.WindowOptions{
			TitleBarStyle: titleBar,
			Title:         "Harness",
			Width:         1200,
			Height:        800,
			MinWidth:      880,
			MinHeight:     560,
			StateKey:      "main",
			Content:       ui.View(a.view),
		})
		a.appActive.Store(true)
		supported := mygo.NotificationsSupported()
		a.notificationSupportCheck = func() bool { return supported }
		a.openSystemSettings = func() error {
			if runtime.GOOS != "darwin" {
				return fmt.Errorf("当前系统不支持直接打开通知设置")
			}
			return mygo.Shell.OpenExternal(darwinNotificationSettingsURL)
		}
		a.notificationBadgeSink = func(count int) {
			mygo.App.SetBadgeCount(count)
		}
		a.notificationFallbackSink = func(notice notificationNotice) {
			a.toast(notice.Title + " · " + notice.Body)
		}
		a.notificationSink = func(notice notificationNotice) {
			if !a.systemNotificationsSupported() {
				a.notifyAttention(notice)
				a.win.FlashFrame(true)
				return
			}
			id := notificationID(notice)
			showCtx, cancel := context.WithCancel(context.Background())
			n := mygo.NewNotification(mygo.NotificationOptions{
				ID: id, Title: notice.Title, Subtitle: "Harness",
				Body: notice.Body, Group: fmt.Sprintf("harness-task-%d", notice.TaskID),
			})
			a.notificationPendingMu.Lock()
			if previous := a.notificationPending[id]; previous != nil {
				previous.cancel()
			}
			a.notificationPending[id] = &notificationDelivery{cancel: cancel, notice: n, ctx: showCtx}
			a.notificationPendingMu.Unlock()
			go func() {
				err := n.ShowContext(showCtx)
				a.notificationPendingMu.Lock()
				if delivery := a.notificationPending[id]; delivery == nil || delivery.ctx != showCtx {
					a.notificationPendingMu.Unlock()
					return
				}
				delete(a.notificationPending, id)
				a.notificationPendingMu.Unlock()
				if err == nil {
					a.setNotificationDenied(false)
					return
				}
				if !errors.Is(err, context.Canceled) {
					if errors.Is(err, mygo.ErrNotificationsDenied) {
						a.setNotificationDenied(true)
					} else {
						log.Printf("show desktop notification: %v", err)
					}
					a.notifyAttention(notice)
					a.post(func() { a.win.FlashFrame(true) })
				}
			}()
		}
		a.notificationCloseSink = func(notice notificationNotice) {
			id := notificationID(notice)
			a.notificationPendingMu.Lock()
			if pending := a.notificationPending[id]; pending != nil {
				pending.cancel()
				delete(a.notificationPending, id)
			}
			a.notificationPendingMu.Unlock()
			mygo.NewNotification(mygo.NotificationOptions{ID: id}).Close()
		}
		a.notificationClearAllSink = func() {
			a.notificationPendingMu.Lock()
			for id, pending := range a.notificationPending {
				pending.cancel()
				pending.notice.Close()
				delete(a.notificationPending, id)
			}
			a.notificationPendingMu.Unlock()
			mygo.ClearNotifications()
		}
		a.win.OnFocus(func() {
			a.appActive.Store(true)
			a.win.FlashFrame(false)
			a.clearAllNotifications()
			mygo.ClearNotifications()
			a.notificationMu.Lock()
			selectedID := a.selected.Peek()
			selected := a.notificationWatchers[taskKey{project: a.activeProjectKey(), task: selectedID}]
			a.notificationMu.Unlock()
			if selected != nil {
				a.clearTaskNotifications(selectedID, "permission", "question")
			}
			if _, id, _ := a.pendingNotification(); id != 0 {
				a.openNotificationTask(id)
			}
		})
		a.win.OnBlur(func() {
			a.appActive.Store(false)
			a.notifyPendingRequests()
		})
		mygo.App.SetMenu(a.menu())
		a.boot()
	})
	mygo.App.OnQuit(func() {
		a.shutdown()
	})
	if err := mygo.App.Run(); err != nil {
		log.Fatal(err)
	}
}
