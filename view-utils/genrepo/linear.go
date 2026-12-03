package main

import "fmt"

func init() { register("linear", "generate a linear commit history", runLinear) }

func runLinear(opts *options, args []string) error {
	commits := opts.count("commits", "number of commits")
	if err := opts.parse(args); err != nil {
		return err
	}
	if err := opts.checkCount("commits", *commits); err != nil {
		return err
	}
	return createRepo(opts.out, func(s *stream) { linear(s, *commits) })
}

func linear(s *stream, commits int) {
	for i := 1; i <= commits; i++ {
		path := "my.txt"
		if i%10 != 0 {
			path = fmt.Sprintf("%d.txt", i%100)
		}
		s.commit("main", fmt.Sprintf("m-%07d", i), epoch+i)
		s.file(path, fmt.Sprintf("c-%07d", i))
	}
}
