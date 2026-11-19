#!/usr/bin/env bash
# vivo (testprovider 通道) M1 验收一条龙 — 10 分钟版
# 前提: runst 已起 (cargo run -p app, :8820); vivo 插 USB 且已授权 USB 调试
# 手机侧观察点只有一处: 运动页蓝点在操场移动、「开始跑步」亮蓝
# (开始跑步/有效记录的 app 侧行为已由 huawei §3 实证, 这里不重复)
set -uo pipefail
S=10CD9D0FR0001JD
B=http://127.0.0.1:8820/api
# 注意: 不能写 -d "${2:-{}}" — bash 会把末尾 } 当字面量拼进已设置的 $2
# (实测: $2 有值时 body 多一个 } → 服务器报 trailing characters)
J() {
  local data="${2:-}"
  if [ -z "$data" ]; then data='{}'; fi
  curl -s -m 25 -XPOST "$B/$1" -H 'Content-Type: application/json' -d "$data"
}
ST() { curl -s -m 5 "$B/status"; }

echo "== 0. 预检 (防双写者互踩 + 坑#1 定位开关预开) =="
adb -s "$S" get-state >/dev/null 2>&1 || { echo "!! vivo 不在线 (插USB/手机上允许调试)"; exit 1; }
systemctl --user stop route-studio@vivo 2>/dev/null || true
adb -s "$S" shell cmd location set-location-enabled true 2>/dev/null || true

echo "== 1. connect (期望 mode=testprovider) =="
BODY=$(J connect "{\"platform\":\"android\",\"udid\":\"$S\"}")
echo "  原始响应: $BODY"
echo "$BODY" | python3 -c "
import json,sys
d=json.load(sys.stdin)
if d.get('error'):
    print('!! connect 错误:', d['error']); sys.exit(1)
print('state:',d['state'],'| mode:',(d['diagnostics'] or {}).get('mode'))
sys.exit(0 if d['state']=='ready' else 1)" || { echo "!! connect 失败, 中止 (若为 location disabled: adb -s $S shell cmd location set-location-enabled true 后重跑)"; exit 1; }

echo "== 2. import + route =="
python3 -c "
import json
gpx=open('/home/sesley/Workspace/runst/reference/config/playground_loop.gpx').read()
print(json.dumps({'gpx':gpx,'name':'操场loop'}))" > /tmp/vivo_import.json
POINTS=$(J import "$(cat /tmp/vivo_import.json)" | python3 -c "import json,sys;print(json.dumps(json.load(sys.stdin)['points']))")
J route "{\"points\":$POINTS,\"name\":\"操场loop\"}" | python3 -c "
import json,sys
d=json.load(sys.stdin)
print('route:',d['route']['name'],len(d['route']['points']),'点 | total:',round(d['total_m']),'m')"

echo "== 3. settings (生产参数整包) =="
J settings '{"speed_kmh":13.33,"interval":1.0,"speed_variation_pct":3.0,"lateral_variation_m":1.5,"variation_period":10.0,"loop":true,"random_seed":14}' \
  | python3 -c "import json,sys;d=json.load(sys.stdin);print('speed:',d['settings']['speed_kmh'],'| loop:',d['settings']['loop'])"

echo "== 4. start + 观察 5s =="
J start | python3 -c "import json,sys;print('state:',json.load(sys.stdin)['state'])"
sleep 5
ST | python3 -c "
import json,sys
d=json.load(sys.stdin)
print('state:',d['state'],'| current:',d['current'],'| 里程:',round(d['distance_m'],1),'m | speed:',d['speed_kmh'])"

echo "== 5. stop → 再 start (注入复活断言, pitfalls #R7) =="
J stop | python3 -c "import json,sys;print('stop 后 state:',json.load(sys.stdin)['state'])"
J start | python3 -c "import json,sys;print('再 start state:',json.load(sys.stdin)['state'])"
sleep 2
ST | python3 -c "import json,sys;d=json.load(sys.stdin);print('推进中 current:',d['current'],'里程:',round(d['distance_m'],1),'m')"

echo "== 6. pause / stop / disconnect + appops 还原检查 =="
J pause >/dev/null; J stop >/dev/null; sleep 1
J disconnect | python3 -c "import json,sys;d=json.load(sys.stdin);print('state:',d['state'],'| connected:',d['connected'])"
echo "appops: $(adb -s "$S" shell appops get com.android.shell android:mock_location | tr -d '\r')  (期望 default/原值)"
echo "== 完成 =="
