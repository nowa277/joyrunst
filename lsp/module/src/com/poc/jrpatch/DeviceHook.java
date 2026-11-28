package com.poc.jrpatch;

import android.content.ContentResolver;
import android.content.Context;
import android.provider.Settings;

import java.security.SecureRandom;

import de.robv.android.xposed.XC_MethodHook;
import de.robv.android.xposed.XposedHelpers;

/**
 * Controllable device identifier hook (module v9) for bypassing server-side
 * per-device login limits and switching accounts without reinstalling.
 *
 * Mechanism:
 *   Since Android 8+, Settings.Secure.ANDROID_ID is derived per
 *   (signing key, user, device). Re-signing alters the app-scoped value,
 *   whereas reading ANDROID_ID from adb shell returns the shell-scoped value
 *   in a different namespace. Intercepting Settings.Secure inside the app
 *   process avoids re-signing and uninstall/reinstall churn.
 *
 * Configuration (adb shell settings put global KEY VAL):
 *   jrdevice      Explicit 16-hex-char ANDROID_ID override; empty/unset passes through.
 *   jrdevice_rand 1 = mint a fresh per-process random ANDROID_ID at startup.
 *
 * Account-switch workflow:
 *   adb shell "settings put global jrdevice_rand 1"
 *   adb shell "am force-stop com.joyrunworld.app"
 *   # Relaunch app -> fresh device fingerprint -> sign in with any account.
 */
public final class DeviceHook {
    private static final String KEY = "jrdevice";
    private static final String KEY_RAND = "jrdevice_rand";

    private static volatile Context ctx;
    private static volatile String cached;
    private static volatile boolean resolved = false;

    private DeviceHook() {}

    public static void install(ClassLoader cl) {
        XC_MethodHook hook = new XC_MethodHook() {
            @Override protected void beforeHookedMethod(MethodHookParam param) {
                try {
                    Object name = param.args.length > 1 ? param.args[1] : null;
                    if (!"android_id".equals(name)) return;
                    String v = value();
                    if (v != null && v.length() == 16) {
                        param.setResult(v);
                    }
                } catch (Throwable ignored) { }
            }
        };

        Class<?> secure = null;
        try {
            secure = Class.forName("android.provider.Settings$Secure");
        } catch (Throwable t) {
            JrLog.w("device: resolve Settings$Secure FAIL " + t);
        }

        if (secure != null) {
            boolean ok = false;
            try {
                XposedHelpers.findAndHookMethod(secure, "getString",
                        ContentResolver.class, String.class, hook);
                ok = true;
            } catch (Throwable t) {
                JrLog.w("device: hook getString(2) FAIL " + t);
            }
            try {
                XposedHelpers.findAndHookMethod(secure, "getStringForUser",
                        ContentResolver.class, String.class, int.class, hook);
                ok = true;
            } catch (Throwable ignored) { }
            JrLog.w("device: android_id hook " + (ok ? "ok" : "FAILED"));
        }

        // Resolve override or mint a per-process random ID once Context is available.
        Thread t = new Thread(DeviceHook::pickRandom, "jrdevice");
        t.setDaemon(true);
        t.start();
    }

    /** Mint a per-process random ANDROID_ID when jrdevice_rand=1 and jrdevice is unset. */
    private static void pickRandom() {
        Context c = null;
        for (int i = 0; i < 80 && c == null; i++) {
            try { Thread.sleep(250); } catch (InterruptedException e) { return; }
            c = ctx();
        }
        if (c == null) { JrLog.w("device: no context"); return; }
        ctx = c;
        try {
            ContentResolver cr = c.getContentResolver();
            boolean rand = Settings.Global.getInt(cr, KEY_RAND, 0) != 0;
            String cur = Settings.Global.getString(cr, KEY);
            if (cur != null && cur.length() == 16) {
                cached = cur;
                resolved = true;
                JrLog.w("device: using jrdevice=" + cur);
            } else if (rand) {
                // App lacks WRITE_SECURE_SETTINGS so we cannot persist back; hold in memory for this process.
                String fresh = randomHex();
                cached = fresh;
                resolved = true;
                JrLog.w("device: random per-process jrdevice=" + fresh);
            } else {
                JrLog.w("device: passthrough (真实 ANDROID_ID)");
            }
        } catch (Throwable t) {
            JrLog.w("device: pickRandom error " + t);
        }
    }

    private static String value() {
        if (resolved) return cached;
        Context c = ctx();
        if (c == null) return null;
        ctx = c;
        try {
            String v = Settings.Global.getString(c.getContentResolver(), KEY);
            if (v != null && v.length() == 16) {
                cached = v;
                resolved = true;
                return v;
            }
        } catch (Throwable ignored) { }
        return null;
    }

    private static String randomHex() {
        SecureRandom r = new SecureRandom();
        byte[] b = new byte[8];
        r.nextBytes(b);
        StringBuilder sb = new StringBuilder(16);
        for (byte x : b) sb.append(String.format("%02x", x));
        return sb.toString();
    }

    private static Context ctx() {
        try {
            Class<?> at = Class.forName("android.app.ActivityThread");
            Object app = at.getMethod("currentApplication").invoke(null);
            if (app instanceof Context) return ((Context) app).getApplicationContext();
        } catch (Throwable ignored) { }
        return null;
    }
}
