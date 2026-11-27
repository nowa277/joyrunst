package com.poc.jrpatch;

import android.content.ContentResolver;
import android.content.Context;
import android.location.Criteria;
import android.location.Location;
import android.location.LocationManager;
import android.os.SystemClock;
import android.provider.Settings;

/**
 * 进程内 GPS 注入 (模块 v5) — 给不支持 ADB test-provider 的 ROM 用 (华为 EMUI 等)
 *
 * 背景:
 *   Route Studio 走的是 `cmd location providers add-test-provider gps` 这条 ADB 通道,
 *   华为 EMUI 直接回 "No shell command implementation", 整条链断。
 *
 * 原理:
 *   AOSP LocationManagerService 里 mock provider 存在独立的 mMockProviders 表,
 *   与真实 provider 表互不冲突 -> 只要调用方有 android:mock_location appop,
 *   就能 addTestProvider("gps") 覆盖真实 GPS (这是免 root 假定位 App 的标准做法)。
 *   模块跑在 app 进程里, 只要 `appops set <pkg> android:mock_location allow` 就成立。
 *
 * 数据源:
 *   Settings.Global.jrpos = "lat,lon[,accuracy]"  (PC 侧 adb 写入, ~40ms 一次)
 *
 * 开关 (默认关, 避免和 vivo 那台的 ADB 注入打架):
 *   jrgps_feed  1/0   总开关 (默认 0)
 *
 * 说明:
 *   注入的 Location 天生带 mock 标记 -> 已被 MainHook 的
 *   isFromMockProvider()/isMock() 钩子统一改回 false;
 *   v10 起注入点补 satellites extras + bearing (运动学连续性)。
 *   v10.1 起海拔由 setAltitude(10.0) 改为 terrainM() 坐标地形 (同址同高) —
 *   恒定海拔是服务端最易抓的机器特征 (count(distinct altitude)=1)。
 */
public final class GpsFeed {
    private static final String TAG = "JRPatch";
    private static final String KEY_POS = "jrpos";
    private static final String KEY_ON = "jrgps_feed";
    private static final String PROVIDER = "gps";
    private static final String PROVIDER_NET = "network";

    private static volatile Context ctx;
    private static volatile LocationManager lm;
    private static volatile boolean gpsReady = false;
    private static volatile boolean netReady = false;

    private static double lastLat = Double.NaN, lastLon = Double.NaN;
    private static long lastStamp = 0L;

    private GpsFeed() {}

    public static void install() {
        Thread t = new Thread(GpsFeed::loop, "jrgps-feed");
        t.setDaemon(true);
        t.start();
        JrLog.w("gpsfeed: thread started");
    }

    private static void loop() {
        String lastRaw = null;
        long lastInject = 0L;
        boolean wasOn = false;

        while (true) {
            try {
                Thread.sleep(200);
            } catch (InterruptedException e) {
                return;
            }

            Context c = ctx();
            if (c == null) continue;

            boolean on;
            String raw;
            try {
                ContentResolver cr = c.getContentResolver();
                on = Settings.Global.getInt(cr, KEY_ON, 0) != 0;
                raw = Settings.Global.getString(cr, KEY_POS);
            } catch (Throwable e) {
                continue;
            }

            // 关掉时释放 mock provider, 否则残留的 [mock] provider 会一直顶替真实 GPS
            if (!on) {
                if (wasOn || gpsReady || netReady) {
                    release();
                    wasOn = false;
                }
                continue;
            }
            wasOn = true;

            if (raw == null || raw.length() < 5) continue;

            long now = SystemClock.elapsedRealtime();
            boolean changed = !raw.equals(lastRaw);
            // 参数没变也要按秒刷新时间戳, 否则 app 判定 GPS 过期
            if (!changed && now - lastInject < 1000L) continue;
            lastRaw = raw;

            double[] p = parse(raw);
            if (p == null) continue;

            if (inject(c, p[0], p[1], p.length > 2 ? p[2] : 5.0)) {
                lastInject = now;
            }
        }
    }

