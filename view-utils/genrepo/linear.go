// linear is the simplest history gitview sees: one branch, one commit per
// step, no merges or tags. Each commit m-NNNNNNN writes c-NNNNNNN to the file
// named after its step: N.txt, or my.txt when the step is a multiple of ten.
// So 10.txt and its multiples never exist, and above 100 commits the 90
// numeric paths are reused.
//
// Example: linear --commits 11 (newest first)
//
//	  commit               file written
//	* m-0000011 (main)     11.txt
//	|
//	* m-0000010            my.txt
//	|
//	* m-0000009            9.txt
//	:
//	* m-0000002            2.txt
//	|
//	* m-0000001            1.txt
//
// Final tree: 1.txt through 9.txt, my.txt and 11.txt; no 10.txt.

package main

import (
	"flag"
	"fmt"
)

func init() {
	register("linear", "generate a linear commit history", setupLinear)
}

func setupLinear(fs *flag.FlagSet) generator {
	commits := countFlag(fs, "commits", "number of commits")
	return func(s *stream) {
		linear(s, *commits)
	}
}

func linear(s *stream, commits int) {
	for i := 1; i <= commits; i++ {
		s.commit(mainBranch, fmt.Sprintf("m-%07d", i))
		s.write(linearPath(i), fmt.Sprintf("c-%07d", i))
	}
}

func linearPath(i int) string {
	if i%10 == 0 {
		return "my.txt"
	}
	return fmt.Sprintf("%d.txt", i%100)
}
