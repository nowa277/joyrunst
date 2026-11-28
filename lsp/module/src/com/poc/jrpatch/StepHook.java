package com.poc.jrpatch;

import android.content.Context;
import android.os.Handler;
import android.os.Looper;

import de.robv.android.xposed.XC_MethodHook;
import de.robv.android.xposed.XposedBridge;
import de.robv.android.xposed.XposedHelpers;

/**
 * Synthetic pedometer engine (module v2).
 *
 * Reverse-engineering notes (jadx v1.1.21 / smali classes4):
 *   L0.a  Flutter pedometer plugin; creates two EventChannels on init:
 *           "step_detection" -> L0.c(binding, 18) emits 1 per step
 *           "step_count"     -> L0.c(binding, 19) emits cumulative steps since boot
 *   L0.c  fields: a=L0.b listener, b=SensorManager, c=Sensor, d=String ("StepDetection"/"StepCount")
 *   L0.c.onListen(Object, EventSink) registers the hardware sensor listener
 *   L0.b.onSensorChanged(SensorEvent) forwards values[0] directly to Dart via sink.success()
 *
 * Strategy:
 *   1) Hook L0.c.onListen/onCancel to capture and release EventSinks.
 *   2) Hook L0.b.onSensorChanged to suppress hardware sensor events while synthesis is
 *      active (prevents double-counting; jrstep_real=1 re-enables passthrough).
 *   3) Background engine integrates configured cadence with slight organic jitter and
 *      posts step events onto the main looper.
 *   4) Hot-reloaded every second from Settings.Global (adb shell settings put global KEY VAL):
 *        jrstep_on       1/0        master synthesis switch (default 1)
 *        jrstep_cadence  steps/min  target cadence (default 118)
 *        jrstep_real     1/0        pass through real sensor events (default 0)
 *        jrstep_base     int        initial cumulative count (0 = time-derived seed)
 */
public final class StepHook {
    private static final String TAG = "JRPatch";
    private static final String CLS_A = "L0.a";
    private static final String CLS_B = "L0.b";
    private static final String CLS_C = "L0.c";

    private static volatile Context appCtx;
    private static volatile boolean running = false;
    private static volatile double cadence = 118.0;
    private static volatile boolean synthOn = true;
    private static volatile boolean realPassthrough = false;
    private static volatile int baseOverride = 0;

    private static volatile Object countSink;    // step_count
    private static volatile Object detectSink;   // step_detection

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final java.util.Random RNG = new java.util.Random(20261116L);

    private StepHook() {}

    public static void install(ClassLoader cl) {
        // Capture application context on Flutter engine attachment.
        try {
            XposedHelpers.findAndHookMethod(CLS_A, cl, "onAttachedToEngine",
                    "io.flutter.embedding.engine.plugins.FlutterPlugin$FlutterPluginBinding",
                    new XC_MethodHook() {
                @Override protected void afterHookedMethod(MethodHookParam param) {
                    try {
                        appCtx = (Context) XposedHelpers.callMethod(param.args[0], "getApplicationContext");
                        JrLog.bind(appCtx);
                    } catch (Throwable ignored) { }
                }
            });
        } catch (Throwable t) {
            JrLog.w("L0.a hook FAIL: " + t);
        }

        // Capture EventChannel sinks on listen and stop synthesis once all sinks cancel.
        try {
            XposedHelpers.findAndHookMethod(CLS_C, cl, "onListen",
                    Object.class, "io.flutter.plugin.common.EventChannel$EventSink",
                    new XC_MethodHook() {
                @Override protected void afterHookedMethod(MethodHookParam param) {
                    Object self = param.thisObject;
                    String name;
                    try {
                        name = (String) XposedHelpers.getObjectField(self, "d");
                    } catch (Throwable t) {
                        JrLog.w("read channel name FAIL " + t);
                        return;
                    }
                    Object sink = param.args[1];
                    if ("StepCount".equals(name)) {
                        countSink = sink;
                        JrLog.w("step_count sink captured");
                    } else {
                        detectSink = sink;
                        JrLog.w("step_detection sink captured");
                    }
                    startEngine();
                }
            });
            XposedHelpers.findAndHookMethod(CLS_C, cl, "onCancel", Object.class,
                    new XC_MethodHook() {
                @Override protected void afterHookedMethod(MethodHookParam param) {
                    Object self = param.thisObject;
                    String name = null;
                    try { name = (String) XposedHelpers.getObjectField(self, "d"); } catch (Throwable ignored) { }
                    if ("StepCount".equals(name)) countSink = null;
                    else detectSink = null;
                    if (countSink == null && detectSink == null) stopEngine();
                    JrLog.w("channel cancelled " + name);
                }
            });
            JrLog.w("hook L0.c onListen/onCancel ok");
        } catch (Throwable t) {
            JrLog.w("L0.c hook FAIL: " + t);
        }

        // Suppress real sensor callbacks only while synthetic stepping is actively emitting.
        try {
            XposedHelpers.findAndHookMethod(CLS_B, cl, "onSensorChanged",
                    "android.hardware.SensorEvent", new XC_MethodHook() {
                @Override protected void beforeHookedMethod(MethodHookParam param) {
                    if (realPassthrough) return;              // Explicit hardware passthrough
                    if (!synthOn) return;                     // Synthesis disabled -> allow real sensor
                    if (!running) return;                     // Engine idle -> allow real sensor
                    if (countSink == null && detectSink == null) return; // No subscribers -> allow real sensor
                    param.setResult(null);                    // Synthesis active -> suppress to avoid double-counting
                }
            });
            JrLog.w("hook L0.b onSensorChanged (conditional suppress) ok");
        } catch (Throwable t) {
            JrLog.w("L0.b hook FAIL: " + t);
        }
    }