    /** 拆掉自己注册的 mock provider, 把 GPS 交还给真实硬件 */
    private static void release() {
        LocationManager m = lm;
        if (m == null) return;
        for (String name : new String[]{PROVIDER, PROVIDER_NET}) {
            try {
                m.setTestProviderEnabled(name, false);
                m.removeTestProvider(name);
                JrLog.w("gpsfeed: removeTestProvider " + name + " ok");
            } catch (IllegalArgumentException e) {
                // 本来就不是 mock provider -> 已经干净
            } catch (Throwable t) {
                JrLog.w("gpsfeed: removeTestProvider " + name + " err " + t);
            }
        }
        gpsReady = false;
        netReady = false;
    }

    private static double[] parse(String raw) {
        try {
            String[] parts = raw.trim().split(",");
            if (parts.length < 2) return null;
            double lat = Double.parseDouble(parts[0].trim());
            double lon = Double.parseDouble(parts[1].trim());
            double acc = parts.length > 2 ? Double.parseDouble(parts[2].trim()) : 5.0;
            if (lat < -90 || lat > 90 || lon < -180 || lon > 180) return null;
            if (!Double.isFinite(lat) || !Double.isFinite(lon)) return null;
            return new double[]{lat, lon, acc};
        } catch (Throwable t) {
            return null;
        }
    }

    private static boolean inject(Context c, double lat, double lon, double acc) {
        try {
            LocationManager m = lm;
            if (m == null) {
                m = (LocationManager) c.getSystemService(Context.LOCATION_SERVICE);
                lm = m;
            }
            if (m == null) return false;

            if (!gpsReady && !ensureProvider(m, PROVIDER)) return false;
            if (!netReady) ensureProvider(m, PROVIDER_NET);

            long nowMs = System.currentTimeMillis();
            long nowNs = SystemClock.elapsedRealtimeNanos();

            Location loc = new Location(PROVIDER);
            loc.setLatitude(lat);
            loc.setLongitude(lon);
            loc.setAccuracy((float) acc);
            loc.setTime(nowMs);
            loc.setElapsedRealtimeNanos(nowNs);
            // v10: 卫星数补齐 — 看雪 thread-293280: 卫星数参与高德 mock 判定,
            // 注入点不带 extras 时 getExtras().getInt("satellites") = 0 很扎眼。
            // 数量 8..12 每分钟缓变, 模拟真实星座可见数波动。
            try {
                android.os.Bundle ex = new android.os.Bundle();
                int sats = 8 + (int) ((nowMs / 60000L) % 5L);
                ex.putInt("satellites", sats);
                ex.putInt("satellitesUsedInFix", sats - 1);
                loc.setExtras(ex);
            } catch (Throwable ignored) { }
            double moved = Double.isFinite(lastLat) && lastStamp > 0
                    ? distance(lastLat, lastLon, lat, lon) : 0.0;
            if (moved > 0.0 && Double.isFinite(lastLat) && lastStamp > 0) {
                double dt = (nowMs - lastStamp) / 1000.0;
                if (dt > 0.2 && dt < 30) {
                    loc.setSpeed((float) (moved / dt));
                    if (moved > 0.5) {
                        loc.setBearing((float) bearingDeg(lastLat, lastLon, lat, lon));
                    }
                }
            }
            try {
                // v10.1: 动态海拔 — 坐标地形 + GPS 垂直噪声 (MainHook getAltitude 兜底共用)
                loc.setAltitude(terrainM(lat, lon, nowMs));
            } catch (Throwable ignored) { }

            m.setTestProviderLocation(PROVIDER, loc);
            if (netReady) {
                Location n = new Location(PROVIDER_NET);
                n.setLatitude(lat);
                n.setLongitude(lon);
                n.setAccuracy((float) Math.max(acc, 50.0));
                n.setTime(nowMs);
                n.setElapsedRealtimeNanos(nowNs);
                try { m.setTestProviderLocation(PROVIDER_NET, n); } catch (Throwable ignored) { }
            }

            lastLat = lat;
            lastLon = lon;
            lastStamp = nowMs;
            return true;
        } catch (Throwable t) {
            JrLog.w("gpsfeed: inject error " + t);
            return false;
        }
    }

