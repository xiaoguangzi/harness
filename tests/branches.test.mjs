import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { test } from "node:test"
import { desktop, request } from "./support/desktop.mjs"

test("Composer branch menu → local branches, switching, Git's refusal and nothing outside a repository", { timeout: 90000 }, async t => {
  const { home, start } = await desktop(t, "branches")
  const repo = join(home, "repo")
  const plain = join(home, "plain")
  await Promise.all([repo, plain].map(path => mkdir(path)))
  const git = (...args) => execFileSync("git",
    ["-C", repo, "-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", ...args], { encoding: "utf8" }).trim()
  const head = () => git("rev-parse", "--abbrev-ref", "HEAD")
  const notes = () => readFile(join(repo, "notes.txt"), "utf8")
  git("init", "-q", "-b", "main")
  await writeFile(join(repo, "notes.txt"), "on main\n")
  await writeFile(join(repo, "only-main.txt"), "main only\n")
  git("add", "."); git("commit", "-q", "-m", "start")
  git("branch", "alpha")
  git("branch", "feature")
  git("switch", "-q", "feature")
  await writeFile(join(repo, "notes.txt"), "on feature\n")
  // feature changes notes.txt and drops only-main.txt.
  git("rm", "-q", "only-main.txt")
  git("commit", "-q", "-am", "feature work")
  git("switch", "-q", "main")
  // main tracks a remote branch; alpha is checked out in another worktree.
  execFileSync("git", ["init", "-q", "--bare", join(home, "origin.git")])
  git("remote", "add", "origin", join(home, "origin.git"))
  git("push", "-q", "-u", "origin", "main")
  git("worktree", "add", "-q", join(home, "linked"), "alpha")
  let { app, page } = await start(plain)
  const settled = () => page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))))
  const findPage = async name => {
    const deadline = Date.now() + 8000
    while (Date.now() < deadline) {
      for (const candidate of app.windows()) {
        if (candidate.isClosed()) continue
        const label = await candidate.locator(".current-project").innerText({ timeout: 500 }).catch(() => "")
        if (label.trim() === name) return candidate
      }
      await new Promise(resolve => setTimeout(resolve, 100))
    }
    throw new Error("找不到项目页面 " + name)
  }
  try {
    await page.getByText("今天想完成什么？", { exact: true }).waitFor()
    await page.locator(".current-project").getByText("plain", { exact: true }).waitFor()
    // Outside a repository there is no branch to show or to switch to.
    assert.deepEqual((await request(page, "/desktop/branch")).body, { branch: null, sha: null, dirty: false })
    assert.equal((await request(page, "/desktop/branches")).status, 400)
    await settled()
    await page.locator(".context-more").click()
    assert.equal(await page.locator(".context-panel .branch-row").count(), 0)
    await page.keyboard.press("Escape")

    // The repository opens in its own project view in this window.
    await app.evaluate(({ dialog }, path) => {
      dialog.showOpenDialog = async () => ({ canceled: false, filePaths: [path] })
    }, repo)
    await page.getByRole("button", { name: "添加工作区", exact: true }).click()
    page = await findPage("repo")
    const more = () => page.locator(".context-more")
    const menu = () => page.locator(".context-panel")
    const branchRow = () => menu().locator(".branch-row")
    const option = name => menu().locator(".context-branch-option").filter({ has: page.getByText(name, { exact: true }) })
    const openBranches = async () => {
      if (!(await menu().count())) await more().click()
      if (!(await menu().locator(".context-branch-list").count())) await branchRow().click()
      await menu().locator(".context-branch-list").waitFor()
    }
    const branchLabel = async expected => {
      await openBranches()
      if (expected) await menu().locator(".context-value").filter({ hasText: expected }).waitFor()
      const text = await branchRow().locator(".context-value").innerText()
      await page.keyboard.press("Escape")
      await menu().waitFor({ state: "detached" })
      return text
    }
    const pick = async name => {
      await openBranches()
      await option(name).click()
    }
    const tree = name => page.locator(".tree").getByText(name, { exact: true }).first()
    assert.equal(await branchLabel(), "main")
    await openBranches()
    await menu().locator(".context-branch-option").nth(2).waitFor()
    // The checked-out branch comes first, the rest follow by name.
    assert.deepEqual(await menu().locator(".context-branch-option span").allTextContents(), ["main", "alpha", "feature"])
    assert.deepEqual(await menu().locator(".context-branch-option small").allTextContents(), ["跟踪 origin/main", "已在其他 worktree 检出"])
    assert.equal(await option("main").getAttribute("aria-current"), "true")
    assert.equal(await option("main").isDisabled(), true)
    assert.equal(await option("alpha").isDisabled(), true)
    assert.equal(await option("feature").isEnabled(), true)
    assert.deepEqual((await request(page, "/desktop/branches")).body, [
      { name: "main", current: true, upstream: "origin/main" },
      { name: "alpha", current: false, worktree: join(home, "linked") },
      { name: "feature", current: false },
    ])
    await page.keyboard.press("Escape")
    await menu().waitFor({ state: "detached" })

    // Switching moves the checkout, and the files with it.
    await openBranches()
    await option("feature").click()
    await menu().waitFor({ state: "detached" })
    await page.getByRole("status").getByText("已切换到 feature", { exact: true }).waitFor()
    assert.equal(head(), "feature")
    assert.equal(await notes(), "on feature\n")
    await openBranches()
    await option("main").click()
    await menu().waitFor({ state: "detached" })
    await page.getByRole("status").getByText("已切换到 main", { exact: true }).waitFor()
    assert.equal(head(), "main")

    // An edit that differs on both branches keeps Git from switching: its message
    // stays in the list, and nothing moves.
    await writeFile(join(repo, "notes.txt"), "local edit\n")
    assert.equal(await branchLabel("main*"), "main*")
    await pick("feature")
    await menu().locator("pre.error").filter({ hasText: "would be overwritten" }).waitFor()
    assert.equal(head(), "main")
    assert.equal(await notes(), "local edit\n")
    assert.equal(await menu().locator(".context-branch-option").count(), 3, "the list stays open to choose another branch")
    // Other uncommitted changes come along.
    await writeFile(join(repo, "untracked.txt"), "new\n")
    await writeFile(join(repo, "notes.txt"), "on main\n")
    await option("feature").click()
    await menu().waitFor({ state: "detached" })
    await page.getByRole("status").getByText("已切换到 feature", { exact: true }).waitFor()
    assert.equal(head(), "feature")
    assert.equal(await readFile(join(repo, "untracked.txt"), "utf8"), "new\n")
    assert.equal(await branchLabel("feature*"), "feature*")

    // The request takes the name of a local branch and nothing else.
    for (const branch of ["-b", "notes.txt", "origin/main", "", 42]) {
      assert.equal((await request(page, "/desktop/branch", { branch })).status, 400, String(branch))
    }
    assert.equal(head(), "feature")
    assert.equal(await notes(), "on feature\n", "a refused name changes nothing")
    assert.equal((await request(page, "/desktop/branch", { branch: "main" })).body.branch, "main")
    assert.equal(head(), "main")

    // A detached HEAD is named by its commit, and returns to a branch from the same list.
    git("switch", "-q", "--detach")
    const detached = "(" + git("rev-parse", "--short", "HEAD") + ")*"
    assert.equal(await branchLabel(detached), detached)
    await openBranches()
    assert.equal(await menu().locator(".context-branch-option[aria-current]").count(), 0)
    assert.equal(await option("main").isEnabled(), true)
    await option("main").click()
    await menu().waitFor({ state: "detached" })
    assert.equal(head(), "main")
    assert.equal(await branchLabel("main*"), "main*")

    // The file tree follows the checkout.
    await page.getByRole("button", { name: "工作空间", exact: true }).click()
    await tree("only-main.txt").waitFor()
    await openBranches()
    if (process.env.SCREENSHOT) await page.screenshot({ path: process.env.SCREENSHOT, scale: "css" })
    await option("feature").click()
    await menu().waitFor({ state: "detached" })
    assert.equal(await branchLabel("feature*"), "feature*")
    await tree("only-main.txt").waitFor({ state: "detached" })
    assert.equal(await tree("notes.txt").count(), 1)
  } catch (error) {
    for (const candidate of app.windows()) {
      if (!candidate.isClosed() && candidate.url() === "app://harness/") {
        console.error((await candidate.locator("body").innerText().catch(() => "")).slice(0, 3000))
      }
    }
    throw error
  }
})
