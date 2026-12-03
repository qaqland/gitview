# make          Build the tools, fixture repositories and fixtures.db.
# make bins     Build just the tools.
# make repo     Regenerate the fixture repositories and fixtures.db.
# make clean    Remove local outputs; component build caches are kept.

.PHONY: all bins repo clean

all: bins repo

bins:
	@./build.sh bins

repo: bins
	@./build.sh repo

clean:
	rm -rf bin repos fixtures.db
