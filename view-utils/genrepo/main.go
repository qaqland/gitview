// Command genrepo creates deterministic Git repositories for gitview tests.
package main

import (
	"errors"
	"flag"
	"fmt"
	"os"
)

func main() { os.Exit(run(os.Args[1:])) }

func run(args []string) int {
	if len(args) == 0 {
		usage(os.Stderr)
		return 2
	}
	switch args[0] {
	case "-h", "--help":
		usage(os.Stdout)
		return 0
	case "help":
		if len(args) != 2 {
			usage(os.Stderr)
			return 2
		}
		args = []string{args[1], "--help"}
	}
	name := args[0]
	a, ok := applets[name]
	if !ok {
		fmt.Fprintf(os.Stderr, "genrepo: unknown applet %q\n", name)
		usage(os.Stderr)
		return 2
	}
	w := os.Stderr
	if len(args) == 2 && (args[1] == "-h" || args[1] == "--help") {
		w = os.Stdout
	}
	opts := newOptions(name, a.desc, w)
	err := a.run(opts, args[1:])
	switch {
	case err == nil, errors.Is(err, flag.ErrHelp):
		return 0
	case errors.Is(err, errUsage):
		return 2
	default:
		fmt.Fprintln(os.Stderr, err)
		return 1
	}
}
