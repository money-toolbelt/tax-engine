#!/usr/bin/env bash
# Regenerate the expected outputs of the invented households from the
# predecessor CLI (`tax`, the private tax-cli repository), so tax-core's
# parity tests compare against what the predecessor itself prints.
#
#   scripts/regenerate-expected.sh [household…]
#
# TAX_CLI names the predecessor's checkout (default ~/Dev/tax-cli). It is
# built into target/predecessor/ of this repository and run against a copy
# of each household's data root under target/parity/, with a throwaway HOME,
# so neither the checkout nor any real configuration is touched. The paths
# of that copy are stripped from the output, which leaves each path in its
# data-root-relative form, as tax-core prints it.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
tax_cli="${TAX_CLI:-$HOME/Dev/tax-cli}"
fixtures="$repo/crates/tax-core/tests/fixtures/households"

# Untracked files count too: cargo can build one (a new bin, a build.rs, a
# .cargo/config.toml) that the stamped commit does not hold.
# Assigned first so a failing `git status` stops the script (set -e), and
# untracked files asked for whatever the git config says.
status="$(git -C "$tax_cli" status --porcelain --untracked-files=normal)"
if [ -n "$status" ]; then
  echo "the predecessor checkout $tax_cli has uncommitted or untracked files; commit, stash or remove them first" >&2
  exit 1
fi

CARGO_TARGET_DIR="$repo/target/predecessor" \
  cargo build --quiet --locked --manifest-path "$tax_cli/src-tauri/Cargo.toml"
tax="$repo/target/predecessor/debug/tax"

commit="$(git -C "$tax_cli" rev-parse --short HEAD)"
describe="$(git -C "$tax_cli" describe --tags --always)"
stamp="$(printf 'tax-cli %s (%s)' "$commit" "$describe")"

if [ "$#" -gt 0 ]; then
  # A subset keeps the other households' outputs, so it must come from the
  # commit PREDECESSOR already names.
  if [ "$stamp" != "$(cat "$fixtures/PREDECESSOR")" ]; then
    echo "PREDECESSOR names $(cat "$fixtures/PREDECESSOR"), the checkout is $stamp;" \
      "regenerate every household to move to it" >&2
    exit 1
  fi
  for name in "$@"; do
    if [ -z "$name" ] || [ "$name" != "$(basename "$name")" ] || [ ! -d "$fixtures/$name/root" ]; then
      echo "$name: not a household under $fixtures" >&2
      exit 2
    fi
  done
  households=("$@")
else
  # PREDECESSOR is written after every household succeeded (at the end).
  full=1
  households=()
  for dir in "$fixtures"/*/; do
    households+=("$(basename "$dir")")
  done
fi

full="${full:-0}"
for name in "${households[@]}"; do
  case_dir="$fixtures/$name"
  work="$repo/target/parity/$name"
  rm -rf "$work"
  mkdir -p "$work/home/.config/tax"
  cp -R "$case_dir/root" "$work/root"
  printf '{\n  "data_root": "%s"\n}\n' "$work/root" >"$work/home/.config/tax/config.json"

  year="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["tax_year"])' "$case_dir/case.json")"
  as_of="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["as_of"])' "$case_dir/case.json")"
  modes="$(python3 -c 'import json,sys; print(" ".join(json.load(open(sys.argv[1]))["modes"]))' "$case_dir/case.json")"

  mkdir -p "$case_dir/expected"
  for mode in $modes; do
    case "$mode" in
      estimate) flags=() ;;
      split) flags=(--split) ;;
      *) echo "$name: unknown mode $mode" >&2; exit 2 ;;
    esac
    raw="$work/$mode.json"
    # TAX_TODAY pins the predecessor's clock to the as-of date: tax-core has
    # no clock and reads "today" as the as-of date.
    HOME="$work/home" XDG_CONFIG_HOME="$work/home/.config" XDG_CACHE_HOME="$work/home/.cache" \
      TAX_TODAY="$as_of" "$tax" --json estimate --year "$year" --as-of "$as_of" ${flags[@]+"${flags[@]}"} \
      >"$raw" 2>"$work/$mode.stderr" || {
        echo "$name $mode: the predecessor failed:" >&2
        cat "$work/$mode.stderr" "$raw" >&2
        exit 1
      }
    python3 - "$raw" "$work/root" "$case_dir/expected/$mode.json" <<'PY'
import json, sys
raw, root, out = sys.argv[1:]
text = open(raw).read().replace(root + "/", "").replace(root, "")
value = json.loads(text)
with open(out, "w") as f:
    json.dump(value, f, indent=2, ensure_ascii=False)
    f.write("\n")
PY
    echo "$name $mode: expected/$mode.json"
  done
done

if [ "$full" = 1 ]; then
  printf '%s\n' "$stamp" >"$fixtures/PREDECESSOR"
fi
