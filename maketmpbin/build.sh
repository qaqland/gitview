#!/bin/sh
# Build steps for the Makefile; use make repo to build tools before fixtures.
set -eu

TOP=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$TOP"

INDEX=../view-index

header() {
	printf '\n [---] %s\n' "$1"
}

bins() {
	mkdir -p bin

	header bin/genrepo
	go build -C ../view-utils/genrepo -o "$TOP/bin/genrepo" .

	header libgit
	make --no-print-directory -C "$INDEX" libgit

	header 'meson setup'
	meson setup --reconfigure "$INDEX/build" "$INDEX"

	header bin/view-index
	ninja -C "$INDEX/build" view-index
	ln -sfn ../../view-index/build/view-index bin/view-index

	# Same source with test hooks, for the sync tests only.
	header 'meson setup (test hooks)'
	meson setup --reconfigure -Dtest_hooks=true "$INDEX/build-test" "$INDEX"

	header bin/view-index-test
	ninja -C "$INDEX/build-test" view-index
	ln -sfn ../../view-index/build-test/view-index bin/view-index-test

	header bin/view-query
	cargo build --release --locked --manifest-path ../view-query/Cargo.toml
	ln -sfn ../../view-query/target/release/view-query bin/view-query

	header bin/view-webui
	cargo build --release --locked --manifest-path ../view-webui/Cargo.toml
	ln -sfn ../../view-webui/target/release/view-webui bin/view-webui
}

# The applet name is also the repository name; pass any extra genrepo options.
# Each fixture is generated and indexed right away.
fixture() {
	name=$1
	shift
	header "repos/$name"
	bin/genrepo "$name" --out "repos/$name" "$@"
	bin/view-index -t fixtures.db -a "$TOP/repos/$name"
	bin/view-index -t fixtures.db "$name"
}

# genrepo never overwrites, so start from scratch.
repo() {
	rm -rf repos fixtures.db fixtures.db-wal fixtures.db-shm
	mkdir -p repos

	fixture linear --commits 100
	fixture merges
	fixture refs --refs 100
}

case ${1:-} in
bins) bins ;;
repo) repo ;;
*)
	echo "usage: $0 bins|repo" >&2
	exit 2
	;;
esac
