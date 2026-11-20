#!/usr/bin/env bash
# runst Tauri 冒烟：启动 target/debug/app，等 /api/health，可选 X11 截图。
# 不启动 trunk；app 使用 frontend/dist 内的构建产物。
set -u

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIN="${RUNST_TAURI_BIN:-$ROOT/target/debug/app}"
API="${RUNST_API:-http://127.0.0.1:8820}"
API="${API%/}"
OUT="${RUNST_OUT:-/tmp/m4gui-test}"
LOG="$OUT/tauri-smoke.log"
SHOT="$OUT/tauri-window.png"

mkdir -p "$OUT"

if [[ ! -x "$BIN" ]]; then
  echo "SKIP: $BIN 不存在或不可执行（先 cargo build -p app）"
  exit 0
fi

if ! command -v curl >/dev/null 2>&1; then
  echo "SKIP: curl 不存在"
  exit 0
fi

if [[ -z "${DISPLAY:-}" && -z "${WAYLAND_DISPLAY:-}" ]]; then
  echo "SKIP: 无 DISPLAY/WAYLAND_DISPLAY，无法启动 Tauri GUI"
  exit 0
fi

if curl -fsS --max-time 2 "$API/api/health" >/dev/null 2>&1; then
  echo "SKIP: $API 已有服务在跑，避免重复启动"
  exit 0
fi

echo "启动 $BIN (log: $LOG)"
"$BIN" >"$LOG" 2>&1 &
pid=$!
cleanup() {
  if kill -0 "$pid" >/dev/null 2>&1; then
    kill "$pid" >/dev/null 2>&1 || true
    wait "$pid" 2>/dev/null || true
  fi
}
trap cleanup EXIT

healthy=0
for _ in $(seq 1 60); do
  if curl -fsS --max-time 2 "$API/api/health" >/dev/null 2>&1; then
    healthy=1
    break
  fi
  if ! kill -0 "$pid" >/dev/null 2>&1; then
    break
  fi
  sleep 0.5
done

if [[ "$healthy" -ne 1 ]]; then
  echo "FAIL: 启动后 /api/health 未就绪"
  tail -n 40 "$LOG" 2>/dev/null || true
  exit 1
fi

echo "PASS: $API/api/health -> $(curl -fsS --max-time 2 "$API/api/health")"

if command -v import >/dev/null 2>&1; then
  if import -window root "$SHOT" >/dev/null 2>&1; then
    echo "PASS: 截图 $SHOT"
  else
    echo "SKIP: X11 import 截图失败（窗口未就绪/权限）"
  fi
else
  echo "SKIP: 未安装 ImageMagick import，跳过截图"
fi

exit 0
