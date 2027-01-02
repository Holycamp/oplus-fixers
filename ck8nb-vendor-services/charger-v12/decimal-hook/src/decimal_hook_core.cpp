#include "decimal_hook_core.h"

#include <atomic>
#include <cstring>
#include <string>

#ifndef OPLUS_DECIMAL_HOST_TEST
#include <android/log.h>
#include <dobby.h>
#include <lsplant.hpp>
#include "elf_art_resolver.h"
#include "bridge_dex.h"

#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, "OplusDecimalHook", __VA_ARGS__)
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN, "OplusDecimalHook", __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, "OplusDecimalHook", __VA_ARGS__)
#else
#include <cstdio>
#define LOGI(...) do {} while (0)
#define LOGW(...) do {} while (0)
#define LOGE(...) do {} while (0)
#endif

namespace oplus_decimal {

namespace {

inline bool ClearIfException(JNIEnv* env) {
    if (env->ExceptionCheck()) {
        env->ExceptionClear();
        return true;
    }
    return false;
}

struct CachedDecimalIds {
    std::atomic<bool> initialized{false};
    jfieldID f_isSuperVooc = nullptr;
    jfieldID f_level = nullptr;
    jfieldID f_levelToDecimalHelper = nullptr;

    jfieldID f_mEstimatedBatteryRate = nullptr;
    jfieldID f_mStopCalculate = nullptr;
    jfieldID f_mLastIntegerPart = nullptr;
    jfieldID f_mLastDecimalPart = nullptr;
    jfieldID f_mEstimateDuration = nullptr;
    jfieldID f_mHandler = nullptr;
    jfieldID f_mCalculateBatteryRateRunnable = nullptr;

