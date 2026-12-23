package main

import (
	"bytes"
	"cmp"
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/egoist/mygo"
	"github.com/egoist/mygo/transfer"
	"github.com/egoist/mygo/ui"
	"github.com/egoist/mygo/ui/markdown"
)

// statusInfo is the selected task's head: what it is called, how it runs,
// and whether it is waiting.
type statusInfo struct {
	Progress           requestProgress
	ID                 int64
	Title              string
	Agent              string
	Model              string
	Effort             string
	SubagentModel      string
	Status             string
	Mode               string
	SessionID          string
	Active             bool
	Pending            int
	PendingPermissions int
	PendingQuestions   int
	Turns              int
	Started            int64
	LastElapsed        int64
	ContextUsed        int64
	ContextWindow      int64
}

type questionOption struct {
	Label       string
	Description string
}

type permState struct {
	Busy   bool
	Done   bool
	Answer string
}

type questionState struct {
	Busy   bool
	Done   bool
	Status string
	Answer string
}

// subagentState is one subagent's live card in the transcript.
type subagentState struct {
	ID          string
	Label       string
	AgentType   string
	Model       string
	Status      string // running, completed, failed, stopped
	ToolCalls   int
	LastCall    string
	Seconds     int64
	Running     bool
	Background  bool
	Description string
	// Where an isolated subagent's changes live: its worktree's branch
	// and directory, "" for one working in the conversation's checkout.
	WorktreeBranch string
	WorktreeDir    string
	WorktreeExists bool
}

// chatItem is one row of the transcript. Its text, result and state are
// signals of its own, so a reply coming in changes only its row.
type chatItem struct {
	Turn *chatItem // shared disclosure for this user turn, nil outside a turn
	ID   string
	Kind string // turn, user, assistant, thinking, tool, permission, question, note, subagent

	UserText    string
	Meta        string
	ToolName    string
	ToolInput   string
	Summary     string
	CallID      string
	FilePath    string // workspace-relative review key for a valid edit or write
	Attachments *ui.Signal[[]toolAttachment]
	Files       *ui.Signal[[]deliveredFile] // existing files named in an assistant reply

	// Only the first grouped tool in a consecutive run owns the activity row.
	Activity     *ui.Signal[[]*chatItem]
	ActivityOpen *ui.Signal[bool]
	Grouped      bool

	PermID     int64
	Reason     string
	Suggestion string
	Agent      string
	SubID      string

	QID      int64
	Question string
	Options  []questionOption
	Note     string

	Text      *ui.Signal[string]
	Done      *ui.Signal[bool]
	Result    *ui.Signal[string]
	ToolState *ui.Signal[string] // pending, done, error, cancelled
	Open      *ui.Signal[bool]
	Perm      *ui.Signal[permState]
	QState    *ui.Signal[questionState]
	Custom    *ui.Signal[string]
	Sub       *ui.Signal[subagentState]

	md     *markdown.Options     // assistant row's options, kept so images stay cached
	mdView *markdown.ViewElement // assistant row's view, for heading anchors
}

func newChatItem(kind string) *chatItem {
	return &chatItem{
		Kind:        kind,
		Text:        ui.NewSignal(""),
		Done:        ui.NewSignal(false),
		Result:      ui.NewSignal(""),
		Attachments: ui.NewSignalFunc[[]toolAttachment](nil, nil),
		Files:       ui.NewSignalFunc[[]deliveredFile](nil, deliveredFilesEqual),
		ToolState:   ui.NewSignal("pending"),
		Open:        ui.NewSignal(false),
		Perm:        ui.NewSignal(permState{}),
		QState:      ui.NewSignal(questionState{}),
		Custom:      ui.NewSignal(""),
		Sub:         ui.NewSignal(subagentState{}),
	}
}

// app is the window's state: the harness server, the selected task, and
// the transcript shown.
type app struct {
	opts backendOptions
	win  *mygo.Window

	// The open projects: one harness server per workspace, each with its
	// own saved window state. The fields the view binds to always show the
	// active project; switching swaps the saved state in and out.
	projectsMu          sync.Mutex
	projects            []*project
	currentProject      *project
	projectList         *ui.Signal[[]*project]
	activeProjectKeySig *ui.Signal[string]
	nextProjectID       int
	savedProjects       []string
	savedActiveProject  string
	attachUsed          bool
	// Headless tests can deliver server callbacks on their own UI loop.
	postTest func(func())

	tasks          *ui.Signal[[]TaskSummary]
	sessions       *ui.Signal[[]SessionSummary]
	selected       *ui.Signal[int64]
	status         *ui.Signal[statusInfo]
	clock          *ui.Signal[int64] // the current Unix second, while an active task ticks
	items          *ui.Signal[[]*chatItem]
	transcript     *ui.Memo[[]*chatItem]
	changes        *ui.Memo[[]*chatItem]
	review         *ui.Signal[*chatItem]
	gallery        *ui.Signal[*imageGallery]
	snippet        *ui.Signal[*codeSnippet]
	draft          *ui.Signal[string]
	draftEditor    *ui.Signal[uint64] // remounts the editor (including undo history) between drafts
	busy           *ui.Signal[bool]
	sendError      *ui.Signal[string]
	opening        *ui.Signal[bool]
	loadingChat    *ui.Signal[bool]
	phase          *ui.Signal[string]
	banner         *ui.Signal[string]
	configErr      *ui.Signal[string]
	configPath     *ui.Signal[string]
	workspace      *ui.Signal[string]
	git            *ui.Signal[gitState] // the workspace's checkout, for the sidebar's branch chip
	query          *ui.Signal[string]   // the sidebar's search
	sidebarOpen    *ui.Signal[bool]     // whether the sidebar shows
	sidebarWidth   *ui.Signal[float32]  // the split's first pane
	models         *ui.Signal[[]string] // models the server offers
	modelChoice    *ui.Signal[string]   // the model the composer picks
	modeChoice     *ui.Signal[string]   // the permission mode the composer picks
	worktreeChoice *ui.Signal[bool]     // run a new task in a git worktree of its own

	// The composer's model menu: the effort and the subagent model,
	// applied to the task like the CLI's `/model` picker does.
	effortChoice   *ui.Signal[string] // "", or low…max; "" follows the config
	subagentChoice *ui.Signal[string] // "", or provider/model; "" follows the main model
	modelAsk       *ui.Signal[bool]
	settingsAsk    *ui.Signal[bool]
	listAsk        *ui.Signal[bool]
	listTitle      *ui.Signal[string]
	listItems      *ui.Signal[[]dialogRow] // each row carries a unique id
	resumeFilter   *ui.Signal[string]
	nextListRowID  int
	deleteAsk      *ui.Signal[bool]
	deleteID       *ui.Signal[int64]
	deleteTitle    *ui.Signal[string]
	sessionAsk     *ui.Signal[bool]
	sessionID      *ui.Signal[string]
	sessionTitle   *ui.Signal[string]
	// The history list's multi-select mode: whether it is on, the picked
	// session IDs, and the batch delete confirmation's resolved items.
	sessionSelecting *ui.Signal[bool]
	sessionPicked    *ui.Signal[[]string]
	batchAsk         *ui.Signal[bool]
	batchItems       *ui.Signal[[]sessionDeletion]
	rewindAsk        *ui.Signal[bool]
	checkpoints      *ui.Signal[[]Checkpoint]

	// The composer's completion menus: `/` commands and `@` files.
	gitIndex      *ui.Signal[[]string] // the workspace's files, for `@`
	gitFromGit    *ui.Signal[bool]     // whether the index came from git
	compItems     *ui.Memo[[]compItem] // the menu's rows, from the draft
	compSel       *ui.Signal[string]   // the highlighted row's label
	compDismissed *ui.Signal[bool]

	// The latest `/api/info` reply, for the settings and info dialogs.
	info *ui.Signal[*Info]

	// The settings dialog's state: the global fields as signals, the
	// settings file parsed, and the plugin forms the rows bind to.
	settingsDoc      *ui.Signal[map[string]any]
	settingsText     *ui.Signal[string] // the JSON tab's text
	settingsModel    *ui.Signal[string]
	settingsSubagent *ui.Signal[string]
	settingsEffort   *ui.Signal[string]
	settingsAdvisor  *ui.Signal[string]
	// The DeepSeek web tools' key, kept out of the model configuration.
	settingsDeepSeek *ui.Signal[string]
	settingsState    *settingsState
	settingsTools    *ui.Signal[[]ToolInfo]
	settingsErr      *ui.Signal[string]
	settingsBusy     *ui.Signal[bool]
	settingsTab      *ui.Signal[int]

	// The plugin browser in the settings: what is installed, the
	// marketplaces and what they offer, and the plugin dialog with the
	// settings form its userConfig builds.
	pluginList         *ui.Signal[[]PluginInfo]
	pluginMarkets      *ui.Signal[[]MarketplaceInfo]
	pluginAvailable    *ui.Signal[[]AvailableMarketplace]
	pluginAvailItems   *ui.Memo[[]AvailablePlugin]
	pluginMarketNames  *ui.Memo[[]string]
	pluginAvailMarket  *ui.Signal[string]
	pluginSearch       *ui.Signal[string]
	pluginBusy         *ui.Signal[bool]
	pluginErr          *ui.Signal[string]
	pluginMarketSrc    *ui.Signal[string]
	pluginMarketAuto   *ui.Signal[bool]
	pluginAsk          *ui.Signal[bool]
	pluginDlgMode      *ui.Signal[string]
	pluginDlgInfo      *ui.Signal[*PluginInfo]
	pluginInputs       *ui.Signal[[]pluginOptionInput]
	pluginDlgErr       *ui.Signal[string]
	pluginUninstallAsk *ui.Signal[bool]
	pluginUninstallID  *ui.Signal[string]
	pluginMarketAsk    *ui.Signal[bool]
	pluginMarketName   *ui.Signal[string]
	// Whether the marketplace catalog has been fetched this run; the first
	// fetch clones the git catalogs, so it happens once, on opening the
	// settings.
	pluginCatalogFetched bool

	// The MCP add dialog's fields: one server's name and transport, and
	// its command, args, env, URL or headers.
	mcpAddAsk     *ui.Signal[bool]
	mcpAddName    *ui.Signal[string]
	mcpAddKind    *ui.Signal[string]
	mcpAddCommand *ui.Signal[string]
	mcpAddArgs    *ui.Signal[string]
	mcpAddEnv     *ui.Signal[string]
	mcpAddURL     *ui.Signal[string]
	mcpAddHeaders *ui.Signal[string]
	mcpAddErr     *ui.Signal[string]

	// The provider dialog: the fields of the provider being added or
	// edited, and the fetch-models button's state inside it.
	// providerEditName names the provider being edited; "" adds a new one.
	providerAsk          *ui.Signal[bool]
	providerEditName     *ui.Signal[string]
	providerDlgName      *ui.Signal[string]
	providerDlgProtocol  *ui.Signal[string]
	providerDlgBaseURL   *ui.Signal[string]
	providerDlgAPIKey    *ui.Signal[string]
	providerDlgModels    *ui.Signal[string]
	providerDlgMaxTokens *ui.Signal[string]
	providerDlgCtxWindow *ui.Signal[string]
	providerDlgFetchErr  *ui.Signal[string]
	providerDlgErr       *ui.Signal[string]
	// Per-model settings edited in the provider dialog, by model name, and
	// the model dialog that edits one of them.
	providerDlgModelConfigs  map[string]map[string]any
	providerModelRev         *ui.Signal[int]
	providerModelAsk         *ui.Signal[bool]
	providerModelName        *ui.Signal[string]
	providerModelMaxTokens   *ui.Signal[string]
	providerModelCtxWindow   *ui.Signal[string]
	providerModelEffort      *ui.Signal[string]
	providerModelPriceInput  *ui.Signal[string]
	providerModelPriceOutput *ui.Signal[string]
	providerModelPriceCacheR *ui.Signal[string]
	providerModelPriceCacheW *ui.Signal[string]
	providerModelExtraBody   *ui.Signal[string]
	providerModelMultimodal  *ui.Signal[bool]
	providerModelErr         *ui.Signal[string]

	// The provider model picker: the models the provider reports plus the
	// ones already filled in, which of them are checked, and the search.
	providerPickAsk    *ui.Signal[bool]
	providerPickModels *ui.Signal[[]string]
	providerPickShown  *ui.Memo[[]string]
	providerPickQuery  *ui.Signal[string]
	providerPickBusy   *ui.Signal[bool]
	providerPickErr    *ui.Signal[string]
	providerPickCount  *ui.Signal[int]
	providerPickChecks map[string]*ui.Signal[bool]
	providerPickGen    int

	// The MCP import dialog: the JSON a user pastes, and the name of a
	// single server's config when the pasted JSON holds none.
	mcpAsk        *ui.Signal[bool]
	mcpImportName *ui.Signal[string]
	mcpImportText *ui.Signal[string]
	mcpImportErr  *ui.Signal[string]

	// The lists the settings and info dialogs render, from the signals.
	providerItems       *ui.Memo[[]docEntry]
	mcpItems            *ui.Memo[[]docEntry]
	skillItems          *ui.Memo[[]SkillInfo]
	agentItems          *ui.Memo[[]AgentInfo]
	mcpStatus           *ui.Memo[[]statusItem]
	modelGroupItems     *ui.Memo[[]modelGroup] // the models grouped by provider
	modelFilter         *ui.Signal[string]     // the model dialog's search
	filteredModelGroups *ui.Memo[[]modelGroup] // the groups the search keeps

	md markdown.Options

	mu         sync.Mutex
	api        *client
	gen        int
	cancel     context.CancelFunc
	lastSeq    int64
	streamTask int64

	pollStart                  sync.Once
	shutdownOnce               sync.Once
	notificationMu             sync.Mutex
	notificationWatchers       map[taskKey]*notificationWatcher
	pendingNotices             map[string]notificationNotice
	appActive                  atomic.Bool
	notificationsEnabled       atomic.Bool
	notificationEnabled        *ui.Signal[bool]
	notificationDenied         *ui.Signal[bool]
	notificationSupportCheck   func() bool
	openSystemSettings         func() error
	previewFileHook            func(string) error
	openFileHook               func(string) error
	revealFileHook             func(string)
	openExternalHook           func(string) error
	desktopPrefPath            string
	notificationSink           func(notificationNotice)
	notificationFallbackSink   func(notificationNotice)
	notificationCloseSink      func(notificationNotice)
	notificationClearAllSink   func()
	notificationBadgeSink      func(int)
	pendingNotificationTask    atomic.Int64
	pendingNotificationSeq     atomic.Int64
	pendingNotificationProject atomic.Value
	notificationPendingMu      sync.Mutex
	notificationPending        map[string]*notificationDelivery

	// The fields below change on the UI thread alone.
	turn         *chatItem
	assistant    *chatItem
	thinking     *chatItem
	thinkingText strings.Builder
	replyText    strings.Builder
	toolByID     map[string]*chatItem
	toolQueue    map[string][]*chatItem
	subagentByID map[string]*chatItem
	nextItem     int

	// Images pasted into the draft with Ctrl+V, as the CLI's Ctrl+V does:
	// the highest number given out, the images by that number until the
	// message carrying their placeholder sends them, and the draft's text
	// area for putting the placeholder at the caret.
	imgSeq             int
	imgData            map[int]pastedImage
	drafts             map[int64]conversationDraft
	navigateSeq        uint64
	focusDraftOnMount  bool
	focusSearchOnMount bool
	// The session ID the next Shift-click's range starts from.
	sessionAnchor string
	composerEl    *ui.TextAreaElement
	searchEl      ui.Element
	chatList      *ui.ListElement[*chatItem, string]
}

