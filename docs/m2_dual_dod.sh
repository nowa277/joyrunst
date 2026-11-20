#!/usr/bin/env bash
# M2 双设备并行 DoD — vivo (testprovider) + huawei (settings) 同时会话
# 覆盖 M2-ACCEPTANCE §1.1: 双设备独立播放 / 会话隔离 / 重复连接拒绝 / active 绑定 /
#                          双通道同跑 / settings 机型 jrpos 实证
# 前提: 两台设备都插 USB 且已授权; runst app 未启动则自动后台启动。
set -uo pipefail
V=10CD9D0FR0001JD
H=MKB4C20611016287
HWIFI=192.168.1.173:5555
B=http://127.0.0.1:8820
REPO="$(cd "$(dirname "$0")/.." && pwd)"
PASS=0; FAIL=0
ok()  { PASS=$((PASS+1)); echo "  ✅ $*"; }
bad() { FAIL=$((FAIL+1)); echo "  ❌ $*"; }
J()   { curl -s -m 30 -XPOST "$B/api/$1" -H 'Content-Type: application/json' -d "${2:-}"; }
JG()  { curl -s -m 30 "$B/api/$1"; }
sess() { # $1=key $2=python 表达式 (d=fleet dict, s=该 key 会话)
  JG fleet | python3 -c "
import json,sys
d=json.load(sys.stdin)
s=next((x for x in d['sessions'] if x['key']=='$1'), None)
$2" 2>/dev/null; }

VWIFI="${VWIFI:-192.168.1.137:5555}"
VWIFI_FROM_PG=$(python3 -c "import json;print(json.load(open('/home/sesley/Workspace/paceghost/devices.json'))['vivo'].get('wifi',''))" 2>/dev/null || true)
[ -n "$VWIFI_FROM_PG" ] && VWIFI="$VWIFI_FROM_PG"

echo "===== 0. 预检 (USB 优先, WiFi 兜底 — 单线场景) ====="
if adb -s "$V" get-state >/dev/null 2>&1; then VT="$V"; else
  adb connect "$VWIFI" >/dev/null 2>&1; sleep 1
  adb -s "$VWIFI" get-state >/dev/null 2>&1 && VT="$VWIFI" || { echo "!! vivo 不在线 (USB/WiFi 均不通; 先做 无线调试开关: 见聊天说明)"; exit 1; }
fi
if adb -s "$H" get-state >/dev/null 2>&1; then HT="$H"; else
  adb connect "$HWIFI" >/dev/null 2>&1; sleep 1
  adb -s "$HWIFI" get-state >/dev/null 2>&1 && HT="$HWIFI" || { echo "!! huawei 不在线 (USB/WiFi 均不通)"; exit 1; }
fi
echo "  vivo target=$VT  huawei target=$HT"
systemctl --user stop route-studio@vivo route-studio@huawei 2>/dev/null || true
# WiFi 目标时预置 registry.wifi (onboard 的 matches_serial 靠它把地址归到已登记设备)
seed_wifi() { # $1=serial字段值 $2=wifi地址
  JG registry | python3 -c "
import json,sys
d=json.load(sys.stdin).get('devices') or {}
tgt='$1'; wifi='$2'
hit=[(a,e) for a,e in d.items() if e.get('serial')==tgt or (wifi and e.get('wifi')==wifi)]
if hit:
    a,e=hit[0]
    if not e.get('wifi'): e['wifi']=wifi
    print(json.dumps({'devices':d}))
" > /tmp/m2d_reg.json
  if [ -s /tmp/m2d_reg.json ]; then curl -s -m 10 -XPOST "$B/api/registry" -H 'Content-Type: application/json' -d @/tmp/m2d_reg.json >/dev/null; fi
}
if ! curl -s -m 2 "$B/api/health" >/dev/null 2>&1; then
  ( cd "$REPO" && nohup cargo run -p app >> /tmp/runst_app.log 2>&1 & )
  for _ in $(seq 1 120); do curl -s -m 2 "$B/api/health" >/dev/null 2>&1 && break; sleep 1; done
fi
curl -s -m 2 "$B/api/health" >/dev/null 2>&1 || { echo "!! runst app 未就绪"; exit 1; }
ok "双设备在线 / app 就绪 / paceghost 实例已停"

echo "===== 1. 清洁起点 ====="
for K in "$VT" "$HT"; do
  [ -n "$(sess "$K" "print('x' if s else '')")" ] && { J "fleet/$K/disconnect" '{}' >/dev/null; echo "  断开旧会话 $K"; }
done
ok "清洁完成"

echo "===== 2. 接入两台设备 (onboard) ====="
[ "$VT" != "$V" ] && seed_wifi "$V" "$VT"
[ "$HT" != "$H" ] && seed_wifi "$H" "$HT"
for K in "$VT" "$HT"; do
  echo "  --- onboard $K ---"
  J fleet/onboard "{\"serial\":\"$K\"}" | python3 -c "
import json,sys
d=json.load(sys.stdin)
for s in d['steps']:
    print(('  ✅ ' if s['ok'] else '  ❌ ')+s['step']+': '+s['detail'][:100])
print('  done:', d['done'])"
done
VSTATE=$(sess "$VT" "print((s or {}).get('status',{}).get('state'))")
HSTATE=$(sess "$HT" "print((s or {}).get('status',{}).get('state'))")
VMODE=$(sess "$VT" "print(((s or {}).get('status',{}).get('diagnostics') or {}).get('mode'))")
HMODE=$(sess "$HT" "print(((s or {}).get('status',{}).get('diagnostics') or {}).get('mode'))")
[ "$VSTATE" = "ready" ] && ok "vivo ready (mode=$VMODE)" || bad "vivo state=$VSTATE"
[ "$HSTATE" = "ready" ] && ok "huawei ready (mode=$HMODE)" || bad "huawei state=$HSTATE"
[ "$VMODE" = "testprovider" ] && ok "vivo 通道=testprovider" || bad "vivo mode=$VMODE"
[ "$HMODE" = "settings" ] && ok "huawei 通道=settings" || bad "huawei mode=$HMODE"

echo "===== 3. mode 回写 registry (auto → 实测值) ====="
JG registry | python3 -c "
import json,sys
d=json.load(sys.stdin)['devices']
for a,e in d.items():
    if e.get('serial') in ('$V','$H','$VT','$HT'): print(f\"  {a}: mode={e.get('mode')}\")"

echo "===== 4. 双设备各自路线+参数+开跑 ====="
python3 -c "import json;print(json.dumps({'gpx':open('$REPO/reference/config/playground_loop.gpx').read(),'name':'操场loop'}))" > /tmp/m2d_import.json
for K in "$VT" "$HT"; do
  PTS=$(J "fleet/$K/import" "$(cat /tmp/m2d_import.json)" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['points']))")
  J "fleet/$K/route" "{\"points\":$PTS,\"name\":\"操场loop\"}" >/dev/null
  J "fleet/$K/settings" '{"speed_kmh":13.33,"interval":1.0,"speed_variation_pct":3.0,"lateral_variation_m":1.5,"variation_period":10.0,"loop":true,"random_seed":14}' >/dev/null
  J "fleet/$K/start" '{}' >/dev/null
done
sleep 6
for K in "$VT" "$HT"; do
  ST=$(sess "$K" "print((s or {}).get('status',{}).get('state'))")
  D=$(sess "$K" "print(round((s or {}).get('status',{}).get('distance_m',0),1))")
  C=$(sess "$K" "print((s or {}).get('status',{}).get('current'))")
  [ "$ST" = "playing" ] && ok "$K playing 里程 ${D}m current=$C" || bad "$K state=$ST"
done
JRPOS=$(adb -s "$HT" shell settings get global jrpos 2>/dev/null | tr -d '\r')
echo "  huawei jrpos 实证: ${JRPOS:-（空）}"
echo "$JRPOS" | grep -qE '^-?[0-9]+\.[0-9]{8},' && ok "settings 通道 jrpos 8 位小数在写" || bad "jrpos 未在写: $JRPOS"

echo "===== 5. 会话隔离: pause vivo, huawei 不受影响 ====="
J "fleet/$VT/pause" '{}' >/dev/null
sleep 1
VS=$(sess "$VT" "print((s or {}).get('status',{}).get('state'))")
HS=$(sess "$HT" "print((s or {}).get('status',{}).get('state'))")
[ "$VS" = "paused" ] && ok "vivo paused" || bad "vivo state=$VS"
[ "$HS" = "playing" ] && ok "huawei 仍 playing (隔离成立)" || bad "huawei state=$HS"

echo "===== 6. 重复连接拒绝 + RS 兼容端点绑 active ====="
CODE=$(curl -s -o /tmp/m2d_dup.json -w '%{http_code}' -m 20 -XPOST "$B/api/fleet/connect" -H 'Content-Type: application/json' -d "{\"platform\":\"android\",\"udid\":\"$VT\"}")
[ "$CODE" = "400" ] && ok "重复 connect 400: $(head -c 100 /tmp/m2d_dup.json)" || bad "重复 connect 返回 $CODE"
ACT=$(JG fleet | python3 -c "import json,sys;print(json.load(sys.stdin)['active'])")
RSU=$(curl -s -m 5 "$B/api/status" | python3 -c "import json,sys;print(json.load(sys.stdin).get('udid'))")
[ "$RSU" = "$HT" ] && ok "RS 兼容端点绑定 active=$ACT (udid=huawei)" || bad "RS status udid=$RSU (active=$ACT)"

echo "===== 7. 收尾 ====="
for K in "$VT" "$HT"; do J "fleet/$K/stop" '{}' >/dev/null; J "fleet/$K/disconnect" '{}' >/dev/null; done
sleep 1
N=$(JG fleet | python3 -c "import json,sys;print(len(json.load(sys.stdin)['sessions']))")
[ "$N" = "0" ] && ok "双会话已清空" || bad "剩余会话 $N"

echo
echo "===== M2 双设备 DoD 结果: PASS=$PASS FAIL=$FAIL ====="
[ "$FAIL" = "0" ] && echo "✅ 双设备并行全过 — M2 全部关闭, 可拍板 M3" || echo "❌ 有失败项, 贴输出给 ZCode"
