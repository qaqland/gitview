#!/usr/bin/env bats
# syncer -H: post-receive hook queuing, coalescing, detached worker and validation.
load helper.bash
load lib/sync.bash
load lib/syncer.bash

@test "syncer-hook: queues the push and returns before the index run ends" {
	local d=$BATS_TEST_TMPDIR two
	init_origin "$d/origin.git" "$d/work" >/dev/null
	"$index" -t "$d/db" -a "$d/origin.git" >/dev/null
	gated_view_index "$d"

	two=$(commit_empty "$d/work" two)
	git -C "$d/work" push -q origin main
	run_hook "$d" "$d/origin.git"
	assert_success
	assert_output --partial 'origin: queued for indexing'

	# The hook has returned while its worker is still inside view-index.
	await test -f "$d/ready"
	run flock -n "$d/db.hook.lock" true
	assert_failure

	rm "$d/gate"
	await hook_idle "$d/db"
	assert_equal "$(sync_calls "$d/calls")" 1
	commit_indexed "$d/db" "$two"
	assert_file_contains "$d/db.hook.log" 'origin: synced'
}

@test "syncer-hook: a push during an index run of the same repository gets another run" {
	local d=$BATS_TEST_TMPDIR two three
	init_origin "$d/origin.git" "$d/work" >/dev/null
	"$index" -t "$d/db" -a "$d/origin.git" >/dev/null
	gated_view_index "$d"

	two=$(commit_empty "$d/work" two)
	git -C "$d/work" push -q origin main
	run_hook "$d" "$d/origin.git"
	assert_success
	# The first run has read the refs and is held after its index.
	await test -f "$d/ready"
	commit_indexed "$d/db" "$two"

	three=$(commit_empty "$d/work" three)
	git -C "$d/work" push -q origin main
	run_hook "$d" "$d/origin.git"
	assert_success
	run commit_indexed "$d/db" "$three"
	assert_failure

	rm "$d/gate"
	await hook_idle "$d/db"
	assert_equal "$(sync_calls "$d/calls")" 2
	commit_indexed "$d/db" "$three"
}

@test "syncer-hook: hooks queued during a run are coalesced per repository" {
	local d=$BATS_TEST_TMPDIR i
	mirror_named "$d" a linear
	mirror_named "$d" b merges
	gated_view_index "$d"

	run_hook "$d" "$d/a.git"
	assert_success
	await test -f "$d/ready"
	for i in 1 2 3; do
		echo "push $i to a"
		run_hook "$d" "$d/a.git"
		assert_success
	done
	run_hook "$d" "$d/b.git"
	assert_success

	rm "$d/gate"
	await hook_idle "$d/db"
	assert_equal "$(grep -c -- '-- a$' "$d/calls")" 2
	assert_equal "$(grep -c -- '-- b$' "$d/calls")" 1
}

@test "syncer-hook: core.hooksPath runs the hook on a real push" {
	local d=$BATS_TEST_TMPDIR one two
	one=$(init_origin "$d/origin.git" "$d/work")
	"$index" -t "$d/db" -a "$d/origin.git" >/dev/null

	hooks_dir "$d"
	git -C "$d/origin.git" config core.hooksPath "$d/hooks"

	two=$(commit_empty "$d/work" two)
	run env -u VIEW_DATABASE PATH="$bin:$PATH" git -C "$d/work" push origin main
	assert_success
	assert_output --partial 'remote: '
	assert_output --partial 'origin: queued for indexing'
	await commit_indexed "$d/db" "$two"
	await hook_idle "$d/db"
	commit_indexed "$d/db" "$one"
}

@test "syncer-hook: -H runs from a custom post-receive that reads stdin" {
	local d=$BATS_TEST_TMPDIR two
	init_origin "$d/origin.git" "$d/work" >/dev/null
	"$index" -t "$d/db" -a "$d/origin.git" >/dev/null

	cat >"$d/origin.git/hooks/post-receive" <<EOF
#!/bin/sh
cat >"$d/refs.log"
exec "$syncer" -H -t "$d/db"
EOF
	chmod +x "$d/origin.git/hooks/post-receive"

	two=$(commit_empty "$d/work" two)
	run env -u VIEW_DATABASE PATH="$bin:$PATH" git -C "$d/work" push origin main
	assert_success
	assert_output --partial 'origin: queued for indexing'
	assert_file_contains "$d/refs.log" "$two refs/heads/main"
	await commit_indexed "$d/db" "$two"
	await hook_idle "$d/db"
}

@test "syncer-hook: falls back to VIEW_DATABASE" {
	local d=$BATS_TEST_TMPDIR
	mirror_named "$d" a linear
	run in_dir "$d/a.git" env GIT_DIR=. VIEW_DATABASE="$d/db" PATH="$bin:$PATH" \
		"$syncer" -H </dev/null
	assert_success
	assert_output --partial 'a: queued for indexing'
	await hook_idle "$d/db"
}

@test "syncer-hook: rejects a relative database path" {
	local d=$BATS_TEST_TMPDIR
	mirror_named "$d" a linear

	run in_dir "$d/a.git" env GIT_DIR=. VIEW_DATABASE=db PATH="$bin:$PATH" \
		"$syncer" -H </dev/null
	assert_failure
	assert_equal "$status" 2
	assert_output --partial 'absolute database path'

	run in_dir "$d/a.git" env -u VIEW_DATABASE GIT_DIR=. PATH="$bin:$PATH" \
		"$syncer" -H -t db </dev/null
	assert_failure
	assert_equal "$status" 2
	assert_output --partial 'absolute database path'

	assert_dir_not_exists "$d/a.git/db.hook.d"
}

@test "syncer-hook: ignores an unregistered repository" {
	local d=$BATS_TEST_TMPDIR
	"$index" -t "$d/db" -l >/dev/null
	git init -q --bare "$d/unregistered.git"
	run_hook "$d" "$d/unregistered.git"
	assert_success
	assert_output ''
	assert_dir_not_exists "$d/db.hook.d"
}

@test "syncer-hook: fails without a database" {
	local d=$BATS_TEST_TMPDIR
	git init -q --bare "$d/a.git"
	run in_dir "$d/a.git" env -u VIEW_DATABASE GIT_DIR=. PATH="$bin:$PATH" \
		"$syncer" -H </dev/null
	assert_failure
	assert_output --partial 'database required'
}