    jmethodID m_setCallback = nullptr;
    jmethodID m_hasCallbacks = nullptr;
    jmethodID m_post = nullptr;
};

CachedDecimalIds g_ids;

bool EnsureDecimalIds(JNIEnv* env, jclass view_cls, jclass helper_cls) {
    if (g_ids.initialized.load(std::memory_order_acquire)) {
        return g_ids.f_isSuperVooc != nullptr && g_ids.m_post != nullptr;
    }

    jfieldID f_isSuperVooc = env->GetFieldID(view_cls, "isSuperVooc", "Z");
    if (ClearIfException(env) || !f_isSuperVooc) return false;
    jfieldID f_level = env->GetFieldID(view_cls, "level", "I");
    if (ClearIfException(env) || !f_level) return false;
    jfieldID f_helper = env->GetFieldID(
        view_cls, "levelToDecimalHelper", "Lcom/oplus/charge/BatteryLevelToDecimalHelper;");
    if (ClearIfException(env) || !f_helper) return false;

    jfieldID f_rate = env->GetFieldID(helper_cls, "mEstimatedBatteryRate", "F");
    if (ClearIfException(env) || !f_rate) return false;
    jfieldID f_stop = env->GetFieldID(helper_cls, "mStopCalculate", "Z");
    if (ClearIfException(env) || !f_stop) return false;
    jfieldID f_lastInt = env->GetFieldID(helper_cls, "mLastIntegerPart", "I");
    if (ClearIfException(env) || !f_lastInt) return false;
    jfieldID f_lastDec = env->GetFieldID(helper_cls, "mLastDecimalPart", "I");
    if (ClearIfException(env) || !f_lastDec) return false;
    jfieldID f_dur = env->GetFieldID(helper_cls, "mEstimateDuration", "I");
    if (ClearIfException(env) || !f_dur) return false;
    jfieldID f_handler = env->GetFieldID(
        helper_cls, "mHandler", "Lcom/oplus/charge/BatteryLevelToDecimalHelper$1;");
    if (ClearIfException(env) || !f_handler) return false;
    jfieldID f_runnable = env->GetFieldID(
        helper_cls, "mCalculateBatteryRateRunnable",
        "Lcom/oplus/charge/BatteryLevelToDecimalHelper$2;");
    if (ClearIfException(env) || !f_runnable) return false;

    jmethodID m_setCb = env->GetMethodID(
        helper_cls, "setCallback",
        "(Lcom/oplus/charge/BatteryLevelToDecimalHelper$BatteryLevelToDecimalCallback;)V");
    if (ClearIfException(env) || !m_setCb) return false;

    jclass handler_cls = env->FindClass("android/os/Handler");
    if (ClearIfException(env) || !handler_cls) return false;
    jmethodID m_hasCb = env->GetMethodID(handler_cls, "hasCallbacks", "(Ljava/lang/Runnable;)Z");
    jmethodID m_post = env->GetMethodID(handler_cls, "post", "(Ljava/lang/Runnable;)Z");
    env->DeleteLocalRef(handler_cls);
    if (ClearIfException(env) || !m_hasCb || !m_post) return false;

    g_ids.f_isSuperVooc = f_isSuperVooc;
    g_ids.f_level = f_level;
    g_ids.f_levelToDecimalHelper = f_helper;
    g_ids.f_mEstimatedBatteryRate = f_rate;
    g_ids.f_mStopCalculate = f_stop;
    g_ids.f_mLastIntegerPart = f_lastInt;
    g_ids.f_mLastDecimalPart = f_lastDec;
    g_ids.f_mEstimateDuration = f_dur;
    g_ids.f_mHandler = f_handler;
    g_ids.f_mCalculateBatteryRateRunnable = f_runnable;
    g_ids.m_setCallback = m_setCb;
    g_ids.m_hasCallbacks = m_hasCb;
    g_ids.m_post = m_post;
    g_ids.initialized.store(true, std::memory_order_release);
    return true;
}

}  // namespace

// Exact mirror of ChargeLevelAndLogoView.updateChargeAnim offsets 003f..0069
// executed ONLY when !isSuperVooc && level < 100.
bool TriggerDecimalIfNeeded(JNIEnv* env, jobject view_this) {
    if (!env || !view_this) return false;

    jclass view_cls = env->GetObjectClass(view_this);
    if (ClearIfException(env) || !view_cls) return false;

    // Fetch helper object first so we can resolve its class cleanly on first run
    jfieldID f_helper = g_ids.initialized.load(std::memory_order_acquire)
                            ? g_ids.f_levelToDecimalHelper
                            : env->GetFieldID(view_cls, "levelToDecimalHelper",
                                              "Lcom/oplus/charge/BatteryLevelToDecimalHelper;");
    if (ClearIfException(env) || !f_helper) {
        env->DeleteLocalRef(view_cls);
        return false;
    }

    jobject helper = env->GetObjectField(view_this, f_helper);
    if (ClearIfException(env) || !helper) {
        env->DeleteLocalRef(view_cls);
        return false;
    }

    jclass helper_cls = env->GetObjectClass(helper);
    if (ClearIfException(env) || !helper_cls) {
        env->DeleteLocalRef(helper);
        env->DeleteLocalRef(view_cls);
        return false;
    }

    bool ids_ok = EnsureDecimalIds(env, view_cls, helper_cls);
    env->DeleteLocalRef(helper_cls);
    env->DeleteLocalRef(view_cls);
    if (!ids_ok) {
        env->DeleteLocalRef(helper);
        return false;
    }

    // 1. Preserve SuperVOOC native path untouched & stop cleanly at 100%
    jboolean is_super_vooc = env->GetBooleanField(view_this, g_ids.f_isSuperVooc);
    jint level = env->GetIntField(view_this, g_ids.f_level);
    if (ClearIfException(env) || is_super_vooc || level >= 100) {
        env->DeleteLocalRef(helper);
        return false;
    }

    // 2. Skip if decimal animator is already running (0043..004a)
    jfloat est_rate = env->GetFloatField(helper, g_ids.f_mEstimatedBatteryRate);
    if (ClearIfException(env) || est_rate > 0.0f) {
        env->DeleteLocalRef(helper);
        return false;
    }

    // 3. Exact Dalvik 004d..0069 startup sequence
    env->CallVoidMethod(helper, g_ids.m_setCallback, view_this);
    if (ClearIfException(env)) {
        env->DeleteLocalRef(helper);
        return false;
    }

    env->SetBooleanField(helper, g_ids.f_mStopCalculate, JNI_FALSE);
    env->SetIntField(helper, g_ids.f_mLastIntegerPart, -1);
    env->SetIntField(helper, g_ids.f_mLastDecimalPart, -1);
    env->SetIntField(helper, g_ids.f_mEstimateDuration, 1000);

    jobject handler = env->GetObjectField(helper, g_ids.f_mHandler);
    jobject runnable = env->GetObjectField(helper, g_ids.f_mCalculateBatteryRateRunnable);
    bool posted = false;
    if (!ClearIfException(env) && handler && runnable) {
        jboolean has_cb = env->CallBooleanMethod(handler, g_ids.m_hasCallbacks, runnable);
        if (!ClearIfException(env) && !has_cb) {
            posted = (env->CallBooleanMethod(handler, g_ids.m_post, runnable) == JNI_TRUE);
            ClearIfException(env);
        }
    }

    if (runnable) env->DeleteLocalRef(runnable);
    if (handler) env->DeleteLocalRef(handler);
    env->DeleteLocalRef(helper);
    return posted;
}

#ifndef OPLUS_DECIMAL_HOST_TEST

namespace {

ElfArtResolver g_art_resolver;
jclass g_bridge_cls = nullptr;
jobject g_bridge_instance = nullptr;
jobject g_hooked_app_on_create_method = nullptr;
std::atomic<bool> g_charge_hooked{false};

void JNICALL NativeAfterUpdateChargeAnim(JNIEnv* env, jclass /*clazz*/, jobject view_this) {
    TriggerDecimalIfNeeded(env, view_this);
}

void JNICALL NativeOnAppCreated(JNIEnv* env, jclass /*clazz*/, jobject app) {
    if (g_charge_hooked.exchange(true)) {
        return;
    }
    if (!app || !g_bridge_cls || !g_bridge_instance) {
        return;
    }

    // Unhook Instrumentation.callApplicationOnCreate immediately so it never runs again
    if (g_hooked_app_on_create_method) {
        lsplant::UnHook(env, g_hooked_app_on_create_method);
        env->DeleteGlobalRef(g_hooked_app_on_create_method);
        g_hooked_app_on_create_method = nullptr;
    }

    jclass app_cls = env->GetObjectClass(app);
    jmethodID m_getCl = env->GetMethodID(app_cls, "getClassLoader", "()Ljava/lang/ClassLoader;");
    env->DeleteLocalRef(app_cls);
    if (ClearIfException(env) || !m_getCl) return;

    jobject cl = env->CallObjectMethod(app, m_getCl);
    if (ClearIfException(env) || !cl) return;

    jclass cl_cls = env->GetObjectClass(cl);
    jmethodID m_loadClass = env->GetMethodID(
        cl_cls, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;");
    env->DeleteLocalRef(cl_cls);
    if (ClearIfException(env) || !m_loadClass) {
        env->DeleteLocalRef(cl);
        return;
    }

    jstring s_view = env->NewStringUTF("com.oplus.charge.view.ChargeLevelAndLogoView");
    jstring s_info = env->NewStringUTF("com.oplus.charge.model.OplusChargeInfo");
    auto view_cls = static_cast<jclass>(env->CallObjectMethod(cl, m_loadClass, s_view));
    auto info_cls = static_cast<jclass>(env->CallObjectMethod(cl, m_loadClass, s_info));
    env->DeleteLocalRef(s_view);
    env->DeleteLocalRef(s_info);
    env->DeleteLocalRef(cl);
    if (ClearIfException(env) || !view_cls || !info_cls) {
        LOGW("ChargeLevelAndLogoView or OplusChargeInfo not found in SystemUI ClassLoader");
        if (view_cls) env->DeleteLocalRef(view_cls);
        if (info_cls) env->DeleteLocalRef(info_cls);
        return;
    }

    jclass class_cls = env->FindClass("java/lang/Class");
    jmethodID m_getDeclaredMethod = env->GetMethodID(
        class_cls, "getDeclaredMethod",
        "(Ljava/lang/String;[Ljava/lang/Class;)Ljava/lang/reflect/Method;");

    jobjectArray params = env->NewObjectArray(1, class_cls, info_cls);
    jstring s_update = env->NewStringUTF("updateChargeAnim");
    jobject target_method = env->CallObjectMethod(view_cls, m_getDeclaredMethod, s_update, params);
    env->DeleteLocalRef(s_update);
    env->DeleteLocalRef(params);
    env->DeleteLocalRef(info_cls);
    env->DeleteLocalRef(view_cls);
    if (ClearIfException(env) || !target_method) {
        LOGE("Failed to reflect ChargeLevelAndLogoView.updateChargeAnim");
        env->DeleteLocalRef(class_cls);
        return;
    }

    jclass obj_arr_cls = env->FindClass("[Ljava/lang/Object;");
    jobjectArray cb_params = env->NewObjectArray(1, class_cls, obj_arr_cls);
    jstring s_cb = env->NewStringUTF("hookUpdateChargeAnim");
    jobject cb_method = env->CallObjectMethod(g_bridge_cls, m_getDeclaredMethod, s_cb, cb_params);
    env->DeleteLocalRef(s_cb);
    env->DeleteLocalRef(cb_params);
    env->DeleteLocalRef(obj_arr_cls);
    env->DeleteLocalRef(class_cls);
    if (ClearIfException(env) || !cb_method) {
        LOGE("Failed to reflect Bridge.hookUpdateChargeAnim");
        env->DeleteLocalRef(target_method);
        return;
    }

    jobject backup = lsplant::Hook(env, target_method, g_bridge_instance, cb_method);
    env->DeleteLocalRef(target_method);
    env->DeleteLocalRef(cb_method);
    if (ClearIfException(env) || !backup) {
        LOGE("lsplant::Hook failed on ChargeLevelAndLogoView.updateChargeAnim");
        return;
    }

    jfieldID f_orig = env->GetStaticFieldID(
        g_bridge_cls, "origUpdateChargeAnim", "Ljava/lang/reflect/Method;");
    if (!ClearIfException(env) && f_orig) {
        env->SetStaticObjectField(g_bridge_cls, f_orig, backup);
        LOGI("Successfully hooked ChargeLevelAndLogoView.updateChargeAnim inside com.android.systemui");
    }
    env->DeleteLocalRef(backup);
}

bool LoadBridgeClassInMemory(JNIEnv* env) {
    jobject buf = env->NewDirectByteBuffer(
        const_cast<unsigned char*>(kBridgeDex), static_cast<jlong>(kBridgeDexLen));
    if (ClearIfException(env) || !buf) return false;

    jclass cl_cls = env->FindClass("java/lang/ClassLoader");
    jmethodID m_sysCl = env->GetStaticMethodID(
        cl_cls, "getSystemClassLoader", "()Ljava/lang/ClassLoader;");
    jobject sys_cl = env->CallStaticObjectMethod(cl_cls, m_sysCl);
    env->DeleteLocalRef(cl_cls);
    if (ClearIfException(env) || !sys_cl) {
        env->DeleteLocalRef(buf);
        return false;
    }

    jclass in_mem_cls = env->FindClass("dalvik/system/InMemoryDexClassLoader");
    jmethodID m_ctor = env->GetMethodID(
        in_mem_cls, "<init>", "(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V");
    jobject loader = env->NewObject(in_mem_cls, m_ctor, buf, sys_cl);
    env->DeleteLocalRef(buf);
    env->DeleteLocalRef(sys_cl);
    if (ClearIfException(env) || !loader) {
        env->DeleteLocalRef(in_mem_cls);
        return false;
    }

    jmethodID m_load = env->GetMethodID(
        in_mem_cls, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;");
    jstring s_bridge = env->NewStringUTF("oplus.decimal.bridge.Bridge");
    auto local_bridge = static_cast<jclass>(env->CallObjectMethod(loader, m_load, s_bridge));
    env->DeleteLocalRef(s_bridge);
    env->DeleteLocalRef(loader);
    env->DeleteLocalRef(in_mem_cls);
    if (ClearIfException(env) || !local_bridge) return false;

    static const JNINativeMethod kNatives[] = {
        {"nativeOnAppCreated", "(Ljava/lang/Object;)V",
         reinterpret_cast<void*>(NativeOnAppCreated)},
        {"nativeAfterUpdateChargeAnim", "(Ljava/lang/Object;)V",
         reinterpret_cast<void*>(NativeAfterUpdateChargeAnim)},
    };
    if (env->RegisterNatives(local_bridge, kNatives, 2) != JNI_OK || ClearIfException(env)) {
        env->DeleteLocalRef(local_bridge);
        return false;
    }

    jmethodID m_bridge_ctor = env->GetMethodID(local_bridge, "<init>", "()V");
    jobject local_inst = env->NewObject(local_bridge, m_bridge_ctor);
    if (ClearIfException(env) || !local_inst) {
        env->DeleteLocalRef(local_bridge);
        return false;
    }

    g_bridge_cls = static_cast<jclass>(env->NewGlobalRef(local_bridge));
    g_bridge_instance = env->NewGlobalRef(local_inst);
    env->DeleteLocalRef(local_inst);
    env->DeleteLocalRef(local_bridge);
    return g_bridge_cls != nullptr && g_bridge_instance != nullptr;
}

}  // namespace

bool InstallSystemUiHooks(JNIEnv* env) {
    if (!env) return false;
    if (!g_art_resolver.Init()) {
        LOGE("ElfArtResolver failed to map libart.so");
        return false;
    }
    LOGI("Resolved libart.so at %s (bias=0x%lx)",
         g_art_resolver.libart_path().c_str(),
         static_cast<unsigned long>(g_art_resolver.load_bias()));

    lsplant::InitInfo init_info{
        .inline_hooker = [](void* target, void* hooker) -> void* {
            void* orig = nullptr;
            if (DobbyHook(target, hooker, &orig) == 0) {
                return orig;
            }
            return nullptr;
        },
        .inline_unhooker = [](void* func) -> bool {
            return DobbyDestroy(func) == 0;
        },
        .art_symbol_resolver = [](std::string_view symbol) -> void* {
            return g_art_resolver.Resolve(symbol);
        },
        .art_symbol_prefix_resolver = [](std::string_view prefix) -> void* {
            return g_art_resolver.ResolvePrefix(prefix);
        },
    };

    if (!lsplant::Init(env, init_info)) {
        LOGE("lsplant::Init failed");
        return false;
    }

    if (!LoadBridgeClassInMemory(env)) {
        LOGE("LoadBridgeClassInMemory failed");
        return false;
    }

    // Hook Instrumentation.callApplicationOnCreate(Application) from bootclasspath
    jclass inst_cls = env->FindClass("android/app/Instrumentation");
    jclass app_cls = env->FindClass("android/app/Application");
    jclass class_cls = env->FindClass("java/lang/Class");
    jclass obj_arr_cls = env->FindClass("[Ljava/lang/Object;");
    if (ClearIfException(env) || !inst_cls || !app_cls || !class_cls || !obj_arr_cls) {
        return false;
    }

    jmethodID m_getDeclaredMethod = env->GetMethodID(
        class_cls, "getDeclaredMethod",
        "(Ljava/lang/String;[Ljava/lang/Class;)Ljava/lang/reflect/Method;");

    jobjectArray params = env->NewObjectArray(1, class_cls, app_cls);
    jstring s_call = env->NewStringUTF("callApplicationOnCreate");
    jobject target = env->CallObjectMethod(inst_cls, m_getDeclaredMethod, s_call, params);
    env->DeleteLocalRef(s_call);
    env->DeleteLocalRef(params);

    jobjectArray cb_params = env->NewObjectArray(1, class_cls, obj_arr_cls);
    jstring s_cb = env->NewStringUTF("hookAppOnCreate");
    jobject cb = env->CallObjectMethod(g_bridge_cls, m_getDeclaredMethod, s_cb, cb_params);
    env->DeleteLocalRef(s_cb);
    env->DeleteLocalRef(cb_params);

    env->DeleteLocalRef(obj_arr_cls);
    env->DeleteLocalRef(class_cls);
    env->DeleteLocalRef(app_cls);
    env->DeleteLocalRef(inst_cls);

    if (ClearIfException(env) || !target || !cb) {
        if (target) env->DeleteLocalRef(target);
        if (cb) env->DeleteLocalRef(cb);
        return false;
    }

    jobject backup = lsplant::Hook(env, target, g_bridge_instance, cb);
    env->DeleteLocalRef(cb);
    if (ClearIfException(env) || !backup) {
        LOGE("lsplant::Hook failed on Instrumentation.callApplicationOnCreate");
        env->DeleteLocalRef(target);
        return false;
    }

    g_hooked_app_on_create_method = env->NewGlobalRef(target);
    env->DeleteLocalRef(target);

    jfieldID f_orig = env->GetStaticFieldID(
        g_bridge_cls, "origAppOnCreate", "Ljava/lang/reflect/Method;");
    if (!ClearIfException(env) && f_orig) {
        env->SetStaticObjectField(g_bridge_cls, f_orig, backup);
    }
    env->DeleteLocalRef(backup);
    LOGI("Armed SystemUI bootstrap hook cleanly");
    return true;
}

#endif  // OPLUS_DECIMAL_HOST_TEST

}  // namespace oplus_decimal
