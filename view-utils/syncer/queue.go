package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"syscall"
	"time"
)

// A post-receive hook never indexes by itself. It drops a marker for its
// repository into <db>.hook.d and makes sure a detached worker is running; the
// worker owns <db>.hook.lock and indexes queued repositories one at a time.
//
// The worker removes a marker before it starts view-index on that repository,
// so a push that lands while the repository is being indexed writes a new
// marker and gets another run. Repeated pushes to a queued repository share one
// marker. The hook writes its marker before it probes the lock, and the worker
// looks for markers again after it releases the lock, so a marker is never left
// behind with no worker to pick it up.

const (
	maxHookLog = 1 << 20
	tempPrefix = ".tmp-"
)

// workerEnv marks the detached worker and carries its database. It is the
// only way into worker mode, and the worker drops it before running anything.
const workerEnv = "GITVIEW_SYNCER_WORKER"

func hookQueueDir(database string) string {
	return database + ".hook.d"
}

func hookLogPath(database string) string {
	return database + ".hook.log"
}

// markerName hashes a repository name, so no name can escape the queue
// directory or clash with its own files (such as ".tmp-*").
func markerName(repo string) string {
	sum := sha256.Sum256([]byte(repo))
	return hex.EncodeToString(sum[:16])
}

// enqueue marks repo as needing a run.
func enqueue(dir, repo string) error {
	if err := os.MkdirAll(dir, 0775); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(dir, tempPrefix+"*")
	if err != nil {
		return err
	}
	_, werr := tmp.WriteString(repo)
	cerr := tmp.Close()
	if werr == nil {
		werr = cerr
	}
	if werr == nil {
		// appears whole, and replaces the marker of a second push
		werr = os.Rename(tmp.Name(), filepath.Join(dir, markerName(repo)))
	}
	if werr != nil {
		_ = os.Remove(tmp.Name())
	}
	return werr
}

// listPending returns the marker paths in dir, oldest first.
func listPending(dir string) ([]string, error) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return nil, nil
		}
		return nil, err
	}
	type marker struct {
		path string
		mod  time.Time
	}
	var markers []marker
	for _, e := range entries {
		info, err := e.Info()
		if err != nil || !info.Mode().IsRegular() {
			continue
		}
		path := filepath.Join(dir, e.Name())
		if strings.HasPrefix(e.Name(), ".") {
			continue
		}
		markers = append(markers, marker{path, info.ModTime()})
	}
	sort.SliceStable(markers, func(i, j int) bool { return markers[i].mod.Before(markers[j].mod) })
	paths := make([]string, len(markers))
	for i, m := range markers {
		paths[i] = m.path
	}
	return paths, nil
}

func takePending(path string) (string, bool, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return "", false, nil
		}
		return "", false, err
	}
	if err := os.Remove(path); err != nil && !errors.Is(err, os.ErrNotExist) {
		return "", false, err
	}
	repo := string(data)
	if repo == "" {
		return "", false, nil
	}
	return repo, true, nil
}

func openHookLog(database string) (*os.File, error) {
	return os.OpenFile(hookLogPath(database), os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0664)
}

func rotateHookLog(database string) {
	path := hookLogPath(database)
	info, err := os.Stat(path)
	if err != nil || info.Size() <= maxHookLog {
		return
	}
	if err := os.Rename(path, path+".1"); err != nil {
		return
	}
	f, err := openHookLog(database)
	if err != nil {
		return
	}
	defer f.Close()
	fd := int(f.Fd())
	if fd != int(os.Stdout.Fd()) {
		_ = syscall.Dup3(fd, int(os.Stdout.Fd()), 0)
	}
	if fd != int(os.Stderr.Fd()) {
		_ = syscall.Dup3(fd, int(os.Stderr.Fd()), 0)
	}
}

// startHookWorker launches a worker unless one already holds the hook lock.
func startHookWorker(database string) error {
	lock, ok, err := tryLock(hookLockPath(database))
	if err != nil {
		return err
	}
	if !ok {
		return nil
	}
	unlock(lock)

	exe, err := os.Executable()
	if err != nil {
		return err
	}
	closeInheritedOnExec()
	cmd := exec.Command(exe)
	cmd.Dir = "/"
	cmd.Env = cleanGitEnv(workerEnv + "=" + database)
	// own session and log file, so the push does not wait for view-index
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	if log, err := openHookLog(database); err == nil {
		defer log.Close()
		cmd.Stdout = log
		cmd.Stderr = log
	} else {
		logf("hook: cannot open %s, worker output is discarded: %v", hookLogPath(database), err)
	}
	if err := cmd.Start(); err != nil {
		return err
	}
	return cmd.Process.Release()
}

func closeInheritedOnExec() {
	entries, err := os.ReadDir("/proc/self/fd")
	if err != nil {
		return
	}
	for _, e := range entries {
		if fd, err := strconv.Atoi(e.Name()); err == nil && fd > 2 {
			syscall.CloseOnExec(fd)
		}
	}
}

// runHookWorker drains the queue while holding the hook lock, or returns nil
// if another worker holds it. It looks for markers again after unlocking, for
// pushes that could not start a worker of their own.
func runHookWorker(ctx context.Context, database string) error {
	dir := hookQueueDir(database)
	for {
		lock, ok, err := tryLock(hookLockPath(database))
		if err != nil {
			return fmt.Errorf("cannot acquire the hook lock: %w", err)
		}
		if !ok {
			return nil
		}
		err = drainQueue(ctx, database, dir)
		unlock(lock)
		if err != nil {
			return err
		}
		more, err := listPending(dir)
		if err != nil {
			return err
		}
		if len(more) == 0 {
			return nil
		}
	}
}

func drainQueue(ctx context.Context, database, dir string) error {
	for {
		paths, err := listPending(dir)
		if err != nil {
			return err
		}
		if len(paths) == 0 {
			return nil
		}
		for _, path := range paths {
			if ctx.Err() != nil {
				return errStopped
			}
			// taken before view-index reads the repository, so a push that
			// re-queues in between is not lost
			repo, ok, err := takePending(path)
			if err != nil {
				return err
			}
			if !ok {
				continue
			}
			rotateHookLog(database)
			start := time.Now()
			cmd := exec.Command(viewIndexBin, indexArgs(database, "--", repo)...)
			cmd.Env = cleanGitEnv()
			cmd.Stdout = os.Stdout
			cmd.Stderr = os.Stderr
			code, err := runChild(ctx, cmd, indexTimeout)
			switch {
			case errors.Is(err, errStopped):
				// The marker is gone already; put it back for the next worker.
				if qerr := enqueue(dir, repo); qerr != nil {
					logf("%s: interrupted and could not be queued again: %v", repo, qerr)
				}
				return errStopped
			case err != nil:
				logf("%s: sync failed: %v", repo, err)
			case code != 0:
				logf("%s: sync failed with status %d", repo, code)
			default:
				logf("%s: synced in %s", repo, time.Since(start).Round(time.Millisecond))
			}
		}
	}
}
