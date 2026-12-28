#!/usr/bin/env bats
# Readers and writers while a sync is paused or killed at a phase.
load helper.bash
load lib/sync.bash

published() {
	sqlite3 -readonly "$dir/db" '
		SELECT published_commit_id
		     , synced_at
		  FROM repositories;
		SELECT full_name
		     , commit_id
		  FROM refs
		 ORDER BY full_name;'
}

# A fresh mirror for $phase. For "incremental", the previous publication is
# main~2 ($old) and main has moved on; $tip is the commit the sync adds.
prepare() {
	dir=$BATS_TEST_TMPDIR/$phase
	repo=$dir/merges.git
	mirror "$dir"
	if [[ $1 == incremental ]]; then
		rewind "$dir"
		"$index" -t "$dir/db" merges
		old=$(git -C "$repo" rev-parse main)
		restore "$dir"
	fi
	tip=$(git -C "$repo" rev-parse main)
}

# The new tip is in the database but not reachable by hash. The row check
# keeps the second one from passing vacuously.
assert_tip_staged() {
	assert_equal "$(sqlite3 "$dir/db" "SELECT COUNT(*) FROM commits WHERE commit_hash = '$tip';")" 1
	run timeout 5 "$query" -t "$dir/db" -r "$tip" merges
	assert_failure 1
	assert_output --partial 'revision not found'
}

@test "paused first sync: nothing is visible at any phase" {
	local phase dir repo tip
	for phase in walk backfill publish; do
		echo "phase: $phase"
		prepare first
		pause_writer
		assert_tip_staged
		run timeout 5 "$query" -t "$dir/db" merges
		assert_failure 1
		assert_output --partial 'revision not found'
		release_writer
	done
}

@test "paused incremental sync: readers keep the previous tip and history" {
	local phase dir repo tip old history
	for phase in walk backfill publish; do
		echo "phase: $phase"
		prepare incremental
		history=$(git -C "$repo" rev-list --first-parent "$old" -- main.txt)
		pause_writer
		assert_tip_staged
		run timeout 5 "$query" -t "$dir/db" merges
		assert_success
		assert_output "$old"
		run timeout 5 "$query" -t "$dir/db" -n 200 merges -- main.txt
		assert_success
		assert_output "$history"
		release_writer
	done
}

@test "paused sync: -l and -s work and report the previous sync" {
	local phase dir repo tip old before_status
	for phase in walk backfill publish; do
		echo "phase: $phase"
		prepare incremental
		before_status=$("$index" -t "$dir/db" -s merges)
		pause_writer
		run timeout 5 "$index" -t "$dir/db" -l
		assert_success
		assert_output --partial merges
		run timeout 5 "$index" -t "$dir/db" -s merges
		assert_success
		assert_output "$before_status"
		release_writer
	done
}

@test "killed first sync: -s ignores unpublished rows" {
	local phase=walk dir repo tip
	prepare first
	pause_writer
	kill_writer
	assert_tip_staged
	run "$index" -t "$dir/db" -s merges
	assert_success
	assert_output --partial 'synced:     never'
	assert_output --partial 'commits:    0'
	assert_output --partial 'changes:    0'
	assert_output --partial 'references: 0 (branches: 0, tags: 0)'
}

@test "killed sync: the previous publication is unchanged" {
	local phase dir repo tip old before
	for phase in walk backfill publish; do
		echo "phase: $phase"
		prepare incremental
		before=$(published)
		pause_writer
		kill_writer
		assert_equal "$(published)" "$before"
		assert_equal "$(sqlite3 "$dir/db" 'PRAGMA integrity_check;')" ok
		assert_tip_staged
	done
}

@test "killed sync: the next sync publishes a complete index" {
	local phase dir repo tip old
	for phase in walk backfill publish; do
		echo "phase: $phase"
		prepare incremental
		pause_writer
		kill_writer
		"$index" -t "$dir/db" merges
		run "$query" -t "$dir/db" merges
		assert_success
		assert_output "$tip"
		assert_full "$dir/db" "$repo" merges
	done
}

@test "released sync: publishes the new tip and a complete index" {
	local phase dir repo tip old
	for phase in walk backfill publish; do
		echo "phase: $phase"
		prepare incremental
		pause_writer
		release_writer
		run "$query" -t "$dir/db" merges
		assert_success
		assert_output "$tip"
		run "$query" -t "$dir/db" -n 200 merges -- main.txt
		assert_success
		assert_output "$(git -C "$repo" rev-list --first-parent main -- main.txt)"
		assert_full "$dir/db" "$repo" merges
	done
}

@test "paused sync: published refs and synced_at describe the snapshot, not the later COMMIT" {
	local dir=$BATS_TEST_TMPDIR phase=walk tip before ready synced
	mirror "$dir"
	before=$(date +%s)
	pause_writer
	ready=$(date +%s)
	tip=$(git -C "$dir/merges.git" rev-parse main)
	git -C "$dir/merges.git" update-ref refs/heads/main main~1
	# synced_at is second-granular. Release in a distinguishable second,
	# after the ref changed, without guessing when the writer read refs.
	await later_than "$ready"
	release_writer
	synced=$(sqlite3 "$dir/db" 'SELECT synced_at FROM repositories;')
	((before <= synced && synced <= ready))
	run "$query" -t "$dir/db" merges
	assert_success
	assert_output "$tip"
	"$index" -t "$dir/db" merges
	run "$query" -t "$dir/db" merges
	assert_success
	assert_output "$(git -C "$dir/merges.git" rev-parse main)"
}

later_than() { [[ $(date +%s) -gt $1 ]]; }

# Start a second writer while one is paused after backfill; it must report
# that it is waiting.
start_waiter() {
	"$index" -t "$dir/db" "$@" >"$dir/waiter.log" 2>&1 3>&- &
	waiter=$!
	await grep -q waiting "$dir/waiter.log"
}

@test "writers: a second sync waits for the running one" {
	local dir=$BATS_TEST_TMPDIR phase=backfill
	mirror "$dir"
	pause_writer
	start_waiter merges
	release_writer
	wait "$waiter"
	waiter=''
	assert_full "$dir/db" "$dir/merges.git" merges
}

@test "writers: removal waits for the running sync" {
	local dir=$BATS_TEST_TMPDIR phase=backfill
	mirror "$dir"
	pause_writer
	start_waiter -r merges
	release_writer
	wait "$waiter"
	waiter=''
	assert_equal "$(sqlite3 "$dir/db" 'SELECT COUNT(*) FROM repositories;')" 0
}

@test "writers: registration waits, and proceeds when the holder is killed" {
	local dir=$BATS_TEST_TMPDIR phase=backfill
	mirror "$dir"
	pause_writer
	start_waiter -a "$repos/linear"
	kill_writer
	wait "$waiter"
	waiter=''
	assert_equal "$(sqlite3 "$dir/db" 'SELECT COUNT(*) FROM repositories;')" 2
	"$index" -t "$dir/db" merges
	assert_full "$dir/db" "$dir/merges.git" merges
}
