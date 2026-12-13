# shellcheck source=lib/invariants.bash
source "${BASH_SOURCE[0]%/*}/lib/invariants.bash"

setup() {
	bats_load_library bats-support
	bats_load_library bats-assert
	bats_load_library bats-file
	export LC_ALL=C
	test_root=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
	local top=$test_root/../..
	# syncer finds view-index in PATH.
	bin=$top/view-index/build
	index=$bin/view-index
	index_test=$bin/view-index-test
	genrepo=$top/view-utils/genrepo/genrepo
	syncer=$top/view-utils/syncer/syncer
	query=${VIEW_TEST_QUERY:-$top/view-query/target/release/view-query}
	repos=$top/view-utils/build/repos
	export VIEW_DATABASE="${VIEW_DATABASE:-$top/view-utils/build/fixtures.db}"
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
	assert_dir_exists "$GIT_DIR"
	export GIT_DIR
}