// pastedImage is an image the clipboard held when Ctrl+V attached it: its
// media type and bytes, sent with the message as base64.
type pastedImage struct {
	mediaType string
	data      []byte
}

func newApp(opts backendOptions) *app {
	a := &app{
		// Notifications are on by default; loadDesktopPreferences may turn
		// them off from the local preference file.
		opts:                 opts,
		notificationWatchers: make(map[taskKey]*notificationWatcher),
		pendingNotices:       make(map[string]notificationNotice),
		notificationPending:  make(map[string]*notificationDelivery),
		notificationEnabled:  ui.NewSignal(true),
		notificationDenied:   ui.NewSignal(false),
		projectList:          ui.NewSignalFunc[[]*project](nil, nil),
		activeProjectKeySig:  ui.NewSignal(""),
		tasks:                ui.NewSignalFunc[[]TaskSummary](nil, nil),
		sessions:             ui.NewSignalFunc[[]SessionSummary](nil, nil),
		selected:             ui.NewSignal(int64(0)),
		status:               ui.NewSignal(statusInfo{}),
		clock:                ui.NewSignal(int64(0)),
		items:                ui.NewSignalFunc[[]*chatItem](nil, nil),
		review:               ui.NewSignal[*chatItem](nil),
		gallery:              ui.NewSignal[*imageGallery](nil),
		snippet:              ui.NewSignal[*codeSnippet](nil),
		draft:                ui.NewSignal(""),
		draftEditor:          ui.NewSignal(uint64(0)),
		busy:                 ui.NewSignal(false),
		sendError:            ui.NewSignal(""),
		opening:              ui.NewSignal(false),
		loadingChat:          ui.NewSignal(false),
		phase:                ui.NewSignal("starting"),
		banner:               ui.NewSignal(""),
		configErr:            ui.NewSignal(""),
		configPath:           ui.NewSignal(""),
		workspace:            ui.NewSignal(opts.Workspace),
		git:                  ui.NewSignal(gitState{}),
		query:                ui.NewSignal(""),
		sidebarOpen:          ui.NewSignal(true),
		sidebarWidth:         ui.NewSignal(float32(272)),
		models:               ui.NewSignalFunc[[]string](nil, nil),
		modelChoice:          ui.NewSignal(""),
		modeChoice:           ui.NewSignal(""),
		worktreeChoice:       ui.NewSignal(false),
		effortChoice:         ui.NewSignal(""),
		subagentChoice:       ui.NewSignal(""),
		modelAsk:             ui.NewSignal(false),
		settingsAsk:          ui.NewSignal(false),
		listAsk:              ui.NewSignal(false),
		listTitle:            ui.NewSignal(""),
		listItems:            ui.NewSignalFunc[[]dialogRow](nil, nil),
		resumeFilter:         ui.NewSignal(""),
		deleteAsk:            ui.NewSignal(false),
		deleteID:             ui.NewSignal(int64(0)),
		deleteTitle:          ui.NewSignal(""),
		sessionAsk:           ui.NewSignal(false),
		sessionID:            ui.NewSignal(""),
		sessionTitle:         ui.NewSignal(""),
		sessionSelecting:     ui.NewSignal(false),
		sessionPicked:        ui.NewSignalFunc[[]string](nil, slices.Equal[[]string]),
		batchAsk:             ui.NewSignal(false),
		batchItems:           ui.NewSignalFunc[[]sessionDeletion](nil, slices.Equal[[]sessionDeletion]),
		rewindAsk:            ui.NewSignal(false),
		checkpoints:          ui.NewSignalFunc[[]Checkpoint](nil, nil),
		gitIndex:             ui.NewSignalFunc[[]string](nil, nil),
		gitFromGit:           ui.NewSignal(false),
		compSel:              ui.NewSignal(""),
		compDismissed:        ui.NewSignal(false),
		info:                 ui.NewSignalFunc[*Info](nil, nil),
		settingsTab:          ui.NewSignal(0),
		settingsDoc:          ui.NewSignalFunc[map[string]any](nil, nil),
		settingsText:         ui.NewSignal(""),
		settingsModel:        ui.NewSignal(""),
		settingsSubagent:     ui.NewSignal(""),
		settingsEffort:       ui.NewSignal(""),
		settingsAdvisor:      ui.NewSignal(""),
		settingsDeepSeek:     ui.NewSignal(""),
		settingsState:        newSettingsState(),
		settingsTools:        ui.NewSignalFunc[[]ToolInfo](nil, nil),
		settingsErr:          ui.NewSignal(""),
		settingsBusy:         ui.NewSignal(false),

		pluginList:         ui.NewSignalFunc[[]PluginInfo](nil, nil),
		pluginMarkets:      ui.NewSignalFunc[[]MarketplaceInfo](nil, nil),
		pluginAvailable:    ui.NewSignalFunc[[]AvailableMarketplace](nil, nil),
		pluginAvailMarket:  ui.NewSignal(""),
		pluginSearch:       ui.NewSignal(""),
		pluginBusy:         ui.NewSignal(false),
		pluginErr:          ui.NewSignal(""),
		pluginMarketSrc:    ui.NewSignal(""),
		pluginMarketAuto:   ui.NewSignal(false),
		pluginAsk:          ui.NewSignal(false),
		pluginDlgMode:      ui.NewSignal(""),
		pluginDlgInfo:      ui.NewSignalFunc[*PluginInfo](nil, nil),
		pluginInputs:       ui.NewSignalFunc[[]pluginOptionInput](nil, nil),
		pluginDlgErr:       ui.NewSignal(""),
		pluginUninstallAsk: ui.NewSignal(false),
		pluginUninstallID:  ui.NewSignal(""),
		pluginMarketAsk:    ui.NewSignal(false),
		pluginMarketName:   ui.NewSignal(""),

		mcpAddAsk:     ui.NewSignal(false),
		mcpAddName:    ui.NewSignal(""),
		mcpAddKind:    ui.NewSignal("stdio"),
		mcpAddCommand: ui.NewSignal(""),
		mcpAddArgs:    ui.NewSignal(""),
		mcpAddEnv:     ui.NewSignal(""),
		mcpAddURL:     ui.NewSignal(""),
		mcpAddHeaders: ui.NewSignal(""),
		mcpAddErr:     ui.NewSignal(""),

		providerAsk:              ui.NewSignal(false),
		providerEditName:         ui.NewSignal(""),
		providerDlgName:          ui.NewSignal(""),
		providerDlgProtocol:      ui.NewSignal("anthropic"),
		providerDlgBaseURL:       ui.NewSignal(""),
		providerDlgAPIKey:        ui.NewSignal(""),
		providerDlgModels:        ui.NewSignal(""),
		providerDlgMaxTokens:     ui.NewSignal(""),
		providerDlgCtxWindow:     ui.NewSignal(""),
		providerDlgFetchErr:      ui.NewSignal(""),
		providerDlgErr:           ui.NewSignal(""),
		providerModelRev:         ui.NewSignal(0),
		providerModelAsk:         ui.NewSignal(false),
		providerModelName:        ui.NewSignal(""),
		providerModelMaxTokens:   ui.NewSignal(""),
		providerModelCtxWindow:   ui.NewSignal(""),
		providerModelEffort:      ui.NewSignal("默认"),
		providerModelPriceInput:  ui.NewSignal(""),
		providerModelPriceOutput: ui.NewSignal(""),
		providerModelPriceCacheR: ui.NewSignal(""),
		providerModelPriceCacheW: ui.NewSignal(""),
		providerModelExtraBody:   ui.NewSignal(""),
		providerModelMultimodal:  ui.NewSignal(true),
		providerModelErr:         ui.NewSignal(""),

		providerPickAsk:    ui.NewSignal(false),
		providerPickModels: ui.NewSignalFunc[[]string](nil, nil),
		providerPickQuery:  ui.NewSignal(""),
		providerPickBusy:   ui.NewSignal(false),
		providerPickErr:    ui.NewSignal(""),
		providerPickCount:  ui.NewSignal(0),
		providerPickChecks: map[string]*ui.Signal[bool]{},

		mcpAsk:        ui.NewSignal(false),
		mcpImportName: ui.NewSignal(""),
		mcpImportText: ui.NewSignal(""),
		mcpImportErr:  ui.NewSignal(""),
		toolByID:      map[string]*chatItem{},
		toolQueue:     map[string][]*chatItem{},
		subagentByID:  map[string]*chatItem{},
		imgData:       map[int]pastedImage{},
		drafts:        map[int64]conversationDraft{},
	}
	a.notificationsEnabled.Store(true)
	a.pendingNotificationProject.Store("")
	a.previewFileHook = mygo.Shell.PreviewItem
	a.openFileHook = mygo.Shell.OpenPath
	a.revealFileHook = mygo.Shell.ShowItemInFolder
	a.openExternalHook = mygo.Shell.OpenExternal
	a.changes = ui.NewMemoFunc(func() []*chatItem {
		var changes []*chatItem
		for _, it := range a.items.Get() {
			if it.FilePath != "" && it.ToolState.Get() == "done" {
				changes = append(changes, it)
			}
		}
		return changes
	}, slices.Equal[[]*chatItem])
	a.transcript = ui.NewMemoFunc(a.transcriptRows, slices.Equal[[]*chatItem])
	// The completion menu recomputes from the draft as it is typed, the
	// way the CLI's menu does.
	a.compItems = ui.NewMemoFunc(func() []compItem {
		return a.completionItems(a.draft.Get())
	}, slices.Equal[[]compItem])
	// The settings and info dialogs render their lists through these, so
	// adding or removing an entry redraws its rows.
	a.providerItems = ui.NewMemoFunc(func() []docEntry {
		return docEntries(a.settingsDoc.Get(), "providers")
	}, docEntriesEqual)
	a.providerPickShown = ui.NewMemoFunc(func() []string {
		return filterProviderModels(a.providerPickModels.Get(), a.providerPickQuery.Get())
	}, slices.Equal[[]string])
	a.mcpItems = ui.NewMemoFunc(func() []docEntry {
		return docEntries(a.settingsDoc.Get(), "mcpServers")
	}, docEntriesEqual)
	// The discover section lists the chosen marketplace's plugins,
	// filtered by its search field.
	a.pluginAvailItems = ui.NewMemoFunc(func() []AvailablePlugin {
		var list []AvailablePlugin
		for _, m := range a.pluginAvailable.Get() {
			if m.Name == a.pluginAvailMarket.Get() {
				list = m.Plugins
				break
			}
		}
		q := strings.ToLower(strings.TrimSpace(a.pluginSearch.Get()))
		if q == "" {
			return list
		}
		var out []AvailablePlugin
		for _, p := range list {
			if strings.Contains(strings.ToLower(p.ID), q) ||
				strings.Contains(strings.ToLower(p.Description), q) ||
				strings.Contains(strings.ToLower(p.Category), q) {
				out = append(out, p)
			}
		}
		return out
	}, availableEqual)
	a.pluginMarketNames = ui.NewMemoFunc(func() []string {
		return marketplaceNames(a.pluginAvailable.Get())
	}, slices.Equal[[]string])
	a.skillItems = ui.NewMemoFunc(func() []SkillInfo {
		if info := a.info.Get(); info != nil {
			return info.Skills
		}
		return nil
	}, slices.Equal[[]SkillInfo])
	a.agentItems = ui.NewMemoFunc(func() []AgentInfo {
		if info := a.info.Get(); info != nil {
			return info.Agents
		}
		return nil
	}, agentItemsEqual)
	// The model dialog lists the models grouped by provider, filtered by
	// its search field.
	a.modelFilter = ui.NewSignal("")
	a.modelGroupItems = ui.NewMemoFunc(func() []modelGroup {
		return modelGroups(a.offeredModels())
	}, modelGroupsEqual)
	a.filteredModelGroups = ui.NewMemoFunc(func() []modelGroup {
		return filterModelGroups(a.modelGroupItems.Get(), a.modelFilter.Get())
	}, modelGroupsEqual)
	a.mcpStatus = ui.NewMemoFunc(func() []statusItem {
		info := a.info.Get()
		if info == nil {
			return nil
		}
		var out []statusItem
		for _, raw := range info.MCP {
			m := asMap(raw)
			if m == nil {
				continue
			}
			detail := ""
			if tools := asSlice(m["tools"]); len(tools) > 0 {
				detail = fmt.Sprintf("%d 个工具", len(tools))
			}
			if ms := asInt64(m["connect_ms"]); ms > 0 {
				detail = strings.TrimSpace(detail + " · " + fmt.Sprintf("%dms", ms))
			}
			if errText := asString(m["error"]); errText != "" {
				detail = "⚠ " + truncate(errText, 80)
			}
			out = append(out, statusItem{Name: asString(m["name"]), Detail: detail})
		}
		return out
	}, slices.Equal[[]statusItem])
	a.configureMarkdown()
	return a
}

