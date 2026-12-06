// paths shows how paths change on one branch, with no merges or tags.
//
//	commit       change
//	initial      create a, b, note.txt and two fixed name examples under docs/
//	remove a     leave a absent for one commit
//	nest a       create a/inner.txt
//	nest b       replace b with b/inner.txt in the same commit
//	remove note  delete note.txt
//	restore note re-create the same path with different content

package main

import "flag"

func init() {
	register("paths", "generate a linear history of path changes", setupPaths)
}

func setupPaths(*flag.FlagSet) generator {
	return paths
}

func paths(s *stream) {
	const note = "note.txt"

	s.commit(mainBranch, "initial")
	s.write("a", "a\n")
	s.write("b", "b\n")
	s.write(note, "first\n")
	s.write("docs/with space.txt", "text\n")
	s.write("docs/中文.md", "text\n")

	s.commit(mainBranch, "remove a")
	s.remove("a")

	s.commit(mainBranch, "nest a")
	s.write("a/inner.txt", "a\n")

	s.commit(mainBranch, "nest b")
	s.remove("b")
	s.write("b/inner.txt", "b\n")

	s.commit(mainBranch, "remove note")
	s.remove(note)

	s.commit(mainBranch, "restore note")
	s.write(note, "second\n")
}