    private static boolean ensureProvider(LocationManager m, String name) {
        try {
            // 已存在同名 mock provider 会抛 IllegalArgumentException -> 视为就绪
            m.addTestProvider(name, false, true, false, false, true, true, true,
                    Criteria.POWER_LOW, Criteria.ACCURACY_FINE);
            JrLog.w("gpsfeed: addTestProvider " + name + " ok");
        } catch (IllegalArgumentException e) {
            JrLog.w("gpsfeed: " + name + " provider already mock");
        } catch (SecurityException e) {
            JrLog.w("gpsfeed: addTestProvider " + name + " DENIED (缺 mock_location appop) " + e);
            return false;
        } catch (Throwable t) {
            JrLog.w("gpsfeed: addTestProvider " + name + " err " + t);
        }
        try {
            m.setTestProviderEnabled(name, true);
        } catch (Throwable t) {
            JrLog.w("gpsfeed: setTestProviderEnabled " + name + " err " + t);
            return false;
        }
        if (PROVIDER.equals(name)) gpsReady = true;
        else netReady = true;
        JrLog.w("gpsfeed: " + name + " ready");
        return true;
    }

    private static double distance(double lat1, double lon1, double lat2, double lon2) {
        double r = 6371000.0;
        double p1 = Math.toRadians(lat1), p2 = Math.toRadians(lat2);
        double dp = p2 - p1;
        double dl = Math.toRadians(lon2 - lon1);
        double a = Math.sin(dp / 2) * Math.sin(dp / 2)
                + Math.cos(p1) * Math.cos(p2) * Math.sin(dl / 2) * Math.sin(dl / 2);
        return 2 * r * Math.atan2(Math.sqrt(a), Math.sqrt(1 - a));
    }

    /**
     * v10.1: 动态海拔 — 由经纬度推平滑地形起伏 (米): 同一坐标恒得同一高程
     * (与运动学一致, 服务端 cross-check 过得了), 幅值 ~±42m 校区缓坡尺度;
     * 叠加分钟级缓变垂直噪声 (真实 GPS 的海平面拟合抖动 ±2m)。
     * GpsFeed 注入与 MainHook getAltitude 兜底共用, 两通道海拔口径一致。
     */
    static double terrainM(double lat, double lon, long nowMs) {
        double x = lon * 111320.0, y = lat * 110540.0;
        double h = 38.0
                + 22.0 * Math.sin(y / 850.0 + 0.7)
                + 14.0 * Math.sin(x / 640.0 - 1.3)
                + 6.0 * Math.sin((x + y) / 300.0);
        return h + 1.8 * Math.sin(nowMs / 47000.0) + 0.9 * Math.sin(nowMs / 9100.0);
    }

    /** v10: 初始航向角 (0-360, 正北起顺时针), 与 setSpeed 配合保持运动学连续 */
    private static double bearingDeg(double lat1, double lon1, double lat2, double lon2) {
        double p1 = Math.toRadians(lat1), p2 = Math.toRadians(lat2);
        double dl = Math.toRadians(lon2 - lon1);
        double y = Math.sin(dl) * Math.cos(p2);
        double x = Math.cos(p1) * Math.sin(p2) - Math.sin(p1) * Math.cos(p2) * Math.cos(dl);
        return (Math.toDegrees(Math.atan2(y, x)) + 360.0) % 360.0;
    }

    private static Context ctx() {
        Context c = ctx;
        if (c != null) return c;
        try {
            Class<?> at = Class.forName("android.app.ActivityThread");
            Object app = at.getMethod("currentApplication").invoke(null);
            if (app instanceof Context) {
                c = ((Context) app).getApplicationContext();
                ctx = c;
            }
        } catch (Throwable ignored) { }
        return c;
    }
}
