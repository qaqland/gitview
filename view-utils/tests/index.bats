#!/usr/bin/env bats
# Stored SQLite index checked directly against Git, without view-query.
load helper.bash

@test "index: commits, ancestor jumps and previous path touches agree with Git" {
	local repo
	for repo in linear merges paths refs; do
		echo "repo: $repo"
		use_fixture "$repo"
		run python3 -B "$test_root/git-index.py" "$VIEW_DATABASE" "$repo_id" "$repo"
		assert_success
	done
}

@test "index: published fixtures have complete refs and no staged commits" {
	local repo expected
	assert_clean "$VIEW_DATABASE"
	for repo in linear merges paths refs; do
		echo "repo: $repo"
		use_fixture "$repo"
		# for-each-ref gives the object itself for lightweight tags, the
		# peeled object (*objectname) for the annotated tags in our fixtures.
		expected=$(git for-each-ref --sort=refname --format='%(refname) %(objectname) %(*objectname)' refs/heads refs/tags |
			awk '{print $1, ($3 ? $3 : $2)}')
		run sql "
			SELECT r.full_name || ' ' || c.commit_hash
			  FROM refs AS r
			  LEFT JOIN commits AS c
			 USING (repository_id, commit_id)
			 WHERE r.repository_id = $repo_id
			 ORDER BY r.full_name;"
		assert_success
		assert_output "$expected"
	done
}

@test "index: Git oracle on rename, mode, symlink, gitlink, empty commit and raw paths" {
	local repo=$BATS_TEST_TMPDIR/edges db=$BATS_TEST_TMPDIR/db
	git init -q -b main "$repo"
	cd "$repo"
	export GIT_AUTHOR_NAME=fixture GIT_AUTHOR_EMAIL=test@example.invalid GIT_AUTHOR_DATE='1800000000 +0000'
	export GIT_COMMITTER_NAME=$GIT_AUTHOR_NAME GIT_COMMITTER_EMAIL=$GIT_AUTHOR_EMAIL GIT_COMMITTER_DATE=$GIT_AUTHOR_DATE
	mkdir -p dir/deeper
	printf text >dir/deeper/Case
	printf raw >$'tab\tnewline\n'
	ln -s dir/deeper/Case link
	git add .
	git commit -qm root
	git update-index --chmod=+x dir/deeper/Case
	git commit -qm mode
	git mv dir/deeper/Case dir/deeper/case
	git update-index --add --cacheinfo "160000,$(git rev-parse HEAD),module"
	git commit -qm 'rename and gitlink'
	git commit --allow-empty -qm empty
	"$index" -t "$db" -a "$repo"
	"$index" -t "$db" edges
	assert_clean "$db"
	GIT_DIR=$repo/.git python3 -B "$test_root/git-index.py" "$db" 1 edges
}

@test "index: malformed tree with duplicate entries does not fail sync" {
	local repo=$BATS_TEST_TMPDIR/dup db=$BATS_TEST_TMPDIR/db b1 b2 tree commit
	git init -q -b main "$repo"
	cd "$repo"
	export GIT_AUTHOR_NAME=fixture GIT_AUTHOR_EMAIL=test@example.invalid GIT_AUTHOR_DATE='1800000000 +0000'
	export GIT_COMMITTER_NAME=$GIT_AUTHOR_NAME GIT_COMMITTER_EMAIL=$GIT_AUTHOR_EMAIL GIT_COMMITTER_DATE=$GIT_AUTHOR_DATE
	b1=$(printf 'first\n' | git hash-object -w --stdin)
	b2=$(printf 'second\n' | git hash-object -w --stdin)
	tree=$(python3 -c '
import sys
b1, b2 = bytes.fromhex(sys.argv[1]), bytes.fromhex(sys.argv[2])
sys.stdout.buffer.write(b"100644 dup.txt\0" + b1 + b"100644 dup.txt\0" + b2)
' "$b1" "$b2" | git hash-object -t tree --literally -w --stdin)
	commit=$(git commit-tree "$tree" -m duplicate)
	git update-ref refs/heads/main "$commit"
	"$index" -t "$db" -a "$repo"
	run "$index" -t "$db" dup
	assert_success
	assert_clean "$db"
	assert_equal "$(sqlite3 "$db" 'SELECT COUNT(*) FROM changes;')" 1
	assert_equal "$("$query" -t "$db" dup -- dup.txt)" "$commit"
}

@test "index: explicit SHA-1 and SHA-256 fixtures agree with Git" {
	local repo fmt len expected
	for repo in paths-sha1 paths-sha256 refs-sha1 refs-sha256; do
		echo "repo: $repo"
		use_fixture "$repo"
		fmt=${repo##*-}
		len=40
		if [[ $fmt == sha256 ]]; then len=64; fi
		assert_equal "$(git rev-parse --show-object-format)" "$fmt"
		run python3 -B "$test_root/git-index.py" "$VIEW_DATABASE" "$repo_id" "$repo"
		assert_success
		expected=$(git for-each-ref --sort=refname --format='%(refname) %(objectname) %(*objectname)' refs/heads refs/tags |
			awk '{print $1, ($3 ? $3 : $2)}')
		run sql "
			SELECT r.full_name || ' ' || c.commit_hash
			  FROM refs AS r
			  LEFT JOIN commits AS c
			 USING (repository_id, commit_id)
			 WHERE r.repository_id = $repo_id
			 ORDER BY r.full_name;"
		assert_success
		assert_output "$expected"
		run sql "
			SELECT COUNT(*)
			  FROM commits
			 WHERE repository_id = $repo_id
			   AND length(commit_hash) != $len;"
		assert_success
		assert_output 0
	done
}
