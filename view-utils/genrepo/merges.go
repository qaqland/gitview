// merges puts two merges on main's first-parent chain and leaves topic
// unmerged. Each branch writes its own file; each merge brings in just
// the file written by its second parent.
//
//	*   merge side2 (main)
//	|\
//	| * u1 (side2)
//	* | m3
//	|/
//	| * t1 (topic)
//	|/
//	*   merge side
//	|\
//	| * s1 (side)
//	* | m2
//	|/
//	* m1

package main

import "flag"

func init() {
	register("merges", "generate two merges and an unmerged branch", setupMerges)
}

func setupMerges(*flag.FlagSet) generator {
	return merges
}

func merges(s *stream) {
	s.commit(mainBranch, "m1")
	s.write("main.txt", "1\n")

	s.commit("side", "s1")
	s.from(mainBranch)
	s.write("side.txt", "side\n")

	s.commit(mainBranch, "m2")
	s.write("main.txt", "2\n")

	s.commit(mainBranch, "merge side")
	s.merge("side")
	s.write("side.txt", "side\n")

	s.commit("topic", "t1")
	s.from(mainBranch)
	s.write("topic.txt", "topic\n")

	s.commit("side2", "u1")
	s.from(mainBranch)
	s.write("side2.txt", "side2\n")

	s.commit(mainBranch, "m3")
	s.write("main.txt", "3\n")

	s.commit(mainBranch, "merge side2")
	s.merge("side2")
	s.write("side2.txt", "side2\n")
}