// agentItemsEqual compares the agent list by name, as AgentInfo is not
// comparable with its tool list.
func agentItemsEqual(a, b []AgentInfo) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i].Name != b[i].Name {
			return false
		}
	}
	return true
}

func (a *app) client() *client {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.api
}

func (a *app) setClient(c *client) {
	a.mu.Lock()
	a.api = c
	a.mu.Unlock()
}

// post changes the interface from a goroutine.
func (a *app) post(fn func()) {
	if a.win != nil {
		a.win.Update(fn)
		return
	}
	if a.postTest != nil {
		a.postTest(fn)
	}
}

func (a *app) toast(message string) {
	if message == "" {
		return
	}
	a.post(func() {
		ui.Current().Toast(message)
	})
}

// boot restores the open projects, starts each project's server and
// starts the poll loop; the window must exist.
func (a *app) boot() {
	a.pollStart.Do(func() { go a.pollLoop() })
	a.restoreProjects()
}

func (a *app) restoreProjects() {
	a.initProjects()
	p := a.activeProject()
	if p == nil {
		a.clearProjectUI()
		return
	}
	a.activeProjectKeySig.Set(p.key)
	a.restoreProjectState(p)
	for _, project := range a.allProjects() {
		a.startProject(project)
	}
}

// refreshGit reads the workspace's checkout for the sidebar's branch
// chip. The AI may check out or commit while a turn runs, so the poll
// loop keeps it current; a directory that is no longer a repository
// (or not one yet) simply shows no chip.
func (a *app) refreshGit() {
	dir := a.workspace.Peek()
	if dir == "" {
		return
	}
	go func() {
		g, err := readGitState(dir)
		a.post(func() {
			if a.workspace.Peek() != dir {
				return
			}
			if err != nil {
				g = gitState{}
			}
			a.git.Set(g)
		})
	}()
}

func (a *app) shutdown() {
	a.shutdownOnce.Do(func() {
		a.shutdownProjects()
	})
}

func (a *app) pollLoop() {
	t := time.NewTicker(3 * time.Second)
	defer t.Stop()
	for range t.C {
		for _, p := range a.allProjects() {
			if p.phaseValue() == "ready" && p.client() != nil {
				a.refreshProject(p)
			}
		}
		if p := a.activeProject(); p != nil && p.client() != nil {
			// refreshGit reads the workspace signal, so it runs on the UI thread.
			a.post(a.refreshGit)
		}
	}
}

// refresh reloads the active project's task and session lists.
func (a *app) refresh() {
	p := a.activeProject()
	if p == nil {
		return
	}
	a.refreshProject(p)
}

