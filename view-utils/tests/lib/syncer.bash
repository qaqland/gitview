# Helpers for syncer and post-receive hook tests. Load after lib/sync.bash.

run_syncer() {
	local path=${sync_path:-$bin}
	run env PATH="$path:$PATH" "$syncer" "$@"
}

# Make an empty commit in $1 with subject $2 and print its hash.
commit_empty() {
	git -C "$1" -c user.name=test -c user.email=test@example.com \
		commit -q --allow-empty -m "$2"
	git -C "$1" rev-parse HEAD
}

# Create a bare origin ($1) and worktree ($2) with one pushed commit; print its hash.
init_origin() {
	local bare=$1 work=$2 hash
	git init -q --bare "$bare"
	git init -q -b main "$work"
	hash=$(commit_empty "$work" one)
	git -C "$work" remote add origin "$bare"
	git -C "$work" push -q origin main
	printf '%s\n' "$hash"
}

# Put a view-index wrapper in $1/bin that logs every call to $1/calls. While
# $1/gate exists, a sync call runs the real index and then blocks, touching
# $1/ready; removing the gate lets it exit.
gated_view_index() {
	local dir=$1
	mkdir -p "$dir/bin"
	cat >"$dir/bin/view-index" <<'EOF2'
#!/bin/sh
printf '%s\n' "$*" >>"$CALLS"
"$REAL" "$@" || exit
case "$*" in *' -- '*)
	if [ -e "$GATE" ]; then
		touch "$READY"
		while [ -e "$GATE" ]; do sleep .02; done
	fi
	;;
esac
EOF2
	chmod +x "$dir/bin/view-index"
	: >"$dir/gate"
	# shellcheck disable=SC2034 # released by teardown() in lib/sync.bash
	gate="$dir/gate"
}

# A hooks directory holding only a post-receive that runs syncer -H against
# $1/db, the layout core.hooksPath is meant to point at.
hooks_dir() {
	mkdir -p "$1/hooks"
	printf '#!/bin/sh\nexec "%s" -H -t "%s"\n' "$syncer" "$1/db" >"$1/hooks/post-receive"
	chmod +x "$1/hooks/post-receive"
}

# Run a command from inside directory $1 (busybox env has no -C).
in_dir() { (cd "$1" && shift && exec "$@"); }

# Run the post-receive hook for the bare repository $2 the way git would.
run_hook() {
	local dir=$1 gitdir=$2
	hooks_dir "$dir"
	run in_dir "$gitdir" env GIT_DIR=. PATH="$dir/bin:$bin:$PATH" \
		CALLS="$dir/calls" REAL="$index" \
		GATE="$dir/gate" READY="$dir/ready" \
		"$dir/hooks/post-receive" </dev/null
}

# No queued marker and no worker holding the hook lock.
hook_idle() {
	[ -z "$(ls -A "$1.hook.d" 2>/dev/null)" ] && flock -n "$1.hook.lock" true
}

commit_indexed() {
	[ "$(sqlite3 "$1" "SELECT COUNT(*) FROM commits WHERE commit_hash = '$2';")" = 1 ]
}

# Count the sync invocations recorded by a `view-index` wrapper.
sync_calls() {
	local n
	n=$(grep -c ' -- ' "$1" 2>/dev/null) || n=0
	printf '%s\n' "$n"
}
