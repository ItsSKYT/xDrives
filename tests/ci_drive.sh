#!/bin/bash
# Montuje katalog jako dysk i uruchamia na nim drive_test.py.
set -u
cd "$(dirname "$0")/.."
cargo build --release -p xdrives-core --example mount_local || exit 1
T=target/drive_test
rm -rf "$T.src" "$T.cache" "$T.data"
mkdir -p "$T.src" "$T.data"
export XDRIVES_DATA="$PWD/$T.data"
target/release/examples/mount_local "$T.src" X 0 600 > "$T.log" 2>&1 &
pid=$!
for _ in $(seq 60); do
  dir=$(sed -n 's/^zamontowano \(.*\) w [0-9.]*[mµns]*s$/\1/p' "$T.log")
  [ -n "$dir" ] && break
  kill -0 $pid 2>/dev/null || break
  sleep 1
done
cat "$T.log"
[ -n "$dir" ] || { echo "dysk się nie zamontował"; kill $pid 2>/dev/null; exit 1; }
PYTHONIOENCODING=utf-8 python tests/drive_test.py "$dir" "$T.src"
code=$?
kill -9 $pid
wait $pid 2>/dev/null
grep -v 'Not Implemented' "$T.log" | tail -20
PYTHONIOENCODING=utf-8 python tests/crash_test.py target/release/examples/mount_local target || code=1
# Po zabitym programie w Linuksie zostaje martwy punkt montowania, na którym wywraca się zapis pamięci CI.
if [ "$(uname)" = Linux ]; then
  findmnt -rno TARGET,FSTYPE | awk -v p="$PWD/target/" 'index($1,p)==1 && $2 ~ /^fuse/ {print $1}' | while read -r m; do fusermount3 -uz "$m"; done
fi
exit $code
