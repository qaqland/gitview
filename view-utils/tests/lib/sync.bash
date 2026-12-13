# Helpers for tests that write to a mutable Git mirror and SQLite database.

# Clone the merges fixture as a writable mirror and register it in $1/db.
mirror() {
	git clone -q --mirror "$repos/merges" "$1/merges.git"
	"$index" -t "$1/db" -a "$1/merges.git" >/dev/null
}

# Clone a fixture as a named mirror and register it in $1/db.
mirror_named() {
	local dir=$1 name=$2 fixture=${3:-merges}
	git clone -q --mirror "$repos/$fixture" "$dir/$name.git"
	"$index" -t "$dir/db" -a "$dir/$name.git" >/dev/null
}

rewind() {
	git -C "$1/merges.git" for-each-ref --format='delete %(refname)' |
		grep -v ' refs/heads/main$' | git -C "$1/merges.git" update-ref --stdin
	git -C "$1/merges.git" update-ref refs/heads/main main~2
}

restore() { git -C "$1/merges.git" fetch -q --prune origin; }

# Stable rows for one repository. If a gitdir is supplied, compare just the
# histories reachable through its current heads/tags, including merge sides.
dump() {
	local name=${2:-merges} filter='' hashes
	if [[ -n ${3:-} ]]; then
		hashes=$(git -C "$3" rev-list --branches --tags) || return
		filter="AND commit_hash IN ('${hashes//$'
'/\',\'}')"
	fi
	sqlite3 -readonly "$1" "
		CREATE TEMP VIEW selected AS
		SELECT c.*
		  FROM commits AS c
		  JOIN repositories
		 USING (repository_id)
		 WHERE repository_name = '${name//\'/\'\'}' $filter;
		SELECT 'C'
		     , commit_hash
		     , parent_hash
		     , first_depth
		  FROM selected
		 ORDER BY 2;
		SELECT 'X'
		     , c.commit_hash
		     , HEX(p.hash)
		     , l.commit_hash
		     , x.first_depth
		  FROM selected AS c
		  JOIN changes AS x
		 USING (commit_id, repository_id)
		  JOIN paths AS p
		 USING (path_id)
		  LEFT JOIN commits AS l
		    ON l.commit_id = x.last_commit_id
		 ORDER BY 2, 3;
		SELECT 'A'
		     , c.commit_hash
		     , a.exponent
		     , t.commit_hash
		  FROM selected AS c
		  JOIN ancestors AS a
		 USING (commit_id)
		  JOIN commits AS t
		    ON t.commit_id = a.ancestor_id
		 ORDER BY 2, 3;
		SELECT 'R'
		     , r.full_name
		     , r.show_name
		     , c.commit_hash
		     , r.ref_time
		     , r.ref_type
		     , r.is_dirty
		  FROM refs AS r
		  JOIN repositories AS p
		 USING (repository_id)
		  LEFT JOIN commits AS c
		 USING (repository_id, commit_id)
		 WHERE p.repository_name = '${name//\'/\'\'}'
		 ORDER BY 2;"
}

full_dump() {
	local dir=$BATS_TEST_TMPDIR/full
	mirror "$dir"
	"$index" -t "$dir/db" merges >/dev/null 2>&1
	dump "$dir/db"
}

assert_full() {
	local db=$1 repo=$2 name=$3 fresh lhs rhs
	assert_clean "$db"
	fresh=$(mktemp -d "$BATS_TEST_TMPDIR/full.XXXXXX")/db
	"$index" -t "$fresh" -a "$repo"
	"$index" -t "$fresh" "$name"
	lhs=$(dump "$db" "$name" "${4:-}")
	rhs=$(dump "$fresh" "$name")
	assert_equal "$lhs" "$rhs"
}

# Kill any background writers left running by a failed test and release gates.
teardown() {
	local p
	[[ -z ${gate:-} ]] || rm -f "$gate"
	for p in "${writer:-}" "${waiter:-}"; do
		[[ -n $p ]] || continue
		kill -KILL "$p" 2>/dev/null || :
		wait "$p" 2>/dev/null || :
	done
}

# Poll an explicit acknowledgement; never sleep to guess that a phase was reached.
await() {
	local i
	for ((i = 0; i < 500; i++)); do
		if "$@"; then return 0; fi
		sleep .01
	done
	fail "timeout waiting for $* (phase ${phase:-?})"
}

# Start a sync of $dir/db paused at $phase. Close FD 3 so Bats does not wait.
pause_writer() {
	VIEW_INDEX_TEST_PAUSE=$phase \
		"$index_test" -t "$dir/db" merges >"$dir/writer.log" 2>&1 3>&- &
	writer=$!
	await test -f "$dir/db.paused" # a poll, so not assert_file_exists
}

release_writer() {
	rm "$dir/db.paused"
	wait "$writer"
	writer=''
}

kill_writer() {
	local rc=0
	kill -KILL "$writer"
	wait "$writer" || rc=$?
	writer=''
	assert_equal "$rc" 137
}
