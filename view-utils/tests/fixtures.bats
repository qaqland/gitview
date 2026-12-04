#!/usr/bin/env bats
# Check the generated repositories and their index without running view-query.

load helper.bash

assert_counts() {
	use_fixture "$1"

	run git rev-list --all --count
	assert_success
	assert_output "$2"

	run git for-each-ref
	assert_success
	assert_equal "${#lines[@]}" "$3"

	run sql "
		SELECT COUNT(*)
		  FROM commits
		 WHERE repository_id = $repo_id;"
	assert_success
	assert_output "$2"

	run sql "
		SELECT COUNT(*)
		  FROM refs
		 WHERE repository_id = $repo_id;"
	assert_success
	assert_output "$3"
}

@test "fixtures: commit and ref counts in Git and the index" {
	# repository   commits  refs (including main)
	assert_counts	linear	100	1
	assert_counts	merges	58	8
	assert_counts	refs	1	101
}

@test "fixtures: indexed main tip matches Git" {
	for repo in linear merges refs; do
		use_fixture "$repo"
		tip=$(git rev-parse refs/heads/main)
		run sql "
			SELECT commits.commit_hash
			  FROM refs
			  JOIN commits
			 USING (commit_id, repository_id)
			 WHERE repository_id = $repo_id
			   AND full_name = 'refs/heads/main';"
		assert_success
		assert_output "$tip"
	done
}

@test "merges: two merges on the first-parent chain" {
	use_fixture merges
	run git rev-list --count --first-parent --merges main
	assert_success
	assert_output 2
}

@test "index: file and directory keys are the first 16 bytes of SHA-256" {
	for path in a a/; do
		digest=$(printf %s "$path" | sha256sum)
		run sql "
			SELECT COUNT(*)
			  FROM paths
			 WHERE hash = X'${digest:0:32}';"
		assert_success
		assert_output 1
	done
}
