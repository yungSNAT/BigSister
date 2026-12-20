#!/usr/bin/env bash
# Reruns docs/transcript-scan-benchmark.md on Linux x86-64: downloads the 3 tools at the
# pinned versions below and checks their SHA-256 sums, builds the supervisor and corpus,
# then, as root in a network namespace with no interfaces, checks parity, times every row
# and prints the results table.
#
# Usage: bench/run.sh <work-dir>
# Needs curl, gcc with static libc, cargo, sudo and unshare. Put <work-dir> on disk-backed
# storage, not tmpfs: the cold rows drop the page cache.
set -euo pipefail

BIGSISTER_VERSION=0.6.1
BIGSISTER_SHA256=9778d7d9406f2ee9a8bdf7223b7d4e9342a34bd1939a470356500e70ec3ac613
AGENTTRACE_VERSION=0.11.0
AGENTTRACE_SHA256=be0d47bccc3dc1509697703c33c5d6df1732c00f16b6bd9ae874360e9e4c587a
NODE_VERSION=22.23.5
NODE_SHA256=cdeb8670a0c81f51b4dc4ac61919f9b1ad917b304bf8221eb939570663d240f8
# CodeBurn's version and every dependency's integrity hash are in codeburn/package-lock.json.

kit=$(cd "$(dirname "$0")" && pwd)

die() {
	echo "run.sh: $*" >&2
	exit 1
}

# Whether folder $1 belongs to user $2 and nobody else can write to it, so the root phase
# can trust what is inside.
private() { [ "$(stat -c %u "$1")" = "$2" ] && [ -z "$(find "$1" -maxdepth 0 -perm /022)" ]; }

# The command for one row and tool, in the caller's array c.
cmd() {
	case $1:$2 in
	*version:bs) c=("$work/bin/bigsister" --version) ;;
	*version:at) c=("$work/bin/agenttrace" --version) ;;
	*version:cb) c=("$work/node/bin/node" "$cb" --version) ;;
	scan:bs) c=("$work/bin/bigsister" all --since 2026-12-01 --agent claude --claude-root "$projects" --json) ;;
	scan:at) c=("$work/bin/agenttrace" -f json -d "$projects" --overview) ;;
	scan:cb) c=("$work/node/bin/node" "$cb" report --period all --provider claude --format json) ;;
	esac
}

# Root, offline phase: run.sh --timed <work-dir> <uid> <gid>.
timed() {
	work=$1 uid=$2 gid=$3
	[ "$(id -u)" = 0 ] || die "--timed needs root"
	[ "$(tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' ')" = lo ] || die "--timed must run in a new network namespace (unshare -n)"
	# Root works only inside the pinned folder, by relative paths.
	cd -P "${work:?}"
	private . "$uid" || die "$work must belong to user $uid and be writable by nobody else"
	[ -e .bigsister-bench ] || die "$work was not made by run.sh"
	umask 022
	local home=$work/home c
	projects=$home/.claude/projects
	cb=$work/codeburn/node_modules/codeburn/dist/cli.js
	export PATH=/usr/bin:/bin HOME=$home LANG=C.UTF-8
	# Tools read no terminal, and their stderr goes to out/stderr.log, outside the timing.
	sup() { ./bin/sup "$uid" "$gid" "$@" </dev/null 2>>out/stderr.log; }
	# Every tool cache and config folder goes; only the corpus stays.
	# find follows no symlink, so a linked home or .claude is not walked through.
	wipe() { find ./home -mindepth 1 -maxdepth 2 ! -path ./home/.claude ! -path ./home/.claude/projects -exec rm -rf {} +; }
	drop() {
		sync -f . /usr
		echo 3 >/proc/sys/vm/drop_caches
	}
	run() {
		cmd "$1" "$2"
		printf '%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$(sup /dev/null "${c[@]}")" >>results.tsv
	}
	order() {
		case $(($1 % 3)) in
		0) echo bs at cb ;;
		1) echo at cb bs ;;
		2) echo cb bs at ;;
		esac
	}

	local t status
	for t in bs at cb; do
		cmd scan "$t"
		status=$(sup "out/$t.json" "${c[@]}" | cut -f3)
		[ "$status" = 0 ] || die "$t scan for the parity check exited with wait status $status"
	done
	./target/release/bench-kit parity out

	: >results.tsv
	echo "load before: $(cut -d' ' -f1-3 /proc/loadavg)"
	for i in 1 2 3 4 5; do for t in $(order "$i"); do
		drop
		run cold-version "$t" "$i"
	done; done
	for i in 0 1 2 3 4 5 6 7 8 9 10; do for t in $(order "$i"); do run warm-version "$t" "$i"; done; done
	for i in 0 1 2 3 4 5; do for t in $(order "$i"); do
		wipe
		run scan "$t" "$i"
	done; done
	wipe
	echo "load after: $(cut -d' ' -f1-3 /proc/loadavg)"
}

