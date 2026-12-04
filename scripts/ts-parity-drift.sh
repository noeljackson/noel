#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${repo_root}"

make_bin="${MAKE:-make}"
cargo_bin="${CARGO:-cargo}"
docker_bin="${DOCKER:-docker}"
reference_repo="${TS_REFERENCE_REPO:-https://github.com/earendil-works/pi.git}"
tracking_ref="${TS_PARITY_TRACKING_REF:-main}"
fixtures_dir="${TS_PARITY_FIXTURES_DIR:-tests/fixtures/ts-parity}"
out_dir="${TS_PARITY_DRIFT_DIR:-target/ts-parity-drift}"
fresh_fixtures_dir="${out_dir}/fixtures"
diff_file="${out_dir}/fixture.diff"
brief_file="${out_dir}/brief.md"
# The run's verdict, for the workflow to act on: `clean`, `drift` or
# `generator-failed`. The workflow reads this file and nothing else, because a
# diff cannot tell the two apart: a generator that failed and wrote fewer
# files leaves a non-empty diff too, and mirroring that set deletes goldens
# as though upstream had dropped them (PR #235).
verdict_file="${out_dir}/verdict"
# The image's generator log, so a failure names the generators that failed.
generator_log="${out_dir}/generators.log"

rm -rf "${out_dir}"
mkdir -p "${fresh_fixtures_dir}" "${fixtures_dir}"

"${make_bin}" ts-parity-build \
  TS_REFERENCE_REPO="${reference_repo}" \
  TS_REFERENCE_REF="${tracking_ref}"

"${docker_bin}" run --rm "${TS_PARITY_IMAGE:-pi-ts-parity}" \
  git -C /ts-reference rev-parse HEAD > "${out_dir}/reference-sha"
reference_sha="$(cat "${out_dir}/reference-sha")"

# Chord v2's fixtures (chord-v2-*.json) and `make chord2-interop` follow their
# own pin, CHORD2_REFERENCE_REF in the Makefile; its drift is the commits to
# packages/chord on the tracking ref after the pin. Every other fixture,
# chord-delta.json and the env goldens included, is made from the tracking ref.
chord2_file="${out_dir}/chord2-commits"
chord2_pin="$(sed -n 's/^CHORD2_REFERENCE_REF ?= //p' "${repo_root}/Makefile")"
"${docker_bin}" run --rm "${TS_PARITY_IMAGE:-pi-ts-parity}" \
  git -C /ts-reference log --oneline "${chord2_pin}..HEAD" -- packages/chord > "${chord2_file}"

# The image run fails when a generator fails, hangs or writes nothing
# (scripts/ts-parity/run-fixtures.sh). Its status is the verdict's, not the
# diff's: a failed generator leaves fewer files, and that is not drift.
generators_status=0
"${docker_bin}" run --rm \
  -v "${repo_root}/${fresh_fixtures_dir}:/fixtures" \
  "${TS_PARITY_IMAGE:-pi-ts-parity}" 2>&1 | tee "${generator_log}" || generators_status=${PIPESTATUS[0]}

if [ "${generators_status}" -ne 0 ]; then
  printf 'generator-failed\n' > "${verdict_file}"
  rm -rf "${fresh_fixtures_dir}"
  mkdir -p "${fresh_fixtures_dir}"
  {
    printf '# TS Parity Drift Brief\n\n'
    printf 'The fixture image failed, so no fixture was regenerated and nothing is mirrored.\n\n'
    printf '## Reference\n\n'
    printf -- '- Repository: `%s`\n' "${reference_repo}"
    printf -- '- Ref: `%s`\n' "${tracking_ref}"
    printf -- '- Commit: `%s`\n\n' "${reference_sha}"
    printf '## Generators that failed\n\n'
    printf '```text\n'
    grep -E 'FAILED|removed partial|skipped here|Error|error:' "${generator_log}" || printf '(no failure line in the log; see the full run)\n'
    printf '```\n\n'
    printf 'A generator that fails, hangs or writes nothing is a defect in the harness or a reference it no longer runs against, never a change to mirror. Fix the generator, or port what it needs, and re-run.\n'
  } > "${brief_file}"
  printf 'TS parity fixture generation failed; nothing is mirrored.\n' >&2
  printf 'Verdict: %s\n' "${verdict_file}" >&2
  printf 'Agent brief: %s\n' "${brief_file}" >&2
  exit 1
fi

fixtures_drift=0
diff -ru "${fixtures_dir}" "${fresh_fixtures_dir}" > "${diff_file}" || fixtures_drift=1

if [ "${fixtures_drift}" -eq 0 ] && [ ! -s "${chord2_file}" ]; then
  printf 'clean\n' > "${verdict_file}"
else
  printf 'drift\n' > "${verdict_file}"
fi

