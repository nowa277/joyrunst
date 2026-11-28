package com.poc.jrpatch;

import android.content.ContentResolver;
import android.content.Context;
import android.location.Criteria;
import android.location.Location;
import android.location.LocationManager;
import android.os.SystemClock;
import android.provider.Settings;

/**
 * In-process GPS feeder (module v5) for ROMs lacking ADB test-provider support
 * (e.g., Huawei EMUI where `cmd location providers add-test-provider` returns
 * "No shell command implementation").
 *
 * Mechanism:
 *   AOSP LocationManagerService stores mock providers in a separate mMockProviders
 *   table isolated from real hardware providers. Once the target package holds
 *   `appops set <pkg> android:mock_location allow`, it can register a test provider
 *   for "gps" directly from inside the app process without root.
 *
 * Feed input:
 *   Settings.Global.jrpos = "lat,lon[,accuracy]" (written by host over ADB).
 *
 * Control switch (default off to avoid colliding with the ADB test-provider channel):
 *   jrgps_feed  1/0  master switch (default 0)
 *
 * Notes:
 *   Injected fixes carry the system mock flag, which MainHook clears on both the
 *   Parcel/setter write path and getter read path.
 *   v10+: populates satellite extras and kinematic bearing.
 *   v10.1+: replaces constant altitude with spatially coherent terrainM() so
 *   revisited coordinates report consistent elevation without flat-altitude fingerprints.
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

            // Tear down mock providers when disabled so stale entries do not shadow real GPS.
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
            // Refresh timestamps at least once per second so the app does not treat static fixes as stale.
            if (!changed && now - lastInject < 1000L) continue;
            lastRaw = raw;

            double[] p = parse(raw);
            if (p == null) continue;

            if (inject(c, p[0], p[1], p.length > 2 ? p[2] : 5.0)) {
                lastInject = now;
            }
        }
    }

    /** Unregister our test providers and return GPS ownership to real hardware. */
    private static void release() {
        LocationManager m = lm;
        if (m == null) return;
        for (String name : new String[]{PROVIDER, PROVIDER_NET}) {
            try {
                m.setTestProviderEnabled(name, false);
                m.removeTestProvider(name);
                JrLog.w("gpsfeed: removeTestProvider " + name + " ok");
            } catch (IllegalArgumentException e) {
                // Not registered as a mock provider; already clean.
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
            // v10: populate satellite extras; AMap mock heuristics flag fixes where
            // getExtras().getInt("satellites") == 0. Drift slowly across 8..12 per minute.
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
                // v10.1: spatially coherent terrain elevation + GPS vertical noise (shared with MainHook.getAltitude).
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
            // IllegalArgumentException means a mock provider with this name already exists; treat as ready.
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
     * Synthesizes smooth deterministic terrain elevation (meters) from (lat, lon)
     * at campus-slope amplitude (~+/-42m) plus slow ~+/-2m vertical GPS noise.
     * Shared between GpsFeed injection and MainHook.getAltitude so both channels
     * report identical elevation for the same coordinate.
     */
    static double terrainM(double lat, double lon, long nowMs) {
        double x = lon * 111320.0, y = lat * 110540.0;
        double h = 38.0
                + 22.0 * Math.sin(y / 850.0 + 0.7)
                + 14.0 * Math.sin(x / 640.0 - 1.3)
                + 6.0 * Math.sin((x + y) / 300.0);
        return h + 1.8 * Math.sin(nowMs / 47000.0) + 0.9 * Math.sin(nowMs / 9100.0);
    }

    /** Initial compass bearing (0..360 deg clockwise from true north) paired with speed for kinematic continuity. */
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
