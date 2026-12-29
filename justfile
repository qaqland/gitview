_os := if os() == "linux" { "" } else { error("GitView only supports Linux") }

# `out` must be absolute: fixtures.db records repository paths.
out := justfile_directory() / "view-utils/build"
db := out / "fixtures.db"
tests := "view-utils/tests"

prefix := "/usr/local"
destdir := ""
bindir := destdir + prefix / "bin"

default:
    @just --list

# Fast suite and view-webui's tests.
test *args: fixtures
    bats {{tests}} {{args}}
    cargo test --locked --manifest-path view-webui/Cargo.toml

test-slow *args: fixtures
    bats {{tests}}/slow {{args}}

# `load` and setup() provide shared variables to separate Bats processes;
# ShellCheck cannot follow their assignments across files/test cases.
[doc('shfmt, ShellCheck and py_compile')]
lint:
    shfmt -d view-utils/set-version.sh
    shfmt -d {{tests}}/*.bash {{tests}}/lib/*.bash
    shfmt -d -ln bats {{tests}}/*.bats {{tests}}/slow/*.bats
    shellcheck -s sh view-utils/set-version.sh
    shellcheck -x -P {{tests}} -s bash -e SC2034 {{tests}}/helper.bash
    shellcheck -s bash -e SC2154 {{tests}}/lib/*.bash
    shellcheck -s bats -e SC2154,SC2030,SC2031 {{tests}}/*.bats {{tests}}/slow/*.bats
    python3 -m py_compile {{tests}}/*.py

fmt:
    clang-format -i view-index/view-index.c
    cargo fmt --manifest-path view-query/Cargo.toml
    cargo fmt --manifest-path view-webui/Cargo.toml
    stylua .
    gofmt -w view-utils/genrepo view-utils/syncer
    prettier --write view-webui/static/*.css
    shfmt -w view-utils/set-version.sh
    shfmt -w {{tests}}/*.bash {{tests}}/lib/*.bash
    shfmt -w -ln bats {{tests}}/*.bats {{tests}}/slow/*.bats

build: _build-index _build-query _build-webui _build-genrepo _build-syncer

# Install the binaries from `just build`.
install:
    install -Dm755 view-index/build/view-index '{{bindir}}/view-index'
    install -Dm755 view-webui/target/release/view-webui '{{bindir}}/view-webui'

install-query:
    install -Dm755 view-query/target/release/view-query '{{bindir}}/view-query'

install-syncer:
    install -Dm755 view-utils/syncer/syncer '{{bindir}}/syncer'

# Regenerated every time: it takes well under a second.
fixtures: _build-index _build-query _build-genrepo _build-syncer _clean \
    (_fixture "linear" "linear" "--commits" "100") \
    (_fixture "merges" "merges") \
    (_fixture "paths" "paths") \
    (_fixture "refs" "refs" "--refs" "100") \
    (_fixture "paths-sha1" "paths" "-sha" "1") \
    (_fixture "paths-sha256" "paths" "-sha" "256") \
    (_fixture "refs-sha1" "refs" "-sha" "1" "--refs" "10") \
    (_fixture "refs-sha256" "refs" "-sha" "256" "--refs" "10")

clean-all:
    rm -rf '{{out}}' view-index/build view-utils/genrepo/genrepo view-utils/syncer/syncer
    cargo clean --manifest-path view-query/Cargo.toml
    cargo clean --manifest-path view-webui/Cargo.toml
    test ! -d view-index/git || make --no-print-directory -C view-index clean

_build-index:
    make --no-print-directory -j{{num_cpus()}} -C view-index libgit
    test -f view-index/build/build.ninja || meson setup view-index/build view-index
    meson compile -C view-index/build

_build-query:
    cargo build --release --locked --manifest-path view-query/Cargo.toml

_build-webui:
    cargo build --release --locked --manifest-path view-webui/Cargo.toml

_build-genrepo:
    go build -C view-utils/genrepo

_build-syncer:
    go build -C view-utils/syncer

# genrepo never overwrites, so start from scratch.
_clean:
    @rm -rf '{{out}}'
    @mkdir -p '{{out}}/repos'

# `name` is the directory and repository name; view-index reports to stderr.
_fixture name applet *args:
    @view-utils/genrepo/genrepo {{applet}} --out '{{out}}/repos/{{name}}' {{args}}
    @view-index/build/view-index -t '{{db}}' -a '{{out}}/repos/{{name}}' 2>'{{out}}/{{name}}.log'
    @view-index/build/view-index -t '{{db}}' {{name}} 2>>'{{out}}/{{name}}.log'