// refreshProject fetches one project's tasks and sessions. Background
// projects keep their lists and notification watchers current too, so
// switching to them shows fresh state and their running tasks still notify.
func (a *app) refreshProject(p *project) {
	cl := p.client()
	if cl == nil {
		return
	}
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		tasks, err := cl.listTasks(ctx)
		if err != nil {
			return
		}
		sessions, err := cl.listSessions(ctx)
		if err != nil {
			sessions = nil
		}
		a.mu.Lock()
		gen := a.gen
		a.mu.Unlock()
		a.post(func() {
			if p.client() != cl || a.findProject(p.key) != p {
				return
			}
			p.lists.Set(projectLists{tasks, sessions})
			a.updateProjectCounts(p, tasks)
			a.syncProjectNotificationWatchers(p, tasks)
			if a.activeProject() != p || a.client() != cl {
				return
			}
			a.tasks.Set(tasks)
			a.sessions.Set(sessions)
			a.pruneSessionPicks(sessions)
			// Subagent snapshots belong to the conversation open in the active
			// project; the selected task is read on the UI thread.
			id := a.selected.Peek()
			if id == 0 {
				return
			}
			go func() {
				ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
				defer cancel()
				subs, err := cl.listSubagents(ctx, id)
				if err != nil {
					return
				}
				a.post(func() {
					if a.activeProject() != p || a.client() != cl || a.selected.Peek() != id || !a.stillCurrent(gen) {
						return
					}
					for _, snap := range subs {
						a.applySubagent(snap)
					}
				})
			}()
		})
	}()
}

// A project switch invalidates window callbacks (navigateSeq), but does
// not supersede the conversation the user chose in the outgoing project.
func (a *app) beginNavigation() {
	a.navigateSeq++
	if p := a.activeProject(); p != nil {
		p.lastNavigation = a.navigateSeq
	}
}

func (a *app) newConversation() {
	a.clearPendingNotification()
	previousTask := a.selected.Peek()
	// The composer falls back to the configured subagent model; a task
	// opened keeps its own, set in openTaskSummary.
	configured := ""
	if info := a.info.Peek(); info != nil && info.Config.Active != nil {
		configured = info.Config.Active.SubagentModel
	}
	a.beginNavigation()
	a.opening.Set(false)
	if a.selected.Peek() != 0 {
		a.saveDraft()
		a.selected.Set(0)
		a.restoreDraft(0)
		a.draftEditor.Update(func(key uint64) uint64 { return key + 1 })
	}
	a.cancelStream()
	a.status.Set(statusInfo{})
	a.loadingChat.Set(false)
	a.resetTranscript()
	a.modeChoice.Set("default")
	a.effortChoice.Set("")
	a.subagentChoice.Set(configured)
	a.notifyPendingRequests()
	a.clearTaskNotifications(previousTask)
}

func (a *app) resetWorkspaceConversation() {
	a.newConversation()
	clear(a.drafts)
	a.restoreDraft(0)
	a.draftEditor.Update(func(key uint64) uint64 { return key + 1 })
}

func (a *app) openTask(id int64) {
	if pending := a.pendingNotificationTask.Load(); pending != 0 && pending != id {
		a.clearPendingNotification()
	}
	a.beginNavigation()
	seq := a.navigateSeq
	a.opening.Set(false)
	if id == 0 {
		a.startConversation()
		return
	}
	if id == a.selected.Peek() {
		return
	}
	if a.pendingNotificationTask.Load() != id {
		for _, t := range a.tasks.Peek() {
			if t.ID == id {
				a.openTaskSummary(t)
				return
			}
		}
	}
	cl := a.client()
	if cl == nil {
		a.toast("harness 服务尚未就绪")
		return
	}
	a.opening.Set(true)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		t, err := cl.getTask(ctx, id)
		a.post(func() {
			a.finishNavigation(cl, seq, id, t, err)
		})
	}()
}

func (a *app) openNotificationTask(id int64) {
	if id == 0 {
		return
	}
	key := a.pendingNotificationProjectKey()
	if p := a.findProject(key); p != nil && a.activeProject() != p {
		a.setPendingNotification(p.key, id)
		if !a.switchProject(p) {
			a.clearPendingNotification()
		}
		return
	}
	if key != "" && a.findProject(key) == nil && key != a.activeProjectKey() {
		// The notification belongs to a project that has been closed.
		a.clearPendingNotification()
		return
	}
	p := a.activeProject()
	activeKey := a.activeProjectKey()
	if p != nil && id == a.selected.Peek() {
		a.clearPendingNotification()
		if a.chatList != nil {
			a.chatList.ScrollToEnd()
		}
		return
	}
	if a.client() == nil || (p != nil && a.phase.Peek() != "ready") {
		a.setPendingNotification(orDefault(activeKey, key), id)
		return
	}
	a.setPendingNotification(orDefault(activeKey, key), id)
	if a.opening.Peek() {
		return
	}
	a.openTask(id)
}

func (a *app) finishNavigation(cl *client, seq uint64, requestedTaskID int64, task *TaskSummary, err error) {
	if a.client() != cl || a.navigateSeq != seq {
		return
	}
	a.opening.Set(false)
	if err != nil {
		a.toast(err.Error())
		if pending := a.pendingNotificationTask.Load(); pending != 0 {
			if pending == requestedTaskID {
				a.clearPendingNotification()
			} else if a.pendingNotificationProjectKey() == a.activeProjectKey() {
				a.openNotificationTask(pending)
			} else {
				a.clearPendingNotification()
			}
		}
		return
	}
	a.showTaskSummary(*task)
	a.refresh()
	if pending := a.pendingNotificationTask.Load(); pending != 0 && pending != task.ID {
		if a.pendingNotificationProjectKey() == a.activeProjectKey() {
			a.openNotificationTask(pending)
		} else {
			a.clearPendingNotification()
		}
	}
}

func (a *app) openTaskSummary(t TaskSummary) {
	if t.ID == 0 || t.ID == a.selected.Peek() {
		return
	}
	a.showTaskSummary(t)
}

// showTaskSummary opens a task even when it is already the selected one;
// switching projects uses it to reload the transcript on the restored task.
func (a *app) showTaskSummary(t TaskSummary) {
	if t.ID == 0 {
		return
	}
	wasNotificationNavigation := a.pendingNotificationForActive(t.ID)
	if wasNotificationNavigation {
		a.pendingNotificationSeq.Store(t.EventSeq - 1)
	}
	if a.notificationSuppressed(t.ID) {
		a.clearTaskNotifications(t.ID)
	} else {
		a.clearTaskNotifications(t.ID, "permission", "question")
	}
	a.saveDraft()
	a.mu.Lock()
	a.gen++
	gen := a.gen
	if a.cancel != nil {
		a.cancel()
	}
	ctx, cancel := context.WithCancel(context.Background())
	a.cancel = cancel
	// -1 means the initial stream has not consumed any event yet. Once the
	// first event arrives, reconnects resume after its sequence number.
	a.lastSeq = -1
	a.mu.Unlock()

	a.selected.Set(t.ID)
	a.notifyPendingRequests()
	a.opening.Set(false)
	a.loadingChat.Set(true)
	a.resetTranscript()
	a.restoreDraft(t.ID)
	a.draftEditor.Update(func(key uint64) uint64 { return key + 1 })
	a.status.Set(taskStatus(t))
	if t.Model != "" {
		a.modelChoice.Set(t.Model)
	}
	a.effortChoice.Set(t.Effort)
	a.subagentChoice.Set(t.SubagentModel)
	if t.PermissionMode != "" {
		a.modeChoice.Set(t.PermissionMode)
	}
	go a.stream(ctx, gen, t.ID)
	if wasNotificationNavigation && t.EventSeq == 0 {
		a.clearPendingNotification()
	}
}

func taskStatus(t TaskSummary) statusInfo {
	return statusInfo{
		ID:            t.ID,
		Title:         t.Title,
		Agent:         t.Agent,
		Model:         t.Model,
		Effort:        t.Effort,
		SubagentModel: t.SubagentModel,
		Status:        t.Status,
		Mode:          t.PermissionMode,
		SessionID:     t.SessionID,
		Active:        t.Active,
		Pending:       t.PendingTasks,
		// The transcript stream replays the task from event zero and rebuilds
		// these counters as each request and answer event arrives.
		PendingPermissions: 0,
		PendingQuestions:   0,
		Turns:              t.Turns,
		Started:            t.Started,
		LastElapsed:        t.Elapsed,
		ContextUsed:        t.Context.UsedTokens,
		ContextWindow:      t.Context.ContextWindowSize,
	}
}

func (a *app) cancelStream() {
	a.mu.Lock()
	a.gen++
	if a.cancel != nil {
		a.cancel()
		a.cancel = nil
	}
	a.mu.Unlock()
}

func (a *app) lastSeqFor(gen int) int64 {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.gen != gen {
		return -1
	}
	return a.lastSeq
}

func (a *app) prepareStream(gen int, taskID int64) bool {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.gen != gen {
		return false
	}
	if a.streamTask != taskID {
		a.streamTask = taskID
		a.lastSeq = -1
	}
	return true
}

func (a *app) stillCurrent(gen int) bool {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.gen == gen
}

func (a *app) recordSeq(gen int, seq int64) {
	a.mu.Lock()
	if a.gen == gen {
		a.lastSeq = seq
	}
	a.mu.Unlock()
}

func (a *app) stream(ctx context.Context, gen int, taskID int64) {
	if !a.prepareStream(gen, taskID) {
		return
	}
	down := false
	for {
		if ctx.Err() != nil {
			return
		}
		cl := a.client()
		if cl == nil {
			select {
			case <-ctx.Done():
				return
			case <-time.After(time.Second):
			}
			continue
		}
		after := a.lastSeqFor(gen)
		err := cl.events(ctx, taskID, after, func(seq int64, data []byte) {
			a.recordSeq(gen, seq)
			var ev map[string]any
			dec := json.NewDecoder(bytes.NewReader(data))
			dec.UseNumber()
			if dec.Decode(&ev) != nil {
				return
			}
			a.post(func() {
				a.applyEvent(gen, ev)
				if a.pendingNotificationForActive(taskID) && seq >= a.pendingNotificationSeq.Load() {
					if a.chatList != nil {
						a.chatList.ScrollToEnd()
					}
					a.clearPendingNotification()
				}
			})
		})
		if ctx.Err() != nil {
			return
		}
		if err != nil && isFatal(err) {
			a.post(func() {
				if !a.stillCurrent(gen) {
					return
				}
				a.loadingChat.Set(false)
				a.addNote("✖ " + err.Error())
			})
			return
		}
		if err != nil && !down {
			down = true
			a.post(func() {
				if a.stillCurrent(gen) {
					a.addNote("与 harness 的连接断开，正在重连…")
				}
			})
		}
		if err == nil && down {
			down = false
			a.post(func() {
				if a.stillCurrent(gen) {
					a.addNote("已重新连接")
				}
			})
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(time.Second):
		}
	}
}

