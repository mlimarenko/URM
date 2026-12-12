#!/bin/sh
# Сравнение двух каталогов стенда по отчётам их verify.sh: набор логинов,
# членство в группах и руководители должны совпадать буквально — один источник
# сидов, две реализации. Аргументы: два каталога с people.txt, memberships.txt
# и managers.txt.
set -eu
[ $# -eq 2 ] || { echo "usage: compare-directories.sh <report-dir-a> <report-dir-b>" >&2; exit 2; }
status=0
for name in people memberships managers; do
  if diff -u "$1/$name.txt" "$2/$name.txt"; then
    printf '%s: совпадает (%s строк)\n' "$name" "$(wc -l < "$1/$name.txt")"
  else
    printf 'FAIL: %s различается между %s и %s\n' "$name" "$1" "$2" >&2
    status=1
  fi
done
exit "$status"
