#!/usr/bin/env bash
# M2 真机 DoD — vivo 单设备全量 (docs/M2-ACCEPTANCE.md §1 的自动化版)
# 覆盖: 接入状态机 / fleet 会话 / 路线 / 播放 / 人脸上传(备份回推) /
#       人脸守卫启停 / 看门狗自愈 (模拟 MagicOS 拆 provider) / 预置冲突 409 / appops 还原
# 前提: vivo 插 USB 且已授权调试; runst app 未启动时本脚本会后台启动它。
set -uo pipefail
S=10CD9D0FR0001JD
B=http://127.0.0.1:8820
REPO="$(cd "$(dirname "$0")/.." && pwd)"
PASS=0; FAIL=0
ok()   { PASS=$((PASS+1)); echo "  ✅ $*"; }
bad()  { FAIL=$((FAIL+1)); echo "  ❌ $*"; }
J()    { curl -s -m 30 -XPOST "$B/api/$1" -H 'Content-Type: application/json' -d "${2:-}"; }
JG()   { curl -s -m 30 "$B/api/$1"; }
# fleet 会话字段提取: state/里程/注入 provider
sess() { # $1=python 表达式 (变量 d 为 fleet dict, s 为 key 对应会话)
  JG fleet | python3 -c "
import json,sys
d=json.load(sys.stdin)
s=next((x for x in d['sessions'] if x['key']=='$S'), None)
$1" 2>/dev/null; }

echo "===== 0. 预检 ====="
adb -s "$S" get-state >/dev/null 2>&1 || { echo "!! vivo 不在线 (插USB/允许调试)"; exit 1; }
systemctl --user stop route-studio@vivo 2>/dev/null || true
if ! curl -s -m 2 "$B/api/health" >/dev/null 2>&1; then
  echo "启动 runst app (后台, 日志 /tmp/runst_app.log)…"
  ( cd "$REPO" && nohup cargo run -p app >> /tmp/runst_app.log 2>&1 & )
  for _ in $(seq 1 120); do curl -s -m 2 "$B/api/health" >/dev/null 2>&1 && break; sleep 1; done
fi
curl -s -m 2 "$B/api/health" >/dev/null 2>&1 || { echo "!! runst app 未就绪 (看 /tmp/runst_app.log)"; exit 1; }
ok "adb 在线 / app 就绪 / paceghost 实例已停"

echo "===== 1. 清洁起点: 断开已有同名会话 ====="
if [ -n "$(sess "print('x' if s else '')")" ]; then
  J "fleet/$S/disconnect" '{}' >/dev/null; ok "已断开旧会话"
else
  ok "无旧会话"
fi

echo "===== 2. 接入状态机 (onboard) ====="
OB=$(J fleet/onboard "{\"serial\":\"$S\"}")
echo "$OB" | python3 -c "
import json,sys
d=json.load(sys.stdin)
for s in d['steps']:
    mark='✅' if s['ok'] else ('⚠️ ' if any(s['step'] in m for m in d['manual']) else '❌')
    print(f\"  {mark} {s['step']}: {s['detail'][:110]}\")
print('  done:', d['done'], '| manual:', d['manual'])"
if echo "$OB" | grep -q '"done": *true'; then ok "onboard done=true"; else bad "onboard 未完成 (见上步骤)"; fi
MODE=$(sess "print(((s or {}).get('status',{}).get('diagnostics') or {}).get('mode'))")
STATE=$(sess "print((s or {}).get('status',{}).get('state'))")
[ "$STATE" = "ready" ] && ok "会话 ready, mode=$MODE" || bad "会话状态异常: $STATE"
[ "$MODE" = "testprovider" ] && ok "mode=testprovider (ROM 探测)" || bad "mode=$MODE"

echo "===== 3. 登记表 (onboard 自动 upsert) ====="
JG registry | python3 -c "
import json,sys
d=json.load(sys.stdin)['devices']
m=[(a,e) for a,e in d.items() if e.get('serial')=='$S']
print('  runst registry:', [(a,e.get('port'),e.get('mode')) for a,e in m])"
[ -z "$(JG registry | python3 -c "import json,sys;d=json.load(sys.stdin)['devices'];print('x' if any(e.get('serial')=='$S' for e in d.values()) else '')")" ] \
  && bad "registry 未登记" || ok "registry 已登记 (备份目录 ~/.runst/backups)"

echo "===== 4. 路线 + 参数 + 播放 ====="
python3 -c "import json;print(json.dumps({'gpx':open('$REPO/reference/config/playground_loop.gpx').read(),'name':'操场loop'}))" > /tmp/m2_import.json
PTS=$(J "fleet/$S/import" "$(cat /tmp/m2_import.json)" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['points']))")
J "fleet/$S/route" "{\"points\":$PTS,\"name\":\"操场loop\"}" >/dev/null
J "fleet/$S/settings" '{"speed_kmh":13.33,"interval":1.0,"speed_variation_pct":3.0,"lateral_variation_m":1.5,"variation_period":10.0,"loop":true,"random_seed":14}' >/dev/null
J "fleet/$S/start" '{}' >/dev/null
sleep 5
ST=$(sess "print((s or {}).get('status',{}).get('state'))")
DIST=$(sess "print(round((s or {}).get('status',{}).get('distance_m',0),1))")
[ "$ST" = "playing" ] && ok "playing, 5s 里程 ${DIST}m" || bad "state=$ST"
CUR=$(sess "print((s or {}).get('status',{}).get('current'))")
echo "  current: $CUR  (手机上应看到蓝点绕操场)"

echo "===== 5. 预置冲突 409 (playing 中) ====="
CODE=$(curl -s -o /tmp/m2_prep.json -w '%{http_code}' -m 20 -XPOST "$B/api/fleet/prepare" -H 'Content-Type: application/json' -d "{\"serial\":\"$S\"}")
if [ "$CODE" = "409" ]; then ok "prepare 409 冲突: $(head -c 100 /tmp/m2_prep.json)"; else bad "prepare 返回 $CODE (期望 409)"; fi

echo "===== 6. 人脸上传 (先备份设备图, 回推同图验证管线) ====="
FACE_DEV=/sdcard/Android/data/com.joyrunworld.app/files/face_use.jpg
if adb -s "$S" shell test -f "$FACE_DEV" 2>/dev/null; then
  adb -s "$S" pull "$FACE_DEV" /tmp/m2_face_backup.jpg >/dev/null 2>&1 && ok "设备现有 face_use.jpg 已备份" \
    || bad "备份失败"
  SRC=/tmp/m2_face_backup.jpg
else
  python3 - <<'PYEOF'
import struct, zlib
w=h=1080
row=b'\x00'+b'\x80\x80\x80\xff'*w
raw=row*h
def chunk(tag,data):
    c=struct.pack('>I',len(data))+tag+data
    return c+struct.pack('>I',zlib.crc32(tag+data)&0xffffffff)
png=(b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',struct.pack('>IIBBBBB',w,h,8,6,0,0,0))+chunk(b'IDAT',zlib.compress(raw))+chunk(b'IEND',b''))
open('/tmp/m2_face_backup.jpg','wb').write(png)
PYEOF
  SRC=/tmp/m2_face_backup.jpg
  echo "  设备无人脸图, 生成占位图"
fi
python3 -c "
import base64, json
print(json.dumps({'filename': 'dod_face.jpg', 'data_b64': base64.b64encode(open('$SRC','rb').read()).decode()}))" > /tmp/m2_face_body.json
FB=$(curl -s -m 60 -XPOST "$B/api/fleet/$S/face" -H 'Content-Type: application/json' -d @/tmp/m2_face_body.json)
if echo "$FB" | grep -q '"ok": *true'; then ok "face 推送: $(echo "$FB" | head -c 160)"; else bad "face 失败: $(echo "$FB" | head -c 200)"; fi
DEV_SIZE=$(adb -s "$S" shell stat -c %s "$FACE_DEV" 2>/dev/null | tr -d '\r')
echo "  设备侧 face_use.jpg: ${DEV_SIZE:-?} B"

echo "===== 7. 人脸守卫启停 ====="
GS=$(J "fleet/$S/guard-start" '{}')
echo "$GS" | grep -q '"running": *true' && ok "守卫 running=true" || bad "守卫启动异常: $GS"
sleep 3
STOP=$(J "fleet/$S/guard-stop" '{}')
echo "$STOP" | grep -q '"ok": *true' && ok "守卫已停止" || bad "守卫停止异常"

echo "===== 8. 看门狗自愈 (模拟 MagicOS 拆 test provider, pitfalls #9) ====="
adb -s "$S" shell cmd location providers remove-test-provider gps >/dev/null 2>&1
SAW_ERR=0; HEALED=0
for i in $(seq 1 100); do
  ST=$(sess "print((s or {}).get('status',{}).get('state'))")
  [ "$ST" = "error" ] && SAW_ERR=1
  if [ "$SAW_ERR" = "1" ] && [ "$ST" = "playing" ]; then HEALED=1; break; fi
  sleep 0.3
done
sleep 1
ST=$(sess "print((s or {}).get('status',{}).get('state'))")
INJ=$(sess "print('gps' in (((s or {}).get('status',{}).get('diagnostics') or {}).get('injections') or {}))")
if [ "$HEALED" = "1" ] || { [ "$SAW_ERR" = "0" ] && [ "$ST" = "playing" ]; }; then
  ok "看门狗自愈: error=$SAW_ERR → 恢复 playing (injections.gps=$INJ)"
else
  bad "看门狗未恢复: error=$SAW_ERR state=$ST"
fi

echo "===== 9. 收尾: stop / disconnect / appops 还原 ====="
J "fleet/$S/stop" '{}' >/dev/null
J "fleet/$S/disconnect" '{}' >/dev/null
sleep 1
[ -z "$(sess "print('x' if s else '')")" ] && ok "会话已移除" || bad "会话仍存在"
APOPS=$(adb -s "$S" shell appops get com.android.shell android:mock_location 2>/dev/null | tr -d '\r')
echo "  appops com.android.shell mock_location: ${APOPS:-（空）}"
echo "$APOPS" | grep -qiE "default|No operations" && ok "appops 已还原" || echo "  ⚠️ appops 现值: $APOPS (若为 allow 请手动还原)"

echo
echo "===== M2 vivo DoD 结果: PASS=$PASS FAIL=$FAIL ====="
[ "$FAIL" = "0" ] && echo "✅ 全过 — 可拍板 M3 (双设备并行项待 huawei 空闲时补)" || echo "❌ 有失败项, 把输出贴给 ZCode"
