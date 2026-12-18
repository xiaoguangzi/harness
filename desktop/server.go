package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"
)

// backendOptions say how the desktop app reaches harness: either it starts
// one, or it attaches to a server the user already runs.
type backendOptions struct {
	Workspace  string
	HarnessBin string
	ServerURL  string
	Token      string
}

// backend owns the harness web server: the process it started, or the
// server it attached to.
type backend struct {
	mu         sync.Mutex
	workspace  string
	harnessBin string
	attachURL  string
	attachTok  string
	baseURL    string
	token      string
	cmd        *exec.Cmd
	done       chan struct{}
	running    bool
	exitErr    error
	log        ringLog
}

func newBackend(opts backendOptions) *backend {
	b := &backend{
		workspace:  opts.Workspace,
		harnessBin: opts.HarnessBin,
		attachURL:  strings.TrimRight(opts.ServerURL, "/"),
		attachTok:  opts.Token,
	}
	b.log.max = 64 << 10
	return b
}

func (b *backend) setWorkspace(dir string) {
	b.mu.Lock()
	b.workspace = dir
	b.mu.Unlock()
}

// start makes sure a harness server answers at the backend's address, then
// waits for it to be ready.
func (b *backend) start(ctx context.Context) error {
	b.mu.Lock()
	if b.attachURL != "" {
		b.baseURL, b.token = b.attachURL, b.attachTok
		b.mu.Unlock()
		return b.waitReady(ctx)
	}
	workspace, bin := b.workspace, b.harnessBin
	b.mu.Unlock()

	if workspace == "" {
		workspace = resolveWorkspace("")
	}
	if bin == "" {
		found, err := resolveHarnessBinary(workspace)
		if err != nil {
			return err
		}
		bin = found
	}

	port, err := freePort()
	if err != nil {
		return err
	}
	baseURL := fmt.Sprintf("http://127.0.0.1:%d", port)
	token, err := randomToken()
	if err != nil {
		return err
	}

	cmd := exec.Command(bin, "--web=127.0.0.1:"+strconvI(port))
	cmd.Dir = workspace
	cmd.Env = withEnv(os.Environ(),
		"HARNESS_WEB_TOKEN", token,
		"HARNESS_DESKTOP", "1",
		"NO_COLOR", "1",
	)
	cmd.Stdout = &b.log
	cmd.Stderr = &b.log
	configureProcess(cmd)

	done := make(chan struct{})
	b.mu.Lock()
	b.workspace, b.baseURL, b.token = workspace, baseURL, token
	b.cmd, b.done, b.exitErr, b.running = cmd, done, nil, false
	b.mu.Unlock()

	if err := cmd.Start(); err != nil {
		b.mu.Lock()
		b.cmd, b.done = nil, nil
		b.mu.Unlock()
		close(done)
		return fmt.Errorf("starting %s: %w\n%s", bin, err, b.logTail())
	}
	b.mu.Lock()
	b.running = true
	b.mu.Unlock()

	go func() {
		err := cmd.Wait()
		b.mu.Lock()
		b.exitErr = err
		b.running = false
		if b.cmd == cmd {
			b.cmd, b.done = nil, nil
		}
		b.mu.Unlock()
		close(done)
	}()
	return b.waitReady(ctx)
}

func (b *backend) waitReady(ctx context.Context) error {
	b.mu.Lock()
	baseURL, token := b.baseURL, b.token
	b.mu.Unlock()
	if baseURL == "" {
		return errors.New("harness: no server to connect to")
	}
	deadline := time.Now().Add(90 * time.Second)
	for {
		if err := ctx.Err(); err != nil {
			return err
		}
		b.mu.Lock()
		running, exitErr := b.running, b.exitErr
		b.mu.Unlock()
		if !running && exitErr != nil {
			return fmt.Errorf("harness stopped before it was ready: %v\n%s", exitErr, b.logTail())
		}
		reqCtx, cancel := context.WithTimeout(ctx, 2*time.Second)
		_, err := newClient(baseURL, token).info(reqCtx)
		cancel()
		if err == nil {
			return nil
		}
		var apiErr *apiError
		if errors.As(err, &apiErr) && (apiErr.Status == http.StatusUnauthorized || apiErr.Status == http.StatusForbidden) {
			return fmt.Errorf("harness refused the token: %w", err)
		}
		if time.Now().After(deadline) {
			return fmt.Errorf("harness did not answer at %s within 90s\n%s", baseURL, b.logTail())
		}
		time.Sleep(150 * time.Millisecond)
	}
}

func (b *backend) stop() {
	b.mu.Lock()
	cmd, done := b.cmd, b.done
	b.cmd, b.done = nil, nil
	b.mu.Unlock()
	if cmd == nil || cmd.Process == nil {
		return
	}
	_ = signalGroup(cmd, os.Interrupt)
	if done == nil {
		return
	}
	select {
	case <-done:
		return
	case <-time.After(8 * time.Second):
	}
	_ = killGroup(cmd)
	select {
	case <-done:
	case <-time.After(2 * time.Second):
	}
}

func (b *backend) client() *client {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.baseURL == "" {
		return nil
	}
	return newClient(b.baseURL, b.token)
}

func (b *backend) logTail() string {
	s := b.log.String()
	if len(s) > 2000 {
		s = s[len(s)-2000:]
	}
	return strings.TrimSpace(s)
}

// ringLog keeps the last max bytes written, so a failed server can say why.
type ringLog struct {
	mu  sync.Mutex
	buf []byte
	max int
}