func (a *app) applyEvent(gen int, ev map[string]any) {
	if !a.stillCurrent(gen) {
		return
	}
	a.loadingChat.Set(false)
	kind := asString(ev["type"])
	switch kind {
	case "thinking":
		a.appendThinking(asString(ev["text"]), asBool(ev["complete"]))
		return
	case "request_progress":
		if asString(ev["phase"]) != "thinking" {
			a.finishThinking()
		}
		st := a.status.Peek()
		st.Progress = requestProgress{
			phase: asString(ev["phase"]), received: asInt64(ev["received_bytes"]), at: asInt64(ev["at"]),
		}
		a.status.Set(st)
		return
	case "retry":
		a.finishThinking()
		a.finishAssistant()
		st := a.status.Peek()
		if st.Progress.phase != "" {
			st.Progress = requestProgress{phase: "retry"}
			a.status.Set(st)
		}
	case "user", "wake", "tool_call", "done", "error", "cancelled", "reset", "waiting", "compact_start":
		a.finishThinking()
		st := a.status.Peek()
		if st.Progress.phase != "" {
			st.Progress = requestProgress{}
			a.status.Set(st)
		}
	}
	switch kind {
	case "user":
		a.finishAssistant()
		it := newChatItem("user")
		it.UserText = asString(ev["text"])
		if attachments := toolAttachments(ev["images"]); len(attachments) != 0 {
			it.Attachments.Set(attachments)
		}
		var meta []string
		if attachments := asSlice(ev["attachments"]); len(attachments) > 0 {
			meta = append(meta, "附件: "+strings.Join(stringsFrom(attachments), ", "))
		}
		if warnings := asSlice(ev["warnings"]); len(warnings) > 0 {
			meta = append(meta, "⚠ "+strings.Join(stringsFrom(warnings), "; "))
		}
		it.Meta = strings.Join(meta, "\n")
		a.startTurn(it)
	case "text":
		if text := asString(ev["text"]); text != "" {
			a.finishThinking()
			a.ensureAssistant()
			// String shares the immutable prefix instead of copying the
			// entire reply for each token.
			a.replyText.WriteString(text)
			a.assistant.Text.Set(a.replyText.String())
		}
	case "text_end":
		a.finishAssistant()
	case "tool_call":
		a.onToolCall(ev)
	case "tool_result":
		a.onToolResult(ev)
	case "permission":
		a.finishAssistant()
		st := a.status.Peek()
		st.PendingPermissions++
		a.status.Set(st)
		it := newChatItem("permission")
		it.PermID = asInt64(ev["id"])
		it.ToolName = asString(ev["tool"])
		it.ToolInput = prettyJSON(ev["input"])
		it.Reason = asString(ev["reason"])
		it.Suggestion = asString(ev["suggestion"])
		it.Agent = asString(ev["agent"])
		a.appendItem(it)
	case "permission_answered":
		st := a.status.Peek()
		st.PendingPermissions = max(0, st.PendingPermissions-1)
		a.status.Set(st)
		a.onPermissionAnswered(ev)
	case "user_question":
		st := a.status.Peek()
		st.PendingQuestions++
		a.status.Set(st)
		a.onUserQuestion(ev)
	case "user_question_answered":
		st := a.status.Peek()
		st.PendingQuestions = max(0, st.PendingQuestions-1)
		a.status.Set(st)
		a.onQuestionAnswered(ev)
	case "status":
		st := a.status.Peek()
		st.Status = asString(ev["status"])
		if model := asString(ev["model"]); model != "" {
			st.Model = model
		}
		st.Active = asBool(ev["active"])
		st.Started = asInt64(ev["started"])
		if _, ok := ev["elapsed"]; ok {
			st.LastElapsed = asInt64(ev["elapsed"])
		}
		a.status.Set(st)
	case "done":
		st := a.status.Peek()
		st.Status = "idle"
		st.Active = false
		st.Started = 0
		st.Pending = int(asInt64(ev["pending_tasks"]))
		elapsed, hasElapsed := ev["elapsed_seconds"]
		if hasElapsed {
			st.LastElapsed = asInt64(elapsed)
		}
		a.status.Set(st)
		a.finishAssistant()
		label := ""
		if hasElapsed {
			label = "用时 " + formatElapsed(st.LastElapsed)
		}
		if a.turn == nil && label != "" {
			a.addNote("✓ " + label)
		}
		a.finishTurn(label)
	case "waiting":
		st := a.status.Peek()
		st.Status = "waiting"
		st.Active = false
		st.Pending = int(asInt64(ev["pending_tasks"]))
		a.status.Set(st)
		a.finishAssistant()
	case "error":
		st := a.status.Peek()
		st.Status = "error"
		st.Active = false
		st.Started = 0
		st.LastElapsed = asInt64(ev["elapsed_seconds"])
		a.status.Set(st)
		a.finishAssistant()
		a.finishTurn("")
		note := "✖ " + asString(ev["message"])
		if st.LastElapsed > 0 {
			note += " · 用时 " + formatElapsed(st.LastElapsed)
		}
		a.addNote(note)
		a.abandonPending()
	case "cancelled":
		st := a.status.Peek()
		st.Status = "cancelled"
		st.Active = false
		st.Started = 0
		st.LastElapsed = asInt64(ev["elapsed_seconds"])
		a.status.Set(st)
		a.finishAssistant()
		a.finishTurn("")
		note := "— 已取消"
		if st.LastElapsed > 0 {
			note += " · 用时 " + formatElapsed(st.LastElapsed)
		}
		a.addNote(note + " —")
		a.abandonPending()
	case "note":
		a.addNote(asString(ev["text"]))
	case "hook":
		a.addNote("⚑ " + asString(ev["message"]))
	case "retry":
		a.addNote(fmt.Sprintf("↻ 请求出错（%s），%d 秒后重新请求（%d/%d）",
			asString(ev["message"]), asInt64(ev["wait"]), asInt64(ev["attempt"]), asInt64(ev["max"])))
	case "wake":
		a.finishAssistant()
		a.addNote("↻ 后台任务有了结果，继续")
	case "waiting_tasks":
		ids := asSlice(ev["task_ids"])
		st := a.status.Peek()
		st.Pending = len(ids)
		a.status.Set(st)
		if len(ids) > 0 {
			a.addNote(fmt.Sprintf("↻ 等待 %d 个后台任务完成", len(ids)))
		}
	case "compact_start":
		a.finishAssistant()
		a.addNote("✻ 正在压缩会话…")
	case "compact":
		a.finishAssistant()
		a.addNote(fmt.Sprintf("✻ 已压缩会话：上下文 %dk → 约 %dk",
			asInt64(ev["before"])/1000, asInt64(ev["after"])/1000))
	case "context":
		st := a.status.Peek()
		st.ContextUsed = asInt64(ev["used_tokens"])
		st.ContextWindow = asInt64(ev["context_window_size"])
		a.status.Set(st)
	case "model":
		if model := asString(ev["model"]); model != "" {
			a.modelChoice.Set(model)
			st := a.status.Peek()
			st.Model = model
			a.status.Set(st)
			a.addNote("模型切换为 " + model)
		}
	case "effort":
		effort := asString(ev["effort"])
		st := a.status.Peek()
		st.Effort = effort
		a.status.Set(st)
		a.effortChoice.Set(effort)
		if effort == "" {
			a.addNote("思考强度恢复为配置默认（" + asString(ev["resolved"]) + "）")
		} else {
			a.addNote("思考强度切换为 " + effort)
		}
	case "subagent_model":
		model := asString(ev["model"])
		st := a.status.Peek()
		st.SubagentModel = model
		a.status.Set(st)
		a.subagentChoice.Set(model)
		if model == "" {
			a.addNote("子代理恢复为跟随主模型")
		} else {
			a.addNote("子代理模型切换为 " + model)
		}
	case "permission_mode":
		mode := asString(ev["mode"])
		st := a.status.Peek()
		st.Mode = mode
		a.status.Set(st)
		a.modeChoice.Set(mode)
		a.addNote("权限模式切换为 " + mode)
	case "advisor":
		a.finishThinking()
		a.finishAssistant()
		a.addNote("◆ 正在咨询顾问模型 " + asString(ev["model"]) + "…")
	case "advisor_result":
		a.finishAssistant()
		if advice := asString(ev["advice"]); advice != "" {
			a.addNote("◆ " + asString(ev["summary"]) + "\n" + truncate(advice, 2000))
		} else {
			a.addNote("◆ " + asString(ev["summary"]))
		}
	case "advisor_refused":
		a.finishAssistant()
		a.addNote("⚑ API 拒绝了这个顾问模型，之后不带顾问继续（" + asString(ev["message"]) + "）")
	case "subagent":
		it := a.subagentCard(asString(ev["id"]), asString(ev["label"]))
		st := it.Sub.Peek()
		st.Running = true
		st.LastCall = asString(ev["tool"]) + " " + summarizeTool(asString(ev["tool"]), ev["input"])
		if asBool(ev["background"]) {
			st.Background = true
		}
		it.Sub.Set(st)
	case "subagent_status":
		it := a.subagentCard(asString(ev["id"]), asString(ev["label"]))
		a.fillSubagent(it, ev)
	case "reset":
		st := a.status.Peek()
		st.PendingPermissions = 0
		st.PendingQuestions = 0
		a.status.Set(st)
		a.resetTranscript()
	}
}

func (a *app) ensureAssistant() {
	if a.assistant != nil {
		return
	}
	a.nextItem++
	it := newChatItem("assistant")
	it.ID = fmt.Sprintf("i%d", a.nextItem)
	a.assistant = it
	a.appendItem(it)
}

func (a *app) finishAssistant() {
	if a.assistant != nil {
		it := a.assistant
		it.Done.Set(true)
		if text := it.Text.Peek(); strings.TrimSpace(text) != "" {
			it.Files.Set(deliveredFiles(a.workspace.Peek(), text))
		}
		a.assistant = nil
		a.replyText.Reset()
	}
}

func (a *app) appendItem(it *chatItem) {
	it.Turn = a.turn
	if it.ID == "" {
		a.nextItem++
		it.ID = fmt.Sprintf("i%d", a.nextItem)
	}
	a.items.Update(func(items []*chatItem) []*chatItem {
		if it.Kind == "tool" {
			fileChange := (it.ToolName == "edit" || it.ToolName == "write") && it.FilePath != ""
			if fileChange {
				// File changes stay visible in the transcript instead of being
				// hidden inside a collapsed run of unrelated tool calls.
				it.Open.Set(true)
			}
			var previous *chatItem
			if len(items) > 0 {
				previous = items[len(items)-1]
			}
			previousIsFileChange := previous != nil && previous.FilePath != "" && (previous.ToolName == "edit" || previous.ToolName == "write")
			if previous != nil && previous.Kind == "tool" && previous.Turn == it.Turn && !fileChange && !previousIsFileChange {
				it.Activity = previous.Activity
				it.Grouped = true
				it.Activity.Update(func(tools []*chatItem) []*chatItem { return append(tools, it) })
			} else {
				it.Activity = ui.NewSignalFunc([]*chatItem{it}, nil)
				it.ActivityOpen = ui.NewSignal(fileChange)
			}
		}
		return append(items, it)
	})
}

