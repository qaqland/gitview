#!/usr/bin/env bats
# view-index incremental sync, ref changes, rewinds, head fallback and failures.
load helper.bash
load lib/sync.bash

sync_merges() { "$index" -t "$dir/db" merges; }

published_mark() { sqlite3 "$dir/db" 'SELECT published_commit_id FROM repositories;'; }
synced_at() { sqlite3 "$dir/db" 'SELECT synced_at FROM repositories;'; }

@test "sync: an incremental sync matches a full sync" {
	local dir=$BATS_TEST_TMPDIR/inc
	mirror "$dir"
	rewind "$dir"
	run sync_merges
	assert_success
	restore "$dir"
	run sync_merges
	assert_success
	assert_full "$dir/db" "$dir/merges.git" merges
}

@test "sync: a small sync reports just the final WAL checkpoint" {
	local dir=$BATS_TEST_TMPDIR
	mirror "$dir"
	run sync_merges
	assert_success
	assert_output --regexp 'wal +: 1 checkpoint, [0-9]+\.[0-9]{2}s total'
	refute_output --partial 'checkpointing'
}

@test "sync: a stale lock file does not block the next writer" {
	local dir=$BATS_TEST_TMPDIR/lock
	mirror "$dir"
	# A stale file is not a held lock. The simultaneous-writer case uses
	# the deterministic pause handshake in concurrency.bats.
	printf 'stale\n' >"$dir/db.lock"
	run timeout 5 "$index" -t "$dir/db" merges
	assert_success
}

@test "refs-only sync: added, moved and deleted tags publish without backfill" {
	local dir=$BATS_TEST_TMPDIR repo=$BATS_TEST_TMPDIR/merges.git mark
	mirror "$dir"
	git -C "$repo" update-ref refs/tags/moved main~2
	git -C "$repo" update-ref refs/tags/deleted main~2
	sync_merges
	mark=$(published_mark)
	git -C "$repo" update-ref refs/tags/added main~1
	git -C "$repo" update-ref refs/tags/moved main
	git -C "$repo" update-ref -d refs/tags/deleted
	sqlite3 "$dir/db" 'UPDATE repositories SET synced_at = 1;'
	run sync_merges
	assert_success
	assert_output --partial '0 new commits'
	assert_output --partial '1 deleted'
	refute_output --partial 'bf.'
	assert_equal "$(published_mark)" "$mark"
	(($(synced_at) > 1))
	assert_full "$dir/db" "$repo" merges
}

@test "empty sync: only synced_at changes" {
	local dir=$BATS_TEST_TMPDIR before
	mirror "$dir"
	sync_merges
	before=$(dump "$dir/db")
	sqlite3 "$dir/db" 'UPDATE repositories SET synced_at = 1;'
	run sync_merges
	assert_success
	assert_output --partial '0 new commits'
	refute_output --partial 'discard   :'
	refute_output --partial 'bf.'
	(($(synced_at) > 1))
	assert_equal "$(dump "$dir/db")" "$before"
}

@test "sync: moving the last tag preserves published hashes but not reachability" {
	local dir=$BATS_TEST_TMPDIR repo=$BATS_TEST_TMPDIR/merges.git old tip
	mirror "$dir"
	old=$(git -C "$repo" rev-parse topic)
	git -C "$repo" update-ref refs/tags/only-topic "$old"
	git -C "$repo" update-ref -d refs/heads/topic
	sync_merges
	git -C "$repo" update-ref refs/tags/only-topic main
	sync_merges
	sync_merges
	assert_full "$dir/db" "$repo" merges "$repo"
	run "$query" -t "$dir/db" -r "$old" merges
	assert_success
	assert_output "$old"
	tip=$(git -C "$repo" rev-parse main)
	run "$query" -t "$dir/db" -r refs/tags/only-topic merges
	assert_success
	assert_output "$tip"
}

@test "pagination across publications: fast-forward, rewind and deleted branches" {
	local dir=$BATS_TEST_TMPDIR repo=$BATS_TEST_TMPDIR/merges.git cursor old topic expected rev
	mirror "$dir"
	rewind "$dir"
	sync_merges
	run "$query" -t "$dir/db" -n 2 merges
	assert_success
	cursor=${lines[-1]}
	restore "$dir"
	sync_merges
	expected=$(git -C "$repo" rev-list --first-parent "$cursor^1")
	run "$query" -t "$dir/db" -n 200 -a "$cursor" merges
	assert_success
	assert_output "$expected"
	old=$(git -C "$repo" rev-parse main)
	topic=$(git -C "$repo" rev-parse topic)
	run "$query" -t "$dir/db" -n 2 merges
	assert_success
	cursor=${lines[-1]}
	rewind "$dir"
	sync_merges
	sync_merges
	assert_full "$dir/db" "$repo" merges "$repo"
	for rev in "$old" "$topic"; do
		run "$query" -t "$dir/db" -r "$rev" merges
		assert_success
		assert_output "$rev"
	done
	run "$query" -t "$dir/db" -n 200 merges
	assert_success
	assert_output "$(git -C "$repo" rev-list --first-parent main)"
	run "$query" -t "$dir/db" -a "$cursor" merges
	assert_failure
	assert_output --partial 'cursor'
	run "$query" -t "$dir/db" -r "$old" -a "$cursor" -n 200 merges
	assert_success
	assert_output "$(git -C "$repo" rev-list --first-parent "$cursor^1")"
}