    private static synchronized void startEngine() {
        if (running) return;
        running = true;
        Thread th = new Thread(StepHook::engineLoop, "jrstep");
        th.setDaemon(true);
        th.start();
        JrLog.w("step engine started");
    }

    private static synchronized void stopEngine() {
        running = false;
        JrLog.w("step engine stopped");
    }

    private static void engineLoop() {
        int base = baseOverride > 0 ? baseOverride
                : 1000 + (int) (System.currentTimeMillis() % 3000);
        double cumulative = base;
        double acc = 0.0;
        long last = System.nanoTime();
        int tick = 0;

        while (running) {
            try { Thread.sleep(100); } catch (InterruptedException e) { break; }
            long now = System.nanoTime();
            double dt = (now - last) / 1e9;
            last = now;

            if ((tick++ % 10) == 0) {
                readConfig();
                if (baseOverride > 0 && cumulative < baseOverride) cumulative = baseOverride;
            }
            if (!synthOn) continue;

            double wob = Math.sin(now / 1e9 / 9.7) * 0.03;          // +/-3% slow drift
            double jit = (RNG.nextDouble() - 0.5) * 0.02;           // +/-1% per-tick jitter
            double eff = cadence * (1.0 + wob + jit);

            acc += eff / 60.0 * dt;
            int newSteps = 0;
            while (acc >= 1.0) { acc -= 1.0; cumulative += 1.0; newSteps++; }

            final int steps = newSteps;
            final int cum = (int) cumulative;
            if (steps > 0 || (tick % 10) == 0) {
                MAIN.post(() -> {
                    Object ds = detectSink;
                    if (ds != null) {
                        for (int i = 0; i < steps; i++) {
                            try { XposedHelpers.callMethod(ds, "success", 1); } catch (Throwable ignored) { }
                        }
                    }
                    Object cs = countSink;
                    if (cs != null) {
                        try { XposedHelpers.callMethod(cs, "success", cum); } catch (Throwable ignored) { }
                    }
                });
            }
        }
    }

    private static void readConfig() {
        Context ctx = appCtx;
        if (ctx == null) return;
        try {
            android.content.ContentResolver cr = ctx.getContentResolver();
            synthOn = android.provider.Settings.Global.getInt(cr, "jrstep_on", 1) != 0;
            cadence = android.provider.Settings.Global.getInt(cr, "jrstep_cadence", 118);
            realPassthrough = android.provider.Settings.Global.getInt(cr, "jrstep_real", 0) != 0;
            baseOverride = android.provider.Settings.Global.getInt(cr, "jrstep_base", 0);
        } catch (Throwable ignored) { }
    }
}
