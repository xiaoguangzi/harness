import assert from "node:assert/strict"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { desktop, request, respond, respondToTitle, serve } from "./support/desktop.mjs"

async function body(req) {
  let raw = ""
  for await (const chunk of req) raw += chunk
  return JSON.parse(raw)
}

test("Desktop advisor selection sends only explicit context to an independent provider", { timeout: 45000 }, async t => {
  const { home, start } = await desktop(t, "advisor")
  const main = [], reviews = []
  const reviewer = await serve(t, async (req, res) => {
    reviews.push({ url: req.url, auth: req.headers.authorization, body: await body(req) })
    res.writeHead(200, { "content-type": "text/event-stream" })
    const event = {
      choices: [{ index: 0, delta: { content: "independent opinion" }, finish_reason: "stop" }],
      usage: { prompt_tokens: 41, completion_tokens: 6, prompt_cache_hit_tokens: 13 },
    }
    res.end("data: " + JSON.stringify(event) + "\n\ndata: [DONE]\n\n")
  })
  const primary = await serve(t, async (req, res) => {
    const data = await body(req)
    if (respondToTitle(res, data)) return
    main.push(data)
    if (main.length > 1) return respond(res, main.length === 2 ? "咨询已完成" : "关闭已验证")
    res.writeHead(200, { "content-type": "text/event-stream" })
    const emit = event => res.write("data: " + JSON.stringify(event) + "\n\n")
    emit({ type: "message_start", message: { content: [] } })
    emit({ type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "a1", name: "advisor", input: {} } })
    emit({ type: "content_block_delta", index: 0, delta: { type: "input_json_delta",
      partial_json: JSON.stringify({ question: "review this", context: "only this excerpt" }) } })
    emit({ type: "content_block_stop", index: 0 })
    emit({ type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { input_tokens: 5, output_tokens: 2 } })
    emit({ type: "message_stop" })
    res.end()
  })
  await mkdir(join(home, ".harness"))
  const path = join(home, ".harness/settings.json")
  await writeFile(path, JSON.stringify({
    model: "primary/custom", desktop: { full_access: true },
    providers: {
      primary: { protocol: "anthropic", base_url: primary, api_key: "main-key", models: { custom: {} } },
      review: { protocol: "openai-chat", base_url: reviewer, api_key: "review-key",
        models: { "org/critic": { effort: "low", max_tokens: 3210 } } },
    },
  }))
  const { page } = await start(home)
  const button = name => page.getByRole("button", { name, exact: true })
  async function choose(model) {
    await button("设置").click()
    await button("模型与服务").click()
    await page.getByLabel("顾问模型", { exact: true }).selectOption(model)
    await page.getByText(model ? "顾问模型已更新为 " + model : "已关闭顾问模型", { exact: true }).waitFor()
    assert.equal(JSON.parse(await readFile(path, "utf8")).advisor_model, model || undefined)
    await button("关闭设置").click()
  }
  assert.equal((await request(page, "/api/models/advisor", { model: "review/missing" })).status, 400)
  await choose("review/org/critic")
  await page.locator("textarea").fill("do not forward this private prompt")
  await button("发送").click()
  await page.getByText("咨询已完成", { exact: true }).first().waitFor()
  assert.equal(main[0].tools.filter(t => t.name === "advisor" && !t.type).length, 1)
  assert.doesNotMatch(JSON.stringify(main[0]), /advisor_20260301|<advisor>/)
  assert.equal(reviews.length, 1)
  const review = reviews[0]
  assert.equal(review.url, "/v1/chat/completions")
  assert.equal(review.auth, "Bearer review-key")
  assert.equal(review.body.model, "org/critic")
  assert.equal(review.body.reasoning_effort, "low")
  assert.equal(review.body.max_tokens, 3210)
  assert.equal(review.body.tools, undefined)
  assert.match(JSON.stringify(review.body), /review this[\s\S]*only this excerpt/)
  assert.doesNotMatch(JSON.stringify(review.body), /private prompt|main-key/)
  assert.match(JSON.stringify(main[1].messages), /independent opinion/)
  await choose("")
  await page.locator("textarea").fill("check again")
  await button("发送").click()
  await page.getByText("关闭已验证", { exact: true }).first().waitFor()
  assert.ok(!main.at(-1).tools.some(t => t.name === "advisor"))
  assert.equal(reviews.length, 1)
})