if [ "${1:-}" = --timed ]; then
	shift
	timed "$@"
	exit
fi

[ $# = 1 ] || die "usage: bench/run.sh <work-dir>"
[ "$(id -u)" != 0 ] || die "run as a normal user; the timed phase uses sudo"
mkdir -p "$1"
work=$(cd "$1" && pwd)
private "$work" "$(id -u)" || die "$work must be yours and writable by nobody else"
[ "$(stat -f -c %T "$work")" != tmpfs ] || die "$work is on tmpfs, where dropping the page cache does nothing"
# Refuse to clear a folder this script did not make.
if [ -n "$(ls -A "$work")" ] && [ ! -e "$work/.bigsister-bench" ]; then
	die "$work is not empty and was not made by run.sh"
fi
rm -rf "${work:?}"/{dl,bin,node,codeburn,home,out,results.tsv}
touch "$work/.bigsister-bench"
mkdir -p "$work"/{dl,bin,home/.claude/projects,out}
fetch() { curl -fsSL --retry 3 -o "$2" "$1"; }
sum() { echo "$1  $2" | sha256sum -c --quiet; }

fetch "https://github.com/luoyuctl/agenttrace/releases/download/v$AGENTTRACE_VERSION/agenttrace-linux-amd64" "$work/bin/agenttrace"
sum "$AGENTTRACE_SHA256" "$work/bin/agenttrace"

tgz=bigsister-$BIGSISTER_VERSION-x86_64-unknown-linux-musl.tar.gz
rel=https://github.com/yungSNAT/BigSister/releases/download/v$BIGSISTER_VERSION
fetch "$rel/$tgz" "$work/dl/$tgz"
tar -xzf "$work/dl/$tgz" -C "$work/dl"
find "$work/dl" -type f -name bigsister -exec cp {} "$work/bin/bigsister" \;
sum "$BIGSISTER_SHA256" "$work/bin/bigsister"
chmod 755 "$work/bin/bigsister" "$work/bin/agenttrace"

node=node-v$NODE_VERSION-linux-x64
fetch "https://nodejs.org/dist/v$NODE_VERSION/$node.tar.xz" "$work/dl/$node.tar.xz"
sum "$NODE_SHA256" "$work/dl/$node.tar.xz"
tar -xJf "$work/dl/$node.tar.xz" -C "$work"
mv "$work/$node" "$work/node"

mkdir "$work/codeburn"
cp "$kit/codeburn/package.json" "$kit/codeburn/package-lock.json" "$work/codeburn/"
(cd "$work/codeburn" && PATH="$work/node/bin:$PATH" npm ci --ignore-scripts --no-audit --no-fund --loglevel=error)

gcc -O2 -static -o "$work/bin/sup" "$kit/sup.c"
(cd "$kit" && CARGO_TARGET_DIR=$work/target cargo build --quiet --release --locked)
"$work/target/release/bench-kit" corpus "$work/home/.claude/projects"

bytes() { find "$@" -type f -printf '%s\n' | awk '{s += $1} END {print s}'; }
payload=("$(bytes "$work/bin/bigsister")" "$(bytes "$work/bin/agenttrace")" "$(bytes "$work/codeburn/node_modules")")
(cd "$work/bin" && sha256sum bigsister agenttrace)
echo "codeburn node_modules bytes: ${payload[2]}; node $("$work/node/bin/node" --version)"

sudo unshare -n -- bash "$kit/run.sh" --timed "$work" "$(id -u)" "$(id -g)"
echo
"$work/target/release/bench-kit" table "$work/results.tsv" "${payload[@]}"
