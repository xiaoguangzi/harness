package main

import (
	"os"
	"path/filepath"
	"testing"
)

func TestResolveHarnessBinaryPrefersWorkspaceBuildOverPath(t *testing.T) {
	pathDir := t.TempDir()
	pathHarness := filepath.Join(pathDir, "harness")
	if err := os.WriteFile(pathHarness, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("HARNESS_BIN", "")
	t.Setenv("PATH", pathDir)

	workspace := t.TempDir()
	built := filepath.Join(workspace, "target", "release", "harness")
	if err := os.MkdirAll(filepath.Dir(built), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(built, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	got, err := resolveHarnessBinary(workspace)
	if err != nil {
		t.Fatal(err)
	}
	if got != built {
		t.Fatalf("resolved %q, want workspace build %q", got, built)
	}

	// A workspace without a build still falls back to PATH.
	empty := t.TempDir()
	got, err = resolveHarnessBinary(empty)
	if err != nil {
		t.Fatal(err)
	}
	if got != pathHarness {
		t.Fatalf("resolved %q, want PATH harness %q", got, pathHarness)
	}
}

func TestResolveHarnessBinarySkipsSelf(t *testing.T) {
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("HARNESS_BIN", "")
	t.Setenv("PATH", t.TempDir())

	workspace := t.TempDir()
	release := filepath.Join(workspace, "target", "release", "harness")
	if err := os.MkdirAll(filepath.Dir(release), 0o755); err != nil {
		t.Fatal(err)
	}
	// Like MacOS/Harness on a case-insensitive filesystem, the "harness"
	// candidate resolves to the desktop executable itself.
	if err := os.Symlink(self, release); err != nil {
		t.Fatal(err)
	}
	debug := filepath.Join(workspace, "target", "debug", "harness")
	if err := os.MkdirAll(filepath.Dir(debug), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(debug, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}

	got, err := resolveHarnessBinary(workspace)
	if err != nil {
		t.Fatal(err)
	}
	if got != debug {
		t.Fatalf("resolved %q, want %q", got, debug)
	}

	t.Setenv("HARNESS_BIN", release)
	if _, err := resolveHarnessBinary(workspace); err == nil {
		t.Fatalf("HARNESS_BIN pointing at the desktop app was accepted")
	}
}

func TestCheckoutHarnessOutsideWorkspace(t *testing.T) {
	root := t.TempDir()
	dir := filepath.Join(root, "desktop")
	bin := filepath.Join(root, "target", "release", "harness")
	for _, d := range []string{dir, filepath.Dir(bin)} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile(bin, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	if got := checkoutHarness(dir); got != "" {
		t.Fatalf("unrelated desktop directory picked %q", got)
	}
	if err := os.WriteFile(filepath.Join(dir, "go.mod"), []byte("module harness/desktop\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if got := checkoutHarness(dir); got != bin {
		t.Fatalf("checkout harness = %q, want %q", got, bin)
	}
}