func (a *app) addNote(text string) {
	if strings.TrimSpace(text) == "" {
		return
	}
	it := newChatItem("note")
	it.Note = text
	a.appendItem(it)
}

func (a *app) resetTranscript() {
	a.turn = nil
	a.thinking = nil
	a.thinkingText.Reset()
	a.review.Set(nil)
	a.gallery.Set(nil)
	a.snippet.Set(nil)
	a.replyText.Reset()
	a.items.Set(nil)
	a.nextItem = 0
	a.assistant = nil
	a.toolByID = map[string]*chatItem{}
	a.toolQueue = map[string][]*chatItem{}
	a.subagentByID = map[string]*chatItem{}
}

func (a *app) onToolCall(ev map[string]any) {
	a.finishAssistant()
	name := asString(ev["name"])
	input := ev["input"]
	id := asString(ev["id"])
	if name == "ask_user_question" {
		m := asMap(input)
		question := asString(m["question"])
		if question != "" {
			it := newChatItem("question")
			it.Question = question
			it.Options = questionOptions(m["options"])
			it.CallID = id
			a.appendItem(it)
			a.registerTool(id, name, it)
			return
		}
	}
	it := newChatItem("tool")
	it.ToolName = name
	it.ToolInput = prettyJSON(input)
	it.Summary = summarizeTool(name, input)
	it.FilePath = reviewPath(a.workspace.Peek(), name, asMap(input))
	it.CallID = id
	a.appendItem(it)
	a.registerTool(id, name, it)
}

func (a *app) registerTool(id, name string, it *chatItem) {
	if id != "" {
		a.toolByID[id] = it
		return
	}
	a.toolQueue[name] = append(a.toolQueue[name], it)
}

func (a *app) takeTool(id, name string) *chatItem {
	if id != "" {
		it := a.toolByID[id]
		delete(a.toolByID, id)
		return it
	}
	queue := a.toolQueue[name]
	if len(queue) == 0 {
		return nil
	}
	it := queue[0]
	a.toolQueue[name] = queue[1:]
	return it
}

func (a *app) onToolResult(ev map[string]any) {
	it := a.takeTool(asString(ev["id"]), asString(ev["name"]))
	if it == nil {
		a.addNote(formatToolContent(ev["content"]))
		return
	}
	it.Result.Set(formatToolContent(ev["content"]))
	if it.Kind == "question" && it.QID == 0 {
		// History carries a tool result, but no live question to answer.
		it.QState.Set(questionState{Done: true, Status: "recorded", Answer: it.Result.Peek()})
	}
	if attachments := toolAttachments(ev["images"]); len(attachments) != 0 {
		it.Attachments.Set(attachments)
	}
	if asBool(ev["is_error"]) {
		it.ToolState.Set("error")
	} else {
		it.ToolState.Set("done")
	}
}

func (a *app) onPermissionAnswered(ev map[string]any) {
	id := asInt64(ev["id"])
	for _, it := range a.items.Peek() {
		if it.Kind == "permission" && it.PermID == id {
			it.Perm.Set(permState{Done: true, Answer: asString(ev["answer"])})
			return
		}
	}
}

func (a *app) onUserQuestion(ev map[string]any) {
	request := asMap(ev["request"])
	question := asString(request["question"])
	options := questionOptions(request["options"])
	agent := asString(ev["agent"])
	qid := asInt64(ev["id"])

	if agent == "" {
		for _, it := range a.items.Peek() {
			if it.Kind == "question" && it.QID == 0 && it.Question == question && !it.QState.Peek().Done {
				it.QID = qid
				it.Options = options
				it.QState.Set(questionState{Status: "pending"})
				return
			}
		}
	}
	a.finishAssistant()
	it := newChatItem("question")
	it.QID = qid
	it.QState.Set(questionState{Status: "pending"})
	it.Question = question
	it.Options = options
	it.Agent = agent
	a.appendItem(it)
}

func (a *app) onQuestionAnswered(ev map[string]any) {
	id := asInt64(ev["id"])
	for _, it := range a.items.Peek() {
		if it.Kind == "question" && it.QID == id {
			it.QState.Set(questionState{
				Done:   true,
				Status: asString(ev["status"]),
				Answer: asString(ev["answer"]),
			})
			return
		}
	}
}

// subagentCard returns the transcript card of one subagent, making it
// the first time the app hears of it.
func (a *app) subagentCard(id, label string) *chatItem {
	if id == "" {
		id = label
	}
	if it, ok := a.subagentByID[id]; ok {
		return it
	}
	it := newChatItem("subagent")
	it.SubID = id
	st := it.Sub.Peek()
	st.ID = id
	st.Label = label
	if st.Label == "" {
		st.Label = "子代理"
	}
	it.Sub.Set(st)
	a.subagentByID[id] = it
	a.appendItem(it)
	return it
}

// fillSubagent writes a subagent_status event or a poll's snapshot into
// its card.
func (a *app) fillSubagent(it *chatItem, ev map[string]any) {
	st := it.Sub.Peek()
	if status := asString(ev["status"]); status != "" {
		st.Status = status
		st.Running = status == "running"
	}
	if model := asString(ev["model"]); model != "" {
		st.Model = model
	}
	if agentType := asString(ev["agent_type"]); agentType != "" {
		st.AgentType = agentType
	}
	if label := asString(ev["label"]); label != "" {
		st.Label = label
	}
	if desc := asString(ev["description"]); desc != "" {
		st.Description = desc
	}
	st.ToolCalls = int(asInt64(ev["tool_calls"]))
	if call, ok := ev["last_call"].(string); ok {
		st.LastCall = call
	}
	st.Seconds = asInt64(ev["seconds"])
	st.Background = asBool(ev["background"])
	// An isolated subagent names the worktree its changes live in.
	if wt, ok := ev["worktree"].(map[string]any); ok {
		st.WorktreeBranch = asString(wt["branch"])
		st.WorktreeDir = asString(wt["dir"])
		st.WorktreeExists = asBool(wt["exists"])
	}
	it.Sub.Set(st)
}

func (a *app) applySubagent(snap SubagentSnapshot) {
	ev := map[string]any{
		"id":          snap.ID,
		"label":       snap.Label,
		"agent_type":  snap.AgentType,
		"description": snap.Description,
		"model":       snap.Model,
		"status":      snap.Status,
		"tool_calls":  snap.ToolCalls,
		"seconds":     snap.Seconds,
		"background":  snap.Background,
	}
	if snap.LastCall != nil {
		ev["last_call"] = *snap.LastCall
	}
	if snap.Worktree != nil {
		ev["worktree"] = map[string]any{"branch": snap.Worktree.Branch, "dir": snap.Worktree.Dir, "exists": snap.Worktree.Exists}
	}
	it := a.subagentCard(snap.ID, snap.Label)
	a.fillSubagent(it, ev)
}

func (a *app) abandonPending() {
	clear(a.toolQueue)
	clear(a.toolByID)
	for _, it := range a.items.Peek() {
		switch it.Kind {
		case "tool":
			if it.ToolState.Peek() == "pending" {
				it.ToolState.Set("cancelled")
			}
		case "permission":
			if !it.Perm.Peek().Done {
				it.Perm.Set(permState{Done: true, Answer: "dropped"})
			}
		case "question":
			if !it.QState.Peek().Done {
				it.QState.Set(questionState{Done: true, Status: "cancelled"})
			}
		case "subagent":
			st := it.Sub.Peek()
			if st.Running {
				st.Running = false
				if st.Status == "" || st.Status == "running" {
					st.Status = "stopped"
				}
				it.Sub.Set(st)
			}
		}
	}
}

func questionOptions(v any) []questionOption {
	var out []questionOption
	for _, raw := range asSlice(v) {
		m := asMap(raw)
		if m == nil {
			continue
		}
		out = append(out, questionOption{
			Label:       asString(m["label"]),
			Description: asString(m["description"]),
		})
	}
	return out
}

func stringsFrom(values []any) []string {
	out := make([]string, 0, len(values))
	for _, v := range values {
		out = append(out, asString(v))
	}
	return out
}

// The largest image the API takes, in bytes before base64 makes it 5 MB,
// as the CLI's clipboard limits them.
const maxImageBytes = 3_932_160

// currentModel is the model the next message goes to: the one picked in the
// composer (or the open task's model), else the server's default.
func (a *app) currentModel() string {
	if m := strings.TrimSpace(a.modelChoice.Peek()); m != "" {
		return m
	}
	if info := a.info.Peek(); info != nil && info.Config.Active != nil {
		return info.Config.Active.DefaultModel
	}
	return ""
}

// supportsMultimodal reports whether model takes images and PDFs. The live
// config from the server decides when it knows the model; the settings doc
// is the fallback.
func (a *app) supportsMultimodal(model string) bool {
	if model == "" {
		return true
	}
	if info := a.info.Peek(); info != nil && info.Config.Active != nil {
		if ok, known := info.Config.Active.Multimodal[model]; known {
			return ok
		}
	}
	provider, name, ok := strings.Cut(model, "/")
	if !ok {
		return true
	}
	cfg := docMap(docMap(docMap(a.settingsDoc.Peek(), "providers"), provider), "models")
	if mc := docMap(cfg, name); mc != nil {
		if on, known := mc["multimodal"].(bool); known {
			return on
		}
	}
	return true
}

func (a *app) rejectImagesIfTextOnly(model string) bool {
	if model == "" {
		model = a.currentModel()
	}
	if a.supportsMultimodal(model) {
		return false
	}
	label := model
	if label == "" {
		label = "当前模型"
	}
	a.toast(fmt.Sprintf("%s 不支持多模态（图片/PDF 输入）；请在供应商设置中编辑该模型或切换模型", label))
	return true
}

