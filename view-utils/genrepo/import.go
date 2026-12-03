package main

import (
	"bufio"
	"fmt"
)

const epoch = 1800000000
const identity = "qaqland <test@qaq.land>"

// bufio.Writer remembers the first write error until Flush.
type stream struct {
	*bufio.Writer
	commits int
	refs    map[string]struct{}
}

func (s *stream) line(line string) {
	s.WriteString(line)
	s.WriteByte('\n')
}

func (s *stream) data(text string) {
	fmt.Fprintf(s, "data %d\n", len(text))
	s.line(text)
}

func (s *stream) commit(branch, message string, timestamp int) {
	ref := "refs/heads/" + branch
	s.commits++
	s.refs[ref] = struct{}{}
	s.line("commit " + ref)
	fmt.Fprintf(s, "committer %s %d +0000\n", identity, timestamp)
	s.data(message)
}

func (s *stream) file(path, content string) {
	s.line("M 100644 inline " + path)
	s.data(content)
}

func (s *stream) ref(ref, from string) {
	s.refs[ref] = struct{}{}
	s.line("reset " + ref)
	s.line("from " + from)
}

func (s *stream) tag(name, from, message string, timestamp int) {
	s.refs["refs/tags/"+name] = struct{}{}
	s.line("tag " + name)
	s.line("from " + from)
	fmt.Fprintf(s, "tagger %s %d +0000\n", identity, timestamp)
	s.data(message)
}
