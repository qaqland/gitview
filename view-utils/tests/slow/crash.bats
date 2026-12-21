#!/usr/bin/env bats
# Exhaustive per-WAL-commit SIGKILL crash-recovery sweeps for view-index.
load ../helper.bash
load ../lib/sync.bash

# What a reader gets for the default branch and for the new tip by hash.
reader_refs() {
	"$query" -t "$1/db" -r refs/heads/main merges 2>&1 || true
	"$query" -t "$1/db" -r "$2" merges 2>&1 || true
}

synced_at() {
	sqlite3 "$1/db" "SELECT synced_at FROM repositories;"
}

# Sync a fresh copy of base.db, killed after WAL commit N. One row per
# transaction gives the small fixture enough kill points.
crash_after() {
	rm -f "$1/db" "$1/db-wal" "$1/db-shm"
	sqlite3 "$1/base.db" ".backup '$1/db'"
	run env VIEW_INDEX_TEST_BATCH=1 VIEW_INDEX_TEST_CRASH="$2" "$index_test" -t "$1/db" merges
}

# Kill the sync from base.db after every commit in turn. Readers must see
# either all of the base version or all of the new one, and the next sync
# must end up as a full sync would.
assert_crashes_recover() {
	local dir=$1 tip full before synced n
	tip=$(git -C "$dir/merges.git" rev-parse main)
	full=$(full_dump)
	sqlite3 "$dir/base.db" 'UPDATE repositories SET synced_at = 1 WHERE synced_at IS NOT NULL;'
	sqlite3 "$dir/base.db" ".backup '$dir/db'"
	before=$(reader_refs "$dir" "$tip")
	synced=$(synced_at "$dir")

	for ((n = 1; ; n++)); do
		((n <= 1024)) || fail 'sync did not finish within 1024 WAL commits'
		echo "WAL commit $n: $dir"
		crash_after "$dir" "$n"
		((status == 0)) && break   # past the last commit
		assert_equal "$status" 137 # SIGKILL

		if [[ $(reader_refs "$dir" "$tip") == "$before" ]]; then
			assert_equal "$(synced_at "$dir")" "$synced"
		else
			assert_equal "$(reader_refs "$dir" "$tip")" "$tip"$'\n'"$tip"
			[[ $(synced_at "$dir") != "$synced" ]] ||
				fail "commit $n: refs published without synced_at"
		fi

		run "$index" -t "$dir/db" merges
		assert_success
		assert_clean "$dir/db"
		assert_equal "$(dump "$dir/db")" "$full"
		run "$query" -t "$dir/db" -r "$tip" merges
		assert_success
		assert_output "$tip"
	done
	assert_equal "$(dump "$dir/db")" "$full"
	((n > 10)) || fail "only $((n - 1)) commits to abort after"
}

@test "slow: a first sync killed at any WAL commit recovers" {
	local dir=$BATS_TEST_TMPDIR/first
	mirror "$dir"
	sqlite3 "$dir/db" ".backup '$dir/base.db'"
	assert_crashes_recover "$dir"
}

@test "slow: an incremental sync killed at any WAL commit recovers" {
	local dir=$BATS_TEST_TMPDIR/incremental
	mirror "$dir"
	rewind "$dir"
	run "$index" -t "$dir/db" merges
	assert_success
	sqlite3 "$dir/db" ".backup '$dir/base.db'"
	restore "$dir"
	assert_crashes_recover "$dir"
}
