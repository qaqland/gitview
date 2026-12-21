#!/usr/bin/env bats
# Black-box tests of view-query on the indexed fixtures.
load helper.bash

ALL=100000

# Git supplies labels for the hashes, not the expected path history.
use_named() {
	use_fixture "$1"
	declare -gA subject
	local log hash title
	log=$(git log --all --format='%H %s')
	while read -r hash title; do subject[$hash]=$title; done <<<"$log"
}

assert_history() {
	local expected=$1 hash actual=()
	shift
	run "$query" -n "$ALL" "$@"
	assert_success
	for hash in "${lines[@]}"; do
		[[ -n ${subject[$hash]:-} ]] || fail "unknown commit: $hash"
		actual+=("${subject[$hash]}")
	done
	assert_equal "${actual[*]}" "$expected"
}

@test "query: default query returns the tip of main" {
	use_fixture linear
	run "$query" linear
	assert_success
	assert_output "$(git rev-parse main)"
}

@test "query: whole repository first-parent commits match Git order" {
	local repo
	for repo in linear merges paths refs; do
		echo "repo: $repo"
		use_fixture "$repo"
		run "$query" -n "$ALL" -r refs/heads/main "$repo"
		assert_success
		assert_output "$(git rev-list --first-parent main)"
	done
}

@test "query: all ten changes to my.txt on linear in order" {
	use_fixture linear
	run "$query" -n "$ALL" linear -- my.txt
	assert_success
	assert_equal "${#lines[@]}" 10
	assert_output "$(git rev-list --first-parent main -- my.txt)"
}

@test "paths: a file deleted before a directory of the same name" {
	use_named paths
	assert_history 'remove a initial' paths -- a
	assert_history 'nest a' paths -- a/
}

@test "paths: -N joins file and directory history" {
	use_named paths
	assert_history 'nest a remove a initial' -N paths -- a
}

@test "paths: a file replaced by a directory in one commit" {
	use_named paths
	assert_history 'nest b initial' paths -- b
	assert_history 'nest b' paths -- b/
}

@test "paths: -N lists a commit that changes file and directory once" {
	use_named paths
	assert_history 'nest b initial' -N paths -- b
}

@test "paths: a deleted and re-created file keeps one history" {
	use_named paths
	assert_history 'restore note remove note initial' paths -- note.txt
}

@test "paths: non-ASCII and spaces in names" {
	use_named paths
	assert_history 'initial' paths -- docs/中文.md
	assert_history 'initial' paths -- 'docs/with space.txt'
}

@test "paths: directory history matches git rev-list" {
	local path
	use_fixture paths
	for path in a/ b/ docs/; do
		echo "path: $path"
		run "$query" -n "$ALL" paths -- "$path"
		assert_success
		assert_output "$(git rev-list --first-parent main -- "$path")"
	done
}

@test "paths: a path that never existed has empty history" {
	run "$query" -n "$ALL" paths -- missing
	assert_success
	assert_output ''
	run "$query" -n "$ALL" -N paths -- missing
	assert_success
	assert_output ''
}

@test "merges: a change brought in by a merge belongs to the merge" {
	use_named merges
	assert_history 'merge side' merges -- side.txt
	assert_history 'merge side2' merges -- side2.txt
}

@test "merges: history follows the selected branch's first parents" {
	use_named merges
	assert_history 'm3 m2 m1' merges -- main.txt
	assert_history 'm2 m1' -r refs/heads/topic merges -- main.txt
}

@test "merges: a path only on an unmerged branch" {
	use_named merges
	assert_history 't1' -r refs/heads/topic merges -- topic.txt
	assert_history '' merges -- topic.txt
}

# Compare every page, including the final empty one, using the actual cursor.
assert_pages() {
	local size=$1 rev=$2 offset=0 after=() mode=() expected
	shift 2
	if [[ ${1:-} == -N ]]; then
		mode=(-N)
		shift
	fi
	while :; do
		expected=$(git rev-list --first-parent --skip="$offset" -n "$size" "$rev" -- "$@")
		run "$query" -n "$size" -r "$rev" "${mode[@]}" "${after[@]}" "$fixture" -- "$@"
		assert_success
		assert_output "$expected"
		[[ -n $expected ]] || break
		after=(-a "${lines[-1]}")
		offset=$((offset + size))
	done
}

@test "pagination: a sparse file on a long history" {
	use_fixture linear
	assert_pages 3 refs/heads/main my.txt
}

@test "pagination: whole history across merges" {
	use_fixture merges
	assert_pages 1 refs/heads/main
	assert_pages 3 refs/heads/main
}

@test "pagination: a file and a directory" {
	use_fixture merges
	assert_pages 1 refs/heads/main main.txt
	use_fixture paths
	assert_pages 1 refs/heads/main docs/
}

@test "pagination: -N across file and directory changes" {
	use_fixture paths
	assert_pages 1 refs/heads/main -N a
	assert_pages 2 refs/heads/main -N b
}

@test "pagination: on an unmerged branch" {
	use_fixture merges
	assert_pages 1 refs/heads/topic main.txt
}

assert_revision() {
	local rev=$1 expected
	expected=$(git rev-list --first-parent "${2:-$rev}^{commit}")
	run "$query" -n "$ALL" -r "$rev" "$fixture"
	assert_success
	assert_output "$expected"
}

