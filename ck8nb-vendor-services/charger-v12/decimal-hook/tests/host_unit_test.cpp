#include <cassert>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <string>

// Minimal JNI mock for host C++20 validation of TriggerDecimalIfNeeded()
using jboolean = uint8_t;
using jint = int32_t;
using jfloat = float;
using jsize = int32_t;
constexpr jboolean JNI_FALSE = 0;
constexpr jboolean JNI_TRUE = 1;

struct _jobject { int tag; };
using jobject = _jobject*;
using jclass = _jobject*;
struct _jfieldID { const char* name; };
using jfieldID = _jfieldID*;
struct _jmethodID { const char* name; };
using jmethodID = _jmethodID*;

struct MockState {
    bool isSuperVooc = false;
    int level = 67;
    bool hasHelper = true;
    float estRate = 0.0f;
    bool stopCalc = true;
    int lastInt = 0;
    int lastDec = 0;
    int estDur = 0;
    bool hasCallbacks = false;
    bool setCallbackCalled = false;
    bool postCalled = false;
    bool pendingException = false;
} g_mock;

_jobject g_view_cls{1}, g_helper_cls{2}, g_handler_cls{3};
_jobject g_view_obj{10}, g_helper_obj{20}, g_handler_obj{30}, g_runnable_obj{40};

_jfieldID f_isSuperVooc{"isSuperVooc"}, f_level{"level"}, f_helper{"levelToDecimalHelper"};
_jfieldID f_rate{"mEstimatedBatteryRate"}, f_stop{"mStopCalculate"};
_jfieldID f_lastInt{"mLastIntegerPart"}, f_lastDec{"mLastDecimalPart"}, f_dur{"mEstimateDuration"};
_jfieldID f_handler{"mHandler"}, f_runnable{"mCalculateBatteryRateRunnable"};

_jmethodID m_setCb{"setCallback"}, m_hasCb{"hasCallbacks"}, m_post{"post"};

struct JNIEnv {
    jboolean ExceptionCheck() { return g_mock.pendingException ? JNI_TRUE : JNI_FALSE; }
    void ExceptionClear() { g_mock.pendingException = false; }
    jclass GetObjectClass(jobject o) {
        if (o == &g_view_obj) return &g_view_cls;
        if (o == &g_helper_obj) return &g_helper_cls;
        return nullptr;
    }
    jclass FindClass(const char* name) {
        if (std::strcmp(name, "android/os/Handler") == 0) return &g_handler_cls;
        return nullptr;
    }
    void DeleteLocalRef(jobject) {}
    jfieldID GetFieldID(jclass, const char* name, const char*) {
        if (std::strcmp(name, "isSuperVooc") == 0) return &f_isSuperVooc;
        if (std::strcmp(name, "level") == 0) return &f_level;
        if (std::strcmp(name, "levelToDecimalHelper") == 0) return &f_helper;
        if (std::strcmp(name, "mEstimatedBatteryRate") == 0) return &f_rate;
        if (std::strcmp(name, "mStopCalculate") == 0) return &f_stop;
        if (std::strcmp(name, "mLastIntegerPart") == 0) return &f_lastInt;
        if (std::strcmp(name, "mLastDecimalPart") == 0) return &f_lastDec;
        if (std::strcmp(name, "mEstimateDuration") == 0) return &f_dur;
        if (std::strcmp(name, "mHandler") == 0) return &f_handler;
        if (std::strcmp(name, "mCalculateBatteryRateRunnable") == 0) return &f_runnable;
        return nullptr;
    }
    jmethodID GetMethodID(jclass, const char* name, const char*) {
        if (std::strcmp(name, "setCallback") == 0) return &m_setCb;
        if (std::strcmp(name, "hasCallbacks") == 0) return &m_hasCb;
        if (std::strcmp(name, "post") == 0) return &m_post;
        return nullptr;
    }
    jobject GetObjectField(jobject, jfieldID f) {
        if (f == &f_helper) return g_mock.hasHelper ? &g_helper_obj : nullptr;
        if (f == &f_handler) return &g_handler_obj;
        if (f == &f_runnable) return &g_runnable_obj;
        return nullptr;
    }
    jboolean GetBooleanField(jobject, jfieldID f) {
        if (f == &f_isSuperVooc) return g_mock.isSuperVooc ? JNI_TRUE : JNI_FALSE;
        return JNI_FALSE;
    }
    jint GetIntField(jobject, jfieldID f) {
        if (f == &f_level) return g_mock.level;
        return 0;
    }
    jfloat GetFloatField(jobject, jfieldID f) {
        if (f == &f_rate) return g_mock.estRate;
        return 0.0f;
    }
    void SetBooleanField(jobject, jfieldID f, jboolean v) {
        if (f == &f_stop) g_mock.stopCalc = (v == JNI_TRUE);
    }
    void SetIntField(jobject, jfieldID f, jint v) {
        if (f == &f_lastInt) g_mock.lastInt = v;
        if (f == &f_lastDec) g_mock.lastDec = v;
        if (f == &f_dur) g_mock.estDur = v;
    }
    void CallVoidMethod(jobject, jmethodID m, ...) {
        if (m == &m_setCb) g_mock.setCallbackCalled = true;
    }
    jboolean CallBooleanMethod(jobject, jmethodID m, ...) {
        if (m == &m_hasCb) return g_mock.hasCallbacks ? JNI_TRUE : JNI_FALSE;
        if (m == &m_post) { g_mock.postCalled = true; return JNI_TRUE; }
        return JNI_FALSE;
    }
};

