package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
)

// TaskSummary is what the harness web API says about a task.
type TaskSummary struct {
	ID                   int64             `json:"id"`
	EventSeq             int64             `json:"event_seq"`
	PendingPermissions   int               `json:"pending_permissions"`
	PendingQuestions     int               `json:"pending_questions"`
	PendingPermissionIDs []int64           `json:"pending_permission_ids"`
	PendingQuestionIDs   []int64           `json:"pending_question_ids"`
	Title                string            `json:"title"`
	Agent                string            `json:"agent"`
	Model                string            `json:"model"`
	Effort               string            `json:"effort"`
	SubagentModel        string            `json:"subagent_model"`
	Status               string            `json:"status"`
	Turns                int               `json:"turns"`
	Created              int64             `json:"created"`
	Started              int64             `json:"started"`
	Elapsed              int64             `json:"elapsed"`
	Active               bool              `json:"active"`
	PendingTasks         int               `json:"pending_tasks"`
	PermissionMode       string            `json:"permission_mode"`
	SessionID            string            `json:"session_id"`
	Worktree             *SubagentWorktree `json:"worktree"`
	Context              ContextUsage      `json:"context"`
}

// ContextUsage is how full a task's context window is, as the server counts
// it: tokens the next request would carry and the window's size.
type ContextUsage struct {
	UsedTokens        int64 `json:"used_tokens"`
	ContextWindowSize int64 `json:"context_window_size"`
	UsedPercentage    int   `json:"used_percentage"`
}

// SessionSummary is a saved conversation the harness can resume, listed the
// way the CLI's `/resume` lists it.
type SessionSummary struct {
	ID       string `json:"id"`
	Title    string `json:"title"`
	Model    string `json:"model"`
	Messages int    `json:"messages"`
	Created  int64  `json:"created"`
	Updated  int64  `json:"updated"`
	Elapsed  int64  `json:"elapsed"`
	CWD      string `json:"cwd"`
	Task     *int64 `json:"task"`
}

// apiImage is a pasted image on its way to the server, as the CLI pastes
// one with Ctrl+V: the number its `[Image #n]` placeholder in the prompt
// carries, the image's media type, and its bytes base64-encoded.
type apiImage struct {
	N         int    `json:"n"`
	MediaType string `json:"media_type"`
	Data      string `json:"data"`
}

// Info is the harness server's view of itself: where it runs, what
// configuration it loaded and why a model may be missing, and what the
// server knows about agents, skills, MCP servers and plugins.
type Info struct {
	CWD    string `json:"cwd"`
	Config struct {
		Path     string         `json:"path"`
		Text     string         `json:"text"`
		Error    string         `json:"error"`
		Active   *ActiveConfig  `json:"active"`
		DeepSeek *DeepSeekState `json:"deepseek"`
	} `json:"config"`
	Agents  []AgentInfo     `json:"agents"`
	Skills  []SkillInfo     `json:"skills"`
	MCP     []any           `json:"mcp"`
	Plugins json.RawMessage `json:"plugins"`
}

// DeepSeekState is the key the DeepSeek web tools run with, as the server
// has it: masked, and whether it came from the settings file or the
// environment. It is none of the model's providers.
type DeepSeekState struct {
	APIKey string `json:"api_key"`
	Source string `json:"source"`
}

// AgentInfo is a subagent type the server can dispatch to.
type AgentInfo struct {
	Name        string   `json:"name"`
	Description string   `json:"description"`
	Permission  string   `json:"permission"`
	Tools       []string `json:"tools"`
	Model       string   `json:"model"`
	Source      string   `json:"source"`
}

// SkillInfo is a user-invocable skill.
type SkillInfo struct {
	Name        string `json:"name"`
	Description string `json:"description"`
	Dir         string `json:"dir"`
}

// ActiveConfig is the configuration the server runs with: the models a
// task can be given and where they come from.
type ActiveConfig struct {
	DefaultModel  string          `json:"default_model"`
	SubagentModel string          `json:"subagent_model"`
	AdvisorModel  string          `json:"advisor_model"`
	Effort        string          `json:"effort"`
	Providers     []ProviderInfo  `json:"providers"`
	Models        []string        `json:"models"`
	Multimodal    map[string]bool `json:"multimodal"`
}

