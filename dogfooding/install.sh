#!/bin/sh
set -eu

dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
bindir="/usr/local/bin"

die() {
	echo "install.sh: $*" >&2
	exit 1
}

if [ "$(id -u)" -ne 0 ]; then
	die "must be run as root"
fi

for bin in view-index view-webui syncer; do
	if [ ! -x "$bindir/$bin" ]; then
		die "missing $bindir/$bin"
	fi
done
if ! command -v git >/dev/null; then
	die "missing git"
fi

"$bindir/view-index" -v
"$bindir/view-webui" -v

"$dir/gitview.pre-install"

install -d -m 0750 -o root -g git /etc/gitview
install -d -m 0750 -o git -g git /var/lib/git
install -Dm755 "$dir/gitview.initd" /etc/init.d/gitview

for file in config.toml README.md; do
	dest="/etc/gitview/$file"
	if [ ! -e "$dest" ]; then
		install -Dm640 -o root -g git "$dir/$file" "$dest"
	elif ! cmp -s "$dir/$file" "$dest"; then
		install -Dm640 -o root -g git "$dir/$file" "$dest.new"
		echo "install.sh: $dest differs, installed $dest.new"
	fi
done

crontab -u git "$dir/gitview.crontab"