if [ "${fixtures_drift}" -ne 0 ] || [ -s "${chord2_file}" ]; then
  {
    printf '# TS Parity Drift Brief\n\n'
    printf 'The TypeScript reference fixtures changed against the tracked reference.\n\n'
    printf '## Reference\n\n'
    printf -- '- Repository: `%s`\n' "${reference_repo}"
    printf -- '- Ref: `%s`\n' "${tracking_ref}"
    printf -- '- Commit: `%s`\n' "${reference_sha}"
    printf -- '- Fixtures: `%s`\n' "${fixtures_dir}"
    printf -- '- Diff: `%s`\n\n' "${diff_file}"
    if [ -s "${chord2_file}" ]; then
      printf '## Chord v2 pin\n\n'
      printf 'Chord v2 is pinned to `%s` (`CHORD2_REFERENCE_REF` in the Makefile). `packages/chord` changed after it on the tracked reference:\n\n' "${chord2_pin}"
      printf '```text\n'
      cat "${chord2_file}"
      printf '```\n\n'
      printf 'Audit each commit as `docs/chord-v2-port.md` did (ported, recorded as non-parity, or not affecting noel), move the pin, regenerate with `make chord2-fixtures`, and run `make chord2-interop`.\n\n'
    fi
    printf '## Constraints\n\n'
    printf -- '- Do not run npm on the host.\n'
    printf -- '- Execute TypeScript only through Docker targets such as `make ts-parity-fixtures`, `make ts-parity-update`, or `make ts-parity-drift`.\n'
    printf -- '- Keep changes scoped to Rust parity code, fixtures, tests, and docs required by the drift.\n'
    printf -- '- Run `cargo test -p noel-parity`, `cargo test -p noel-ai --lib matches_ts`, `cargo test -p noel-ai --lib catalog`, `cargo test -p noel-config --lib model`, `cargo test -p noel-cli --test model_parity`, `cargo test -p noel-core --lib upstream_agent_tool_loop_fixture_documents_model_callable_tools`, `cargo test -p noel-core --lib system_prompt_matches_ts_builder`, `cargo test -p noel-cli --bin noel prompt_and_context_files_match_ts_discovery`, `cargo test -p noel-core --lib tool_parity_tests`, `cargo test -p noel-config --lib _ts`, `cargo test -p noel-core --lib input_expansion_matches_ts_session`, `cargo test -p noel-cli --test rpc_parity get_commands_matches_upstream`, `cargo test -p noel-cli --test rpc_parity golden_`, `cargo test -p noel-chord`, `cargo test -p noel-env`, `cargo test -p noel-env-daemon`, `cargo test -p noel-durable`, and `make check` before committing.\n'
    printf -- '- If `packages/coding-agent/examples/extensions` changed, run `scripts/sync-upstream-examples.sh` to refresh the vendored bun-host examples and re-run `cargo test -p noel-core extensions::`.\n'
    printf -- '- If a GitHub issue is provided, include `closes #<number>` in the commit message.\n\n'
    printf '## Suggested Workflow\n\n'
    printf '1. Inspect `tests/fixtures/ts-parity` and the diff below.\n'
    printf '2. Update Rust request builders/parsers to match the official TypeScript reference. `model-catalog.json` is the built-in model catalog itself: a diff there is new model data, compiled in as it is.\n'
    printf '3. Regenerate fixtures with `make ts-parity-update`.\n'
    printf '4. Run `make ts-parity-drift` until it reports no drift.\n'
    printf '5. Run the full Rust validation suite.\n\n'
    printf '## Fixture Diff\n\n'
    printf '```diff\n'
    cat "${diff_file}"
    printf '```\n'
  } > "${brief_file}"

  printf 'TS parity drift detected.\n' >&2
  printf 'Diff: %s\n' "${diff_file}" >&2
  printf 'Agent brief: %s\n' "${brief_file}" >&2

  if [ -n "${NOEL_PARITY_AGENT_COMMAND:-}" ]; then
    printf 'Dispatching parity agent command: %s\n' "${NOEL_PARITY_AGENT_COMMAND}" >&2
    sh -c "${NOEL_PARITY_AGENT_COMMAND}" < "${brief_file}"
  fi

  exit 1
fi

{
  printf '# TS Parity Drift Brief\n\n'
  printf 'No fixture drift detected.\n\n'
  printf 'Reference: `%s` at `%s`.\n' "${reference_repo}" "${tracking_ref}"
} > "${brief_file}"

"${cargo_bin}" test -p noel-ai --lib matches_ts
"${cargo_bin}" test -p noel-ai --lib catalog
"${cargo_bin}" test -p noel-config --lib model
"${cargo_bin}" test -p noel-cli --test model_parity
"${cargo_bin}" test -p noel-core --lib upstream_agent_tool_loop_fixture_documents_model_callable_tools
"${cargo_bin}" test -p noel-core --lib system_prompt_matches_ts_builder
"${cargo_bin}" test -p noel-cli --bin noel prompt_and_context_files_match_ts_discovery
"${cargo_bin}" test -p noel-core --lib tool_parity_tests
"${cargo_bin}" test -p noel-config --lib _ts
"${cargo_bin}" test -p noel-core --lib input_expansion_matches_ts_session
"${cargo_bin}" test -p noel-cli --test rpc_parity get_commands_matches_upstream
"${cargo_bin}" test -p noel-cli --test rpc_parity golden_
"${cargo_bin}" test -p noel-chord
"${cargo_bin}" test -p noel-env
"${cargo_bin}" test -p noel-env-daemon
"${cargo_bin}" test -p noel-durable
"${cargo_bin}" test -p noel-parity

printf 'No TS parity drift detected.\n'
printf 'Brief: %s\n' "${brief_file}"
