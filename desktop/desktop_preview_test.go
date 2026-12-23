package main

import (
	"image/png"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

// TestDesktopPreview exports fixtures without using a server, real history,
// clipboard, or an already open desktop window.
func TestDesktopPreview(t *testing.T) {
	dir := os.Getenv("HARNESS_DESKTOP_PREVIEW_DIR")
	if dir == "" {
		t.Skip("set HARNESS_DESKTOP_PREVIEW_DIR to an existing output directory")
	}
	a := testApp()
	a.phase.Set("ready")
	a.workspace.Set("/Users/demo/code/payment-service")
	a.modelChoice.Set("anthropic/claude-sonnet-4")
	a.modeChoice.Set("default")
	a.effortChoice.Set("high")
	now := time.Now().Unix()
	a.sessions.Set([]SessionSummary{
		{ID: "review", Title: "检查支付模块的错误处理", Model: "anthropic/claude-sonnet-4", Messages: 10, Updated: now},
		{ID: "docs", Title: "完善本地开发文档", Messages: 5, Updated: now - 86400},
	})

	tt := ui.NewTester(a.view, 1200, 760)
	tt.SetTitleBar(ui.TitleBar{Height: 36, Left: 76, Bottom: 30})
	save := func(name string) {
		t.Helper()
		f, err := os.Create(filepath.Join(dir, name+".png"))
		if err != nil {
			t.Fatal(err)
		}
		defer f.Close()
		if err := png.Encode(f, tt.Image()); err != nil {
			t.Fatal(err)
		}
	}
	save("welcome-light")
	first := a.newProject(a.workspace.Peek())
	second := a.newProject("/Users/demo/code/storefront")
	second.lists.Set(projectLists{sessions: []SessionSummary{
		{ID: "home", Title: "调整首页推荐商品布局", Updated: now},
		{ID: "cart", Title: "修复购物车数量同步", Updated: now - 86400},
		{ID: "mobile", Title: "完善移动端结算页交互", Updated: now - 90000},
		{ID: "i18n", Title: "补充订单详情页的国际化文案和回归测试", Updated: now - 91000},
		{ID: "login", Title: "优化登录流程", Updated: now - 92000},
		{ID: "test", Title: "运行单元测试", Updated: now - 93000},
	}})
	a.setActiveProject(first)
	a.activeProjectKeySig.Set(first.key)
	a.setProjects([]*project{first, second})
	tt.Frame()
	save("projects-light")
	tt.SetDark(true)
	save("projects-dark")
	a.setProjects([]*project{first})
	tt.Frame()
	save("welcome-dark")

	a.selected.Set(1)
	a.status.Set(statusInfo{ID: 1, Title: "检查支付模块的错误处理", Model: "anthropic/claude-sonnet-4", Status: "idle"})
	a.applyEvent(0, map[string]any{"type": "user", "text": "帮我检查支付模块的错误处理，看看哪些失败应该重试。"})
	a.applyEvent(0, map[string]any{"type": "status", "status": "running", "started": now})
	a.applyEvent(0, map[string]any{"type": "request_progress", "phase": "thinking", "received_bytes": 2412, "at": now})
	a.applyEvent(0, map[string]any{"type": "thinking", "text": "**检查重试条件**\n\n核对支付接口的超时设置、状态码和幂等键，确认哪些错误可以安全重试。"})
	tt.Frame()
	save("thinking-dark")
	a.applyEvent(0, map[string]any{"type": "text", "text": "我先看请求入口和重试策略，再核对相关测试。"})
	for _, tool := range []string{"read", "read", "grep", "bash"} {
		a.applyEvent(0, map[string]any{"type": "tool_call", "name": tool, "input": map[string]any{"path": "src/payment.rs"}})
		a.applyEvent(0, map[string]any{"type": "tool_result", "name": tool, "content": "ok"})
	}
	a.applyEvent(0, map[string]any{"type": "text", "text": "### 建议只重试临时错误\n\n- **可重试**：连接超时、网关返回 503。\n- **不应重试**：参数校验失败、余额不足、订单状态冲突。\n\n重试前请复用同一个幂等键，避免重复扣款。"})
	a.applyEvent(0, map[string]any{"type": "text_end"})
	a.applyEvent(0, map[string]any{"type": "done", "elapsed_seconds": 309})
	tt.Advance(time.Second)
	save("chat-dark")
	darkChat := imageBlock(t, tt.Image(), "image/png")
	tt.SetDark(false)
	save("chat-light")
	if err := tt.Click("展开或收起处理过程"); err != nil {
		t.Fatal(err)
	}
	tt.Advance(time.Second)
	save("turn-open-light")
	if err := tt.Click("展开或收起处理过程"); err != nil {
		t.Fatal(err)
	}
	tt.Advance(time.Second)
	chat := imageBlock(t, tt.Image(), "image/png")
	if err := tt.Focus("消息输入框"); err != nil {
		t.Fatal(err)
	}
	tt.Type("/c")
	tt.Key(0, ui.KeyDown)
	save("slash-compact")
	a.draft.Set("")
	tt.Frame()
	reviewFixture(a)
	tt.Frame()
	if err := tt.Click("审阅文件改动"); err != nil {
		t.Fatal(err)
	}
	save("review-light")
	if err := tt.Click("左右对照"); err != nil {
		t.Fatal(err)
	}
	tt.SetDark(true)
	save("review-dark")
	tt.Key(0, ui.KeyEscape)
	a.onToolCall(map[string]any{"name": "chrome_screenshot"})
	a.onToolResult(map[string]any{"name": "chrome_screenshot", "images": []any{chat, darkChat}})
	awaitPreview(t, tt, "1200 × 760", 2)
	save("thumbnails-dark")
	if err := tt.Click("预览图片 1"); err != nil {
		t.Fatal(err)
	}
	awaitPreview(t, tt, "1200 × 760", 3)
	save("gallery-dark")
	tt.Key(0, ui.KeyEscape)
	a.resetTranscript()
	tt.Frame()
	a.applyEvent(0, map[string]any{"type": "status", "status": "running"})
	a.applyEvent(0, map[string]any{"type": "user", "text": "用 Rust 举例，哪些请求可以重试？"})
	a.applyEvent(0, map[string]any{"type": "text", "text": "### 只重试临时故障\n\n已确认请求具备幂等性时，可以用 `matches!` 判断响应码：\n\n```rust\nfn should_retry(status: u16) -> bool {\n    matches!(status, 502 | 503 | 504)\n}"})
	tt.Advance(time.Second)
	save("stream-dark")
	a.applyEvent(0, map[string]any{"type": "text", "text": "\n```\n\n| 响应 | 建议 |\n| --- | --- |\n| 400 参数错误 | 修正请求后重新提交 |\n| 503 服务不可用 | 退避后重试 |\n| 504 网关超时 | 使用原幂等键查询结果 |"})
	a.applyEvent(0, map[string]any{"type": "done"})
	tt.Advance(time.Second)
	save("markdown-dark")
	tt.SetDark(false)
	save("markdown-light")
	if err := tt.Click("放大代码"); err != nil {
		t.Fatal(err)
	}
	save("code-reader")
	tt.Key(0, ui.KeyEscape)
	a.applyEvent(0, map[string]any{"type": "status", "status": "running"})
	a.applyEvent(0, map[string]any{"type": "permission", "id": 2, "tool": "bash", "input": map[string]any{"command": "cargo test"}})
	tt.Advance(time.Second)
	save("progress-light")
}