#define _JNI_H_
#define OPLUS_DECIMAL_HOST_TEST 1
#include "../src/decimal_hook_core.cpp"

int main() {
    JNIEnv env;

    // Test 1: Normal / PC USB (isSuperVooc=false, level=67, estRate=0) -> MUST start decimal helper
    g_mock = MockState{};
    assert(oplus_decimal::TriggerDecimalIfNeeded(&env, &g_view_obj) == true);
    assert(g_mock.setCallbackCalled == true);
    assert(g_mock.stopCalc == false);
    assert(g_mock.lastInt == -1 && g_mock.lastDec == -1 && g_mock.estDur == 1000);
    assert(g_mock.postCalled == true);

    // Test 2: SuperVOOC (isSuperVooc=true) -> MUST NOT duplicate native SuperVOOC startup
    g_mock = MockState{};
    g_mock.isSuperVooc = true;
    assert(oplus_decimal::TriggerDecimalIfNeeded(&env, &g_view_obj) == false);
    assert(g_mock.postCalled == false);

    // Test 3: 100% Full (level=100) -> MUST NOT start decimals
    g_mock = MockState{};
    g_mock.level = 100;
    assert(oplus_decimal::TriggerDecimalIfNeeded(&env, &g_view_obj) == false);
    assert(g_mock.postCalled == false);

    // Test 4: Already running (estRate > 0) -> MUST NOT restart
    g_mock = MockState{};
    g_mock.estRate = 67.42f;
    assert(oplus_decimal::TriggerDecimalIfNeeded(&env, &g_view_obj) == false);
    assert(g_mock.postCalled == false);

    // Test 5: Null helper -> safe fail-open
    g_mock = MockState{};
    g_mock.hasHelper = false;
    assert(oplus_decimal::TriggerDecimalIfNeeded(&env, &g_view_obj) == false);

    // Test 6: Callback already queued -> does not double-post
    g_mock = MockState{};
    g_mock.hasCallbacks = true;
    assert(oplus_decimal::TriggerDecimalIfNeeded(&env, &g_view_obj) == false);
    assert(g_mock.postCalled == false);

    std::printf("ALL 6 HOST C++20 TESTS PASSED (Normal/PC USB, SuperVOOC, 100%%, AlreadyRunning, NullHelper, AlreadyQueued)\n");
    return 0;
}