func (r *ringLog) Write(p []byte) (int, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.buf = append(r.buf, p...)
	if r.max > 0 && len(r.buf) > r.max {
		r.buf = append(r.buf[:0], r.buf[len(r.buf)-r.max:]...)
	}
	return len(p), nil
}

func (r *ringLog) String() string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return string(r.buf)
}

func resolveWorkspace(explicit string) string {
	dir := explicit
	if dir == "" {
		dir = os.Getenv("HARNESS_DESKTOP_DIR")
	}
	if dir == "" {
		wd, err := os.Getwd()
		if err == nil {
			dir = wd
		}
	}
	if dir != "" {
		if abs, err := filepath.Abs(dir); err == nil {
			dir = abs
		}
		// Running the desktop app from its own directory: use the
		// repository around it.
		if filepath.Base(dir) == "desktop" {
			parent := filepath.Dir(dir)
			if _, err := os.Stat(filepath.Join(parent, "Cargo.toml")); err == nil {
				dir = parent
			}
		}
	}
	if dir == "" || dir == "/" {
		if home, err := os.UserHomeDir(); err == nil && home != "" {
			dir = home
		}
	}
	return dir
}

// A checkout build (desktop/desktop or go run . from desktop/) can open
// folders outside this repository. Keep using its own Rust build for those
// projects, even when harness isn't installed on PATH.
func checkoutHarness(desktopDir string) string {
	if filepath.Base(desktopDir) != "desktop" {
		return ""
	}
	mod, err := os.ReadFile(filepath.Join(desktopDir, "go.mod"))
	if err != nil || !strings.HasPrefix(string(mod), "module harness/desktop\n") {
		return ""
	}
	for _, profile := range []string{"release", "debug"} {
		bin := filepath.Join(filepath.Dir(desktopDir), "target", profile, "harness")
		if isExecutableFile(bin) {
			return bin
		}
	}
	return ""
}

func resolveHarnessBinary(workspace string) (string, error) {
	var self os.FileInfo
	if exe, err := os.Executable(); err == nil {
		if st, err := os.Stat(exe); err == nil {
			self = st
		}
	}
	if explicit := os.Getenv("HARNESS_BIN"); explicit != "" {
		path, err := executablePath(explicit)
		if err != nil {
			return "", err
		}
		if isSelfBinary(path, self) {
			return "", fmt.Errorf("%s is the Harness desktop app itself, not the harness program", path)
		}
		return path, nil
	}
	// Prefer a harness shipped with or built beside the app, then the
	// workspace's own build, before an older harness installed on PATH: the
	// desktop depends on the server exposing the task summary fields the
	// notification watchers use (event_seq and pending input IDs).
	var candidates []string
	if exe, err := os.Executable(); err == nil {
		dir := filepath.Dir(exe)
		candidates = append(candidates,
			filepath.Join(dir, "harness"),
			filepath.Join(dir, "..", "Resources", "harness"),
			filepath.Join(dir, "..", "..", "Resources", "harness"),
		)
	}
	candidates = append(candidates,
		filepath.Join(workspace, "target", "release", "harness"),
		filepath.Join(workspace, "target", "debug", "harness"),
		filepath.Join(workspace, "..", "target", "release", "harness"),
		filepath.Join(workspace, "..", "target", "debug", "harness"),
	)
	for _, c := range candidates {
		if isSelfBinary(c, self) {
			continue
		}
		if isExecutableFile(c) {
			return filepath.Clean(c), nil
		}
	}
	if path, err := exec.LookPath("harness"); err == nil && !isSelfBinary(path, self) {
		return path, nil
	}
	return "", fmt.Errorf("cannot find the harness program: build it with `cargo build --release`, put it on PATH, or pass --harness PATH")
}

// isSelfBinary reports whether path is the desktop app itself. Inside the
// macOS bundle the executable is MacOS/Harness, and the case-insensitive
// filesystem makes the "harness" candidate next to it match the app; running
// it would pass the desktop's own flags a --web argument it does not accept.
func isSelfBinary(path string, self os.FileInfo) bool {
	if self == nil {
		return false
	}
	st, err := os.Stat(path)
	return err == nil && os.SameFile(self, st)
}

func executablePath(path string) (string, error) {
	if strings.ContainsAny(path, `/\`) {
		abs, err := filepath.Abs(path)
		if err != nil {
			return "", err
		}
		if !isExecutableFile(abs) {
			return "", fmt.Errorf("%s is not an executable file", abs)
		}
		return abs, nil
	}
	found, err := exec.LookPath(path)
	if err != nil {
		return "", fmt.Errorf("cannot find %s on PATH: %w", path, err)
	}
	return found, nil
}

func isExecutableFile(path string) bool {
	st, err := os.Stat(path)
	if err != nil || st.IsDir() {
		return false
	}
	if runtime.GOOS == "windows" {
		return true
	}
	return st.Mode()&0o111 != 0
}

func freePort() (int, error) {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return 0, err
	}
	defer l.Close()
	return l.Addr().(*net.TCPAddr).Port, nil
}

func randomToken() (string, error) {
	buf := make([]byte, 24)
	if _, err := rand.Read(buf); err != nil {
		return "", err
	}
	return hex.EncodeToString(buf), nil
}

func withEnv(env []string, pairs ...string) []string {
	for i := 0; i+1 < len(pairs); i += 2 {
		key, value := pairs[i], pairs[i+1]
		out := env[:0:0]
		prefix := key + "="
		for _, e := range env {
			if !strings.HasPrefix(e, prefix) {
				out = append(out, e)
			}
		}
		out = append(out, prefix+value)
		env = out
	}
	return env
}

func strconvI(n int) string {
	return fmt.Sprintf("%d", n)
}
