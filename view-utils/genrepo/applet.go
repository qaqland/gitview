package main

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"sort"
)

type applet struct {
	desc string
	run  func(*options, []string) error
}

var applets = make(map[string]applet)

func register(name, desc string, run func(*options, []string) error) {
	if _, exists := applets[name]; exists {
		panic("duplicate applet: " + name)
	}
	applets[name] = applet{desc, run}
}

func usage(w io.Writer) {
	fmt.Fprintln(w, "usage: genrepo <applet> [options]\n\napplets:")
	names := make([]string, 0, len(applets))
	for name := range applets {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		fmt.Fprintf(w, "  %-8s %s\n", name, applets[name].desc)
	}
	fmt.Fprintln(w, "\nUse 'genrepo help <applet>' for options.")
}

type options struct {
	*flag.FlagSet
	out string
}

func newOptions(name, desc string, w io.Writer) *options {
	o := &options{FlagSet: flag.NewFlagSet("genrepo "+name, flag.ContinueOnError)}
	o.SetOutput(w)
	o.StringVar(&o.out, "out", "", "new repository directory (must not exist)")
	o.Usage = func() {
		fmt.Fprintf(w, "usage: %s [options]\n%s\n\n", o.Name(), desc)
		o.PrintDefaults()
	}
	return o
}

const (
	defaultCount = 1 << 10
	maxCount     = 1 << 13
)

func (o *options) count(name, desc string) *int {
	return o.Int(name, defaultCount, fmt.Sprintf("%s (1..%d)", desc, maxCount))
}

func (o *options) checkCount(name string, n int) error {
	if n < 1 || n > maxCount {
		return o.invalid(fmt.Sprintf("--%s must be in the range 1..%d", name, maxCount))
	}
	return nil
}

var errUsage = errors.New("invalid arguments")

func (o *options) invalid(message string) error {
	fmt.Fprintf(o.Output(), "%s: %s\n", o.Name(), message)
	o.Usage()
	return errUsage
}

func (o *options) parse(args []string) error {
	if err := o.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return err
		}
		return errUsage // flag already printed the error and usage
	}
	if o.NArg() != 0 {
		return o.invalid(fmt.Sprintf("unexpected argument %q", o.Arg(0)))
	}
	if o.out == "" {
		return o.invalid("--out is required")
	}
	return nil
}
