package main

import (
	"encoding/json"
	"fmt"
	"strings"
)

// parseMcpImport reads the JSON a user pastes into the MCP import dialog.
// It takes the shapes MCP configs travel in: a {"mcpServers": {...}}
// wrapper, a bare {name: config} map, or — with a name given — a single
// server's config object. Same-named servers in the settings file are
// replaced by the import.
func parseMcpImport(name, text string) (map[string]map[string]any, error) {
	text = strings.TrimSpace(text)
	if text == "" {
		return nil, fmt.Errorf("请粘贴 MCP 服务的 JSON")
	}
	var parsed any
	if err := json.Unmarshal([]byte(text), &parsed); err != nil {
		return nil, fmt.Errorf("JSON 有误：%w", err)
	}
	obj, _ := parsed.(map[string]any)
	if obj == nil {
		return nil, fmt.Errorf("JSON 应该是一个对象")
	}
	if inner, ok := obj["mcpServers"].(map[string]any); ok {
		obj = inner
	}
	// A given name means the paste is one server's config, however its
	// fields look.
	if n := strings.TrimSpace(name); n != "" {
		return map[string]map[string]any{n: obj}, nil
	}
	if len(obj) > 0 {
		allConfigs := true
		for _, v := range obj {
			if _, ok := v.(map[string]any); !ok {
				allConfigs = false
				break
			}
		}
		if allConfigs {
			out := make(map[string]map[string]any, len(obj))
			for n, v := range obj {
				cfg, _ := v.(map[string]any)
				out[n] = cfg
			}
			return out, nil
		}
	}
	return nil, fmt.Errorf("认不出这段 JSON：可以是 {\"mcpServers\": {...}} 或 {服务名: {...}}；粘贴单个服务的配置时，请在上方填写服务名称")
}

// parseMcpForm builds one MCP server's config from the add dialog's fields:
// a stdio server's command with its args and env, or an http server's url
// with its headers. Each textarea line holds one arg, one `KEY=value` env
// pair or one `Key: value` header.
func parseMcpForm(name, kind, command, args, env, url, headers string) (map[string]any, error) {
	if name = strings.TrimSpace(name); name == "" {
		return nil, fmt.Errorf("请填写服务名称")
	}
	cfg := map[string]any{}
	if kind == "http" {
		if url = strings.TrimSpace(url); url == "" {
			return nil, fmt.Errorf("请填写服务 URL")
		}
		cfg["url"] = url
		if hs, err := parsePairs(headers, ":", "Key: value"); err != nil {
			return nil, err
		} else if len(hs) > 0 {
			cfg["headers"] = hs
		}
		return cfg, nil
	}
	if command = strings.TrimSpace(command); command == "" {
		return nil, fmt.Errorf("请填写启动命令")
	}
	cfg["command"] = command
	if as := parseLines(args); len(as) > 0 {
		cfg["args"] = as
	}
	if es, err := parsePairs(env, "=", "KEY=value"); err != nil {
		return nil, err
	} else if len(es) > 0 {
		cfg["env"] = es
	}
	return cfg, nil
}

// parseLines splits a textarea into its non-empty trimmed lines.
func parseLines(text string) []string {
	var out []string
	for _, line := range strings.Split(text, "\n") {
		if line = strings.TrimSpace(line); line != "" {
			out = append(out, line)
		}
	}
	return out
}

// parsePairs splits `key<sep>value` lines into a map; a line without the
// separator or with an empty key is an error, naming the form `hint` shows.
func parsePairs(text, sep, hint string) (map[string]any, error) {
	out := map[string]any{}
	for _, line := range parseLines(text) {
		key, value, ok := strings.Cut(line, sep)
		if !ok || strings.TrimSpace(key) == "" {
			return nil, fmt.Errorf("%q 不是 %s 的形式", line, hint)
		}
		out[strings.TrimSpace(key)] = strings.TrimSpace(value)
	}
	return out, nil
}
