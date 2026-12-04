#!/usr/bin/env bats
# Black-box tests of view-query on the indexed fixtures.

load helper.bash

ALL=100000

# Git supplies labels for the hashes, not the expected path history.
use_named_merges() {
	use_fixture merges
	declare -gA subject
	local log hash title
	log=$(git log --all --format='%H %s')
	while read -r hash title; do subject[$hash]=$title; done <<< "$log"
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

@test "linear: default query returns the tip of main" {
	use_fixture linear
	run "$query" linear
	assert_success
	assert_output "$(git rev-parse main)"
}

@test "whole repository: first-parent commits in Git order" {
	for repo in linear merges refs; do
		use_fixture "$repo"
		run "$query" -n "$ALL" -r main "$repo"
		assert_success
		assert_output "$(git rev-list --first-parent main)"
	done
}

@test "linear: all ten changes to my.txt in order" {
	use_fixture linear
	run "$query" -n "$ALL" linear -- my.txt
	assert_success
	assert_equal "${#lines[@]}" 10
	assert_output "$(git rev-list --first-parent main -- my.txt)"
}

@test "merges: a is deleted as a file before it becomes a directory" {
	use_named_merges
	local file='c5 merge side c1' dir='n38 n33 n28 n23 n18 n13 n8 n3 c10 c6'
	assert_history "$file" merges -- a
	assert_history "$dir" merges -- a/
	assert_history "$dir $file" -N merges -- a
}

@test "merges: b becomes a directory in one commit; -N emits c6b only once" {
	use_named_merges
	assert_history 'c6b c1' merges -- b
	assert_history 'c6b' merges -- b/
	assert_history 'c6b c1' -N merges -- b
}

@test "merges: deletion, re-addition, and changes introduced by merges" {
	use_named_merges
	assert_history 'c9 c8 merge side' merges -- src/side.c
	assert_history 'merge side2' merges -- src/side2/
}

@test "merges: src and its nested directories follow first-parent order" {
	use_fixture merges
	for path in src/ src/deep/; do
		run "$query" -n "$ALL" merges -- "$path"
		assert_success
		assert_output "$(git rev-list --first-parent main -- "$path")"
	done
	run "$query" -N -n "$ALL" merges -- src
	assert_success
	assert_output "$(git rev-list --first-parent main -- src)"
}

@test "merges: non-ASCII and spaces in paths" {
	use_named_merges
	assert_history 'n39 n34 n29 n24 n19 n14 n9 n4 c1' merges -- docs/中文.md
	assert_history 'c11 c1' merges -- 'docs/with space.txt'
}

@test "merges: missing paths have empty history" {
	run "$query" -n "$ALL" merges -- missing
	assert_success
	assert_output ''
	run "$query" -N -n "$ALL" merges -- missing
	assert_success
	assert_output ''
}

@test "merges: topic paths start from the unmerged branch" {
	use_named_merges
	assert_history 't1 merge side c2 c1' -r topic merges -- src/lib.c
	assert_history 't1 merge side c2 c1' -r topic merges -- src/
	assert_history 'c6' -r topic merges -- a/
	assert_history 'c6 c5 merge side c1' -r topic -N merges -- a
}

# Compare every page, including the final empty one, using the actual cursor.
assert_pages() {
	local size=$1 offset=0 after=() expected
	shift
	while :; do
		expected=$(git rev-list --first-parent --skip="$offset" -n "$size" main -- "$@")
		run "$query" -n "$size" "${after[@]}" "$fixture" -- "$@"
		assert_success
		assert_output "$expected"
		[[ -n $expected ]] || break
		after=(-a "${lines[-1]}")
		offset=$((offset + size))
	done
}

@test "pagination: sparse changes, whole history, file and directory" {
	use_fixture linear
	assert_pages 3 my.txt
	use_fixture merges
	assert_pages 1
	assert_pages 3
	assert_pages 1 src/lib.c
	assert_pages 3 src/
}

assert_revision() {
	local rev=$1 expected
	expected=$(git rev-list --first-parent "${2:-$rev}^{commit}")
	run "$query" -n "$ALL" -r "$rev" "$fixture"
	assert_success
	assert_output "$expected"
}

@test "-r resolves short and full branch and tag names" {
	use_fixture merges
	for rev in side refs/heads/side v0.1 refs/tags/v0.1 v1.0 refs/tags/v1.0; do
		assert_revision "$rev"
	done
	use_fixture refs
	for rev in branch-00001 tag-00050 annotated-00040; do
		assert_revision "$rev"
	done
}

@test "-r accepts a hash or a prefix of at least 8" {
	use_fixture merges
	commit=$(git rev-parse side~1)
	for rev in "$commit" "${commit:0:8}" "${commit^^}"; do
		assert_revision "$rev" "$commit"
	done
	run "$query" -r "${commit:0:7}" merges
	assert_failure
	assert_output --partial 'revision not found'
}

@test "unknown revision reports an error" {
	run "$query" -r no-such-ref merges
	assert_failure
	assert_output --partial 'revision not found'
}

@test "unknown repository reports an error" {
	run "$query" no-such-repo
	assert_failure
	assert_output --partial 'repository not found'
}
