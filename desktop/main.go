package main

import (
	"flag"
	"log"
	"os"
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

func parseFlags() flags {
	var f flags
	flag.StringVar(&f.dir, "dir", os.Getenv("HARNESS_DESKTOP_DIR"), "workspace directory to run harness in")
	flag.StringVar(&f.harness, "harness", os.Getenv("HARNESS_BIN"), "path to the harness program")
	flag.StringVar(&f.server, "server", os.Getenv("HARNESS_DESKTOP_URL"), "attach to a running harness web server instead of starting one")
	flag.StringVar(&f.token, "token", os.Getenv("HARNESS_DESKTOP_TOKEN"), "token of the server given with --server")
	flag.Parse()
	return f
}

func (a *app) chooseWorkspace() {
	go func() {
		paths, err := mygo.Dialog.Open(mygo.OpenDialogOptions{
			Parent:      a.win,
			Title:       "选择工作区",
			ButtonLabel: "打开",
			Directory:   true,
		})
		if err != nil {
			a.toast(err.Error())
			return
		}
		if len(paths) == 0 {
			return
		}
		dir := paths[0]
		a.post(func() {
			if a.phase.Peek() == "starting" {
				return
			}
			a.workspace.Set(dir)
			a.restartBackend(dir)
		})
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
					Label:       "打开工作区…",
					Accelerator: "CmdOrCtrl+O",
					Click: func(*mygo.MenuItem, *mygo.Window) {
						a.chooseWorkspace()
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
	opts := backendOptions{
		Workspace:  f.dir,
		HarnessBin: f.harness,
		ServerURL:  f.server,
		Token:      f.token,
	}
	a := newApp(opts)

	mygo.App.SetName("Harness")
	if !mygo.App.RequestSingleInstanceLock() {
		return
	}
	mygo.App.OnSecondInstance(func(args []string, workingDir string) {
		a.post(func() {
			if a.win != nil {
				a.win.Show()
				a.win.Focus()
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
