// Command genrepo creates deterministic Git repositories for GitView tests.
//
// Each fixture file defines one scenario. Keep unrelated behaviors separate.
package main

import (
	"bufio"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
)

func main() {
	args := os.Args[1:]
	if len(args) == 0 {
		usage()
		return
	}
	name := args[0]
	if name == "-h" || name == "--help" {
		usage()
		return
	}
	a, ok := applets[name]
	if !ok {
		fmt.Fprintf(os.Stderr, "genrepo: unknown applet %q\n", name)
		usage()
		os.Exit(2)
	}
	os.Exit(a.run(name, args[1:]))
}

func usage() {
	fmt.Fprintln(os.Stderr, "usage: genrepo <applet> [options]\n\napplets:")
	names := make([]string, 0, len(applets))
	for name := range applets {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		fmt.Fprintf(os.Stderr, "  %-8s %s\n", name, applets[name].desc)
	}
	fmt.Fprintln(os.Stderr, "\nUse 'genrepo <applet> -h' for options.")
}

type generator func(*stream)

type applet struct {
	desc  string
	setup func(*flag.FlagSet) generator
}

var applets = make(map[string]applet)

func register(name, desc string, setup func(*flag.FlagSet) generator) {
	if _, exists := applets[name]; exists {
		panic("duplicate applet: " + name)
	}
	applets[name] = applet{desc, setup}
}

func (a applet) run(name string, args []string) int {
	fs := flag.NewFlagSet("genrepo "+name, flag.ExitOnError)
	fs.Usage = func() {
		fmt.Fprintf(os.Stderr, "usage: %s [options]\n%s\n\n", fs.Name(), a.desc)
		fs.PrintDefaults()
	}
	out := fs.String("out", "", "new repository directory (must not exist)")
	objectFormat := shaFlag(fs)
	gen := a.setup(fs)
	fs.Parse(args)
	if fs.NArg() != 0 {
		fmt.Fprintf(os.Stderr, "%s: unexpected argument %q\n", fs.Name(), fs.Arg(0))
		return 2
	}
	if *out == "" {
		fmt.Fprintf(os.Stderr, "%s: -out is required\n", fs.Name())
		return 2
	}

	st, err := createRepo(*out, *objectFormat, gen)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		return 1
	}
	fmt.Printf("created %q: commits=%d refs=%d\n", st.path, st.commits, st.refs)
	return 0
}

func shaFlag(fs *flag.FlagSet) *string {
	var format string
	fs.Func("sha", "object hash algorithm: 1 or 256 (default: Git's default)", func(raw string) error {
		switch raw {
		case "1":
			format = "sha1"
		case "256":
			format = "sha256"
		default:
			return errors.New("must be 1 or 256")
		}
		return nil
	})
	return &format
}

func countFlag(fs *flag.FlagSet, name, desc string) *int {
	const defaultCount, maxCount = 1024, 8192
	n := defaultCount
	help := fmt.Sprintf("%s (1..%d) (default %d)", desc, maxCount, defaultCount)
	fs.Func(name, help, func(raw string) error {
		v, err := strconv.Atoi(raw)
		if err != nil || v < 1 || v > maxCount {
			return fmt.Errorf("must be an integer in the range 1..%d", maxCount)
		}
		n = v
		return nil
	})
	return &n
}

const (
	mainBranch = "main"
	epoch      = 1800000000 // 2027-01-15 08:00 UTC
	identity   = "qaqland <test@qaq.land>"
)

type stream struct {
	w       *bufio.Writer
	commits int
	refs    map[string]struct{}
	at      int // timestamp of the last commit or tag
}

func (s *stream) line(line string) {
	s.w.WriteString(line)
	s.w.WriteByte('\n')
}

func (s *stream) data(text string) {
	fmt.Fprintf(s.w, "data %d\n", len(text))
	s.line(text)
}

func (s *stream) tick() int {
	s.at += 60
	return s.at
}

func (s *stream) commit(branch, message string) {
	ref := "refs/heads/" + branch
	s.commits++
	s.refs[ref] = struct{}{}
	s.line("commit " + ref)
	fmt.Fprintf(s.w, "committer %s %d +0000\n", identity, s.tick())
	s.data(message)
}

func (s *stream) from(branch string) {
	s.line("from refs/heads/" + branch)
}

func (s *stream) merge(branch string) {
	s.line("merge refs/heads/" + branch)
}

func (s *stream) write(path, content string) {
	s.line("M 100644 inline " + path)
	s.data(content)
}

func (s *stream) remove(path string) {
	s.line("D " + path)
}

func (s *stream) rename(from, to string) {
	s.line("R " + from + " " + to)
}

func (s *stream) ref(ref, from string) {
	s.refs[ref] = struct{}{}
	s.line("reset " + ref)
	s.line("from " + from)
}

func (s *stream) head(branch, from string) {
	s.ref("refs/heads/"+branch, "refs/heads/"+from)
}

func (s *stream) lightTag(name string) {
	s.ref("refs/tags/"+name, "refs/heads/"+mainBranch)
}

func (s *stream) annotTag(name, message string) {
	s.refs["refs/tags/"+name] = struct{}{}
	s.line("tag " + name)
	s.line("from refs/heads/" + mainBranch)
	fmt.Fprintf(s.w, "tagger %s %d +0000\n", identity, s.tick())
	s.data(message)
}

type stats struct {
	path    string
	commits int
	refs    int
}

// Leave the new directory in place if generation fails.
func createRepo(out, objectFormat string, gen generator) (stats, error) {
	out, err := filepath.Abs(out)
	if err != nil {
		return stats{}, err
	}
	if err := os.Mkdir(out, 0755); err != nil {
		return stats{}, err
	}
	initArgs := []string{"init", "-q", "--template=", "-b", mainBranch}
	if objectFormat != "" {
		initArgs = append(initArgs, "--object-format="+objectFormat)
	}
	if err := gitIn(out, initArgs...).Run(); err != nil {
		return stats{}, fmt.Errorf("git init: %w", err)
	}
	s, err := importHistory(out, gen)
	if err != nil {
		return stats{}, err
	}
	if err := gitIn(out, "reset", "--hard", "--quiet", "HEAD").Run(); err != nil {
		return stats{}, err
	}
	return stats{out, s.commits, len(s.refs)}, nil
}

// Ignore the caller's Git environment and configuration.
func gitIn(dir string, args ...string) *exec.Cmd {
	cmd := exec.Command("git", args...)
	cmd.Dir = dir
	for _, e := range os.Environ() {
		if !strings.HasPrefix(e, "GIT_") {
			cmd.Env = append(cmd.Env, e)
		}
	}
	cmd.Env = append(cmd.Env, "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL="+os.DevNull)
	cmd.Stderr = os.Stderr
	return cmd
}

func importHistory(dir string, gen generator) (*stream, error) {
	cmd := gitIn(dir, "fast-import", "--quiet", "--done")
	in, err := cmd.StdinPipe()
	if err != nil {
		return nil, err
	}
	if err := cmd.Start(); err != nil {
		return nil, err
	}
	s := &stream{w: bufio.NewWriter(in), refs: make(map[string]struct{}), at: epoch}
	gen(s)
	s.line("done")
	writeErr := s.w.Flush()
	closeErr := in.Close()
	waitErr := cmd.Wait()
	if waitErr != nil {
		return nil, fmt.Errorf("git fast-import: %w", waitErr)
	}
	// bufio.Writer remembers the first write error until Flush.
	if err := errors.Join(writeErr, closeErr); err != nil {
		return nil, err
	}
	return s, nil
}