type ProviderInfo struct {
	Name     string   `json:"name"`
	Protocol string   `json:"protocol"`
	BaseURL  string   `json:"base_url"`
	APIKey   string   `json:"api_key"`
	Models   []string `json:"models"`
}

// ToolInfo is one tool the server exposes, as `/tools` lists it.
type ToolInfo struct {
	Name        string          `json:"name"`
	Description string          `json:"description"`
	Schema      json.RawMessage `json:"schema"`
	ReadOnly    bool            `json:"read_only"`
}

// SubagentSnapshot is what the harness says about one subagent of a task.
type SubagentSnapshot struct {
	ID          string            `json:"id"`
	AgentType   string            `json:"agent_type"`
	Description string            `json:"description"`
	Label       string            `json:"label"`
	Model       string            `json:"model"`
	Status      string            `json:"status"`
	Background  bool              `json:"background"`
	ToolCalls   int               `json:"tool_calls"`
	LastCall    *string           `json:"last_call"`
	Seconds     int64             `json:"seconds"`
	Worktree    *SubagentWorktree `json:"worktree"`
}

// SubagentWorktree is where an isolated subagent's changes live: the git
// worktree it works in, on a branch of its own.
type SubagentWorktree struct {
	Branch string `json:"branch"`
	Dir    string `json:"dir"`
	Exists bool   `json:"exists"`
}

// Checkpoint is a prompt a conversation can be rewound back to.
type Checkpoint struct {
	Message int    `json:"message"`
	Prompt  string `json:"prompt"`
	Time    int64  `json:"time"`
	Files   int    `json:"files"`
}

// apiError is a reply from the harness server that was not a success.
type apiError struct {
	Status  int
	Message string
}

func (e *apiError) Error() string {
	if e.Message != "" {
		return e.Message
	}
	return fmt.Sprintf("harness: HTTP %d", e.Status)
}

// client talks to a harness web server.
type client struct {
	baseURL string
	token   string
	http    *http.Client
}

func newClient(baseURL, token string) *client {
	return &client{
		baseURL: strings.TrimRight(baseURL, "/"),
		token:   token,
		http:    &http.Client{},
	}
}

func (c *client) do(ctx context.Context, method, path string, body, out any) error {
	var r io.Reader
	if body != nil {
		b, err := json.Marshal(body)
		if err != nil {
			return err
		}
		r = bytes.NewReader(b)
	}
	req, err := http.NewRequestWithContext(ctx, method, c.baseURL+path, r)
	if err != nil {
		return err
	}
	req.Header.Set("Authorization", "Bearer "+c.token)
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if method != http.MethodGet {
		req.Header.Set("X-Harness", "1")
	}
	resp, err := c.http.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 400 {
		return readAPIError(resp)
	}
	if out == nil {
		_, _ = io.Copy(io.Discard, resp.Body)
		return nil
	}
	if err := json.NewDecoder(resp.Body).Decode(out); err != nil {
		return fmt.Errorf("reading the reply: %w", err)
	}
	return nil
}

func readAPIError(resp *http.Response) error {
	raw, _ := io.ReadAll(io.LimitReader(resp.Body, 8<<10))
	var payload struct {
		Error any `json:"error"`
	}
	message := ""
	if json.Unmarshal(raw, &payload) == nil && payload.Error != nil {
		if s, ok := payload.Error.(string); ok {
			message = s
		}
	}
	if message == "" {
		message = strings.TrimSpace(string(raw))
	}
	if message == "" {
		message = resp.Status
	}
	return &apiError{Status: resp.StatusCode, Message: message}
}

