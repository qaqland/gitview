#!/bin/sh
set -eu

root=$(CDPATH='' cd "$(dirname "$0")/.." && pwd)
cd "$root"

[ -e .git ] || exit 0

version=$(git describe --tags --always --long)
version=${version#v}

if [ "$version" != "$(cat VERSION)" ]; then
	printf '%s\n' "$version" >VERSION
fi
