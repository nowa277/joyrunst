package com.poc.jrpatch;

import android.app.AppOpsManager;
import android.location.Location;

import de.robv.android.xposed.IXposedHookLoadPackage;
import de.robv.android.xposed.XC_MethodHook;
import de.robv.android.xposed.XposedBridge;
import de.robv.android.xposed.XposedHelpers;
import de.robv.android.xposed.callbacks.XC_LoadPackage;

/**
 * Embedded LSPatch Xposed module for JoyRun mock-location passthrough and
 * anti-detection hardening.
 *
 * Reverse-engineering notes (dec_v2 smali):
 *  - com/amap/flutter/location/AMapLocationClientImpl.smali: hardcodes setMockEnable(false)
 *  - com/amap/api/col/3sl/f.smali: when !isMockEnable and >4 consecutive mock fixes arrive,
 *      emits errorCode(15) "GpsLocation has been mocked!#1501" and zeroes coordinates
 *  - com/amap/api/col/3sl/u.smali:338: calls Reflect.invokeMethod(loc, "isFromMockProvider")
 *      (ART method hooks intercept reflective invocation as well)
 *  - smali_classes2/k/a.smali: security_plus chain checks AppOps.checkOp("android:mock_location")
 *      and getLastKnownLocation().isFromMockProvider()
 *
 * v10+ hardening:
 *  - Write-side scrub: force setIsFromMockProvider/setMock arguments to false and strip
 *      mFieldsMask at Parcel.createFromParcel exit so direct field reads, JNI, and
 *      re-serialization never observe a mock bit.
 *  - Extras scrub: remove "mockLocation" from Location.getExtras() copies.
 *  - Forced GPS-only mode: pin AMapLocationClientOption.setLocationMode to Device_Sensors
 *      so AMap's LBS/Wi-Fi multi-source scorer cannot outrank injected GPS fixes
 *      (controlled by jramap_gps_only, default 1; takes effect on restart).
 */
public class MainHook implements IXposedHookLoadPackage {
    private static final String TAG = "JRPatch";
    private static final String TARGET_PKG = "com.joyrunworld.app";
    private static final String AMAP_OPT = "com.amap.api.location.AMapLocationClientOption";

    @Override
    public void handleLoadPackage(XC_LoadPackage.LoadPackageParam lpp) {
        if (!TARGET_PKG.equals(lpp.packageName)) return;
        XposedBridge.log(TAG + ": injected into " + lpp.packageName);
        ClassLoader cl = lpp.classLoader;

        // 0) Dual-sink logger (install first so downstream hooks can log to file).
        try {
            JrLog.install(cl);
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": JrLog install FAIL: " + t);
        }

