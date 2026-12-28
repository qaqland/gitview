#!/usr/bin/env bats
# view-query CLI errors, cursor validation, timing output and corrupt-index diagnostics.
load helper.bash

reject() {
	local message=$1
	shift
	run "$@"
	assert_failure
	assert_output --partial "$message"
}

@test "query-cli: rejects missing, nonexistent and empty databases" {
	local missing=$BATS_TEST_TMPDIR/no-db base=$VIEW_DATABASE
	reject 'database path' env -u VIEW_DATABASE "$query" linear
	reject 'sqlite error' "$query" -t "$missing" linear
	assert_not_exists "$missing"
	touch "$missing"
	reject 'no such table' "$query" -t "$missing" linear
	run env VIEW_DATABASE="$missing" "$query" -t "$base" -n 0 linear
	assert_success
	assert_output ''
}

@test "query-cli: rejects invalid options, limit, runs and extra arguments" {
	local n
	for n in no 999999999999999999999999999999; do
		echo "limit: $n"
		reject 'invalid limit' "$query" -n "$n" linear
	done
	reject 'invalid runs' "$query" -R 0 linear
	reject 'requires a path' "$query" -N linear
	reject 'repository name required' "$query"
	reject 'unexpected argument' "$query" linear -- a b
	reject 'revision not found' "$query" -r xxxxxxxx merges
}

@test "query-cli: cursor validation and advancing past tip" {
	local hash
	reject 'hexadecimal' "$query" -a abc linear
	use_fixture linear
	hash=$(git rev-parse main)
	reject 'revision not found' "$query" -a "$hash" merges
	use_fixture merges
	reject 'cursor is not' "$query" -a "$(git rev-parse topic)" merges
	reject 'cursor is not' "$query" -a "$(git rev-parse main)" merges -- missing
	run "$query" -a "$(git rev-parse main)" merges
	assert_success
	assert_output "$(git rev-parse main^1)"
}

@test "query-cli: timing is separate TSV and closed stdout is not an error" {
	local d=$BATS_TEST_TMPDIR
	"$query" -n 3 linear >"$d/expected"
	"$query" -T -R 3 -n 3 linear >"$d/out" 2>"$d/timing"
	assert_files_equal "$d/expected" "$d/out"
	awk -F '\t' 'NF != 10 || $1 != "linear" || $4 != 3 || $5 != 3 || $6 != 3 {exit 1} END {if (NR != 1) exit 1}' "$d/timing"
	# Unlike `| head -1` on a small fixture, this guarantees EPIPE.
	run python3 -B -c 'import os, subprocess, sys
r,w=os.pipe(); os.close(r); sys.exit(subprocess.call([sys.argv[1], "linear"], stdout=w))' "$query"
	assert_success
	assert_output ''
}

@test "incomplete index: required first-parent, jump, depth and path links are diagnosed" {
	use_fixture linear
	local db=$BATS_TEST_TMPDIR/db tip cursor id jump_hash jump_id kind message args
	tip=$(git rev-parse main)
	cursor=$(git rev-parse main~8)
	id=$(sql "SELECT commit_id FROM commits WHERE commit_hash = '$tip' AND repository_id = $repo_id;")
	for kind in first jump depth last; do
		echo "kind: $kind"
		sqlite3 -readonly "$VIEW_DATABASE" ".backup '$db'"
		case $kind in
		first)
			sqlite3 "$db" "DELETE FROM ancestors WHERE commit_id = $id AND exponent = 0;"
			args=(linear)
			message='missing first parent'
			;;
		jump)
			# main is at depth 99; main~3 is at depth 96 (aligned to 2^5) and is
			# traversed with exponent 2 when jumping to main~8 (depth 91).
			jump_hash=$(git rev-parse main~3)
			jump_id=$(sql "SELECT commit_id FROM commits WHERE commit_hash = '$jump_hash' AND repository_id = $repo_id;")
			sqlite3 "$db" "DELETE FROM ancestors WHERE commit_id = $jump_id AND exponent = 2;"
			args=(-a "$cursor" linear)
			message='missing ancestor jump'
			;;
		depth)
			sqlite3 "$db" "UPDATE commits SET first_depth = NULL WHERE commit_id = $id;"
			args=(linear -- my.txt)
			message='missing first-parent depth'
			;;
		last)
			sqlite3 "$db" "UPDATE changes SET last_commit_id = NULL WHERE commit_id = $id;"
			args=(linear -- my.txt)
			message='path chain not backfilled'
			;;
		esac
		run "$query" -t "$db" "${args[@]}"
		assert_failure
		assert_output --partial "$message"
	done
}
