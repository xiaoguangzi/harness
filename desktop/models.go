package main

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"strings"
)

// anthropicVersion is the API version the Anthropic protocol requires on
// its requests, as src/llm/anthropic.rs sends it.
const anthropicVersion = "2023-06-01"

// expandEnv expands ${VAR} and ${VAR:-default}, as the settings file's
// base URLs and API keys may hold them; unset variables become "". The
// same expansion src/util.rs' expand_env does.
func expandEnv(s string) string {
	var out strings.Builder
	rest := s
	for {
		start := strings.Index(rest, "${")
		if start < 0 {
			break
		}
		out.WriteString(rest[:start])
		after := rest[start+2:]
		end := strings.Index(after, "}")
		if end < 0 {
			out.WriteString(rest[start:])
			return out.String()
		}
		expr := after[:end]
		value := ""
		if name, def, found := strings.Cut(expr, ":-"); found {
			value = def
			if v := os.Getenv(name); v != "" {
				value = v
			}
		} else if v := os.Getenv(expr); v != "" {
			value = v
		}
		out.WriteString(value)
		rest = after[end+1:]
	}
	out.WriteString(rest)
	return out.String()
}

// providerModelsURL is the provider's model list: `{base}/v1/models`, not
// doubling a `/v1` the base URL already ends in, as ProviderConfig::url in
// src/llm/config.rs builds it.
func providerModelsURL(base string) string {
	base = strings.TrimRight(base, "/")
	if strings.HasSuffix(base, "/v1") {
		return base + "/models"
	}
	return base + "/v1/models"
}

// listProviderModels fetches the provider's model ids from its /v1/models,
// page after page where it pages them as the Anthropic API does. The
// protocol picks the authentication, as ProviderConfig::headers does: the
// Anthropic protocol sends the key as x-api-key, the others as bearer.
func listProviderModels(ctx context.Context, protocol, baseURL, apiKey string) ([]string, error) {
	client := &http.Client{}
	var headers [][2]string
	if apiKey != "" {
		if protocol == "anthropic" {
			headers = append(headers, [2]string{"x-api-key", apiKey})
		} else {
			headers = append(headers, [2]string{"authorization", "Bearer " + apiKey})
		}
	}
	if protocol == "anthropic" {
		headers = append(headers, [2]string{"anthropic-version", anthropicVersion})
	}
	var models []string
	var after string
	for {
		endpoint := providerModelsURL(baseURL)
		if protocol == "anthropic" {
			// The official API gives 20 a page unless asked for more.
			query := url.Values{"limit": []string{"1000"}}
			if after != "" {
				query.Set("after_id", after)
			}
			endpoint += "?" + query.Encode()
		}
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint, nil)
		if err != nil {
			return nil, err
		}
		for _, h := range headers {
			req.Header.Set(h[0], h[1])
		}
		resp, err := client.Do(req)
		if err != nil {
			return nil, fmt.Errorf("请求 %s 的模型列表：%w", endpoint, err)
		}
		body, err := io.ReadAll(io.LimitReader(resp.Body, 8<<20))
		resp.Body.Close()
		if err != nil {
			return nil, fmt.Errorf("读取 %s 的模型列表：%w", baseURL, err)
		}
		if resp.StatusCode >= 400 {
			return nil, fmt.Errorf("%s 回答 %s：%s", baseURL, resp.Status, oneLine(body))
		}
		var page struct {
			Data []struct {
				ID string `json:"id"`
			} `json:"data"`
			LastID  string `json:"last_id"`
			HasMore bool   `json:"has_more"`
		}
		if err := json.Unmarshal(body, &page); err != nil {
			return nil, fmt.Errorf("%s 的回答不是 JSON", baseURL)
		}
		if page.Data == nil {
			return nil, fmt.Errorf("%s 的回答里没有模型列表", baseURL)
		}
		for _, model := range page.Data {
			if model.ID != "" {
				models = append(models, model.ID)
			}
		}
		if protocol != "anthropic" || !page.HasMore || len(page.Data) == 0 || page.LastID == "" || page.LastID == after {
			return models, nil
		}
		after = page.LastID
	}
}

// mergeModelLines keeps the models the form already lists and appends the
// fetched ids it does not hold yet, so fetching never drops a model typed
// by hand.
func mergeModelLines(current string, fetched []string) string {
	var lines []string
	seen := map[string]bool{}
	for _, line := range strings.Split(current, "\n") {
		if model := strings.TrimSpace(line); model != "" && !seen[model] {
			seen[model] = true
			lines = append(lines, model)
		}
	}
	for _, model := range fetched {
		if model != "" && !seen[model] {
			seen[model] = true
			lines = append(lines, model)
		}
	}
	return strings.Join(lines, "\n")
}
