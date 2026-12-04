setup() {
	bats_load_library bats-support
	bats_load_library bats-assert
	export LC_ALL=C
	local tools="$BATS_TEST_DIRNAME/../../maketmpbin"
	export VIEW_DATABASE="${VIEW_DATABASE:-$tools/fixtures.db}"
	query="$tools/bin/view-query"
}

sql() {
	sqlite3 -readonly "$VIEW_DATABASE" "$1"
}

use_fixture() {
	fixture=$1
	repo_id=$(sql "
		SELECT repository_id
		  FROM repositories
		 WHERE repository_name = '$fixture';")
	[[ -n $repo_id ]] || fail "missing fixture '$fixture' in $VIEW_DATABASE"
	GIT_DIR=$(sql "
		SELECT repository_path
		  FROM repositories
		 WHERE repository_id = $repo_id;")
	[[ -d $GIT_DIR ]] || fail "missing Git directory: $GIT_DIR"
	export GIT_DIR
}
