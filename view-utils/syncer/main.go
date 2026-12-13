// Command syncer syncs repositories registered in a GitView index.
package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strconv"
	"sync/atomic"
	"syscall"
	"time"
)

var (
	viewIndexBin = "view-index"
	gitBin       = "git"
)

func main() {
	os.Exit(runMain(os.Args[1:]))
}

// signalContext is cancelled by SIGINT or SIGTERM. exitCode reports the
// shell-style status for the signal that arrived (128+N), or 1 if none did.
func signalContext() (ctx context.Context, stop func(), exitCode func() int) {
	ctx, cancel := context.WithCancel(context.Background())
	ch := make(chan os.Signal, 1)
	signal.Notify(ch, syscall.SIGINT, syscall.SIGTERM)
	var got atomic.Int32
	go func() {
		select {
		case s := <-ch:
			if sig, ok := s.(syscall.Signal); ok {
				got.Store(int32(sig))
			}
			cancel()
		case <-ctx.Done():
		}
	}()
	stop = func() {
		signal.Stop(ch)
		cancel()
	}
	exitCode = func() int {
		if n := got.Load(); n != 0 {
			return 128 + int(n)
		}
		return 1
	}
	return ctx, stop, exitCode
}

func logf(format string, args ...any) {
	stamp := time.Now().Format("2006-01-02 15:04:05")
	fmt.Fprintf(os.Stderr, "[%s] %s\n", stamp, fmt.Sprintf(format, args...))
}

func runMain(args []string) int {
	// GITVIEW_SYNCER_WORKER=<database>
	if db, ok := os.LookupEnv(workerEnv); ok {
		os.Unsetenv(workerEnv)
		return runHookWorkerCmd(db)
	}
	return runSyncCmd(args)
}

func resolveDatabase(flagVal string, hook bool) (string, int) {
	db := flagVal
	if db == "" {
		db = os.Getenv("VIEW_DATABASE")
	}
	if db == "" {
		fmt.Fprintln(os.Stderr, "syncer: database required: use -t or VIEW_DATABASE")
		return "", 2
	}
	if hook && !filepath.IsAbs(db) {
		fmt.Fprintf(os.Stderr, "syncer: -H needs an absolute database path, got %q\n", db)
		return "", 2
	}
	if _, err := os.Stat(db); err != nil {
		logf("no such database: %s", db)
		return "", 1
	}
	p, err := exec.LookPath(viewIndexBin)
	if err != nil {
		logf("%s: not found in PATH", viewIndexBin)
		return "", 1
	}
	viewIndexBin = p
	return db, 0
}

func positiveIntFlag(fs *flag.FlagSet, name string, def int, usage string) *int {
	v := def
	fs.Func(name, usage, func(raw string) error {
		n, err := strconv.Atoi(raw)
		if err != nil || n <= 0 {
			return fmt.Errorf("must be a positive integer, got %q", raw)
		}
		v = n
		return nil
	})
	return &v
}

func runSyncCmd(args []string) int {
	prog := filepath.Base(os.Args[0])
	fs := flag.NewFlagSet(prog, flag.ContinueOnError)
	// Like fs.PrintDefaults, but one line per flag.
	fs.Usage = func() {
		out := fs.Output()
		fmt.Fprintln(out, "Sync every repository registered in a GitView index.")
		fmt.Fprintf(out, "\nUsage of %s:\n", prog)
		fs.VisitAll(func(f *flag.Flag) {
			arg, usage := flag.UnquoteUsage(f)
			if arg != "" {
				arg = " " + arg
			}
			fmt.Fprintf(out, "  %-10s %s\n", "-"+f.Name+arg, usage)
		})
	}

	dbFlag := fs.String("t", "", "SQLite database `DB` (or VIEW_DATABASE)")
	update := fs.Bool("u", false, "run git remote update --prune before syncing each repository")
	interval := positiveIntFlag(fs, "i", 0, "repeat every `HOURS` hours (positive integer; default: run once)")
	jobs := positiveIntFlag(fs, "j", 1, "`N` concurrent fetch workers when -u is set (default 1)")
	hook := fs.Bool("H", false, "queue the pushed repository (run from a post-receive hook)")

	if err := fs.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return 0
		}
		return 2
	}
	if fs.NArg() != 0 {
		fmt.Fprintf(os.Stderr, "%s: unexpected argument %q\n", prog, fs.Arg(0))
		return 2
	}
	if *hook {
		return runHookCmd(*dbFlag)
	}

	db, code := resolveDatabase(*dbFlag, false)
	if code != 0 {
		return code
	}
	if *update {
		if _, err := exec.LookPath(gitBin); err != nil {
			logf("%s: not found in PATH", gitBin)
			return 1
		}
	}

	lockFile, locked, err := tryLock(syncLockPath(db))
	if err != nil {
		logf("cannot acquire sync lock: %v", err)
		return 1
	}
	if !locked {
		logf("another syncer is already running for %s; skipping", db)
		return 0
	}
	defer unlock(lockFile)

	ctx, stop, sigCode := signalContext()
	defer stop()

	cfg := syncConfig{
		database: db,
		update:   *update,
		interval: *interval,
		jobs:     *jobs,
	}
	code, stopped := runLoop(ctx, cfg)
	// a signal ends a loop cleanly, but cuts a one-shot pass short
	if stopped && cfg.interval == 0 {
		return sigCode()
	}
	return code
}

func runHookCmd(dbFlag string) int {
	db, code := resolveDatabase(dbFlag, true)
	if code != 0 {
		return code
	}
	ctx, stop, sigCode := signalContext()
	defer stop()
	if err := runHook(ctx, db); err != nil {
		if errors.Is(err, errStopped) {
			return sigCode()
		}
		logf("gitview: %v", err)
		return 1
	}
	return 0
}

func runHookWorkerCmd(db string) int {
	db, code := resolveDatabase(db, true)
	if code != 0 {
		return code
	}
	ctx, stop, sigCode := signalContext()
	defer stop()
	if err := runHookWorker(ctx, db); err != nil {
		if errors.Is(err, errStopped) {
			logf("worker stopped by signal")
			return sigCode()
		}
		logf("worker: %v", err)
		return 1
	}
	return 0
}