func (c *client) info(ctx context.Context) (*Info, error) {
	var out Info
	if err := c.do(ctx, http.MethodGet, "/api/info", nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *client) listTasks(ctx context.Context) ([]TaskSummary, error) {
	var out []TaskSummary
	if err := c.do(ctx, http.MethodGet, "/api/tasks", nil, &out); err != nil {
		return nil, err
	}
	return out, nil
}

func (c *client) getTask(ctx context.Context, id int64) (*TaskSummary, error) {
	var out TaskSummary
	if err := c.do(ctx, http.MethodGet, fmt.Sprintf("/api/tasks/%d", id), nil, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *client) listSessions(ctx context.Context) ([]SessionSummary, error) {
	var out []SessionSummary
	if err := c.do(ctx, http.MethodGet, "/api/sessions", nil, &out); err != nil {
		return nil, err
	}
	return out, nil
}

// deleteSession removes a saved conversation's file.
func (c *client) deleteSession(ctx context.Context, id string) error {
	return c.do(ctx, http.MethodDelete, "/api/sessions/"+url.PathEscape(id), nil, nil)
}

func (c *client) createTask(ctx context.Context, prompt, model, effort, subagentModel string, images []apiImage, worktree bool) (*TaskSummary, error) {
	var out TaskSummary
	body := map[string]any{"prompt": prompt}
	if model != "" {
		body["model"] = model
	}
	if effort != "" {
		body["effort"] = effort
	}
	if subagentModel != "" {
		body["subagent_model"] = subagentModel
	}
	if len(images) > 0 {
		body["images"] = images
	}
	if worktree {
		body["worktree"] = true
	}
	if err := c.do(ctx, http.MethodPost, "/api/tasks", body, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *client) sendMessage(ctx context.Context, id int64, prompt string, images []apiImage) (*TaskSummary, error) {
	var out TaskSummary
	body := map[string]any{"prompt": prompt}
	if len(images) > 0 {
		body["images"] = images
	}
	if err := c.do(ctx, http.MethodPost, fmt.Sprintf("/api/tasks/%d/messages", id), body, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *client) cancelTask(ctx context.Context, id int64) error {
	return c.do(ctx, http.MethodPost, fmt.Sprintf("/api/tasks/%d/cancel", id), map[string]any{}, nil)
}

// deleteTask removes a task; its saved conversation goes with it, once the
// cancelled turn has let go of the agent.
func (c *client) deleteTask(ctx context.Context, id int64) error {
	return c.do(ctx, http.MethodDelete, fmt.Sprintf("/api/tasks/%d", id), nil, nil)
}

// setModel switches the model a task runs with; the server refuses while
// the task runs.
func (c *client) setModel(ctx context.Context, id int64, model string) (*TaskSummary, error) {
	var out TaskSummary
	body := map[string]any{"model": model}
	if err := c.do(ctx, http.MethodPost, fmt.Sprintf("/api/tasks/%d/model", id), body, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// setEffort overrides the task's reasoning effort for the session; an empty
// effort restores the configured one, as `/effort auto` does.
func (c *client) setEffort(ctx context.Context, id int64, effort string) (*TaskSummary, error) {
	var out TaskSummary
	body := map[string]any{"effort": effort}
	if effort == "" {
		body["effort"] = nil
	}
	if err := c.do(ctx, http.MethodPost, fmt.Sprintf("/api/tasks/%d/effort", id), body, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// setSubagentModel chooses the subagent model for the task's session; an
// empty model makes subagents follow the main model.
func (c *client) setSubagentModel(ctx context.Context, id int64, model string) (*TaskSummary, error) {
	var out TaskSummary
	body := map[string]any{"model": model}
	if model == "" {
		body["model"] = nil
	}
	if err := c.do(ctx, http.MethodPost, fmt.Sprintf("/api/tasks/%d/subagent-model", id), body, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// saveConfig writes the settings file and reloads the server's providers;
// the reply carries the new info and how many running tasks kept the old
// configuration.
func (c *client) saveConfig(ctx context.Context, text string) (*saveConfigReply, error) {
	var out saveConfigReply
	body := map[string]any{"text": text}
	if err := c.do(ctx, http.MethodPost, "/api/config", body, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

type saveConfigReply struct {
	Info                   Info `json:"info"`
	RunningTasksKeptOldCfg int  `json:"running_tasks_kept_old_config"`
}

// listTools are the tools the server exposes, as `/tools` lists them.
func (c *client) listTools(ctx context.Context) ([]ToolInfo, error) {
	var out []ToolInfo
	if err := c.do(ctx, http.MethodGet, "/api/tools", nil, &out); err != nil {
		return nil, err
	}
	return out, nil
}

// setMode switches the permission mode a task grants tools under.
func (c *client) setMode(ctx context.Context, id int64, mode string) (*TaskSummary, error) {
	var out TaskSummary
	body := map[string]any{"mode": mode}
	if err := c.do(ctx, http.MethodPost, fmt.Sprintf("/api/tasks/%d/mode", id), body, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *client) listSubagents(ctx context.Context, id int64) ([]SubagentSnapshot, error) {
	var out []SubagentSnapshot
	if err := c.do(ctx, http.MethodGet, fmt.Sprintf("/api/tasks/%d/subagents", id), nil, &out); err != nil {
		return nil, err
	}
	return out, nil
}

func (c *client) stopSubagent(ctx context.Context, id int64, agentID string) error {
	return c.do(ctx, http.MethodPost,
		fmt.Sprintf("/api/tasks/%d/subagents/%s/stop", id, url.PathEscape(agentID)), map[string]any{}, nil)
}

// listCheckpoints are the prompts a conversation can go back to, newest
// first; the server refuses while the task runs.
func (c *client) listCheckpoints(ctx context.Context, id int64) ([]Checkpoint, error) {
	var out []Checkpoint
	if err := c.do(ctx, http.MethodGet, fmt.Sprintf("/api/tasks/%d/checkpoints", id), nil, &out); err != nil {
		return nil, err
	}
	return out, nil
}

// rewind restores a task to before a checkpoint's prompt, its files with
// code and the conversation with conversation.
func (c *client) rewind(ctx context.Context, id int64, message int, code, conversation bool) error {
	body := map[string]any{"message": message, "code": code, "conversation": conversation}
	return c.do(ctx, http.MethodPost, fmt.Sprintf("/api/tasks/%d/rewind", id), body, nil)
}

func (c *client) resumeSession(ctx context.Context, id string) (*TaskSummary, error) {
	var out TaskSummary
	escaped := url.PathEscape(id)
	if err := c.do(ctx, http.MethodPost, "/api/sessions/"+escaped+"/resume", map[string]any{}, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// forkTask copies a task's conversation into a new idle task.
func (c *client) forkTask(ctx context.Context, id int64) (*TaskSummary, error) {
	var out TaskSummary
	if err := c.do(ctx, http.MethodPost, fmt.Sprintf("/api/tasks/%d/fork", id), map[string]any{}, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// forkSession copies a saved conversation into a new idle task.
func (c *client) forkSession(ctx context.Context, id string) (*TaskSummary, error) {
	var out TaskSummary
	if err := c.do(ctx, http.MethodPost, "/api/sessions/"+url.PathEscape(id)+"/fork", map[string]any{}, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (c *client) answerPermission(ctx context.Context, taskID, questionID int64, answer, message string) error {
	body := map[string]any{"answer": answer}
	if message != "" {
		body["message"] = message
	}
	return c.do(ctx, http.MethodPost,
		fmt.Sprintf("/api/tasks/%d/permissions/%d", taskID, questionID), body, nil)
}

func (c *client) answerQuestion(ctx context.Context, taskID, questionID int64, body map[string]any) error {
	return c.do(ctx, http.MethodPost,
		fmt.Sprintf("/api/tasks/%d/questions/%d", taskID, questionID), body, nil)
}

// events streams a task's events from after, one call at a time: an
// event's sequence and its JSON are given to fn. It returns when the
// stream ends, with the error that ended it, if any.
func (c *client) events(ctx context.Context, taskID, after int64, fn func(seq int64, data []byte)) error {
	return c.streamEvents(ctx, taskID, after, true, fn)
}

func (c *client) eventsAfter(ctx context.Context, taskID, after int64, fn func(seq int64, data []byte)) error {
	return c.streamEvents(ctx, taskID, after, false, fn)
}

func (c *client) streamEvents(ctx context.Context, taskID, after int64, includeThinking bool, fn func(seq int64, data []byte)) error {
	path := fmt.Sprintf("/api/tasks/%d/events", taskID)
	if after >= 0 {
		path += "?after=" + strconv.FormatInt(after, 10)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, c.baseURL+path, nil)
	if err != nil {
		return err
	}
	req.Header.Set("Authorization", "Bearer "+c.token)
	req.Header.Set("Accept", "text/event-stream")
	if includeThinking {
		req.Header.Set("X-Harness-Thinking", "1")
	}
	resp, err := c.http.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return readAPIError(resp)
	}
	return scanSSE(resp.Body, fn)
}

func isFatal(err error) bool {
	apiErr, ok := err.(*apiError)
	if !ok {
		return false
	}
	switch apiErr.Status {
	case http.StatusUnauthorized, http.StatusForbidden, http.StatusNotFound:
		return true
	}
	return false
}
