#!/usr/bin/env bash
# Keep plan table rows whose primary file:line citation still resolves; drop the ones that moved.
# Usage: filter-live.sh PLAN.md [--root DIR] [--allow-missing PREFIX] [--report] [--out FILE] [--force]
#   --root   the revision the plan is pinned to (a detached worktree). This is the only basis the
#            line numbers are true on, so pointing it somewhere else deletes real rows.
#   --report name the dropped rows on stderr.
#   --out    write the filtered document there instead of stdout; publication is atomic, so a failed
#            run cannot truncate an existing destination.
#   --force  allow the run even when the gate claims more than a third of the rows are dead.
# Rows without a resolvable citation (absence claims, working-tree tools) are kept: the first
# version of this script dropped them, which silently deleted real items.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
plan=""; root="."; allow=""; report=0; out=""; force=0; publish=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --root|--allow-missing|--out)
      [[ $# -ge 2 && -n "$2" ]] || { echo "$1 needs a non-empty value" >&2; exit 2; }
      case "$1" in --root) root="$2" ;; --allow-missing) allow="$2" ;; --out) out="$2" ;; esac
      shift 2 ;;
    --report) report=1; shift ;;
    --force) force=1; shift ;;
    --*) echo "unknown option: $1" >&2; exit 2 ;;
    *)
      [[ -z "$plan" ]] || { echo "only one plan markdown file is accepted" >&2; exit 2; }
      plan="$1"; shift ;;
  esac
done
[[ -n "$plan" && -f "$plan" && -r "$plan" ]] || { echo "readable plan markdown file required" >&2; exit 2; }
[[ -d "$root" ]] || { echo "no such --root: $root (a wrong root makes every citation look dead)" >&2; exit 2; }
[[ -z "$out" || ! -d "$out" ]] || { echo "--out must name a file, not a directory" >&2; exit 2; }

t_dir="$(mktemp -d)" || exit 2
t_gate="$t_dir/gate"; t_bad="$t_dir/bad"; t_out="$t_dir/out"; t_stats="$t_dir/stats"; t_dead="$t_dir/dead"
trap 'rm -f "$t_gate" "$t_bad" "$t_out" "$t_stats" "$t_dead" "$publish"; rmdir "$t_dir"' EXIT
: > "$t_dead" || exit 2

# The flag has to travel: a row citing a working-tree tool is skipped by the gate, and without it
# the gate would call that citation missing and this filter would delete a live row.
gate_args=(--root "$root")
[[ -n "$allow" ]] && gate_args+=(--allow-missing "$allow")
bash "$here/verify-citations.sh" "$plan" "${gate_args[@]}" > "$t_gate" 2>&1
gstatus=$?
(( gstatus <= 1 )) || { echo "citation gate failed (exit $gstatus)" >&2; exit 2; }
grep -q "^verified citations: " "$t_gate" || { echo "citation gate produced no verdict (exit $gstatus):" >&2; sed -n "1,8p" "$t_gate" >&2; exit 2; }

# The gate appends " (has N)" to range failures, so take only the first field after the label —
# otherwise an out-of-range citation never matches the row that carries it.
awk '/^(MISSING FILE|NO LINE NUM|OUT OF RANGE|RANGE END|RANGE ORDER|BLANK LINE|ESCAPES ROOT): /{split(substr($0, index($0, ": ") + 2), a, " "); print a[1]}' "$t_gate" > "$t_bad" || exit 2

awk -v badfile="$t_bad" -v report="$report" -v stats="$t_stats" -v dead="$t_dead" '
BEGIN { while ((getline r < badfile) > 0) if (r != "") badref[r] = 1; close(badfile); kept = 0; dropped = 0 }
/^\| *[A-E]-[0-9]{3,4} *\|/ {   # 4 digits, so a tier that outgrows 999 rows cannot escape the filter
  id = $2; ref = ""
  for (i = 1; i <= NF && ref == ""; i++)
    if (match($i, /[a-zA-Z0-9_.\/-]+\.(rs|toml|json|yml|yaml|md|sh|py):[0-9]+(-[0-9]+)?/))
      ref = substr($i, RSTART, RLENGTH)
  if (ref != "" && (ref in badref)) {
    dropped++
    if (report) printf "dropped %s (%s)\n", id, ref > "/dev/stderr"
    printf "%s\n", ref > dead
    next
  }
  kept++
}
{ print }
END { printf "%d %d\n", kept, dropped > stats }' "$plan" > "$t_out" || exit 2

read -r kept dropped < "$t_stats" || exit 2
kept="${kept:-0}"; dropped="${dropped:-0}"
printf 'table rows kept: %s | table rows dropped: %s\n' "$kept" "$dropped" >&2
# A dropped row whose file does exist in the tree you are standing in is usually not a stale
# citation but a working-tree tool: the gate cannot see it through --root, so say so explicitly.
while IFS= read -r ref; do
  path="${ref%%:*}"
  if [[ ! -e "$root/$path" && -f "$path" ]]; then
    echo "note: $path is absent from --root but present here — pass --allow-missing <prefix> to keep that row" >&2
  fi
done < "$t_dead"
if (( dropped > 0 && dropped * 3 > kept + dropped )) && (( ! force )); then
  echo "refusing: the gate calls more than a third of the rows dead — that is a wrong --root, not a stale plan. Re-run with --force if the basis is really right." >&2
  exit 3
fi
if [[ -n "$out" ]]; then
  out_dir="$(dirname "$out")" || exit 2
  publish="$(mktemp "$out_dir/.filter-live.XXXXXX")" || { echo "cannot create output beside: $out" >&2; exit 2; }
  cp "$t_out" "$publish" || exit 2
  if [[ -e "$out" ]]; then
    mode="$(stat -f %Lp "$out" 2>/dev/null || stat -c %a "$out")" || exit 2
    chmod "$mode" "$publish" || exit 2
  fi
  mv "$publish" "$out" || exit 2
  publish=""
else
  cat "$t_out" || exit 2
fi
