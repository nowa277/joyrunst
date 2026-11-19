# PORTING — jr-core (paceghost mockrunning → Rust M1 Wave 1)

行为基准: `reference/mockrunning/src/ios_location_controller/motion.py`、`gpx.py`
与 `web.py:18-29` 的 `parse_gpx`。公共 API 契约来自 lib.rs/gpx.rs/pyrandom.rs 的
stub 签名与文档注释, 全部保持不变 (除 pyrandom.rs 中两处与 CPython 实际行为不符
的算法描述做了最小修正, 见"契约修正")。

## API 映射

| Python (mockrunning) | Rust (jr-core) |
|---|---|
| `gpx.Point` (带 timestamp) | `Point { latitude, longitude }` (契约不含 timestamp, gpx.py 侧 timestamp 仅 load_points 使用) |
| `gpx.distance_meters` | `distance_meters` (haversine, 乘法结合顺序逐项对齐) |
| `gpx.interpolate` | `interpolate` (fraction 截断含 NaN→1.0 的 Python 语义) |
| `gpx.offset_point` | `offset_point` (lon_scale 下限 0.01; 先乘 180 后除 π, 与字面量顺序一致) |
| `gpx.bearing_radians` | `bearing_radians` (atan2 参数顺序一致) |
| `motion.route_points` | `route_points` (ValueError → `RouteError` 三变体) |
| `motion.Settings.parse` | `Settings::parse(&serde_json::Value)` + `validate()` (ValueError → `SettingsError`) |
| `motion.Motion.__init__/advance` | `Motion::new` / `advance -> Step` |
| `motion._LateralNoise` | 私有 `LateralNoise` (内部结构, 无需公开) |
| `random.Random(seed: int \| str)` | `pyrandom::PyRandom::new(u32)` / `from_str_seed(&str)` |
| `web.parse_gpx` | `gpx::parse_gpx` (ValueError → `GpxError`) |

## Golden 锁定

- fixtures: `tests/fixtures/{pyrandom,math,settings,motion,gpx}.json`, 每个文件
  的 `generated_by` 记录生成命令。
- 生成方式: `python3 -I /tmp/gen_jr_fixtures.py` (隔离模式, sys.path 指向
  `reference/mockrunning/src`, 只 import `ios_location_controller.motion/.gpx`
  的纯函数)。parse_gpx 的 golden 在脚本内逐行镜像 `web.py:18-29`
  (stdlib ET + `motion.route_points`), 因为 import web.py 会拖入 device/adb 模块链。
- 覆盖: 种子 42/14/0/2147483647 的 int/str 序列 (各 8 个 `random()` + 8 个
  `getrandbits(32)`); 9 组 60±96 步 `Motion.advance` 仿真 (默认/loop/loop+seed 0/
  loop+seed 2^31-1/lateral 2/三节点/大 dt/快完成); Settings.parse 成功 6 组 +
  错误 13 组; route_points 成功 3 组 + 错误 5 组; 数学函数 15 组; GPX 成功 5 组
  (trkpt 样本=routes/sample.gpx、rtept 兜底、trkpt 优先、带前缀命名空间、忽略
  `<time>`) + 错误 6 组。2 MB 长度边界在 `tests/golden.rs` 内构造 (文本过大不宜入库)。
- 浮点比较全部精确相等: Python `repr` 与 serde_json 均为最短往返表示;
  serde_json 在 jr-core 启用 `float_roundtrip` feature (默认解析器对 17 位
  有效数字可差 1 ulp)。

## 测试映射

| 原 Python 测试 | Rust 测试 |
|---|---|
| `test_motion.py::test_invalid_settings` | `tests.rs::ported::test_invalid_settings` |
| `test_motion.py::test_invalid_routes` | `tests.rs::ported::test_invalid_routes` |
| `test_motion.py::test_motion_repeatability_and_bounds` | `tests.rs::ported::test_motion_repeatability_and_bounds` |
| `test_motion.py::test_end_and_loop` | `tests.rs::ported::test_end_and_loop` |
| `test_motion.py::test_long_straight_lateral_motion_is_bounded_and_not_periodic` | `tests.rs::ported::test_long_straight_lateral_motion_is_bounded_and_not_periodic` |
| `test_motion.py::test_lateral_motion_keeps_route_nodes` | `tests.rs::ported::test_lateral_motion_keeps_route_nodes` |
| `test_motion.py::test_gpx_validation` | `tests.rs::ported::test_gpx_validation` |
| `test_gpx.py::test_sample_route_loads` (load_points) | golden `trkpt_sample` (同一 sample.gpx 内容经 parse_gpx, 断言 3 点、首点 31.2304) |

