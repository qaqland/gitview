package main

import (
	"bufio"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

func createRepo(out string, generate func(*stream)) error {
	out, err := filepath.Abs(out)
	if err != nil {
		return err
	}
	// Never reuse or delete the caller's existing repository.
	if err := os.Mkdir(out, 0755); err != nil {
		return err
	}
	git := func(args ...string) *exec.Cmd {
		cmd := exec.Command("git", args...)
		cmd.Dir = out
		// Ignore ambient GIT_DIR/GIT_WORK_TREE and user config: the fixture
		// must not write elsewhere or vary with the caller's Git setup.
		for _, e := range os.Environ() {
			if !strings.HasPrefix(e, "GIT_") {
				cmd.Env = append(cmd.Env, e)
			}
		}
		cmd.Env = append(cmd.Env, "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL="+os.DevNull)
		cmd.Stderr = os.Stderr
		return cmd
	}
	if err := git("init", "-q", "--template=", "-b", "main").Run(); err != nil {
		return fmt.Errorf("git init: %w", err)
	}
	cmd := git("fast-import", "--quiet", "--done")
	in, err := cmd.StdinPipe()
	if err != nil {
		return err
	}
	if err := cmd.Start(); err != nil {
		return err
	}
	s := &stream{Writer: bufio.NewWriter(in), refs: make(map[string]struct{})}
	generate(s)
	s.line("done")
	writeErr := s.Flush()
	closeErr := in.Close()
	if err := cmd.Wait(); err != nil {
		return fmt.Errorf("git fast-import: %w", err)
	}
	if err := errors.Join(writeErr, closeErr); err != nil {
		return err
	}
	if err := git("reset", "--hard", "--quiet", "HEAD").Run(); err != nil {
		return err
	}
	fmt.Printf("created %q: commits=%d refs=%d\n", out, s.commits, len(s.refs))
	return nil
}
