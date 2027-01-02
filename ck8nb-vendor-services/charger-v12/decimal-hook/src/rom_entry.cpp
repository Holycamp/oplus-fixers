#include "decimal_hook_core.h"

#include <android/log.h>
#include <dlfcn.h>
#include <dobby.h>
#include <fcntl.h>
#include <jni.h>
#include <unistd.h>

#include <atomic>
#include <cstring>

#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, "OplusDecimalHook", __VA_ARGS__)
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN, "OplusDecimalHook", __VA_ARGS__)

namespace {

using SelinuxSetContextFn = int (*)(uid_t, int, const char*, const char*);
using GetCreatedJavaVmsFn = jint (*)(JavaVM**, jsize, jsize*);

void* g_selinux_target = nullptr;
SelinuxSetContextFn g_orig_selinux_setcontext = nullptr;
std::atomic<bool> g_installed_in_child{false};

bool IsZygoteProcess() {
    int fd = open("/proc/self/cmdline", O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    char buf[512] = {0};
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n <= 0) return false;
    // cmdline arguments are NUL-separated; scan all tokens for "--zygote"
    ssize_t pos = 0;
    while (pos < n) {
        const char* tok = buf + pos;
        if (std::strcmp(tok, "--zygote") == 0) {
            return true;
        }
        pos += static_cast<ssize_t>(std::strlen(tok)) + 1;
    }
    return false;
}

int HookedSelinuxAndroidSetContext(uid_t uid, int is_system_server,
                                   const char* seinfo, const char* pkgname) {
    // Always execute real SELinux domain transition first
    int rc = g_orig_selinux_setcontext
                 ? g_orig_selinux_setcontext(uid, is_system_server, seinfo, pkgname)
                 : -1;

    // Unhook immediately in every forked child so unrelated processes have zero overhead
    if (g_selinux_target) {
        DobbyDestroy(g_selinux_target);
        g_selinux_target = nullptr;
    }

    // Strict process filter: ONLY com.android.systemui
    if (is_system_server != 0 || pkgname == nullptr ||
        std::strcmp(pkgname, "com.android.systemui") != 0) {
        return rc;
    }

    if (g_installed_in_child.exchange(true)) {
        return rc;
    }

    auto get_vms = reinterpret_cast<GetCreatedJavaVmsFn>(
        dlsym(RTLD_DEFAULT, "JNI_GetCreatedJavaVMs"));
    if (!get_vms) {
        LOGW("JNI_GetCreatedJavaVMs not found in com.android.systemui");
        return rc;
    }

    JavaVM* vm = nullptr;
    jsize count = 0;
    if (get_vms(&vm, 1, &count) != JNI_OK || count < 1 || !vm) {
        LOGW("No JavaVM available in com.android.systemui");
        return rc;
    }

    JNIEnv* env = nullptr;
    if (vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) != JNI_OK || !env) {
        LOGW("JavaVM::GetEnv failed in com.android.systemui");
        return rc;
    }

    oplus_decimal::InstallSystemUiHooks(env);
    return rc;
}

__attribute__((constructor))
void OplusDecimalRomInit() {
    // Emergency kill-switch without reflashing
    if (access("/data/local/tmp/disable_oplus_decimal_hook", F_OK) == 0) {
        return;
    }
    // Immediate no-op for CLI app_process64 invocations (am, pm, cmd, uiautomator)
    if (!IsZygoteProcess()) {
        return;
    }
    void* sym = dlsym(RTLD_DEFAULT, "selinux_android_setcontext");
    if (!sym) {
        LOGW("selinux_android_setcontext not found; running unmodified");
        return;
    }
    void* orig = nullptr;
    if (DobbyHook(sym, reinterpret_cast<void*>(HookedSelinuxAndroidSetContext), &orig) != 0 || !orig) {
        LOGW("Failed to hook selinux_android_setcontext; running unmodified");
        return;
    }
    g_selinux_target = sym;
    g_orig_selinux_setcontext = reinterpret_cast<SelinuxSetContextFn>(orig);
    LOGI("Armed Zygote64 DT_NEEDED SystemUI-only specialization hook");
}

}  // namespace
