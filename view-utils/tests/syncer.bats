#!/usr/bin/env bats
# syncer: one-shot and loop passes, remote updates, locking, signals and CLI errors.
load helper.bash
load lib/sync.bash
load lib/syncer.bash

@test "syncer: an empty database is a no-op" {
	local db=$BATS_TEST_TMPDIR/db
	"$index" -t "$db" -l >/dev/null
	run_syncer -t "$db"
	assert_success
	assert_output ''
}

@test "syncer: every registered repository is synced" {
	local d=$BATS_TEST_TMPDIR repo
	mirror_named "$d" linear linear
	mirror_named "$d" merges merges
	run_syncer -t "$d/db"
	assert_success
	assert_output --regexp 'linear: synced in [0-9].*s'
	assert_output --regexp 'merges: synced in [0-9].*s'
	for repo in linear merges; do
		assert_equal \
			"$(sqlite3 "$d/db" "
				SELECT COUNT(*)
				  FROM commits AS c
				  JOIN repositories AS p
				 USING (repository_id)
				 WHERE p.repository_name = '$repo';")" \
			"$(git -C "$d/$repo.git" rev-list --all --count)"
	done
}

@test "syncer: one broken repository does not stop the others" {
	local d=$BATS_TEST_TMPDIR repo
	mirror_named "$d" a linear
	mirror_named "$d" b merges
	mirror_named "$d" c paths
	rm -rf "$d/b.git"
	run_syncer -t "$d/db"
	assert_failure
	assert_output --partial 'b: sync failed'
	refute_output --partial 'a: sync failed'
	refute_output --partial 'c: sync failed'
	assert_output --partial '1 of 3 repositories failed'
	for repo in a c; do
		assert_equal \
			"$(sqlite3 "$d/db" "
				SELECT published_commit_id IS NOT NULL
				  FROM repositories
				 WHERE repository_name = '$repo';")" \
			1
	done
}

@test "syncer: names with spaces and non-ASCII work" {
	local d=$BATS_TEST_TMPDIR
	git clone -q --mirror "$repos/linear" "$d/space repo.git"
	git clone -q --mirror "$repos/linear" "$d/仓库.git"
	"$index" -t "$d/db" -a "$d/space repo.git" >/dev/null
	"$index" -t "$d/db" -a "$d/仓库.git" >/dev/null
	run_syncer -t "$d/db"
	assert_success
	assert_equal \
		"$(sqlite3 "$d/db" '
			SELECT group_concat(repository_name)
			  FROM (
			       SELECT repository_name
			         FROM repositories
			        ORDER BY repository_name
			       );')" \
		'space repo,仓库'
	assert_equal \
		"$(sqlite3 "$d/db" '
			SELECT COUNT(*)
			  FROM repositories
			 WHERE published_commit_id IS NOT NULL;')" \
		2
}

@test "syncer: -u updates a mirror before syncing it" {
	local d=$BATS_TEST_TMPDIR one two
	one=$(init_origin "$d/origin.git" "$d/work")
	git clone -q --mirror "$d/origin.git" "$d/mirror.git"
	"$index" -t "$d/db" -a "$d/mirror.git" >/dev/null

	run_syncer -t "$d/db"
	assert_success
	commit_indexed "$d/db" "$one"

	two=$(commit_empty "$d/work" two)
	git -C "$d/work" push -q origin main
	run_syncer -t "$d/db"
	assert_success
	run commit_indexed "$d/db" "$two"
	assert_failure

	run_syncer -t "$d/db" -u
	assert_success
	commit_indexed "$d/db" "$two"
}

@test "syncer: -u -j 2 updates multiple mirrors and syncs them" {
	local d=$BATS_TEST_TMPDIR name hash
	for name in alpha beta gamma; do
		init_origin "$d/origin-$name.git" "$d/work-$name" >/dev/null
		git clone -q --mirror "$d/origin-$name.git" "$d/$name.git"
		"$index" -t "$d/db" -a "$d/$name.git" >/dev/null
	done

	for name in alpha beta gamma; do
		hash=$(commit_empty "$d/work-$name" "second-$name")
		git -C "$d/work-$name" push -q origin main
		printf '%s\n' "$hash" >"$d/$name.hash"
	done

	run_syncer -t "$d/db" -u -j 2
	assert_success
	for name in alpha beta gamma; do
		hash=$(cat "$d/$name.hash")
		commit_indexed "$d/db" "$hash"
	done
}

