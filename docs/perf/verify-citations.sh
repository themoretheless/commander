#!/usr/bin/env bash
# Validate that every `file:line` citation in a plan table resolves in the tree.
# Usage: verify-citations.sh PLAN.md [--root DIR] [--allow-missing PREFIX]
#   --root           the revision the plan is pinned to (a detached worktree). Line numbers are only
#                    true on one basis: resolving them against a working tree that carries unrelated
#                    uncommitted edits silently accepts shifted citations.
#   --allow-missing  paths under this prefix are reported as skipped instead of missing, for tools
#                    and documents that exist only in the working tree — so they can keep a line
#                    citation instead of losing it.
# A fixed handful of processes for the whole document, not two per citation: the shell loop this
# replaces forked `wc` and `sed` per reference, which made the gate minutes-slow on a loaded machine
# and therefore skipped after edits (plan Tier E-009).
set -uo pipefail
plan=""; root="."; allow=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --root|--allow-missing)
      [[ $# -ge 2 && -n "$2" ]] || { echo "$1 needs a non-empty value" >&2; exit 2; }
      [[ "$1" == "--root" ]] && root="$2" || allow="$2"; shift 2 ;;
    --*) echo "unknown option: $1" >&2; exit 2 ;;
    *)
      [[ -z "$plan" ]] || { echo "only one plan markdown file is accepted" >&2; exit 2; }
      plan="$1"; shift ;;
  esac
done
[[ -n "$plan" && -f "$plan" && -r "$plan" ]] || { echo "readable plan markdown file required" >&2; exit 2; }
[[ -d "$root" ]] || { echo "no such --root: $root" >&2; exit 2; }

t_broad="$(mktemp)" || exit 2
t_covered="$(mktemp)" || { rm -f "$t_broad"; exit 2; }
trap 'rm -f "$t_broad" "$t_covered"' EXIT

# Any path.ext:N or path.ext:N-M, then only the covered extensions. The difference between the two
# counts is printed as "ignored", so a citation this gate cannot see becomes a number on screen
# instead of a silent pass. Grep status 1 means no matches; every other failure refuses the run.
grep -oE '[A-Za-z0-9_./-]+\.[A-Za-z0-9]+:[0-9]+(-[0-9]+)?' "$plan" > "$t_broad"
status=$?
(( status <= 1 )) || { echo "cannot read plan: $plan" >&2; exit 2; }
grep -oE '[a-zA-Z0-9_./-]+\.(rs|toml|json|yml|yaml|md|sh|py):[0-9]+(-[0-9]+)?' "$plan" > "$t_covered"
status=$?
(( status <= 1 )) || { echo "cannot read plan: $plan" >&2; exit 2; }
broad="$(sort -u "$t_broad" | wc -l | tr -d ' ')" || exit 2
# ENVIRON, not -v: awk -v interprets backslash escapes in the value, so a root
# literally named `a\tb` would silently become a different directory.
export root allow broad
sort -u -o "$t_covered" "$t_covered" || exit 2
awk '
BEGIN { root = ENVIRON["root"]; allow = ENVIRON["allow"]; broad = ENVIRON["broad"] + 0 }
{ ref[++n] = $0 }
END {
  for (i = 1; i <= n; i++) {
    p = index(ref[i], ":"); f = substr(ref[i], 1, p - 1); spec = substr(ref[i], p + 1)
    digits = spec; sub(/[^0-9].*$/, "", digits)
    tail = spec; sub(/^[0-9]+-?/, "", tail); sub(/[^0-9].*$/, "", tail)
    file[i] = f; line[i] = digits + 0; endline[i] = (tail == "" ? digits + 0 : tail + 0)
    if (f ~ /^\// || f ~ /(^|\/)\.\.(\/|$)/) continue
    if (line[i] >= 1 && !((f SUBSEP line[i]) in wset)) wset[f SUBSEP line[i]] = 1
    if (endline[i] >= 1 && !((f SUBSEP endline[i]) in wset)) wset[f SUBSEP endline[i]] = 1
    if (!(f in seen)) { seen[f] = 1; ord[++nf] = f }
  }
  for (k = 1; k <= nf; k++) {
    f = ord[k]; path = root "/" f; cnt = 0
    while (1) {
      r = getline rec < path
      if (r < 0) { missing[f] = 1; break }
      if (r == 0) break
      cnt++
      if ((f SUBSEP cnt) in wset) content[f SUBSEP cnt] = rec
    }
    close(path)
    nlines[f] = cnt
  }
  ok = 0; bad = 0; skipped = 0
  for (i = 1; i <= n; i++) {
    f = file[i]; ln = line[i]; lastl = endline[i]
    if (f ~ /^\// || f ~ /(^|\/)\.\.(\/|$)/) { printf "ESCAPES ROOT: %s\n", ref[i]; bad++; continue }
    if (f in missing) {
      if (allow != "" && index(f, allow) == 1) { printf "SKIPPED (working-tree tool): %s\n", ref[i]; skipped++; continue }
      printf "MISSING FILE: %s\n", ref[i]; bad++; continue
    }
    if (ln < 1)          { printf "NO LINE NUM: %s\n", ref[i]; bad++; continue }
    if (ln > nlines[f])  { printf "OUT OF RANGE: %s (has %d)\n", ref[i], nlines[f]; bad++; continue }
    if (lastl < ln)     { printf "RANGE ORDER: %s\n", ref[i]; bad++; continue }
    if (lastl > nlines[f]) { printf "RANGE END: %s (has %d)\n", ref[i], nlines[f]; bad++; continue }
    c = content[f SUBSEP ln]; gsub(/[ \t\r]/, "", c)
    if (c == "")         { printf "BLANK LINE: %s\n", ref[i]; bad++; continue }
    ok++
  }
  printf "----\nroot: %s\nverified citations: %d | bad: %d | skipped: %d | ignored (extension not covered): %d\n", root, ok, bad, skipped, broad - n
  exit (bad == 0 ? 0 : 1)
}' "$t_covered"
status=$?
(( status <= 1 )) || exit 2
exit "$status"
