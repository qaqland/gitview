package main

import "fmt"

func init() { register("refs", "generate branches and tags on one commit", runRefs) }

func runRefs(opts *options, args []string) error {
	refs := opts.count("refs", "number of refs in addition to main")
	if err := opts.parse(args); err != nil {
		return err
	}
	if err := opts.checkCount("refs", *refs); err != nil {
		return err
	}
	return createRepo(opts.out, func(s *stream) { generateRefs(s, *refs) })
}

func generateRefs(s *stream, refs int) {
	const main = "refs/heads/main"
	s.commit("main", "initial", epoch)
	s.file("my.txt", "initial")
	branches, annotated := refs/10, refs*4/10
	for i := 1; i <= branches; i++ {
		s.ref(fmt.Sprintf("refs/heads/branch-%05d", i), main)
	}
	for i := 1; i <= refs-branches-annotated; i++ {
		s.ref(fmt.Sprintf("refs/tags/tag-%05d", i), main)
	}
	for i := 1; i <= annotated; i++ {
		s.tag(fmt.Sprintf("annotated-%05d", i), main, fmt.Sprintf("annotated tag %05d", i), epoch)
	}
}