@test "rev: -r resolves full branch names but not short ones" {
	use_fixture merges
	assert_revision refs/heads/side
	run "$query" -r side merges
	assert_failure
	assert_output --partial 'revision not found'
}

@test "rev: -r resolves lightweight and annotated tags" {
	local rev
	use_fixture refs
	for rev in refs/tags/tag-00050 refs/tags/annotated-00040; do
		echo "rev: $rev"
		assert_revision "$rev"
	done
}

@test "rev: -r accepts a hash or a prefix of at least 8" {
	local commit rev
	use_fixture merges
	commit=$(git rev-parse side~1)
	for rev in "$commit" "${commit:0:8}" "${commit^^}"; do
		echo "rev: $rev"
		assert_revision "$rev" "$commit"
	done
	run "$query" -r "${commit:0:7}" merges
	assert_failure
	assert_output --partial 'revision not found'
}

@test "rev: full hashes and prefixes see only published commits" {
	use_fixture linear
	local db=$BATS_TEST_TMPDIR/copy.db visible hidden hash rev watermark
	sqlite3 -readonly "$VIEW_DATABASE" ".backup '$db'"
	# Commit IDs reflect insertion order, not first-parent depth. Pick by ID
	# so that one row is exactly at the watermark and another above it.
	read -r watermark visible < <(sql "
		SELECT commit_id || ' ' || commit_hash
		  FROM commits
		 WHERE repository_id = $repo_id
		 ORDER BY commit_id
		 LIMIT 1;")
	hidden=$(sql "
		SELECT commit_hash
		  FROM commits
		 WHERE repository_id = $repo_id
		 ORDER BY commit_id DESC
		 LIMIT 1;")
	for hash in "$visible" "$hidden"; do
		run "$query" -t "$db" -r "${hash:0:8}" linear
		assert_success
		assert_output "$hash"
	done
	sqlite3 "$db" "UPDATE repositories SET published_commit_id = $watermark WHERE repository_id = $repo_id;"
	for rev in "$visible" "${visible:0:8}"; do
		run "$query" -t "$db" -r "$rev" linear
		assert_success
		assert_output "$visible"
	done
	for rev in "$hidden" "${hidden:0:8}"; do
		run "$query" -t "$db" -r "$rev" linear
		assert_failure
		assert_output --partial 'revision not found'
	done
	sqlite3 "$db" "UPDATE repositories SET published_commit_id = NULL WHERE repository_id = $repo_id;"
	for rev in "$visible" "${visible:0:8}" "$hidden" "${hidden:0:8}"; do
		run "$query" -t "$db" -r "$rev" linear
		assert_failure
		assert_output --partial 'revision not found'
	done
}

@test "rev: ambiguous prefix fails unless colliding commit is unpublished" {
	use_fixture merges
	local db=$BATS_TEST_TMPDIR/copy.db
	sqlite3 -readonly "$VIEW_DATABASE" ".backup '$db'"
	sqlite3 "$db" "
		UPDATE commits
		   SET commit_hash = 'deadbeef' || substr(commit_hash, 9)
		 WHERE commit_id IN (
		       SELECT commit_id
		         FROM commits
		        WHERE repository_id = $repo_id
		        LIMIT 2
		       );"
	run "$query" -t "$db" -r deadbeef merges
	assert_failure
	assert_output --partial 'ambiguous commit hash'
	sqlite3 "$db" "
		UPDATE repositories
		   SET published_commit_id = (
		       SELECT MIN(commit_id)
		         FROM commits
		        WHERE repository_id = $repo_id
		          AND commit_hash GLOB 'deadbeef*'
		       )
		 WHERE repository_id = $repo_id;"
	run "$query" -t "$db" -r deadbeef merges
	assert_success
	assert_output "$(sqlite3 "$db" "
		SELECT commit_hash
		  FROM commits
		  JOIN repositories
		 USING (repository_id)
		 WHERE repository_id = $repo_id
		   AND commit_id = published_commit_id;")"
}

@test "rev: unknown revision reports an error" {
	run "$query" -r no-such-ref merges
	assert_failure
	assert_output --partial 'revision not found'
}

@test "query: unknown repository reports an error" {
	run "$query" no-such-repo
	assert_failure
	assert_output --partial 'repository not found'
}

@test "query: explicit SHA-1 and SHA-256 fixtures match Git across paths, refs and prefixes" {
	local sha repo commit rev
	for sha in 1 256; do
		echo "sha: $sha"
		repo=paths-sha$sha
		use_named "$repo"
		assert_history 'remove a initial' "$repo" -- a
		assert_history 'nest a remove a initial' -N "$repo" -- a
		assert_history 'restore note remove note initial' "$repo" -- note.txt
		assert_history 'initial' "$repo" -- docs/中文.md
		assert_pages 2 refs/heads/main -N b

		commit=$(git rev-parse main~2)
		for rev in "$commit" "${commit^^}" "${commit:0:8}" "${commit:0:40}"; do
			assert_revision "$rev" "$commit"
		done
		run "$query" -r "${commit:0:7}" "$repo"
		assert_failure
		assert_output --partial 'revision not found'

		use_fixture "refs-sha$sha"
		for rev in refs/tags/tag-00001 refs/tags/annotated-00001; do
			assert_revision "$rev"
		done
	done
}