// pasteImage attaches the clipboard's image to the draft, as the CLI's
// Ctrl+V does: the image stands in for itself as `[Image #n]`, numbered
// after the images this conversation already holds, put at the caret, and
// goes with the message that still carries the placeholder. It reports
// whether the clipboard held an image, or one too large for the API.
func (a *app) pasteImage() bool {
	img, ok := clipboardImage()
	if !ok {
		return false
	}
	if a.rejectImagesIfTextOnly(a.currentModel()) {
		return true
	}
	if len(img.data) > maxImageBytes {
		a.toast(fmt.Sprintf("剪贴板里的图片超过 %.1f MB 的限制", float64(maxImageBytes)/1024/1024))
		return true
	}
	a.imgSeq++
	a.imgData[a.imgSeq] = img
	placeholder := imagePlaceholder(a.imgSeq)
	if a.composerEl != nil && a.composerEl.Valid() {
		start, end := a.composerEl.TextSelection()
		a.composerEl.ReplaceText(start, end, placeholder)
	} else {
		a.draft.Update(func(s string) string { return s + placeholder })
	}
	return true
}

// clipboardImage reads the clipboard's image, as PNG first and then JPEG,
// the two types the API takes from it.
func clipboardImage() (pastedImage, bool) {
	for _, f := range []transfer.Format{transfer.PNG, "image/jpeg"} {
		data, err := mygo.Clipboard.Read(f)
		if err != nil {
			continue
		}
		b, err := data.Read(f)
		if err != nil || len(b) == 0 {
			continue
		}
		mediaType := "image/png"
		if f != transfer.PNG {
			mediaType = "image/jpeg"
		}
		return pastedImage{mediaType: mediaType, data: b}, true
	}
	return pastedImage{}, false
}

// takeImages collects the pasted images the text still carries a
// `[Image #n]` placeholder for, as the CLI's submit does.
func (a *app) takeImages(text string) []apiImage {
	var out []apiImage
	for n := 1; n <= a.imgSeq; n++ {
		img, ok := a.imgData[n]
		if !ok || !strings.Contains(text, imagePlaceholder(n)) {
			continue
		}
		out = append(out, apiImage{N: n, MediaType: img.mediaType, Data: base64.StdEncoding.EncodeToString(img.data)})
	}
	return out
}

func imagePlaceholder(n int) string { return fmt.Sprintf("[Image #%d]", n) }

func (a *app) sendBlocked() bool {
	return a.phase.Get() != "ready" || a.busy.Get() || a.opening.Get() || a.loadingChat.Get()
}

func (a *app) sendText(text string) {
	text = strings.TrimSpace(text)
	if text == "" || a.busy.Peek() || a.opening.Peek() || a.loadingChat.Peek() {
		return
	}
	cl := a.client()
	if cl == nil || a.phase.Peek() != "ready" {
		a.toast("harness 服务尚未就绪")
		return
	}
	images := a.takeImages(text)
	model, effort, subagent := a.modelChoice.Peek(), a.effortChoice.Peek(), a.subagentChoice.Peek()
	if len(images) > 0 && a.rejectImagesIfTextOnly(model) {
		return
	}
	p := a.activeProject()
	if p != nil {
		p.sendingSig.Update(func(n int) int { return n + 1 })
	}
	id, nav := a.selected.Peek(), a.navigateSeq
	original := a.draft.Peek()
	worktree := a.worktreeChoice.Peek()
	mode, imgSeq := a.modeChoice.Peek(), a.imgSeq
	a.busy.Set(true)
	a.sendError.Set("")
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
		defer cancel()
		var summary *TaskSummary
		var err error
		if id == 0 {
			summary, err = cl.createTask(ctx, text, model, effort, subagent, images, worktree)
		} else {
			summary, err = cl.sendMessage(ctx, id, text, images)
		}
		a.post(func() {
			if p != nil {
				if p.client() != cl || a.findProject(p.key) != p {
					return // closed or restarted while the request was in flight
				}
				p.sendingSig.Update(func(n int) int { return n - 1 })
			} else if a.client() != cl || a.activeProject() != nil {
				return
			}
			if a.activeProject() == p {
				a.completeSend(id, original, err)
			} else {
				completeDraftSend(p.state.drafts, id, original, err)
			}
			if err != nil {
				return
			}
			if id == 0 {
				a.acceptCreatedTask(p, *summary, nav, imgSeq)
				if mode != "" && mode != "default" {
					a.setTaskMode(cl, summary.ID, mode)
				}
			} else {
				a.acceptMessage(p, *summary)
			}
			if p != nil {
				a.refreshProject(p)
			}
		})
	}()
}

// acceptCreatedTask follows the new conversation in the submitting project
// unless the user has since chosen another chat there. It never switches the
// active project or steals focus when a background server responds.
func (a *app) acceptCreatedTask(p *project, task TaskSummary, nav uint64, imgSeq int) {
	active := a.activeProject() == p
	drafts, selected := a.drafts, a.selected.Peek()
	if !active {
		drafts, selected = p.state.drafts, p.state.selected
	}
	if selected != 0 || (p != nil && p.lastNavigation > nav) || (p == nil && a.navigateSeq != nav) {
		if imgSeq != 0 {
			d := drafts[task.ID]
			d.seq = max(d.seq, imgSeq)
			drafts[task.ID] = d
		}
		return
	}

	// Keep any edits made after Enter in the newly created conversation.
	if active {
		a.saveDraft()
	}
	drafts[task.ID] = drafts[0]
	delete(drafts, 0)
	if active {
		a.restoreDraft(0)
		a.focusDraftOnMount = true
		a.openTaskSummary(task)
	} else {
		p.state.selected = task.ID
		p.state.status = taskStatus(task)
	}
}

// Live progress from SSE may already be newer than the POST reply.
func (a *app) acceptMessage(p *project, task TaskSummary) {
	if a.activeProject() != p {
		if p.state.selected == task.ID {
			p.state.status.Turns, p.state.status.SessionID = task.Turns, task.SessionID
		}
		return
	}
	if a.selected.Peek() == task.ID {
		a.status.Update(func(st statusInfo) statusInfo {
			st.Turns, st.SessionID = task.Turns, task.SessionID
			return st
		})
	}
}

func (a *app) stopTask() {
	id := a.selected.Peek()
	cl := a.client()
	if id == 0 || cl == nil {
		a.toast("没有可停止的任务")
		return
	}
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if err := cl.cancelTask(ctx, id); err != nil {
			a.toast(err.Error())
		}
	}()
}

func (a *app) resumeSession(id string) {
	a.beginNavigation()
	seq := a.navigateSeq
	a.opening.Set(false)
	if a.status.Peek().SessionID == id {
		return
	}
	cl := a.client()
	if cl == nil {
		a.toast("harness 服务尚未就绪")
		return
	}
	a.opening.Set(true)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		t, err := cl.resumeSession(ctx, id)
		a.post(func() { a.finishNavigation(cl, seq, 0, t, err) })
	}()
}

// forkSelectedTask copies the open conversation into a new idle task.
func (a *app) forkSelectedTask() {
	id := a.selected.Peek()
	if id == 0 {
		a.toast("先选择一个任务")
		return
	}
	a.forkTask(id)
}

// forkTask copies task `id`'s conversation into a new idle task and opens it.
func (a *app) forkTask(id int64) {
	if id == 0 {
		return
	}
	a.forkConversation(func(ctx context.Context, cl *client) (*TaskSummary, error) {
		return cl.forkTask(ctx, id)
	})
}

// forkSession copies saved conversation `id` into a new idle task and opens it.
func (a *app) forkSession(id string) {
	if id == "" {
		return
	}
	a.forkConversation(func(ctx context.Context, cl *client) (*TaskSummary, error) {
		return cl.forkSession(ctx, id)
	})
}

func (a *app) forkConversation(call func(context.Context, *client) (*TaskSummary, error)) {
	a.beginNavigation()
	seq := a.navigateSeq
	a.opening.Set(false)
	cl := a.client()
	if cl == nil {
		a.toast("harness 服务尚未就绪")
		return
	}
	a.opening.Set(true)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		t, err := call(ctx, cl)
		a.post(func() { a.finishNavigation(cl, seq, 0, t, err) })
	}()
}

func (a *app) answerPermission(it *chatItem, answer string) {
	if it.Perm.Peek().Busy || it.Perm.Peek().Done {
		return
	}
	id := a.selected.Peek()
	cl := a.client()
	if id == 0 || cl == nil {
		return
	}
	it.Perm.Update(func(p permState) permState { p.Busy = true; return p })
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if err := cl.answerPermission(ctx, id, it.PermID, answer, ""); err != nil {
			a.post(func() {
				it.Perm.Update(func(p permState) permState { p.Busy = false; return p })
				a.toast(err.Error())
			})
		}
	}()
}

func (a *app) answerQuestion(it *chatItem, body map[string]any) {
	if it.QState.Peek().Busy || it.QState.Peek().Done {
		return
	}
	id := a.selected.Peek()
	cl := a.client()
	if id == 0 || cl == nil || it.QID == 0 {
		return
	}
	it.QState.Update(func(q questionState) questionState { q.Busy = true; return q })
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if err := cl.answerQuestion(ctx, id, it.QID, body); err != nil {
			a.post(func() {
				it.QState.Update(func(q questionState) questionState { q.Busy = false; return q })
				a.toast(err.Error())
			})
		}
	}()
}

// chooseModel picks the model the composer shows and, when a task is
// selected, switches that task to it.
func (a *app) chooseModel(model string) {
	if model == "" {
		return
	}
	a.modelChoice.Set(model)
	id := a.selected.Peek()
	cl := a.client()
	if id == 0 || cl == nil || a.status.Peek().Model == model {
		return
	}
	before := a.status.Peek().Model
	st := a.status.Peek()
	st.Model = model
	a.status.Set(st)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if _, err := cl.setModel(ctx, id, model); err != nil {
			a.post(func() {
				if a.client() != cl || a.selected.Peek() != id || a.modelChoice.Peek() != model {
					return
				}
				a.modelChoice.Set(before)
				a.status.Update(func(st statusInfo) statusInfo { st.Model = before; return st })
				a.toast(err.Error())
			})
		}
	}()
}

// chooseEffort picks the session's reasoning effort and, for a task
// selected, switches it, as `/effort` does; "" follows the configuration.
func (a *app) chooseEffort(effort string) {
	a.effortChoice.Set(effort)
	id := a.selected.Peek()
	cl := a.client()
	if id == 0 || cl == nil || a.status.Peek().Effort == effort {
		return
	}
	before := a.status.Peek().Effort
	st := a.status.Peek()
	st.Effort = effort
	a.status.Set(st)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if _, err := cl.setEffort(ctx, id, effort); err != nil {
			a.post(func() {
				if a.client() != cl || a.selected.Peek() != id || a.effortChoice.Peek() != effort {
					return
				}
				a.effortChoice.Set(before)
				a.status.Update(func(st statusInfo) statusInfo { st.Effort = before; return st })
				a.toast(err.Error())
			})
		}
	}()
}

