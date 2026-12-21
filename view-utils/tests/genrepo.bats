#!/usr/bin/env bats
# genrepo: deterministic output, CLI bounds and shared fixture shapes.
load helper.bash

assert_fixture_shape() {
	use_fixture "$1"
	run git rev-list --all --count
	assert_success
	assert_output "$2"
	run git for-each-ref
	assert_success
	assert_equal "${#lines[@]}" "$3"
}

@test "genrepo: shared fixtures have expected commit and ref counts" {
	assert_fixture_shape linear 100 1
	assert_fixture_shape merges 8 4
	assert_fixture_shape paths 6 1
	assert_fixture_shape refs 1 101
	use_fixture merges
	run git rev-list --count --first-parent --merges main
	assert_success
	assert_output 2
}

@test "genrepo: deterministic objects and refs, valid Git repositories" {
	local d=$BATS_TEST_TMPDIR app copy
	for app in linear merges paths refs random; do
		echo "applet: $app"
		local args=("$app")
		case $app in
		linear) args+=(--commits 100) ;;
		refs) args+=(--refs 100) ;;
		random) args+=(--seed 42 --commits 45) ;;
		esac
		for copy in a b; do
			"$genrepo" "${args[@]}" --out "$d/$app-$copy"
			git -C "$d/$app-$copy" fsck --strict
			git -C "$d/$app-$copy" for-each-ref --format='%(refname) %(objectname)' >"$d/manifest-$copy"
		done
		assert_files_equal "$d/manifest-a" "$d/manifest-b"
	done
	assert_equal "$(git -C "$d/refs-a" for-each-ref --format='%(objecttype)' refs/tags | grep -c '^tag$')" 40
	git -C "$d/linear-a" log --reverse --format=%ct >"$d/times"
	awk 'NR>1 && $1<=prev {exit 1} {prev=$1} END {if (NR!=100) exit 1}' "$d/times"
}

@test "genrepo: CLI errors, count bounds and no overwrite" {
	local d=$BATS_TEST_TMPDIR args app n opt
	run "$genrepo" -h
	assert_success
	assert_output --partial 'applets:'
	for args in 'unknown' 'linear extra' 'random --seed invalid'; do
		echo "args: $args"
		read -ra argv <<<"$args"
		run "$genrepo" "${argv[@]}" --out "$d/no"
		assert_equal "$status" 2
	done
	for app in linear refs random; do
		echo "applet: $app"
		opt=--commits
		if [[ $app == refs ]]; then opt=--refs; fi
		for n in 0 8193; do
			run "$genrepo" "$app" "$opt" "$n" --out "$d/invalid"
			assert_equal "$status" 2
			assert_not_exists "$d/invalid"
		done
		"$genrepo" "$app" "$opt" 1 --out "$d/$app"
		run "$genrepo" "$app" "$opt" 1 --out "$d/$app"
		assert_failure 1
		assert_equal "$(git -C "$d/$app" rev-list --count --all)" 1
	done
}

@test "genrepo: -sha 1 and -sha 256 set the object format deterministically" {
	local d=$BATS_TEST_TMPDIR sha fmt len copy tip
	for sha in 1 256; do
		echo "sha: $sha"
		fmt=sha$sha
		len=40
		if [[ $sha == 256 ]]; then len=64; fi
		for copy in a b; do
			"$genrepo" paths -sha "$sha" --out "$d/$fmt-$copy"
			git -C "$d/$fmt-$copy" fsck --strict
			assert_equal "$(git -C "$d/$fmt-$copy" rev-parse --show-object-format)" "$fmt"
			tip=$(git -C "$d/$fmt-$copy" rev-parse main)
			assert_equal "${#tip}" "$len"
			git -C "$d/$fmt-$copy" for-each-ref --format='%(refname) %(objectname)' >"$d/manifest-$copy"
		done
		assert_files_equal "$d/manifest-a" "$d/manifest-b"
	done
	run "$genrepo" paths -sha 512 --out "$d/bad"
	assert_equal "$status" 2
	assert_not_exists "$d/bad"
}
