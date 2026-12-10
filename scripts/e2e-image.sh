#!/usr/bin/env bash
set -euo pipefail

# An image that `read` returns is drawn in the transcript, centred, and is
# still there when the session is reopened. Under tmux the terminal cannot
# answer the graphics protocol's query, so the drawing is the mosaic of
# half-block cells: what this can assert on. (Real pixels are verified by
# hand on Ghostty; tmux swallows the reply.)
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/e2e-isolate.sh
source "${repo_root}/scripts/e2e-isolate.sh"
noel_bin="${NOEL_BIN:-${repo_root}/target/debug/noel}"
work_dir="$(mktemp -d "${e2e_root}/e2e-image.XXXXXX")"
session="noel-e2e-image-${$}"
trap 'e2e_status=$?; tmux kill-session -t "${session}" >/dev/null 2>&1 || true; e2e_isolation_cleanup "${e2e_status}"' EXIT
mkdir -p "${work_dir}/agent" "${work_dir}/sessions"
printf '{"modelRefresh":{"enabled":false},"compaction":{"enabled":false}}\n' > "${work_dir}/agent/settings.json"
# A 16x12 solid PNG: small, valid, and one colour, so the mosaic is uniform.
printf '%s' 'iVBORw0KGgoAAAANSUhEUgAAABAAAAAMCAIAAADkharWAAAAF0lEQVR4nGM8oaHBQApgIkn1qIYRpAEAn4oBMOU3wBAAAAAASUVORK5CYII=' \
  | base64 -d > "${work_dir}/pixel.png"

capture() { tmux capture-pane -t "${session}" -p > "${work_dir}/pane.txt"; }
fail() { cat "${work_dir}/pane.txt" >&2; echo "$* (artifacts: ${work_dir})" >&2; exit 1; }
wait_for() {
  for _ in $(seq 1 100); do
    capture
    if grep -Fq "$1" "${work_dir}/pane.txt"; then return; fi
    sleep 0.1
  done
  fail "missing image marker: $1"
}
# The rows of the mosaic: the half-block cell, at least `1` of them on a row.
# The image's rows: a margin, then exactly the image's width in half-block
# cells (a 16-pixel-wide image is 16 cells), and nothing else. The width is
# what tells them from the startup banner, which is drawn with block
# characters as well but in other runs of them.
cells=16
# A row of the image: after its margin, exactly `cells` half-block cells and
# nothing else. Counted in characters, since the cell is three bytes in
# UTF-8 and a regex's repetition of it would count bytes.
is_image_row() {
  awk -v n="${cells}" '
    {
      line = $0
      sub(/^[[:space:]]+/, "", line)
      sub(/[[:space:]]+$/, "", line)
      if (line !~ /^▀+$/) next
      if (length(line) == n) print $0
    }' "${work_dir}/pane.txt"
}
mosaic_rows() { is_image_row | grep -c . || true; }
image_first_row() { is_image_row | head -n 1; }

tmux new-session -d -s "${session}" -x 100 -y 40
tmux send-keys -t "${session}" \
  "cd '${work_dir}' && env -u NOEL_TUI_E2E_DUMP NOEL_DIR='${work_dir}/agent' '${noel_bin}' --session-dir '${work_dir}/sessions' --model faux/echo" Enter
wait_for '  >'
tmux send-keys -t "${session}" '/read pixel.png' Enter
wait_for 'Read image file'
# The image, under the tool's entry: rows of half-block cells.
for _ in $(seq 1 100); do
  capture
  [ "$(mosaic_rows)" -ge 6 ] && break
  sleep 0.1
done
[ "$(mosaic_rows)" -ge 6 ] || fail "the image's rows are not drawn ($(mosaic_rows) rows of cells)"
# Centred: the image does not start at the left edge, and sits further in
# than the tool's own text. Leading spaces, counted in characters (the cell
# is three bytes in UTF-8, so a byte length says nothing).
image_row="$(image_first_row)"
[ -n "${image_row}" ] || fail "no row of ${cells} half-block cells: the image is not drawn"
leading="$(printf '%s' "${image_row}" | awk '{ match($0, /^ */); print RLENGTH }')"
[ "${leading}" -ge 8 ] || fail "the image is flush left (${leading} leading spaces): ${image_row}"
# The tool's own line is not indented like the image.
grep -q 'Read image file' "${work_dir}/pane.txt" || fail "the tool's result text"
first_text="$(grep -m1 'Read image file' "${work_dir}/pane.txt")"
text_leading="$(printf '%s' "${first_text}" | awk '{ match($0, /^ */); print RLENGTH }')"
[ "${leading}" -gt "${text_leading}" ] || fail "the image is not centred past the text (${leading} vs ${text_leading})"
# No bullet on the image's own: an image-only entry says it with the image.
if grep -E '^●\s*$' "${work_dir}/pane.txt" >/dev/null; then fail "a bullet with no text above the image"; fi
tmux send-keys -t "${session}" /quit Enter
for _ in $(seq 1 100); do
  if ! tmux has-session -t "${session}" 2>/dev/null; then break; fi
  sleep 0.1
done

# Reopened, the same session shows the image again: it is part of the history.
session="${session}-reopen"
tmux new-session -d -s "${session}" -x 100 -y 40
tmux send-keys -t "${session}" \
  "cd '${work_dir}' && env -u NOEL_TUI_E2E_DUMP NOEL_DIR='${work_dir}/agent' '${noel_bin}' --session-dir '${work_dir}/sessions' --continue --model faux/echo" Enter
for _ in $(seq 1 150); do
  capture
  [ "$(mosaic_rows)" -ge 6 ] && grep -Fq 'Read image file' "${work_dir}/pane.txt" && break
  sleep 0.1
done
[ "$(mosaic_rows)" -ge 6 ] || fail "the image is not restored on reopen ($(mosaic_rows) rows)"
wait_for 'Read image file'
tmux send-keys -t "${session}" /quit Enter

echo "image e2e passed (artifacts: ${work_dir})"
