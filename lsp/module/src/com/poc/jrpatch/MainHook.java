package com.poc.jrpatch;

import android.app.AppOpsManager;
import android.location.Location;

import de.robv.android.xposed.IXposedHookLoadPackage;
import de.robv.android.xposed.XC_MethodHook;
import de.robv.android.xposed.XposedBridge;
import de.robv.android.xposed.XposedHelpers;
import de.robv.android.xposed.callbacks.XC_LoadPackage;

/**
 * 悦跑世界 mock 放行模块 (LSPatch 内嵌)
 *
 * smali 依据 (dec_v2):
 *  - com/amap/flutter/location/AMapLocationClientImpl.smali: setLocationOption 硬编码 setMockEnable(false)
 *  - com/amap/api/col/3sl/f.smali: !isMockEnable 且 fix 为 mock -> 计数>4 -> errorCode(15)
 *      "GpsLocation has been mocked!#1501" + 坐标清零
 *  - com/amap/api/col/3sl/u.smali:338: Reflect.invokeMethod(loc,"isFromMockProvider") 反射读取
 *      (ArtMethod hook 对反射同样生效)
 *  - smali_classes2/k/a.smali: security_plus 检测链:
 *      AppOps.checkOp("android:mock_location") + getLastKnownLocation().isFromMockProvider()
 *
 * v10 防检测加固 (调研: 看雪 thread-293280 + MockLocationDetector + FakeLoc):
 *  - 写侧堵源头: mock 标记由 system_server 打进 parcel, app 侧解包走
 *      setIsFromMockProvider/setMock -> 实参强制 false, 字段里真的没有标记
 *      (getters 只骗 Java 直调, 骗不了字段直读/JNI/序列化)
 *  - extras 清洗: getExtras() 去掉 "mockLocation" key (通用检测器必查项)
 *  - 强制 GPS-only: 高德多源评分 (gps vs 自有 LBS/WiFi基站查库) 会丢注入坐标,
 *      setLocationMode 一律 Device_Sensors (开关 jramap_gps_only, 默认 1, 改后需重启 app)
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

        // 0) 日志: logcat + app 外部私有目录文件双通道 (尽早, 后面 hook 都走它)
        try {
            JrLog.install(cl);
        } catch (Throwable t) {
            XposedBridge.log(TAG + ": JrLog install FAIL: " + t);
        }

        // 1) AMapLocationClientOption.setMockEnable(false) -> 参数改为 true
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

        // 2) isMockEnable() -> 永远 true (引擎 3sl/f 的放行开关)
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

        // 3) Location.isFromMockProvider() -> false (覆盖直调 + AMap 反射 + security_plus)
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

        // 4) API 31+: Location.isMock() -> false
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

        // 5) AppOpsManager 全族方法 -> mock_location 一律非 allowed (v10.2 补齐 API 29+/30+ 新接口)
        //    checkOp (已废弃) / checkOpNoThrow / unsafeCheckOp / unsafeCheckOpNoThrow /
        //    noteOp / noteOpNoThrow (3 参 + API 30+ 5 参)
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

        // 5b) Settings.Secure.mock_location 兜底 (旧检测路径 -> "0" / 0)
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

        // 11) 写侧堵源头 (v10): app 侧解包 parcel 时框架会调 setIsFromMockProvider(true)/
        //     setMock(true) 打标记 —— 实参强制 false, 字段里就真的没有 mock 标记。
        //     读侧 getter (hook 3/4) 继续兜底; API 36 起 setIsFromMockProvider 移出公开面,
        //     运行时反射查找找不到就跳过 (字段直读场景由 11b Parcel 出口清位兜)。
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

        // 11b) Parcel 解包出口抹除 mFieldsMask mock 位 (v10.2):
        //      Android 12-16 (API 31-36) 的 Location.CREATOR.createFromParcel 直接读
        //      mFieldsMask 进字段而不一定走 setMock(), 在反序列化出口立即调 setMock(false)
        //      并清 extras.mockLocation, 让底层字段/JNI/二次序列化均彻底无 mock 标记。
        //      首次捕获到带 mock 位的点被抹除时写一条自检日志到 jrpatch.log (桌面端 View log 可见)。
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

        // 12) extras 清洗 (v10): 通用检测器第 3 项会读 getExtras().getBoolean("mockLocation")
        //     (MockLocationDetector)。返回去掉该 key 的副本, 不动原 bundle。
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

        // 13) 强制 GPS-only (v10): 高德 GPS/LBS 多源并存、逐通道评分, LBS 恒定真实坐标,
        //     一旦评分输给它注入就被丢弃 (看雪帖 "距离不动" 的根因)。
        //     setLocationMode 一律改 Device_Sensors, 让 app 只消费注入的 GPS。
        //     开关 jramap_gps_only (默认 1); 无 Context 时按默认强制。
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

        // 14) 海拔兜底 (v10.1): 真机实测 vivo `cmd location` 不支持 --altitude,
        //     testprovider 通道交付的 Location 无海拔 (getAltitude()=NaN), 服务端会
        //     收到整列缺失/0。只兜「无海拔」的点: 真实海拔原样透传; terrainM 按坐标
        //     取值, 与 settings 通道 (GpsFeed) 的海拔口径完全一致 (同址同高)。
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

        // 6) 计步合成 (v2): L0.c sink 接管 + L0.b 真实事件屏蔽, settings global 调参
        StepHook.install(cl);

        // 7) 人脸校验图片顶替 (v4): takePicture 不走相机, 直接回预置 jpg 路径
        FaceHook.install(cl);

        // 8) 进程内 GPS 注入 (v5): 华为等无 ADB test-provider 的 ROM 靠这条
        //    (默认关闭 jrgps_feed=0, 与 ADB 注入路线互斥)
        GpsFeed.install();

        // 9) 设备标识诊断 (v8): jrdiag=1 时导出 shared_prefs 到外部目录
        Diag.install();

        // 10) 设备标识可控 (v9): 覆盖 ANDROID_ID, 免重装换账号
        DeviceHook.install(cl);

        JrLog.w("module v10.2 loaded");
    }

    /** jramap_gps_only 开关 (默认 1): 高德只走 GPS 通道, 掐断自有 LBS 多源评分 */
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
