#!/bin/sh
# Runs every fixture generator of /ts-parity in the parity image and writes
# the fixtures to $1 (mounted at /fixtures).
#
# Every generator must succeed AND produce output. An earlier single `for`
# loop returned the status of its last iteration only, so a generator that
# failed, or that hung and was never killed, ended the run with the status of
# whichever script sorted last: the run looked clean, and the drift harness
# then mirrored the shortened set over the committed fixtures, deleting the
# goldens the failed generator should have written (the Durable goldens went
# this way from 2026-11-28). A generator may also decline with exit 0 when it
# is not given its reference checkout ("skipped here"), which is just as
# silent, so an exit status alone is not trusted either.
#
# So each generator writes into its own empty directory, and a directory left
# empty is that generator's failure whatever its exit status was. Only the
# directories of generators that passed are copied into the output, so a
# partial set is never placed where the drift harness would mirror it as
# though upstream had dropped files.
#
# A generator is bounded in time as well (TS_PARITY_GENERATOR_TIMEOUT seconds,
# 600 by default): one that hangs, as Durable's did on a tool that no longer
# parked (upstream 32c71a6d4), is a failure like any other.
#
# The runtime and the arguments are each script's own:
#   - pi-env: Node's own type stripping, loading upstream's `source` exports;
#   - codemode declarations: tsx; tool-search: Bun (it stubs modules with
#     Bun.plugin); both take the reference checkout as their first argument
#     and skip with exit 0 without it;
#   - Durable: Bun, reading /ts-reference;
#   - Chord v2: Bun at CHORD2_REFERENCE_REF (/chord2-reference), its own pin.
set -eu

out="${1:-/fixtures}"
# The generators' directory; only a test of this script overrides it.
parity="${TS_PARITY_DIR:-/ts-parity}"
generator_timeout="${TS_PARITY_GENERATOR_TIMEOUT:-600}"
status=0
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"

# stem_of /ts-parity/durable-fixture.ts -> durable
stem_of() {
	base="${1##*/}"
	printf '%s' "${base%-fixture.ts}"
}

# run NAME COMMAND...: one generator, into its own directory.
run() {
	name="$1"
	shift
	stem="$(stem_of "$name")"
	dir="$work/$stem"
	mkdir "$dir"
	printf 'fixture: %s\n' "$name"
	# `timeout`'s own status is 124 when it had to kill the generator.
	code=0
	timeout "$generator_timeout" "$@" "$dir" || code="$?"
	produced="$(ls -1A "$dir" 2>/dev/null | wc -l | tr -d ' ')"
	if [ "$code" -ne 0 ] || [ "$produced" -eq 0 ]; then
		printf 'fixture: %s FAILED (exit %s, %s file(s) written, within %ss)\n' \
			"$name" "$code" "$produced" "$generator_timeout" >&2
		rm -rf "$dir"
		status=1
		return
	fi
	# Only a passing generator's files reach the output.
	cp -R "$dir"/. "$out"/
	printf 'fixture: %s wrote %s file(s)\n' "$name" "$produced"
}

for fixture in "$parity"/*-fixture.ts; do
	case "$fixture" in
	*/pi-env-fixture.ts | */pi-env-ssh-fixture.ts)
		run "$fixture" node --conditions=source "$fixture"
		;;
	*/codemode-declarations-fixture.ts)
		# The reference checkout is the first argument, the output the second
		# (with one argument the script skips and exits 0).
		run "$fixture" npx tsx "$fixture" /ts-reference
		;;
	*/tool-search-fixture.ts)
		run "$fixture" bun "$fixture" /ts-reference
		;;
	*/chord-v2-contracts-fixture.ts)
		run "$fixture" bun --conditions=source "$fixture" /chord2-reference /noel-contracts
		;;
	*/chord-v2-messages-fixture.ts)
		run "$fixture" bun --conditions=source "$fixture" /chord2-reference
		;;
	*/durable-fixture.ts)
		run "$fixture" bun --conditions=source "$fixture"
		;;
	*)
		run "$fixture" npx tsx "$fixture"
		;;
	esac
done

exit "$status"
