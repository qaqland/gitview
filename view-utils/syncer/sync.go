package main

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"strings"
	"sync"
	"syscall"
	"time"
)

const (
	indexTimeout = time.Hour
	fetchTimeout = 15 * time.Minute
	killGrace    = 5 * time.Second
)

var (
	errStopped = errors.New("stopped")
	errTimeout = errors.New("timed out")
)

type syncConfig struct {
	database string
	update   bool
	interval int
	jobs     int
}

type repoEntry struct {
	name string
	path string
}

func tryLock(path string) (*os.File, bool, error) {
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0664)
	if err != nil {
		return nil, false, err
	}
	err = syscall.Flock(int(f.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
	if err != nil {
		_ = f.Close()
		if errors.Is(err, syscall.EWOULDBLOCK) || errors.Is(err, syscall.EAGAIN) {
			return nil, false, nil
		}
		return nil, false, err
	}
	return f, true, nil
}

func unlock(f *os.File) {
	if f == nil {
		return
	}
	_ = syscall.Flock(int(f.Fd()), syscall.LOCK_UN)
	_ = f.Close()
}

// syncLockPath is the lock taken by a sync pass.
func syncLockPath(database string) string {
	return database + ".sync.lock"
}

// hookLockPath is held by the one hook worker draining <db>.hook.d.
func hookLockPath(database string) string {
	return database + ".hook.lock"
}

func indexArgs(database string, extra ...string) []string {
	args := make([]string, 0, 2+len(extra))
	if database != "" {
		args = append(args, "-t", database)
	}
	args = append(args, extra...)
	return args
}

func cleanGitEnv(extra ...string) []string {
	base := os.Environ()
	env := make([]string, 0, len(base)+len(extra))
	for _, kv := range base {
		if !strings.HasPrefix(kv, "GIT_") {
			env = append(env, kv)
		}
	}
	env = append(env, extra...)
	return env
}

var gitLocatorEnvPrefixes = []string{
	"GIT_DIR=",
	"GIT_WORK_TREE=",
	"GIT_INDEX_FILE=",
	"GIT_OBJECT_DIRECTORY=",
	"GIT_ALTERNATE_OBJECT_DIRECTORIES=",
	"GIT_COMMON_DIR=",
	"GIT_NAMESPACE=",
	"GIT_SUPER_PREFIX=",
	"GIT_PREFIX=",
	"GIT_TERMINAL_PROMPT=",
}

func hasAnyPrefix(s string, prefixes []string) bool {
	for _, p := range prefixes {
		if strings.HasPrefix(s, p) {
			return true
		}
	}
	return false
}

func gitFetchEnv() []string {
	base := os.Environ()
	env := make([]string, 0, len(base)+1)
	for _, kv := range base {
		if !hasAnyPrefix(kv, gitLocatorEnvPrefixes) {
			env = append(env, kv)
		}
	}
	env = append(env, "GIT_TERMINAL_PROMPT=0")
	return env
}

func terminateProcessGroup(pid int, done <-chan error) {
	_ = syscall.Kill(-pid, syscall.SIGTERM)
	t := time.NewTimer(killGrace)
	defer t.Stop()
	select {
	case <-done:
		return
	case <-t.C:
		logf("process group %d did not exit after %s; sending SIGKILL", pid, killGrace)
		_ = syscall.Kill(-pid, syscall.SIGKILL)
		<-done
	}
}

// runChild runs cmd in its own process group; the caller sets up the rest of
// cmd. A zero timeout means no limit.
func runChild(ctx context.Context, cmd *exec.Cmd, timeout time.Duration) (exitCode int, err error) {
	if ctx.Err() != nil {
		return -1, errStopped
	}
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	if err := cmd.Start(); err != nil {
		return -1, err
	}

	done := make(chan error, 1)
	go func() {
		done <- cmd.Wait()
	}()

	var timerCh <-chan time.Time
	if timeout > 0 {
		timer := time.NewTimer(timeout)
		defer timer.Stop()
		timerCh = timer.C
	}

	select {
	case waitErr := <-done:
		if waitErr == nil {
			return 0, nil
		}
		var exitErr *exec.ExitError
		if errors.As(waitErr, &exitErr) {
			if code := exitErr.ExitCode(); code >= 0 {
				return code, nil
			}
		}
		return -1, waitErr
	case <-ctx.Done():
		terminateProcessGroup(cmd.Process.Pid, done)
		return -1, errStopped
	case <-timerCh:
		logf("%v: exceeded %s; sending SIGTERM", cmd.Args, timeout)
		terminateProcessGroup(cmd.Process.Pid, done)
		return -1, errTimeout
	}
}

func listRepositories(ctx context.Context, database string, env []string) ([]repoEntry, error) {
	var out bytes.Buffer
	cmd := exec.Command(viewIndexBin, indexArgs(database, "-l")...)
	cmd.Env = env
	cmd.Stdout = &out
	cmd.Stderr = os.Stderr
	code, err := runChild(ctx, cmd, 0)
	if err != nil {
		return nil, err
	}
	if code != 0 {
		return nil, fmt.Errorf("%s -l exited with status %d", viewIndexBin, code)
	}
	var repos []repoEntry
	for _, line := range bytes.Split(out.Bytes(), []byte("\n")) {
		idx := bytes.IndexByte(line, '\t')
		if idx <= 0 {
			continue
		}
		name := string(line[:idx])
		path := string(line[idx+1:])
		repos = append(repos, repoEntry{name: name, path: path})
	}
	return repos, nil
}

func updateRepo(ctx context.Context, repo repoEntry) (bool, error) {
	if repo.path == "" {
		logf("%s: empty repository path", repo.name)
		return false, nil
	}
	var errOut bytes.Buffer
	cmd := exec.Command(gitBin, "-C", repo.path, "remote", "update", "--prune")
	cmd.Env = gitFetchEnv()
	cmd.Stderr = &errOut
	code, err := runChild(ctx, cmd, fetchTimeout)
	if err != nil {
		if errors.Is(err, errStopped) {
			return false, err
		}
		logf("%s: remote update failed: %v", repo.name, err)
		return false, nil
	}
	if code != 0 {
		if msg := strings.TrimSpace(errOut.String()); msg != "" {
			logf("%s: remote update failed: %s", repo.name, msg)
		} else {
			logf("%s: remote update failed", repo.name)
		}
		return false, nil
	}
	return true, nil
}

// indexRepo runs view-index for one repository. A zero timeout means no limit;
// a timeout counts as a failure of that repository only.
func indexRepo(ctx context.Context, database string, repo repoEntry, timeout time.Duration) (bool, error) {
	start := time.Now()
	cmd := exec.Command(viewIndexBin, indexArgs(database, "--", repo.name)...)
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	code, err := runChild(ctx, cmd, timeout)
	if err != nil {
		if errors.Is(err, errStopped) {
			return false, err
		}
		logf("%s: sync failed: %v", repo.name, err)
		return false, nil
	}
	if code != 0 {
		logf("%s: sync failed", repo.name)
		return false, nil
	}
	logf("%s: synced in %s", repo.name, time.Since(start).Round(time.Millisecond))
	return true, nil
}

type fetchedRepo struct {
	repo      repoEntry
	updateBad bool
}

// syncPass indexes every repository. Fetches may run in parallel, but indexing
// is a single stage: only one view-index runs at a time.
func syncPass(ctx context.Context, cfg syncConfig, timeout time.Duration) (int, error) {
	repos, err := listRepositories(ctx, cfg.database, nil)
	if err != nil {
		if errors.Is(err, errStopped) {
			return 1, err
		}
		logf("cannot list repositories: %v", err)
		return 1, nil
	}
	if len(repos) == 0 {
		return 0, nil
	}

	passCtx, cancelPass := context.WithCancel(ctx)
	defer cancelPass()

	workers := 1
	if cfg.update {
		workers = min(cfg.jobs, len(repos))
	}

	jobsCh := make(chan repoEntry)
	fetchedCh := make(chan fetchedRepo, workers)

	var wg sync.WaitGroup
	for i := 0; i < workers; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for repo := range jobsCh {
				ok := true
				if cfg.update {
					var err error
					if ok, err = updateRepo(passCtx, repo); err != nil {
						return
					}
				}
				select {
				case fetchedCh <- fetchedRepo{repo: repo, updateBad: !ok}:
				case <-passCtx.Done():
					return
				}
			}
		}()
	}

	go func() {
		defer close(jobsCh)
		for _, repo := range repos {
			select {
			case jobsCh <- repo:
			case <-passCtx.Done():
				return
			}
		}
	}()

	go func() {
		wg.Wait()
		close(fetchedCh)
	}()

	failed := 0
	for item := range fetchedCh {
		ok, err := indexRepo(passCtx, cfg.database, item.repo, timeout)
		if err != nil {
			cancelPass()
			break
		}
		if item.updateBad || !ok {
			failed++
		}
	}

	// drain until workers exit cleanly.
	for range fetchedCh {
	}

	if ctx.Err() != nil {
		return 0, errStopped
	}
	if failed > 0 {
		logf("%d of %d repositories failed", failed, len(repos))
		return 1, nil
	}
	return 0, nil
}

func passIndexTimeout(first bool) time.Duration {
	// Initial imports can be arbitrarily large. Later loop passes retain the
	// timeout so one stuck repository cannot block every future pass.
	if first {
		return 0
	}
	return indexTimeout
}

func runLoop(ctx context.Context, cfg syncConfig) (code int, stopped bool) {
	first := true
	for ctx.Err() == nil {
		start := time.Now()
		status, err := syncPass(ctx, cfg, passIndexTimeout(first))
		first = false
		if errors.Is(err, errStopped) || ctx.Err() != nil {
			return 0, true
		}
		if cfg.interval == 0 {
			return status, false
		}

		timer := time.NewTimer(time.Duration(cfg.interval)*time.Hour - time.Since(start))
		select {
		case <-ctx.Done():
			timer.Stop()
			return 0, true
		case <-timer.C:
		}
	}
	return 0, true
}
