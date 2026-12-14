package main

import (
	"encoding/json"
	"fmt"
	"path/filepath"
	"strings"
	"time"
)

var statusLabels = map[string]string{
	"idle":      "空闲",
	"running":   "运行中",
	"waiting":   "等待",
	"error":     "出错",
	"cancelled": "已取消",
}

func statusLabel(status string) string {
	if label, ok := statusLabels[status]; ok {
		return label
	}
	if status == "" {
		return "空闲"
	}
	return status
}

func statusColorName(status string) string {
	switch status {
	case "running":
		return "accent"
	case "waiting":
		return "warning"
	case "error":
		return "danger"
	case "cancelled":
		return "muted"
	}
	return "muted"
}

func relativeTime(unix int64) string {
	if unix <= 0 {
		return ""
	}
	t := time.Unix(unix, 0)
	d := time.Since(t)
	switch {
	case d < time.Minute:
		return "刚刚"
	case d < time.Hour:
		return fmt.Sprintf("%d 分钟前", int(d/time.Minute))
	case d < 24*time.Hour:
		return fmt.Sprintf("%d 小时前", int(d/time.Hour))
	case d < 7*24*time.Hour:
		return fmt.Sprintf("%d 天前", int(d/(24*time.Hour)))
	}
	return t.Format("2006-01-02")
}

// dateBucket names the group a session's timestamp falls into in the
// sidebar's 历史会话 list, as the desktop chat apps group their history.
func dateBucket(unix int64) string {
	if unix <= 0 {
		return "更早"
	}
	t := time.Unix(unix, 0)
	now := time.Now()
	today := time.Date(now.Year(), now.Month(), now.Day(), 0, 0, 0, 0, now.Location())
	if !t.Before(today) {
		return "今天"
	}
	if !t.Before(today.AddDate(0, 0, -1)) {
		return "昨天"
	}
	if t.After(today.AddDate(0, 0, -7)) {
		return "近 7 天"
	}
	return "更早"
}

// sessionGroup is one date group of the sidebar's history: a label
// (今天, 昨天, 近 7 天, 更早) and its sessions, newest first.
type sessionGroup struct {
	Label string
	Items []SessionSummary
}

// groupSessionsByDate splits an already-sorted session list into its date
// groups, in the order the sessions come.
func groupSessionsByDate(list []SessionSummary) []sessionGroup {
	var out []sessionGroup
	for _, x := range list {
		b := dateBucket(x.Updated)
		if len(out) == 0 || out[len(out)-1].Label != b {
			out = append(out, sessionGroup{Label: b})
		}
		g := &out[len(out)-1]
		g.Items = append(g.Items, x)
	}
	return out
}

// sessionGroupsEqual compares the groups by label and session ids, so the
// sidebar redraws only when a session comes, goes or moves groups.
func sessionGroupsEqual(a, b []sessionGroup) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i].Label != b[i].Label || len(a[i].Items) != len(b[i].Items) {
			return false
		}
		for j := range a[i].Items {
			if a[i].Items[j].ID != b[i].Items[j].ID {
				return false
			}
		}
	}
	return true
}

func prettyJSON(v any) string {
	if v == nil {
		return ""
	}
	b, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		return fmt.Sprint(v)
	}
	return string(b)
}

func oneLine(v any) string {
	if v == nil {
		return ""
	}
	if s, ok := v.(string); ok {
		return truncate(strings.Join(strings.Fields(s), " "), 160)
	}
	b, err := json.Marshal(v)
	if err != nil {
		return truncate(strings.Join(strings.Fields(fmt.Sprint(v)), " "), 160)
	}
	return truncate(strings.Join(strings.Fields(string(b)), " "), 160)
}

func summarizeTool(name string, input any) string {
	m, ok := input.(map[string]any)
	if ok {
		switch name {
		case "bash":
			if command, ok := m["command"].(string); ok {
				line := firstLine(command)
				if truthy(m["run_in_background"]) {
					line += "  (后台)"
				}
				return truncate(line, 200)
			}
		case "read", "write", "edit":
			if path, ok := m["path"].(string); ok {
				return path
			}
		case "grep":
			if pattern, ok := m["pattern"].(string); ok {
				if path, ok := m["path"].(string); ok && path != "" {
					return pattern + "  in " + path
				}
				return pattern
			}
		case "code":
			if description, ok := m["description"].(string); ok && description != "" {
				return description
			}
			if code, ok := m["code"].(string); ok {
				return truncate(firstLine(code), 200)
			}
		case "todo":
			if todos, ok := m["todos"].([]any); ok {
				done := 0
				for _, t := range todos {
					if item, ok := t.(map[string]any); ok && item["status"] == "completed" {
						done++
					}
				}
				return fmt.Sprintf("%d/%d 完成", done, len(todos))
			}
		case "ask_user_question":
			if question, ok := m["question"].(string); ok {
				return truncate(question, 200)
			}
		}
	}
	return oneLine(input)
}

func formatToolContent(v any) string {
	if v == nil {
		return "(空)"
	}
	if s, ok := v.(string); ok {
		if s == "" {
			return "(空)"
		}
		return truncate(s, 8000)
	}
	return truncate(prettyJSON(v), 8000)
}

func firstLine(s string) string {
	if i := strings.IndexByte(s, '\n'); i >= 0 {
		return s[:i]
	}
	return s
}

func truncate(s string, max int) string {
	r := []rune(s)
	if len(r) <= max {
		return s
	}
	return string(r[:max]) + "\n…（已截断）"
}

func truthy(v any) bool {
	switch x := v.(type) {
	case bool:
		return x
	case string:
		return x != "" && x != "false"
	case nil:
		return false
	}
	return true
}

func workspaceName(path string) string {
	if path == "" {
		return ""
	}
	return filepath.Base(path)
}

func asString(v any) string {
	switch x := v.(type) {
	case string:
		return x
	case nil:
		return ""
	}
	return oneLine(v)
}

func asInt64(v any) int64 {
	switch x := v.(type) {
	case json.Number:
		n, _ := x.Int64()
		return n
	case float64:
		return int64(x)
	case int64:
		return x
	case int:
		return int64(x)
	}
	return 0
}

func asBool(v any) bool {
	b, _ := v.(bool)
	return b
}

func asMap(v any) map[string]any {
	m, _ := v.(map[string]any)
	return m
}

func asSlice(v any) []any {
	s, _ := v.([]any)
	return s
}
