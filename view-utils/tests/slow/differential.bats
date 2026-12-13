#!/usr/bin/env bats
load ../helper.bash
load ../lib/sync.bash

@test "slow: seeded index, query pages and incremental/full equivalence" {
	local first=${VIEW_TEST_SEED:-1} count=24 seed d n repo db
	[[ $first =~ ^[0-9]{1,9}$ ]] || fail 'VIEW_TEST_SEED must be a decimal integer in 0..999999999'
	first=$((10#$first))
	if [[ -n ${VIEW_TEST_SEED:-} ]]; then count=1; fi
	for ((seed = first; seed < first + count; seed++)); do
		d=$BATS_TEST_TMPDIR/$seed
		mkdir "$d"
		n=$((36 + seed % 16))
		repo=$d/random.git
		db=$d/db
		echo "replay: VIEW_TEST_SEED=$seed just test-slow"
		"$genrepo" random --seed "$seed" --commits "$n" --out "$d/start"
		git clone -q --mirror "$d/start" "$repo"
		"$index" -t "$db" -a "$repo"
		for state in initial incremental; do
			if [[ $state == incremental ]]; then
				"$genrepo" random --seed "$seed" --commits "$((n + 8))" --out "$d/end"
				git -C "$repo" fetch -q "$d/end" 'refs/heads/*:refs/heads/*'
			fi
			"$index" -t "$db" random
			assert_clean "$db"
			GIT_DIR=$repo python3 -B "$test_root/random-queries.py" "$query" "$db" random "$seed"
		done
		assert_full "$db" "$repo" random
	done
}

@test "slow: batch sizes 1, 2 and 8 recover from every phase" {
	local batch phase dir
	for batch in 1 2 8; do
		for phase in walk backfill publish; do
			echo "batch=$batch phase=$phase"
			dir=$BATS_TEST_TMPDIR/$batch-$phase
			mirror "$dir"
			rewind "$dir"
			VIEW_INDEX_TEST_BATCH=$batch "$index_test" -t "$dir/db" merges
			restore "$dir"
			run env VIEW_INDEX_TEST_BATCH="$batch" VIEW_INDEX_TEST_CRASH="$phase" "$index_test" -t "$dir/db" merges
			assert_equal "$status" 137
			VIEW_INDEX_TEST_BATCH=$batch "$index_test" -t "$dir/db" merges
			assert_full "$dir/db" "$dir/merges.git" merges
		done
	done
}

@test "slow: genrepo accepts the 8192 upper bound" {
	local d=$BATS_TEST_TMPDIR
	"$genrepo" linear --commits 8192 --out "$d/linear"
	assert_equal "$(git -C "$d/linear" rev-list --count --all)" 8192
	"$genrepo" random --commits 8192 --out "$d/random"
	assert_equal "$(git -C "$d/random" rev-list --count --all)" 8192
	"$genrepo" refs --refs 8192 --out "$d/refs"
	assert_equal "$(git -C "$d/refs" for-each-ref | wc -l | tr -d ' ')" 8193
}