# The default query's answer after the next sync.
default_tip() {
	sync_merges
	run "$query" -t "$dir/db" merges
	assert_success
}

@test "head selection: the HEAD recorded at registration is kept" {
	local dir=$BATS_TEST_TMPDIR repo=$BATS_TEST_TMPDIR/merges.git
	mirror "$dir"
	git -C "$repo" symbolic-ref HEAD refs/heads/topic
	default_tip
	assert_equal "$(sqlite3 "$dir/db" 'SELECT repository_head FROM repositories;')" main
	assert_output "$(git -C "$repo" rev-parse main)"
}

@test "head selection: a missing HEAD falls back to master, and dev has no slot" {
	local dir=$BATS_TEST_TMPDIR repo=$BATS_TEST_TMPDIR/merges.git
	mirror "$dir"
	git -C "$repo" update-ref refs/heads/master main~1
	# main~2 is older than side2: `dev` is an ordinary branch, not a fallback.
	git -C "$repo" update-ref refs/heads/dev main~2
	git -C "$repo" update-ref -d refs/heads/main
	default_tip
	assert_output "$(git -C "$repo" rev-parse master)"
	git -C "$repo" update-ref -d refs/heads/master
	default_tip
	assert_output "$(git -C "$repo" rev-parse side2)"
}

@test "head selection: then the newest branch, not the first by name" {
	local dir=$BATS_TEST_TMPDIR repo=$BATS_TEST_TMPDIR/merges.git
	mirror "$dir"
	git -C "$repo" update-ref -d refs/heads/main
	git -C "$repo" update-ref -d refs/heads/side2
	default_tip
	assert_output "$(git -C "$repo" rev-parse topic)" # newer than side
}

@test "head selection: with no branches, the newest tag, not the first by name" {
	local dir=$BATS_TEST_TMPDIR repo=$BATS_TEST_TMPDIR/merges.git ref
	mirror "$dir"
	git -C "$repo" update-ref refs/tags/a-old main~4
	git -C "$repo" update-ref refs/tags/z-new main
	for ref in main side side2 topic; do git -C "$repo" update-ref -d "refs/heads/$ref"; done
	default_tip
	assert_output "$(git -C "$repo" rev-parse z-new)"
}

@test "multiple repositories: recovery cannot discard another repository's staged rows" {
	local dir=$BATS_TEST_TMPDIR a=$BATS_TEST_TMPDIR/merges.git b=$BATS_TEST_TMPDIR/other.git staged clean
	mirror "$dir"
	git clone -q --mirror "$a" "$b"
	"$index" -t "$dir/db" -a "$b"
	rewind "$dir"
	sync_merges
	restore "$dir"
	run env VIEW_INDEX_TEST_CRASH=backfill "$index_test" -t "$dir/db" merges
	assert_equal "$status" 137
	staged=$(dump "$dir/db")
	"$index" -t "$dir/db" other
	assert_equal "$(dump "$dir/db")" "$staged"
	clean=$(dump "$dir/db" other)
	run sync_merges
	assert_success
	assert_output --partial 'discard   :'
	assert_equal "$(dump "$dir/db" other)" "$clean"
	assert_full "$dir/db" "$a" merges
	assert_full "$dir/db" "$b" other
}

@test "multiple repositories: incremental sync after another repo's commits backfills every path" {
	local dir=$BATS_TEST_TMPDIR
	mirror "$dir"
	mirror_named "$dir" linear linear
	rewind "$dir"
	sync_merges
	# Advance global commit_id far past merges's published_commit_id.
	"$index" -t "$dir/db" linear
	restore "$dir"
	run sync_merges
	assert_success
	assert_full "$dir/db" "$dir/merges.git" merges
	assert_full "$dir/db" "$dir/linear.git" linear
}

@test "sync: failed sync does not change a previously published result" {
	local dir=$BATS_TEST_TMPDIR before
	mirror "$dir"
	sync_merges
	before=$(dump "$dir/db")
	run "$index" -t "$dir/db" missing
	assert_failure
	mv "$dir/merges.git" "$dir/moved.git"
	run sync_merges
	assert_failure
	assert_equal "$(dump "$dir/db")" "$before"
}
