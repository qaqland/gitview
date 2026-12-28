#!/usr/bin/env bats
# view-index CLI options, registration, listing, status and removal.
load helper.bash

reject() {
	local message=$1
	shift
	run "$@"
	assert_failure
	assert_output --partial "$message"
}

@test "index-cli: -h and -v print usage and version" {
	run "$index" -h
	assert_success
	assert_output --partial 'Usage:'
	run "$index" -v
	assert_success
	assert_output --partial 'libgit.a'
}

@test "index-cli: -t overrides VIEW_DATABASE and creates an empty database" {
	local db=$BATS_TEST_TMPDIR/'space db' other=$BATS_TEST_TMPDIR/unused
	reject 'database path' env -u VIEW_DATABASE "$index" -l
	reject 'database path' env VIEW_DATABASE='' "$index" -l
	reject 'database path' env VIEW_DATABASE="$other" "$index" -t '' -l
	run env VIEW_DATABASE="$other" "$index" -t "$db" -l
	assert_success
	assert_output ''
	assert_file_exists "$db"
	assert_not_exists "$other"
}

@test "index-cli: rejects invalid options, arguments and conflicting modes" {
	local db=$BATS_TEST_TMPDIR/db
	"$index" -t "$db" -l >/dev/null
	reject 'Usage:' "$index" -a
	reject 'Usage:' "$index" -Q
	reject 'NAME' "$index" -t "$db" -r
	reject 'NAME' "$index" -t "$db" merges other
	reject 'NAME' "$index" -t "$db" -a x other
	reject 'repository not found' "$index" -t "$db" -r missing
	reject 'repository not found' "$index" -t "$db" -s missing
	reject 'only one mode' "$index" -t "$db" -s -r missing
	reject 'only one mode' "$index" -t "$db" -r -a x
	reject 'only one mode' "$index" -t "$db" -l -s missing
	reject 'only one mode' "$index" -t "$db" -a x -a y
}

@test "index-cli: registration normalizes worktree, .git and symlink paths" {
	local d=$BATS_TEST_TMPDIR db=$BATS_TEST_TMPDIR/db p
	git clone -q "$repos/linear" "$d/work"
	ln -s "$d/work" "$d/link"
	for p in "$d/work" "$d/work/.git" "$d/work/" "$d/link"; do
		echo "path: $p"
		run "$index" -t "$db" -a "$p"
		assert_success
		assert_equal "$(sqlite3 "$db" 'SELECT repository_path FROM repositories;')" "$d/work/.git"
	done
	run "$index" -t "$db" -l
	assert_success
	assert_output --partial "$d/work/.git"
}

@test "index-cli: registration handles duplicate names, renamed paths and non-repos" {
	local d=$BATS_TEST_TMPDIR db=$BATS_TEST_TMPDIR/db
	git clone -q "$repos/linear" "$d/work"
	"$index" -t "$db" -a "$d/work"
	git clone -q --mirror "$d/work" "$d/other/work.git"
	reject 'already exists' "$index" -t "$db" -a "$d/other/work.git"
	git -C "$d/work" config repo.name renamed
	reject 'already registered' "$index" -t "$db" -a "$d/work"
	reject 'not a git repository' "$index" -t "$db" -a "$d"
	run "$index" -t "$db" -a "$d/missing"
	assert_failure
}

@test "index-cli: empty repo registration and -s before and after sync" {
	local d=$BATS_TEST_TMPDIR db=$BATS_TEST_TMPDIR/db
	git clone -q "$repos/linear" "$d/work"
	"$index" -t "$db" -a "$d/work"
	run "$index" -t "$db" -s work
	assert_success
	assert_output --partial 'never'
	assert_output --partial 'commits:    0'

	git init -q --bare "$d/empty.git"
	run "$index" -t "$db" -a "$d/empty.git"
	assert_success
	assert_equal "$(sqlite3 "$db" "SELECT repository_head FROM repositories WHERE repository_name = 'empty';")" \
		"$(git -C "$d/empty.git" symbolic-ref --short HEAD)"
	git -C "$d/empty.git" fetch -q "$d/work" main:refs/tags/only
	run "$index" -t "$db" -a "$d/empty.git"
	assert_success
	assert_output --partial 'already exists'
	assert_equal "$(sqlite3 "$db" 'SELECT COUNT(*) FROM repositories;')" 2

	"$index" -t "$db" work
	run "$index" -t "$db" -s work
	assert_success
	assert_output --partial "commits:    $(sqlite3 "$db" 'SELECT COUNT(*) FROM commits;')"
	assert_output --partial "changes:    $(sqlite3 "$db" 'SELECT COUNT(*) FROM changes;')"
	assert_output --partial '1 (branches: 1, tags: 0)'
}

