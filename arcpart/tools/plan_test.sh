#!/bin/bash
# builds ARC's C layout calculator for the host and checks it against the
# shared table that disk/tests/plan.rs also uses
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
gcc -std=c11 -Wall -Wextra -Werror -O1 -I "$here/../arcunin/source" \
	-o "$out/plan_test" "$here/tools/plan_test.c" "$here/../arcunin/source/arcplan.c"
"$out/plan_test" "$here/tests/layout_cases.txt"
