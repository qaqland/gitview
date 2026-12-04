# make          Build the tools, fixture repositories and fixtures.db.
# make bins     Build just the tools.
# make repo     Regenerate the fixture repositories and fixtures.db.
# make check    Run Bats on existing fixtures.
# make clean    Remove local outputs; component build caches are kept.

.PHONY: all bins repo check clean

all: repo

bins:
	@./build.sh bins

repo: bins
	@./build.sh repo

fixtures.db:
	$(MAKE) repo

check: fixtures.db
	VIEW_DATABASE="$(CURDIR)/fixtures.db" bats ../view-utils/tests

clean:
	rm -rf bin repos fixtures.db fixtures.db-wal fixtures.db-shm fixtures.db.lock