@test "syncer: a failed remote update is reported but the sync still runs" {
	local d=$BATS_TEST_TMPDIR one
	one=$(init_origin "$d/origin.git" "$d/work")
	git clone -q --mirror "$d/origin.git" "$d/mirror.git"
	"$index" -t "$d/db" -a "$d/mirror.git" >/dev/null
	git -C "$d/mirror.git" remote set-url origin "$d/missing"

	run_syncer -t "$d/db" -u
	assert_failure
	# git's own error is logged with the failure, even with a single job.
	assert_output --partial 'remote update failed: '
	assert_output --partial "$d/missing"
	assert_output --partial '1 of 1 repositories failed'
	commit_indexed "$d/db" "$one"

	rm -rf "$d/mirror.git"
	run_syncer -t "$d/db" -u
	assert_failure
	assert_output --partial '1 of 1 repositories failed'
}

@test "syncer: skips cleanly when another syncer holds the lock" {
	local d=$BATS_TEST_TMPDIR
	mkdir -p "$d/bin"
	cat >"$d/bin/view-index" <<'EOF'
#!/bin/sh
case "$*" in *' -- '*) touch "$READY"; sleep 3;; esac
exec "$REAL" "$@"
EOF
	chmod +x "$d/bin/view-index"
	mirror_named "$d" a linear
	PATH="$d/bin:$bin:$PATH" READY="$d/ready" REAL="$index" \
		"$syncer" -t "$d/db" >"$d/log" 2>&1 3>&- &
	writer=$!
	await test -f "$d/ready"

	run_syncer -t "$d/db"
	assert_success
	assert_output --partial 'skipping'

	kill -TERM "$writer"
	wait "$writer" || :
	writer=''
}

@test "syncer: SIGTERM stops the loop without another pass" {
	local d=$BATS_TEST_TMPDIR
	mkdir -p "$d/bin"
	cat >"$d/bin/view-index" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"$CALLS"
case "$*" in *' -- '*) trap 'sleep 0.1; echo cleaned >"$CALLS.done"; exit 0' TERM; touch "$CALLS.ready"; sleep 3;; esac
exec "$REAL" "$@"
EOF
	chmod +x "$d/bin/view-index"
	mirror_named "$d" a linear
	mirror_named "$d" b merges
	sync_path="$d/bin:$bin"
	PATH="$sync_path:$PATH" CALLS="$d/calls" REAL="$index" \
		"$syncer" -t "$d/db" -i 1 >"$d/log" 2>&1 3>&- &
	writer=$!
	await test -f "$d/calls.ready"
	kill -TERM "$writer"
	wait "$writer"
	assert_equal "$?" 0
	writer=''
	assert_equal "$(sync_calls "$d/calls")" 1
	assert_file_not_empty "$d/calls.done"
}

@test "syncer: SIGTERM fails a one-shot pass" {
	local d=$BATS_TEST_TMPDIR rc=0
	mkdir -p "$d/bin"
	cat >"$d/bin/view-index" <<'EOF'
#!/bin/sh
case "$*" in *' -- '*) touch "$READY"; sleep 3;; esac
exec "$REAL" "$@"
EOF
	chmod +x "$d/bin/view-index"
	mirror_named "$d" a linear
	PATH="$d/bin:$bin:$PATH" READY="$d/ready" REAL="$index" \
		"$syncer" -t "$d/db" >"$d/log" 2>&1 3>&- &
	writer=$!
	await test -f "$d/ready"
	kill -TERM "$writer"
	wait "$writer" || rc=$?
	writer=''
	assert_equal "$rc" 143
}

@test "syncer: rejects invalid options, missing database and extra arguments" {
	local db=$BATS_TEST_TMPDIR/db
	"$index" -t "$db" -l >/dev/null

	run_syncer -t "$db" -i 0
	assert_failure
	assert_output --partial 'positive integer'

	run_syncer -t "$db" -i abc
	assert_failure
	assert_output --partial 'positive integer'

	run_syncer -t "$db" -j 0
	assert_failure
	assert_output --partial 'positive integer'

	run_syncer -t "$BATS_TEST_TMPDIR/missing" -i 1
	assert_equal "$status" 1
	assert_output --partial 'no such database'

	run_syncer -t "$db" -Q
	assert_failure

	run_syncer -t "$db" extra
	assert_failure
	assert_output --partial 'unexpected argument'
}