        // 1) AMapLocationClientOption.setMockEnable(false) -> force argument to true.
        try {
            XposedHelpers.findAndHookMethod(AMAP_OPT, cl, "setMockEnable",
                    boolean.class, new XC_MethodHook() {
                @Override
                protected void beforeHookedMethod(MethodHookParam param) {
                    param.args[0] = Boolean.TRUE;
                }
            });
            XposedBridge.log(TAG + ": hook setMockEnable ok");
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": setMockEnable hook FAIL: " + t);
        }

        // 2) isMockEnable() -> always true (passthrough gate in AMap engine 3sl/f).
        try {
            XposedHelpers.findAndHookMethod(AMAP_OPT, cl, "isMockEnable",
                    new XC_MethodHook() {
                @Override
                protected void afterHookedMethod(MethodHookParam param) {
                    param.setResult(Boolean.TRUE);
                }
            });
            XposedBridge.log(TAG + ": hook isMockEnable ok");
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": isMockEnable hook FAIL: " + t);
        }

        // 3) Location.isFromMockProvider() -> false (covers direct calls, AMap reflection, and security_plus).
        try {
            XposedHelpers.findAndHookMethod(Location.class, "isFromMockProvider",
                    new XC_MethodHook() {
                @Override
                protected void afterHookedMethod(MethodHookParam param) {
                    param.setResult(Boolean.FALSE);
                }
            });
            XposedBridge.log(TAG + ": hook isFromMockProvider ok");
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": isFromMockProvider hook FAIL: " + t);
        }

        // 4) API 31+: Location.isMock() -> false.
        try {
            XposedHelpers.findAndHookMethod(Location.class, "isMock",
                    new XC_MethodHook() {
                @Override
                protected void afterHookedMethod(MethodHookParam param) {
                    param.setResult(Boolean.FALSE);
                }
            });
            XposedBridge.log(TAG + ": hook isMock ok");
        } catch (Throwable ignored) { }

        // 5) AppOpsManager family -> report mock_location as non-allowed across API 29+/30+ overloads:
        //    checkOp (deprecated), checkOpNoThrow, unsafeCheckOp, unsafeCheckOpNoThrow,
        //    and noteOp / noteOpNoThrow (3-arg and API 30+ 5-arg).
        XC_MethodHook mockOpHook = new XC_MethodHook() {
            @Override
            protected void afterHookedMethod(MethodHookParam param) {
                Object op = param.args.length > 0 ? param.args[0] : null;
                if (op instanceof String && ((String) op).toLowerCase(java.util.Locale.US).contains("mock_location")) {
                    param.setResult(AppOpsManager.MODE_IGNORED); // 1 != MODE_ALLOWED(0)
                }
            }
        };
        int appOpsOk = 0;
        for (String mName : new String[]{
                "checkOp", "checkOpNoThrow",
                "unsafeCheckOp", "unsafeCheckOpNoThrow",
                "noteOp", "noteOpNoThrow"
        }) {
            try {
                XposedHelpers.findAndHookMethod(AppOpsManager.class, mName,
                        String.class, int.class, String.class, mockOpHook);
                appOpsOk++;
            } catch (Throwable ignored) { }
        }
        for (String mName : new String[]{"noteOp", "noteOpNoThrow"}) {
            try {
                XposedHelpers.findAndHookMethod(AppOpsManager.class, mName,
                        String.class, int.class, String.class, String.class, String.class, mockOpHook);
                appOpsOk++;
            } catch (Throwable ignored) { }
        }
        XposedBridge.log(TAG + ": hook AppOpsManager (" + appOpsOk + " overloads) ok");

        // 5b) Settings.Secure.mock_location fallback (legacy detection path -> "0" / 0).
        try {
            XposedHelpers.findAndHookMethod(android.provider.Settings.Secure.class, "getString",
                    android.content.ContentResolver.class, String.class, new XC_MethodHook() {
                @Override
                protected void beforeHookedMethod(MethodHookParam param) {
                    if ("mock_location".equals(param.args[1])) {
                        param.setResult("0");
                    }
                }
            });
            XposedHelpers.findAndHookMethod(android.provider.Settings.Secure.class, "getInt",
                    android.content.ContentResolver.class, String.class, new XC_MethodHook() {
                @Override
                protected void beforeHookedMethod(MethodHookParam param) {
                    if ("mock_location".equals(param.args[1])) {
                        param.setResult(0);
                    }
                }
            });
            XposedHelpers.findAndHookMethod(android.provider.Settings.Secure.class, "getInt",
                    android.content.ContentResolver.class, String.class, int.class, new XC_MethodHook() {
                @Override
                protected void beforeHookedMethod(MethodHookParam param) {
                    if ("mock_location".equals(param.args[1])) {
                        param.setResult(0);
                    }
                }
            });
            XposedBridge.log(TAG + ": hook Settings.Secure mock_location ok");
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": Settings.Secure mock_location hook skip: " + t);
        }

        // 11) Write-side scrub (v10): force setIsFromMockProvider/setMock arguments to false
        //     so the mock bit is never written to the underlying Location field. Read-side
        //     getters (hooks 3/4) remain as defense in depth. API 36 removed
        //     setIsFromMockProvider from public surface; hook 11b covers Parcel exit.
        final java.util.concurrent.atomic.AtomicBoolean strippedOnce =
                new java.util.concurrent.atomic.AtomicBoolean();
        try {
            XposedHelpers.findAndHookMethod(Location.class, "setIsFromMockProvider",
                    boolean.class, new XC_MethodHook() {
                @Override
                protected void beforeHookedMethod(MethodHookParam param) {
                    if (Boolean.TRUE.equals(param.args[0])) {
                        param.args[0] = Boolean.FALSE;
                        if (strippedOnce.compareAndSet(false, true)) {
                            Location loc = (Location) param.thisObject;
                            JrLog.w("mock_selftest: STRIPPED(setIsFromMockProvider) provider="
                                    + (loc != null ? loc.getProvider() : "?")
                                    + " arg=true->false");
                        }
                    } else {
                        param.args[0] = Boolean.FALSE;
                    }
                }
            });
            XposedBridge.log(TAG + ": hook setIsFromMockProvider ok");
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": setIsFromMockProvider hook skip: " + t);
        }
        try {
            XposedHelpers.findAndHookMethod(Location.class, "setMock",
                    boolean.class, new XC_MethodHook() {
                @Override
                protected void beforeHookedMethod(MethodHookParam param) {
                    if (Boolean.TRUE.equals(param.args[0])) {
                        param.args[0] = Boolean.FALSE;
                        if (strippedOnce.compareAndSet(false, true)) {
                            Location loc = (Location) param.thisObject;
                            JrLog.w("mock_selftest: STRIPPED(setMock) provider="
                                    + (loc != null ? loc.getProvider() : "?")
                                    + " arg=true->false");
                        }
                    } else {
                        param.args[0] = Boolean.FALSE;
                    }
                }
            });
            XposedBridge.log(TAG + ": hook setMock ok");
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": setMock hook skip: " + t);
        }

        // 11b) Parcel exit scrub (v10.2): on Android 12-16 (API 31-36),
        //      Location.CREATOR.createFromParcel populates mFieldsMask directly without
        //      calling setMock(). Clear via setMock(false) and strip extras.mockLocation
        //      immediately after unparceling, logging the first observed scrub to jrpatch.log.
        try {
            java.lang.reflect.Field maskFieldRef = null;
            try {
                maskFieldRef = Location.class.getDeclaredField("mFieldsMask");
                maskFieldRef.setAccessible(true);
            } catch (Throwable ignored) { }
            final java.lang.reflect.Field maskField = maskFieldRef;
            XposedHelpers.findAndHookMethod(Location.CREATOR.getClass(), "createFromParcel",
                    android.os.Parcel.class, new XC_MethodHook() {
                @Override
                protected void afterHookedMethod(MethodHookParam param) {
                    Object res = param.getResult();
                    if (!(res instanceof Location)) return;
                    Location loc = (Location) res;
                    int maskBefore = -1;
                    if (maskField != null) {
                        try { maskBefore = maskField.getInt(loc); } catch (Throwable ignored) { }
                    }
                    try {
                        XposedHelpers.callMethod(loc, "setMock", false);
                    } catch (Throwable ignored) {
                        try {
                            XposedHelpers.callMethod(loc, "setIsFromMockProvider", false);
                        } catch (Throwable ignored2) { }
                    }
                    int maskAfter = -1;
                    if (maskField != null) {
                        try { maskAfter = maskField.getInt(loc); } catch (Throwable ignored) { }
                    }
                    boolean extrasHadMock = false;
                    try {
                        android.os.Bundle ex = loc.getExtras();
                        if (ex != null && ex.containsKey("mockLocation")) {
                            extrasHadMock = true;
                            android.os.Bundle clean = new android.os.Bundle(ex);
                            clean.remove("mockLocation");
                            loc.setExtras(clean);
                        }
                    } catch (Throwable ignored) { }
                    boolean wasMock = (maskBefore != -1 && maskAfter != -1 && maskBefore != maskAfter)
                            || extrasHadMock;
                    if (wasMock && strippedOnce.compareAndSet(false, true)) {
                        boolean afterFromMock = loc.isFromMockProvider();
                        boolean afterMock = false;
                        try {
                            afterMock = Boolean.TRUE.equals(XposedHelpers.callMethod(loc, "isMock"));
                        } catch (Throwable ignored) { }
                        android.os.Bundle exAfter = loc.getExtras();
                        boolean afterExtrasMock = exAfter != null && exAfter.containsKey("mockLocation");
                        JrLog.w("mock_selftest: STRIPPED(createFromParcel) provider=" + loc.getProvider()
                                + " mask=0x" + Integer.toHexString(maskBefore)
                                + "->0x" + Integer.toHexString(maskAfter)
                                + " isFromMock=" + afterFromMock
                                + " isMock=" + afterMock
                                + " extrasMock=" + afterExtrasMock);
                    }
                }
            });
            XposedBridge.log(TAG + ": hook Location.CREATOR.createFromParcel ok");
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": Location.CREATOR hook skip: " + t);
        }

        // 12) Extras scrub (v10): return a defensive copy with "mockLocation" removed
        //     (checked by generic MockLocationDetector implementations).
        try {
            XposedHelpers.findAndHookMethod(Location.class, "getExtras",
                    new XC_MethodHook() {
                @Override
                protected void afterHookedMethod(MethodHookParam param) {
                    if (param.getResult() instanceof android.os.Bundle) {
                        android.os.Bundle b = (android.os.Bundle) param.getResult();
                        if (b.containsKey("mockLocation")) {
                            android.os.Bundle clean = new android.os.Bundle(b);
                            clean.remove("mockLocation");
                            param.setResult(clean);
                        }
                    }
                }
            });
            XposedBridge.log(TAG + ": hook getExtras ok");
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": getExtras hook skip: " + t);
        }

        // 13) Force GPS-only mode (v10): AMap fuses GPS with its own LBS/Wi-Fi lookup;
        //     if LBS outscores injected GPS, distance freezes. Pin setLocationMode to
        //     Device_Sensors (jramap_gps_only, default 1; defaults on if Context unavailable).
        try {
            Class<?> mode = XposedHelpers.findClass(
                    "com.amap.api.location.AMapLocationClientOption$AMapLocationMode", cl);
            Object deviceSensors = null;
            for (Object c : mode.getEnumConstants()) {
                if (((Enum<?>) c).name().toLowerCase().contains("device")) {
                    deviceSensors = c;
                    break;
                }
            }
            if (deviceSensors != null) {
                final Object deviceOnly = deviceSensors;
                XposedHelpers.findAndHookMethod(AMAP_OPT, cl, "setLocationMode",
                        mode, new XC_MethodHook() {
                    @Override
                    protected void beforeHookedMethod(MethodHookParam param) {
                        if (gpsOnlyEnabled()) param.args[0] = deviceOnly;
                    }
                });
                XposedBridge.log(TAG + ": hook setLocationMode ok (-> " + deviceSensors + ")");
            } else {
                XposedBridge.log(TAG + ": setLocationMode skip (no Device_* enum constant)");
            }
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": setLocationMode hook skip: " + t);
        }

        // 14) Altitude fallback (v10.1): some ROMs (e.g., vivo) omit --altitude support
        //     in `cmd location`, producing NaN altitude on the testprovider channel.
        //     Synthesize terrainM() only when getAltitude() is NaN so real elevation
        //     passes through untouched and both channels share identical elevation.
        try {
            final java.util.concurrent.atomic.AtomicBoolean once =
                    new java.util.concurrent.atomic.AtomicBoolean();
            XposedHelpers.findAndHookMethod(Location.class, "getAltitude",
                    new XC_MethodHook() {
                @Override
                protected void afterHookedMethod(MethodHookParam param) {
                    Object r = param.getResult();
                    if (r instanceof Double && ((Double) r).isNaN()) {
                        Location self = (Location) param.thisObject;
                        double alt = GpsFeed.terrainM(self.getLatitude(), self.getLongitude(),
                                System.currentTimeMillis());
                        param.setResult(alt);
                        if (once.compareAndSet(false, true)) {
                            XposedBridge.log(TAG + ": getAltitude synth first="
                                    + String.format(java.util.Locale.US, "%.1fm", alt)
                                    + " provider=" + self.getProvider());
                        }
                    }
                }
            });
            XposedBridge.log(TAG + ": hook getAltitude ok (NaN->terrain)");
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": getAltitude hook skip: " + t);
        }

        // 6) Synthetic pedometer (v2): hijack L0.c EventSinks and conditionally suppress L0.b.
        StepHook.install(cl);

        // 7) Face-verification substitution (v4): short-circuit camera capture to staged JPEG.
        FaceHook.install(cl);

        // 8) In-process GPS feeder (v5): fallback for ROMs without ADB test-provider
        //    (jrgps_feed=0 by default; mutually exclusive with ADB test-provider injection).
        GpsFeed.install();

        // 9) Device-ID diagnostics (v8): dump shared_prefs to external files when jrdiag=1.
        Diag.install();

        // 10) Controllable ANDROID_ID (v9): override per-app device ID without reinstall.
        DeviceHook.install(cl);

        JrLog.w("module v10.2 loaded");
    }

    /** jramap_gps_only flag (default 1): restrict AMap to GPS-only to bypass LBS scoring. */
    private static volatile Boolean gpsOnly;
    private static boolean gpsOnlyEnabled() {
        Boolean v = gpsOnly;
        if (v != null) return v;
        try {
            Object app = Class.forName("android.app.ActivityThread")
                    .getMethod("currentApplication").invoke(null);
            if (app instanceof android.content.Context) {
                int i = android.provider.Settings.Global.getInt(
                        ((android.content.Context) app).getContentResolver(),
                        "jramap_gps_only", 1);
                v = (i != 0);
                gpsOnly = v;
                return v;
            }
        } catch (Throwable ignored) { }
        return true;
    }
}