// chooseSubagentModel picks the subagent model and, for a task selected,
// switches it, as `/model`'s subagent tab does; "" follows the main model.
func (a *app) chooseSubagentModel(model string) {
	a.subagentChoice.Set(model)
	id := a.selected.Peek()
	cl := a.client()
	if id == 0 || cl == nil || a.status.Peek().SubagentModel == model {
		return
	}
	before := a.status.Peek().SubagentModel
	st := a.status.Peek()
	st.SubagentModel = model
	a.status.Set(st)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if _, err := cl.setSubagentModel(ctx, id, model); err != nil {
			a.post(func() {
				if a.client() != cl || a.selected.Peek() != id || a.subagentChoice.Peek() != model {
					return
				}
				a.subagentChoice.Set(before)
				a.status.Update(func(st statusInfo) statusInfo { st.SubagentModel = before; return st })
				a.toast(err.Error())
			})
		}
	}()
}

// chooseMode picks the permission mode and switches the selected task.
func (a *app) chooseMode(mode string) {
	if mode == "" {
		return
	}
	a.modeChoice.Set(mode)
	id := a.selected.Peek()
	cl := a.client()
	if id != 0 && cl != nil && a.status.Peek().Mode != mode {
		a.setTaskMode(cl, id, mode)
	}
}

func (a *app) setTaskMode(cl *client, id int64, mode string) {
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		summary, err := cl.setMode(ctx, id, mode)
		a.post(func() {
			if a.client() != cl || a.selected.Peek() != id {
				return
			}
			if err != nil {
				a.modeChoice.Set(a.status.Peek().Mode)
				a.toast(err.Error())
				return
			}
			a.status.Update(func(st statusInfo) statusInfo { st.Mode = summary.PermissionMode; return st })
		})
	}()
}

// askDeleteSelected deletes the selected task through the confirmation.
func (a *app) askDeleteSelected() {
	id := a.selected.Peek()
	if id == 0 {
		a.toast("没有选中的任务")
		return
	}
	title := a.status.Peek().Title
	if title == "" {
		title = "未命名任务"
	}
	a.deleteID.Set(id)
	a.deleteTitle.Set(title)
	a.deleteAsk.Set(true)
}

// askDeleteTask opens the confirmation for one task in the sidebar.
func (a *app) askDeleteTask(t TaskSummary) {
	a.deleteID.Set(t.ID)
	title := t.Title
	if title == "" {
		title = "未命名任务"
	}
	a.deleteTitle.Set(title)
	a.deleteAsk.Set(true)
}

// deleteTask confirms and removes the task the dialog names.
func (a *app) deleteTask() {
	a.deleteAsk.Set(false)
	id := a.deleteID.Peek()
	cl := a.client()
	if id == 0 || cl == nil {
		return
	}
	if a.selected.Peek() == id {
		a.newConversation()
	}
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if err := cl.deleteTask(ctx, id); err != nil {
			a.post(func() { a.toast(err.Error()) })
			return
		}
		a.post(a.refresh)
	}()
}

// askDeleteSession opens the confirmation for one saved session.
func (a *app) askDeleteSession(x SessionSummary) {
	title := x.Title
	if title == "" {
		title = "未命名会话"
	}
	a.sessionID.Set(x.ID)
	a.sessionTitle.Set(title)
	a.sessionAsk.Set(true)
}

// askDeleteHeldSession opens the confirmation for a session an open task
// holds. The server only removes a session through its task — "delete
// that task instead" — so the task goes, its saved conversation with it.
func (a *app) askDeleteHeldSession(x SessionSummary) {
	if x.Task == nil {
		a.askDeleteSession(x)
		return
	}
	id := *x.Task
	title := ""
	for _, t := range a.tasks.Peek() {
		if t.ID == id {
			title = t.Title
			break
		}
	}
	if title == "" {
		title = x.Title
	}
	if title == "" {
		title = "未命名任务"
	}
	a.deleteID.Set(id)
	a.deleteTitle.Set(title)
	a.deleteAsk.Set(true)
}

// deleteSession removes the saved session the dialog names. A session an
// open task still holds cannot be deleted; the server says so.
func (a *app) deleteSession() {
	a.sessionAsk.Set(false)
	id := a.sessionID.Peek()
	cl := a.client()
	if id == "" || cl == nil {
		return
	}
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if err := cl.deleteSession(ctx, id); err != nil {
			a.post(func() { a.toast(err.Error()) })
			return
		}
		a.post(a.refresh)
	}()
}

// openRewind fetches the checkpoints a conversation can go back to.
func (a *app) openRewind() {
	id := a.selected.Peek()
	cl := a.client()
	if id == 0 || cl == nil {
		a.toast("先选择一个任务")
		return
	}
	a.checkpoints.Set(nil)
	a.rewindAsk.Set(true)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		cps, err := cl.listCheckpoints(ctx, id)
		a.post(func() {
			if a.client() != cl || a.selected.Peek() != id || !a.rewindAsk.Peek() {
				return
			}
			if err != nil {
				a.rewindAsk.Set(false)
				a.toast(err.Error())
				return
			}
			a.checkpoints.Set(cps)
		})
	}()
}

// rewindTo goes back to before a checkpoint's prompt, its files with
// code and the conversation with conversation.
func (a *app) rewindTo(cp Checkpoint, code, conversation bool) {
	id := a.selected.Peek()
	cl := a.client()
	if id == 0 || cl == nil {
		return
	}
	a.rewindAsk.Set(false)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		if err := cl.rewind(ctx, id, cp.Message, code, conversation); err != nil {
			a.post(func() { a.toast(err.Error()) })
			return
		}
		a.post(func() {
			a.addNote("↺ 已回退到这条消息之前")
			a.refresh()
		})
	}()
}

// stopSubagent stops one background subagent.
func (a *app) stopSubagent(subID string) {
	id := a.selected.Peek()
	cl := a.client()
	if id == 0 || subID == "" || cl == nil {
		return
	}
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if err := cl.stopSubagent(ctx, id, subID); err != nil {
			a.post(func() { a.toast(err.Error()) })
		}
	}()
}

// attachFiles lets the user pick files to reference with @path in the
// message, which the harness expands server-side.
func (a *app) attachFiles() {
	editor := a.draftEditor.Peek()
	go func() {
		paths, err := mygo.Dialog.Open(mygo.OpenDialogOptions{
			Parent:      a.win,
			Title:       "选择要引用的文件",
			ButtonLabel: "引用",
			Multiple:    true,
		})
		if err != nil {
			a.toast(err.Error())
			return
		}
		if len(paths) == 0 {
			return
		}
		a.post(func() {
			if a.draftEditor.Peek() != editor {
				return
			}
			a.addFileReferences(paths)
		})
	}()
}

// addFileReferences appends files as @path references to the active draft.
func (a *app) addFileReferences(paths []string) {
	if len(paths) == 0 {
		return
	}
	text := a.draft.Peek()
	if text != "" && !strings.HasSuffix(text, "\n") {
		text += "\n"
	}
	for _, path := range paths {
		text += "@" + mentionPath(path) + "\n"
	}
	a.draft.Set(text)
	a.focusComposer()
}

// copyText puts text on the system clipboard.
func (a *app) copyText(text string) {
	if strings.TrimSpace(text) == "" {
		return
	}
	go func() {
		if err := mygo.Clipboard.Write(transfer.TextData(text)); err != nil {
			a.toast(err.Error())
			return
		}
		a.toast("已复制")
	}()
}

// taskActive reports whether a task is still doing something — running
// or waiting for an answer — rather than finished. The sidebar keeps the
// two apart: active tasks list under 任务, and finished conversations
// under 历史会话 through their saved session, so one conversation never
// appears in both places at once.
func taskActive(t TaskSummary) bool {
	return t.Status == "running" || t.Status == "waiting"
}

// filteredTasks is the sidebar's 任务 list: the tasks still running or
// waiting, newest first, narrowed by the search. Finished tasks are not
// here — their conversations are in 历史会话 instead — except one whose
// conversation was never saved at all (cancelled mid its first round,
// before the first save), which would be invisible in both lists; it
// stays here until a turn saves a session or the task goes away.
func (a *app) filteredTasks() []TaskSummary {
	return a.currentLists().filteredTasks(strings.ToLower(strings.TrimSpace(a.query.Get())))
}

func (a *app) currentLists() projectLists {
	return projectLists{a.tasks.Get(), a.sessions.Get()}
}

func (l projectLists) filteredTasks(q string) []TaskSummary {
	saved := map[int64]bool{}
	for _, x := range l.sessions {
		if x.Task != nil {
			saved[*x.Task] = true
		}
	}
	var out []TaskSummary
	for _, t := range l.tasks {
		if !taskActive(t) && saved[t.ID] {
			continue
		}
		if q != "" &&
			!strings.Contains(strings.ToLower(t.Title), q) &&
			!strings.Contains(strings.ToLower(t.Agent), q) &&
			!strings.Contains(strings.ToLower(t.Model), q) {
			continue
		}
		out = append(out, t)
	}
	slices.SortStableFunc(out, func(a, b TaskSummary) int {
		return cmp.Compare(b.Created, a.Created)
	})
	return out
}

// filteredSessions is the sidebar's 历史会话 list: the saved
// conversations, most recently updated first, narrowed by the search.
// A session a running task holds is that task's and lists under 任务;
// the ones finished tasks hold — and the ones no task holds — are
// history, as the CLI's /resume lists them.
func (a *app) filteredSessions() []SessionSummary {
	return a.historySessions(strings.ToLower(strings.TrimSpace(a.query.Get())))
}

func (a *app) historySessions(q string) []SessionSummary {
	return a.currentLists().historySessions(q)
}

func (l projectLists) historySessions(q string) []SessionSummary {
	running := map[int64]bool{}
	for _, t := range l.tasks {
		if taskActive(t) {
			running[t.ID] = true
		}
	}
	var out []SessionSummary
	for _, x := range l.sessions {
		if x.Task != nil && running[*x.Task] {
			continue
		}
		if q != "" &&
			!strings.Contains(strings.ToLower(x.Title), q) &&
			!strings.Contains(strings.ToLower(x.Model), q) {
			continue
		}
		out = append(out, x)
	}
	slices.SortStableFunc(out, func(a, b SessionSummary) int {
		return cmp.Compare(b.Updated, a.Updated)
	})
	return out
}
