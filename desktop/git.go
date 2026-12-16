package main

import (
	"context"
	"errors"
	"fmt"
	"os/exec"
	"sort"
	"strings"
	"time"
)

// gitBranch is one local branch of the workspace, as the branch picker
// lists it.
type gitBranch struct {
	Name     string
	Current  bool
	Upstream string
	// Where the branch is checked out in a linked worktree, if it is;
	// git refuses to check out the same branch in two worktrees.
	Worktree string
}

// gitState is what the workspace's checkout says: the branch checked out,
// HEAD's short sha (also when detached), and whether any file differs
// from HEAD.
type gitState struct {
	Branch string
	Sha    string
	Dirty  bool
}

// label is the checkout as the sidebar's chip shows it: the branch's
// name, or the commit's when HEAD is detached; a trailing * marks files
// that differ from it.
func (g gitState) label() string {
	name := g.Branch
	if name == "" || name == "HEAD" {
		if g.Sha == "" {
			return "?"
		}
		name = "(" + g.Sha + ")"
	}
	if g.Dirty {
		name += "*"
	}
	return name
}

// runGit runs git in dir and returns its stdout, with stderr as the
// error's message when it fails.
func runGit(dir string, timeout time.Duration, args ...string) (string, error) {
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	cmd := exec.CommandContext(ctx, "git", append([]string{"-C", dir}, args...)...)
	var stderr strings.Builder
	cmd.Stderr = &stderr
	out, err := cmd.Output()
	if err != nil {
		msg := strings.TrimSpace(stderr.String())
		if msg == "" {
			msg = err.Error()
		}
		return "", errors.New(msg)
	}
	return string(out), nil
}

// readGitState reads the workspace's checkout. An error means the
// directory is not a repository (or git itself failed).
func readGitState(dir string) (gitState, error) {
	var g gitState
	out, err := runGit(dir, 10*time.Second, "rev-parse", "--abbrev-ref", "HEAD")
	if err != nil {
		return g, err
	}
	g.Branch = strings.TrimSpace(out)
	// The sha also names a detached HEAD; whether the files differ comes
	// from status. A failure of either alone is not worth an error.
	if out, err := runGit(dir, 10*time.Second, "rev-parse", "--short", "HEAD"); err == nil {
		g.Sha = strings.TrimSpace(out)
	}
	out, err = runGit(dir, 10*time.Second, "status", "--porcelain")
	if err != nil {
		return g, err
	}
	g.Dirty = strings.TrimSpace(out) != ""
	return g, nil
}

// listGitBranches lists the workspace's local branches: the checked-out
// one first, then the rest alphabetically. Upstream is "" for a branch
// without one.
func listGitBranches(dir string) ([]gitBranch, error) {
	out, err := runGit(dir, 10*time.Second, "for-each-ref", "refs/heads", "--format=%(refname:short)\t%(HEAD)\t%(upstream:short)")
	if err != nil {
		return nil, err
	}
	var branches []gitBranch
	for _, line := range strings.Split(strings.TrimRight(out, "\n"), "\n") {
		name, rest, _ := strings.Cut(line, "\t")
		if name == "" {
			continue
		}
		head, upstream, _ := strings.Cut(rest, "\t")
		branches = append(branches, gitBranch{Name: name, Current: head == "*", Upstream: upstream})
	}
	sort.SliceStable(branches, func(i, j int) bool {
		if branches[i].Current != branches[j].Current {
			return branches[i].Current
		}
		return branches[i].Name < branches[j].Name
	})
	if out, err := runGit(dir, 10*time.Second, "worktree", "list", "--porcelain"); err == nil {
		paths := map[string]string{}
		path := ""
		for _, line := range strings.Split(out, "\n") {
			switch {
			case strings.HasPrefix(line, "worktree "):
				path = strings.TrimPrefix(line, "worktree ")
			case strings.HasPrefix(line, "branch refs/heads/"):
				paths[strings.TrimPrefix(line, "branch refs/heads/")] = path
			}
		}
		for i := range branches {
			if branches[i].Current {
				continue
			}
			branches[i].Worktree = paths[branches[i].Name]
		}
	}
	return branches, nil
}

// checkoutGitBranch checks out branch in dir, returning git's own error
// (a dirty tree refusing to move, say) when it fails.
func checkoutGitBranch(dir, branch string) error {
	if strings.HasPrefix(branch, "-") {
		return fmt.Errorf("branch name %q cannot be checked out", branch)
	}
	_, err := runGit(dir, 30*time.Second, "checkout", "--quiet", branch)
	return err
}

// openBranchPicker lists the workspace's local branches in the generic
// dialog; picking one checks it out. The AI's own checkouts land on
// whatever branch is current then, so this is also where the user sees
// which branch a conversation's changes went to.
func (a *app) openBranchPicker() {
	dir := a.workspace.Peek()
	if dir == "" {
		a.toast("harness 服务尚未就绪")
		return
	}
	a.openList("切换分支", []dialogRow{{Label: "正在读取分支…"}})
	request := a.nextListRowID
	go func() {
		branches, err := listGitBranches(dir)
		var rows []dialogRow
		if err != nil {
			rows = append(rows, dialogRow{Label: "读取分支失败", Detail: err.Error()})
		} else if len(branches) == 0 {
			rows = append(rows, dialogRow{Label: "这个仓库还没有分支", Detail: "先提交一次，AI 的改动才会落在分支上"})
		} else {
			for _, b := range branches {
				detail := ""
				if b.Current {
					detail = "当前分支"
				}
				if b.Upstream != "" {
					if detail != "" {
						detail += " · "
					}
					detail += "跟踪 " + b.Upstream
				}
				worktree := b.Worktree
				if worktree != "" {
					if detail != "" {
						detail += " · "
					}
					detail += "已在 worktree " + truncate(worktree, 48) + " 中检出"
				}
				branch := b.Name
				rows = append(rows, dialogRow{Label: b.Name, Detail: detail, Click: func() {
					if worktree != "" {
						a.toast("这个分支已在 worktree " + worktree + " 中检出，请到那里查看、合并或删除")
						return
					}
					a.checkoutBranch(branch)
				}})
			}
		}
		a.post(func() {
			if a.workspace.Peek() == dir {
				a.finishList(request, rows, nil)
			}
		})
	}()
}

// checkoutBranch checks out branch in the workspace, then refreshes
// what the checkout feeds: the branch chip and the `@` file index.
func (a *app) checkoutBranch(branch string) {
	dir := a.workspace.Peek()
	if dir == "" {
		return
	}
	if cur := a.git.Peek(); cur.Branch == branch {
		a.toast("已经在 " + branch + " 上")
		return
	}
	go func() {
		err := checkoutGitBranch(dir, branch)
		a.post(func() {
			if a.workspace.Peek() != dir {
				return
			}
			if err != nil {
				a.toast("切换分支失败：" + err.Error())
				return
			}
			a.refreshGit()
			a.refreshGitIndex()
			a.toast("已切换到 " + branch)
		})
	}()
}