@test "index-cli: removal preserves shared paths and permits re-registration" {
	local d=$BATS_TEST_TMPDIR db=$BATS_TEST_TMPDIR/db history
	git clone -q --mirror "$repos/merges" "$d/other.git"
	"$index" -t "$db" -a "$repos/merges"
	"$index" -t "$db" -a "$d/other.git"
	"$index" -t "$db" merges
	"$index" -t "$db" other
	history=$(git -C "$d/other.git" rev-list --first-parent main -- main.txt)
	run "$index" -t "$db" -r other
	assert_success
	assert_output --partial 'removed   : other'
	assert_equal "$(sqlite3 "$db" 'SELECT repository_name FROM repositories;')" merges
	assert_equal "$(sqlite3 "$db" 'SELECT COUNT(*) FROM refs WHERE repository_id NOT IN (SELECT repository_id FROM repositories);')" 0
	assert_equal "$(sqlite3 "$db" 'SELECT COUNT(*) FROM commits WHERE repository_id NOT IN (SELECT repository_id FROM repositories);')" 0
	assert_equal "$(sqlite3 "$db" 'SELECT COUNT(*) FROM ancestors WHERE commit_id NOT IN (SELECT commit_id FROM commits);')" 0
	assert_equal "$(sqlite3 "$db" 'SELECT COUNT(*) FROM changes WHERE commit_id NOT IN (SELECT commit_id FROM commits);')" 0
	assert_clean "$db"
	assert_equal "$("$query" -t "$db" -n 200 merges -- main.txt)" "$history"
	"$index" -t "$db" -a "$d/other.git"
	"$index" -t "$db" other
	assert_equal "$("$query" -t "$db" -n 200 other -- main.txt)" "$history"
}

@test "index-cli: removal works after an unsynced repository is moved" {
	local d=$BATS_TEST_TMPDIR db=$BATS_TEST_TMPDIR/db
	git init -q --bare "$d/empty.git"
	"$index" -t "$db" -a "$d/empty.git"
	mv "$d/empty.git" "$d/moved.git"
	run "$index" -t "$db" -r empty
	assert_success
	assert_output ' removed   : empty'
	assert_equal "$(sqlite3 "$db" 'SELECT COUNT(*) FROM repositories;')" 0
}

@test "index-cli: registration recovers after kill" {
	local db=$BATS_TEST_TMPDIR/db
	run env VIEW_INDEX_TEST_CRASH=add "$index_test" -t "$db" -a "$repos/linear"
	assert_equal "$status" 137
	"$index" -t "$db" -a "$repos/linear"
	"$index" -t "$db" linear
	assert_clean "$db"
	assert_equal "$(sqlite3 "$db" 'SELECT COUNT(*) FROM repositories;')" 1
}

@test "index-cli: unwritable database parent fails" {
	local d=$BATS_TEST_TMPDIR
	if [[ $(id -u) == 0 ]]; then skip 'root bypasses directory mode 555'; fi
	mkdir "$d/readonly"
	chmod 555 "$d/readonly"
	run "$index" -t "$d/readonly/new" -a "$repos/linear"
	chmod 755 "$d/readonly"
	assert_failure
}

@test "index-cli: initializes schema 1.0 and reopens it silently" {
	local db=$BATS_TEST_TMPDIR/db
	"$index" -t "$db" -l
	assert_equal "$(sqlite3 "$db" 'PRAGMA user_version;')" $((1 << 16))
	run "$index" -t "$db" -l
	assert_success
	assert_output ''
}

@test "index-cli: rejects unversioned and incompatible schemas" {
	local db=$BATS_TEST_TMPDIR/db
	"$index" -t "$db" -l
	sqlite3 "$db" 'PRAGMA user_version = 0;'
	reject 'unsupported database schema version 0.0 (expected 1.0)' "$index" -t "$db" -l
	sqlite3 "$db" "PRAGMA user_version = $((99 << 16));"
	reject 'unsupported database schema version 99.0 (expected 1.0)' "$index" -t "$db" -l
	assert_equal "$(sqlite3 "$db" 'PRAGMA user_version;')" $((99 << 16))
}

@test "index-cli: a different schema minor version warns without rewriting it" {
	local db=$BATS_TEST_TMPDIR/db version=$(((1 << 16) | 2))
	"$index" -t "$db" -a "$repos/linear"
	sqlite3 "$db" "PRAGMA user_version = $version;"
	run "$index" -t "$db" -l
	assert_success
	assert_output --partial 'warning: database schema version 1.2 (expected 1.0)'
	assert_output --partial 'linear/.git'
	assert_equal "$(sqlite3 "$db" 'PRAGMA user_version;')" "$version"
}
