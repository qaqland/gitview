// random generates a branching history from a seed. One topic at a time forks
// from main; commits land on either branch until main merges the topic. Topic
// refs stay available. Every commit writes its own message to the same file, so
// from any tip the file's first-parent history is the full first-parent chain.
//
// Example: random --seed 1 --commits 7 (numbers are commit steps)
//
//	* 7 (main)
//	*   6 merges topic-2
//	|\
//	| * 2 (topic-2)
//	* | 5
//	* | 4
//	* | 3
//	|/
//	* 1
//
// The first-parent history of commit.txt on main is 7, 6, 5, 4, 3, 1.

package main

import (
	"flag"
	"fmt"
	"math/rand"
)

func init() {
	register("random", "generate a reproducible branching history", setupRandom)
}

func setupRandom(fs *flag.FlagSet) generator {
	seed := fs.Int64("seed", 1, "random seed (same seed has the same history prefix)")
	n := countFlag(fs, "commits", "number of commits")
	return func(s *stream) {
		random(s, *seed, *n)
	}
}

func random(s *stream, seed int64, n int) {
	r := rand.New(rand.NewSource(seed))
	side := ""
	nextFork, mergeAt := 2, 0
	for i := 1; i <= n; i++ {
		message := fmt.Sprintf("seed=%d commit=%d\n", seed, i)
		switch {
		case i == nextFork:
			side = fmt.Sprintf("topic-%d", i)
			s.commit(side, message)
			s.from(mainBranch)
			mergeAt = i + 3 + r.Intn(5)
		case i == mergeAt:
			s.commit(mainBranch, message)
			s.merge(side)
			nextFork = i + 2 + r.Intn(5)
		case i < mergeAt && r.Intn(2) == 0:
			s.commit(side, message)
		default:
			s.commit(mainBranch, message)
		}
		s.write("commit.txt", message)
	}
}
