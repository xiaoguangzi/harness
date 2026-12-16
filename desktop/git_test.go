package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

// gitRepo makes a temporary repository with one empty commit, for the
// git helpers to run against.
func gitRepo(t *testing.T) string {
	t.Helper()
	dir := t.TempDir()
	run := func(args ...string) {
		cmd := exec.Command("git", append([]string{"-C", dir}, args...)...)
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
	}
	run("init", "-q", "-b", "main")
	run("-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "start")
	return dir
}

// TestReadGitState checks what the sidebar's chip is fed: the branch,
// HEAD's sha, and whether files differ from it.
func TestReadGitState(t *testing.T) {
	dir := gitRepo(t)
	g, err := readGitState(dir)
	if err != nil {
		t.Fatalf("readGitState: %v", err)
	}
	if g.Branch != "main" || g.Dirty || g.Sha == "" {
		t.Errorf("clean repo = %+v, want main, clean, a sha", g)
	}
	if got := g.label(); got != "main" {
		t.Errorf("label() = %q, want main", got)
	}
	if err := os.WriteFile(filepath.Join(dir, "new.txt"), []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	g, err = readGitState(dir)
	if err != nil {
		t.Fatalf("readGitState: %v", err)
	}
	if !g.Dirty {
		t.Error("a new file should mark the checkout dirty")
	}
	if got := g.label(); got != "main*" {
		t.Errorf("label() = %q, want main*", got)
	}
	// A directory that is not a repository says so, and shows no chip.
	if _, err := readGitState(t.TempDir()); err == nil {
		t.Error("readGitState outside a repository should fail")
	}
	// A detached HEAD is named by its commit.
	git := func(args ...string) {
		t.Helper()
		out, err := exec.Command("git", append([]string{"-C", dir}, args...)...).CombinedOutput()
		if err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
	}
	git("checkout", "-q", "--detach")
	g, err = readGitState(dir)
	if err != nil {
		t.Fatalf("readGitState: %v", err)
	}
	if g.Branch != "HEAD" || g.Sha == "" {
		t.Errorf("detached = %+v, want HEAD and a sha", g)
	}
	if got := g.label(); got != "("+g.Sha+")*" {
		t.Errorf("label() = %q, want (%s)*", got, g.Sha)
	}
}

// TestListGitBranches checks the picker's list: the checked-out branch
// first, the rest alphabetical, with upstream names when they exist.
func TestListGitBranches(t *testing.T) {
	dir := gitRepo(t)
	git := func(args ...string) {
		t.Helper()
		out, err := exec.Command("git", append([]string{"-C", dir}, args...)...).CombinedOutput()
		if err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
	}
	git("branch", "feature")
	git("branch", "alpha")
	git("checkout", "-q", "feature")

	branches, err := listGitBranches(dir)
	if err != nil {
		t.Fatalf("listGitBranches: %v", err)
	}
	want := []gitBranch{
		{Name: "feature", Current: true},
		{Name: "alpha"},
		{Name: "main"},
	}
	if len(branches) != len(want) {
		t.Fatalf("got %+v, want %+v", branches, want)
	}
	for i, w := range want {
		if branches[i] != w {
			t.Errorf("branches[%d] = %+v, want %+v", i, branches[i], w)
		}
	}
	// A branch without an upstream names none.
	if branches[0].Upstream != "" {
		t.Errorf("upstream = %q, want empty", branches[0].Upstream)
	}
	// Outside a repository the list fails rather than showing nothing.
	if _, err := listGitBranches(t.TempDir()); err == nil {
		t.Error("listGitBranches outside a repository should fail")
	}
}

// TestCheckoutGitBranch checks switching moves the checkout and that a
// name git could mistake for an option is refused.
func TestCheckoutGitBranch(t *testing.T) {
	dir := gitRepo(t)
	git := func(args ...string) {
		t.Helper()
		out, err := exec.Command("git", append([]string{"-C", dir}, args...)...).CombinedOutput()
		if err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
	}
	git("branch", "feature")
	if err := checkoutGitBranch(dir, "feature"); err != nil {
		t.Fatalf("checkoutGitBranch: %v", err)
	}
	g, err := readGitState(dir)
	if err != nil {
		t.Fatal(err)
	}
	if g.Branch != "feature" {
		t.Errorf("branch = %q, want feature", g.Branch)
	}
	// A checkout that fails says why: here, a branch that does not exist.
	if err := checkoutGitBranch(dir, "nope"); err == nil {
		t.Error("checking out a missing branch should fail")
	}
	if err := checkoutGitBranch(dir, "-b"); err == nil {
		t.Error("a dashed branch name should be refused before git sees it")
	}
}

// TestListGitBranchesMarksWorktrees checks that a branch checked out in a
// linked worktree names that worktree instead of looking switchable.
func TestListGitBranchesMarksWorktrees(t *testing.T) {
	dir := gitRepo(t)
	worktree := filepath.Join(t.TempDir(), "feature-tree")
	git := func(args ...string) {
		t.Helper()
		out, err := exec.Command("git", append([]string{"-C", dir}, args...)...).CombinedOutput()
		if err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
	}
	git("worktree", "add", "-q", "-b", "feature", worktree)
	want, err := filepath.EvalSymlinks(worktree)
	if err != nil {
		t.Fatal(err)
	}
	branches, err := listGitBranches(dir)
	if err != nil {
		t.Fatalf("listGitBranches: %v", err)
	}
	for _, b := range branches {
		if b.Name == "feature" && b.Worktree != want {
			t.Errorf("feature worktree = %q, want %q", b.Worktree, want)
		}
		if b.Name == "main" && b.Worktree != "" {
			t.Errorf("the current branch has a worktree: %+v", b)
		}
	}
}

// TestGitStateLabel checks the chip's text per checkout: branch, dirty
// marker, and the detached commit.
func TestGitStateLabel(t *testing.T) {
	for g, want := range map[gitState]string{
		{Branch: "main", Sha: "abc1234"}:              "main",
		{Branch: "main", Sha: "abc1234", Dirty: true}: "main*",
		{Branch: "HEAD", Sha: "abc1234"}:              "(abc1234)",
		{Branch: "HEAD"}:                              "?",
		{Sha: "abc1234", Dirty: true}:                 "(abc1234)*",
	} {
		if got := g.label(); got != want {
			t.Errorf("label(%+v) = %q, want %q", g, got, want)
		}
	}
}