## 保留的 Python 行为 (有意为之)

- `interpolate` 的 NaN fraction → `min(1.0, NaN) = 1.0` → 返回 b 点 (Python `min` 语义)。
- `route_points` 前置 `isfinite` 与范围检查合并 (NaN/Inf 均落 CoordinateRange)。
- `_LateralNoise` 的 smoothstep、`uniform` 的 `a + (b-a) * random()` 精确算式。
- `Motion.advance` 中 `done` 在 loop 取模/钳制**之前**计算; `int(distance/total)`
  向零截断; `distance %= total` 用 fmod (里程非负时与 Python floor-mod 等价)。
- `Settings::parse` 数值字段接受 JSON 数值字符串 (Python `float(str)`), 错误文本
  镜像 `could not convert string to float: '...'` 与
  `float() argument must be a string or a real number, not 'NoneType'`。
- `parse_gpx` 空文档 (无 trkpt/rtept) → `route_points([])` → Route(NodeCount)
  (与 web.py:24-28 一致; `GpxError::NoPoints` 属契约保留变体, parse_gpx 不产生)。
- 缺失 lat/lon 属性 → `Xml("<tag> is missing a <attr> attribute")` (Python 侧为
  KeyError, 文本无对齐契约, 采用描述性消息)。

## 有意差异 (建议由用户拍板)

1. **bool 数值字段被拒绝**: Python `float(True) = 1.0` 会把 JSON `true` 当 1.0
   接受; 本实现按契约 "类型不符报错" 拒绝 (消息镜像 TypeError 文本, 类型名
   `'bool'`)。除该 quirk 外数值字符串/数值类型与 Python 完全一致。
2. **`float(str)` 的下划线数字**: Python `float("1_0") = 10.0`, Rust `parse` 不接受
   (GPX 属性与 settings 字段中出现下划线数字不现实)。
3. **`Motion::new` 传入未校验路线时的退化行为**: total=0 时 loop 分支
   `distance/total` 在 Python 抛 ZeroDivisionError, Rust 得 NaN/饱和计数。
   契约要求传入 `route_points` 输出 (≥ 0.1 m), 未额外设防。
4. **长度上限按 Unicode 字符计数** (`chars().count()`), 与 Python `len(text)` 一致;
   非 ASCII 文本下字节数会更大, 这是 web.py 的原始语义。

## 契约修正 (stub 文档与实际行为不符)

- `pyrandom.rs` 模块文档与 `from_str_seed` 文档原文写的是
  "sha512(utf8)[..16] LE → 128 位整数 → init_by_array([n])"。经实测
  (Python 3.14.4, `random.Random("lateral:42").random() = 0.3962920750562158`),
  CPython `random.py` `seed()` version-2 的实际算法是
  `int.from_bytes(key + sha512(key), "big")` (74 字节大端整数), 再按 little-endian
  32 位字喂 `init_by_array`。"sha512[..16] LE" 方案输出 0.8841552098442168,
  与 Python 不一致。已按 CPython 实际行为实现并最小修正这两处文档;
  golden 与单元测试锁定该行为。签名未改动。

## 验证

```
cargo fmt -p jr-core --check                       # clean
cargo clippy -p jr-core --all-targets -- -D warnings  # clean (仅工作区既有 manifest 警告)
cargo test -p jr-core                              # 29 unit + 6 golden = 35 passed, 0 failed
```

依赖变更: 仅在 jr-core 对既有依赖 serde_json 启用 `float_roundtrip` feature
(无新增依赖, 未改 workspace Cargo.toml)。该 feature 在全工作区联合构建时对
其他成员同样生效, 只影响浮点解析精度 (更正确), 不改变 API。
