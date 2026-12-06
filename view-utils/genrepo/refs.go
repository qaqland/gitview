// refs exercises the ref side of the UI: a single parentless commit with no
// history behind it, and branches, lightweight tags and annotated tags that
// all resolve to that one commit.
//
// Example: refs --refs 10 (includes main: 11 refs, 1 commit)
//
//	ref                        kind
//	main                       branch (not counted)
//	branch-00001               branch (10%)
//	annotated-00001 .. 00004   annotated tag (40%)
//	tag-00001 .. tag-00005     lightweight tag (rest, 50% here)
//
// The ten requested refs split 1 / 4 / 5; see genRefs for the split rule.

package main

import (
	"flag"
	"fmt"
)

func init() {
	register("refs", "generate branches and tags on one commit", setupRefs)
}

func setupRefs(fs *flag.FlagSet) generator {
	refs := countFlag(fs, "refs", "number of refs in addition to main")
	return func(s *stream) {
		genRefs(s, *refs)
	}
}

func genRefs(s *stream, refs int) {
	s.commit(mainBranch, "initial")
	s.write("my.txt", "initial")

	branches, annotated := refs/10, refs*4/10
	lightweight := refs - branches - annotated
	for i := 1; i <= branches; i++ {
		s.head(fmt.Sprintf("branch-%05d", i), mainBranch)
	}
	for i := 1; i <= lightweight; i++ {
		s.lightTag(fmt.Sprintf("tag-%05d", i))
	}
	for i := 1; i <= annotated; i++ {
		name := fmt.Sprintf("annotated-%05d", i)
		s.annotTag(name, fmt.Sprintf("annotated tag %05d", i))
	}
}
