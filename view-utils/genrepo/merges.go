package main

import "strconv"

func init() { register("merges", "generate a small history with merges and path changes", runMerges) }

func runMerges(opts *options, args []string) error {
	if err := opts.parse(args); err != nil {
		return err
	}
	return createRepo(opts.out, merges)
}

func merges(s *stream) {
	const main = "refs/heads/main"
	t := epoch
	tick := func() int { t += 60; return t }
	commit := func(branch, subject string) { s.commit(branch, subject+"\n", tick()) }
	tag := func(name string) { s.ref("refs/tags/"+name, main) }

	commit("main", "c1")
	for _, path := range []string{"a", "b", "src/lib.c", "docs/readme", "docs/with space.txt", "docs/中文.md"} {
		s.file(path, "1\n")
	}
	commit("main", "c2")
	s.file("src/lib.c", "1\n2\n")
	tag("v0.1")

	// s1 and c3 have the same first-parent depth but touch different files.
	commit("side", "s1")
	s.line("from " + main)
	s.file("src/lib.c", "1\n2\nside\n")
	s.file("src/side.c", "1\n")
	commit("side", "s2")
	s.file("a", "1\nside\n")
	commit("main", "c3")
	s.file("docs/readme", "1\n2\n")
	tag("v0.2")

	// fast-import takes the tree from the first parent: spell out the merge diff.
	commit("main", "merge side")
	s.line("merge refs/heads/side")
	s.file("a", "1\nside\n")
	s.file("src/lib.c", "1\n2\nside\n")
	s.file("src/side.c", "1\n")

	// a becomes a directory in two commits; b does so in a single commit.
	commit("main", "c5")
	s.line("D a")
	commit("main", "c6")
	s.file("a/inner.txt", "1\n")
	commit("main", "c6b")
	s.line("D b")
	s.file("b/inner.txt", "1\n")

	commit("topic", "t1") // never merged
	s.line("from " + main)
	s.file("src/lib.c", "1\n2\nside\ntopic\n")
	commit("main", "c7")
	s.file("src/deep/x/y.c", "1\n")
	commit("main", "c8")
	s.line("D src/side.c")
	s.tag("v1.0", main, "v1.0\n", tick())
	commit("main", "c9")
	s.file("src/side.c", "2\n")
	commit("main", "c10")
	s.file("a/inner.txt", "1\n2\n")

	commit("side2", "u1")
	s.line("from " + main)
	s.file("src/side2/new.c", "1\n")
	commit("side2", "u2")
	s.file("src/side2/new.c", "1\n2\n")
	commit("main", "c11")
	s.file("docs/with space.txt", "1\n2\n")
	commit("main", "merge side2")
	s.line("merge refs/heads/side2")
	s.file("src/side2/new.c", "1\n2\n")

	// Append to alternating paths to provide multiple pages of path history.
	paths := [...]string{"src/lib.c", "docs/readme", "src/deep/x/y.c", "a/inner.txt", "docs/中文.md"}
	contents := [...]string{"1\n2\nside\n", "1\n2\n", "1\n", "1\n2\n", "1\n"}
	for i := 1; i <= 40; i++ {
		j := i % len(paths)
		n := strconv.Itoa(i)
		commit("main", "n"+n)
		contents[j] += n + "\n"
		s.file(paths[j], contents[j])
	}
	tag("v2.0")
}
