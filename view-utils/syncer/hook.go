package main

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
)

func normalizePath(p string) (string, error) {
	abs, err := filepath.Abs(p)
	if err != nil {
		return "", err
	}
	real, err := filepath.EvalSymlinks(abs)
	if err != nil {
		return abs, nil
	}
	return real, nil
}

func gitDirFromEnv() (string, error) {
	gd := os.Getenv("GIT_DIR")
	if gd == "" {
		return "", errors.New("-H must run from a git hook (GIT_DIR not set)")
	}
	return normalizePath(gd)
}

func runHook(ctx context.Context, database string) error {
	gitDir, err := gitDirFromEnv()
	if err != nil {
		return err
	}
	absDB, err := filepath.Abs(database)
	if err != nil {
		return fmt.Errorf("cannot resolve database path: %w", err)
	}

	repos, err := listRepositories(ctx, absDB, cleanGitEnv())
	if err != nil {
		if errors.Is(err, errStopped) {
			return err
		}
		return fmt.Errorf("cannot list repositories: %w", err)
	}

	var matched *repoEntry
	for i := range repos {
		norm, err := normalizePath(repos[i].path)
		if err != nil {
			continue
		}
		if norm == gitDir {
			matched = &repos[i]
			break
		}
	}
	if matched == nil {
		// core.hooksPath may cover more repositories than the index holds.
		return nil
	}

	if err := enqueue(hookQueueDir(absDB), matched.name); err != nil {
		return fmt.Errorf("%s: cannot queue: %w", matched.name, err)
	}
	// start a detached worker, so the push never waits for view-index.
	if err := startHookWorker(absDB); err != nil {
		return fmt.Errorf("%s: queued, but cannot start the worker: %w", matched.name, err)
	}
	logf("gitview: %s: queued for indexing", matched.name)
	return nil
}
