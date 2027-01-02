/*
 * CK8nB Motion Assist + Adaptive Tone + Shake-to-Launch Pure-C Sensor HAL 1.0 Wrapper (v2.4)
 *
 * Wraps stock /vendor/lib64/hw/sensors.mt6893.real.so via standard C HMI
 * (struct sensors_module_t) with zero C++/HIDL/VNDK ABI coupling.
 * Builds on free GitHub Actions ubuntu-latest using Android NDK clang.
 *
 * Exposes ColorOS 17 virtual sensors:
 *   - 33171091 (0x01fa2693) oplus.sensor.car_scene  (on-change,  Motion Assist)
 *   - 33171092 (0x01fa2694) oplus.sensor.car_motion (continuous, Motion Assist)
 *   - 33171001 (0x01fa2639) oplus.sensor.cct        (on-change,  Adaptive Tone)
 */

#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <math.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#ifdef __ANDROID__
#include <android/log.h>
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO,  "CK8nB_SensorsWrap", __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, "CK8nB_SensorsWrap", __VA_ARGS__)
#else
#define LOGI(...) do {} while (0)
#define LOGE(...) do {} while (0)
#endif

/* ---- Standard Android libhardware/sensors.h C ABI (LP64 / aarch64) ---- */

#define HARDWARE_MODULE_TAG         0x48574D54 /* 'HWMT' */
#define HARDWARE_DEVICE_TAG         0x48574454 /* 'HWDT' */
#define SENSORS_HARDWARE_MODULE_ID  "sensors"

#define SENSOR_TYPE_META_DATA       0
#define SENSOR_TYPE_ACCELEROMETER   1
#define SENSOR_TYPE_GYROSCOPE       4
#define SENSOR_TYPE_LIGHT           5
#define META_DATA_FLUSH_COMPLETE    1

#define SENSOR_FLAG_WAKE_UP         (1U << 0)
#define SENSOR_FLAG_CONTINUOUS_MODE (0U << 1)
#define SENSOR_FLAG_ON_CHANGE_MODE  (1U << 1)

/* ColorOS 17 virtual sensor types (decoded from oplus-services.jar & OplusGestureUI.apk) */
#define SENSOR_TYPE_CAR_SCENE       33171091 /* 0x01fa2693 */
#define SENSOR_TYPE_CAR_MOTION      33171092 /* 0x01fa2694 */
#define SENSOR_TYPE_CCT             33171001 /* 0x01fa2639 */
#define SENSOR_TYPE_SHAKING         33171085 /* 0x01fa268d */

#define REAL_SENSORS_SO_PATH        "/vendor/lib64/hw/sensors.mt6893.real.so"

struct hw_module_t;
struct hw_module_methods_t;
struct hw_device_t;

typedef struct hw_module_methods_t {
    int (*open)(const struct hw_module_t* module, const char* id,
                struct hw_device_t** device);
} hw_module_methods_t;

typedef struct hw_module_t {
    uint32_t tag;
    uint16_t module_api_version;
    uint16_t hal_api_version;
    const char* id;
    const char* name;
    const char* author;
    struct hw_module_methods_t* methods;
    void* dso;
    uint64_t reserved[32 - 7];
} hw_module_t;

typedef struct hw_device_t {
    uint32_t tag;
    uint32_t version;
    struct hw_module_t* module;
    uint64_t reserved[12];
    int (*close)(struct hw_device_t* device);
} hw_device_t;

typedef struct sensor_t {
    const char* name;
    const char* vendor;
    int version;
    int handle;
    int type;
    float maxRange;
    float resolution;
    float power;
    int32_t minDelay;
    uint32_t fifoReservedEventCount;
    uint32_t fifoMaxEventCount;
    const char* stringType;
    const char* requiredPermission;
#ifdef __LP64__
    int64_t maxDelay;
    uint64_t flags;
#else
    int32_t maxDelay;
    uint32_t flags;
#endif
    void* reserved[2];
} sensor_t;

typedef struct sensors_event_t {
    int32_t version;
    int32_t sensor;
    int32_t type;
    int32_t reserved0;
    int64_t timestamp;
    union {
        float data[16];
        struct {
            int32_t what;
            int32_t sensor;
        } meta_data;
    };
    uint32_t flags;
    uint32_t reserved1[3];
} sensors_event_t;

struct sensors_direct_mem_t;
struct sensors_direct_cfg_t;

typedef struct sensors_module_t {
    struct hw_module_t common;
    int (*get_sensors_list)(struct sensors_module_t* module,
                            struct sensor_t const** list);
    int (*set_operation_mode)(unsigned int mode);
} sensors_module_t;

typedef struct sensors_poll_device_1 {
    struct hw_device_t common;
    int (*activate)(struct sensors_poll_device_1* dev, int sensor_handle, int enabled);
    int (*setDelay)(struct sensors_poll_device_1* dev, int sensor_handle, int64_t sampling_period_ns);
    int (*poll)(struct sensors_poll_device_1* dev, sensors_event_t* data, int count);
    int (*batch)(struct sensors_poll_device_1* dev, int sensor_handle, int flags,
                 int64_t sampling_period_ns, int64_t max_report_latency_ns);
    int (*flush)(struct sensors_poll_device_1* dev, int sensor_handle);
    int (*inject_sensor_data)(struct sensors_poll_device_1* dev, const sensors_event_t* data);
    int (*register_direct_channel)(struct sensors_poll_device_1* dev,
                                   const struct sensors_direct_mem_t* mem, int channel_handle);
    int (*config_direct_report)(struct sensors_poll_device_1* dev, int sensor_handle,
                                int channel_handle, const struct sensors_direct_cfg_t* config);
    void (*reserved_procs[5])(void);
} sensors_poll_device_1_t;

#if defined(__LP64__)
_Static_assert(sizeof(struct sensors_module_t) == 264, "sensors_module_t must be 264 bytes on LP64");
_Static_assert(sizeof(struct sensor_t) == 104,         "sensor_t must be 104 bytes on LP64");
_Static_assert(sizeof(struct sensors_event_t) == 104,  "sensors_event_t must be 104 bytes on LP64");
#endif

/* ---- Wrapper State ---- */

static pthread_once_t g_load_once = PTHREAD_ONCE_INIT;
static void* g_real_dso = NULL;
static struct sensors_module_t* g_real_hmi = NULL;

static pthread_mutex_t g_lock = PTHREAD_MUTEX_INITIALIZER;
static struct sensor_t* g_merged_list = NULL;
static int g_merged_count = 0;

static int g_accel_handle = -1;
static int g_gyro_handle = -1;
static int g_light_handle = -1;

static int g_car_scene_handle  = 0x7F01;
static int g_car_motion_handle = 0x7F02;
static int g_cct_handle        = 0x7F03;
static int g_shaking_handle    = 0x7F04;

typedef struct wrapper_poll_device {
    sensors_poll_device_1_t dev;
    sensors_poll_device_1_t* real_dev;

    /* Framework activation state for underlying hardware sensors */
    bool fw_accel_active;
    bool fw_gyro_active;
    bool fw_light_active;

    /* Lock-free fast-path flag: true iff any virtual sensor/flush is active */
    atomic_bool any_virtual_active;

    /* Virtual sensor activation state */
    bool car_scene_active;
    bool car_motion_active;
    bool cct_active;
    bool shaking_active;

    bool pending_scene_emit;
    bool pending_cct_emit;
    int pending_flush_scene;
    int pending_flush_motion;
    int pending_flush_cct;
    int pending_flush_shaking;

    /* AntiDizzy filter state */
    bool grav_init;
    float gx, gy, gz;
    float filt_x, filt_y;
    float gyro_x, gyro_y, gyro_z;
    int64_t last_motion_ns;
    int64_t motion_period_ns;

    /* Adaptive Tone virtual CCT filter state */
    bool lux_init;
    float filt_lux;
    float last_emitted_cct;
    float last_emitted_lux;
    int64_t last_cct_ns;

    /* Shake-to-Launch (33171085) double-chop accelerometer state */
    bool s_grav_init;
    float s_gx, s_gy, s_gz;
    bool shake_in_peak;
    int shake_peak_count;
    int64_t shake_last_peak_ns;
    int64_t shake_last_fire_ns;
} wrapper_poll_device_t;

static int64_t now_boottime_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_BOOTTIME, &ts);
    return (int64_t)ts.tv_sec * 1000000000LL + (int64_t)ts.tv_nsec;
}

/*
 * Map ambient lux (from stk33562_l) to a smooth, natural Kelvin CCT estimate:
 *   <= 10 lux   (dark room)       -> 3500 K (warm)
 *   10..80 lux  (dim indoor)      -> 3500..4600 K
 *   80..500 lux (bright indoor)   -> 4600..5800 K
 *   500..3000   (daylight/window) -> 5800..6800 K
 *   > 3000 lux  (outdoor sun)     -> 7000 K (cool/neutral daylight)
 */
static float lux_to_cct(float lux) {
    if (lux < 0.0f) lux = 0.0f;
    if (lux <= 10.0f) return 3500.0f;
    if (lux <= 80.0f) {
        float t = logf(lux / 10.0f) / logf(8.0f);
        return 3500.0f + t * 1100.0f;
    }
    if (lux <= 500.0f) {
        float t = logf(lux / 80.0f) / logf(6.25f);
        return 4600.0f + t * 1200.0f;
    }
    if (lux <= 3000.0f) {
        float t = logf(lux / 500.0f) / logf(6.0f);
        return 5800.0f + t * 1000.0f;
    }
    return 7000.0f;
}

static void load_real_module(void) {
    g_real_dso = dlopen(REAL_SENSORS_SO_PATH, RTLD_NOW);
    if (!g_real_dso) {
        LOGE("dlopen(%s) failed: %s", REAL_SENSORS_SO_PATH, dlerror());
        return;
    }
    g_real_hmi = (struct sensors_module_t*)dlsym(g_real_dso, "HMI");
    if (!g_real_hmi) {
        LOGE("dlsym(HMI) failed: %s", dlerror());
        return;
    }
    LOGI("Loaded real sensors HAL: %s (%s) api=0x%x",
         g_real_hmi->common.name ? g_real_hmi->common.name : "?",
         g_real_hmi->common.author ? g_real_hmi->common.author : "?",
         g_real_hmi->common.module_api_version);
}

static bool ensure_real_loaded(void) {
    pthread_once(&g_load_once, load_real_module);
    return g_real_hmi != NULL;
}

/* ---- Module Callbacks ---- */

static int wrap_get_sensors_list(struct sensors_module_t* module,
                                 struct sensor_t const** list) {
    (void)module;
    if (!ensure_real_loaded() || !g_real_hmi->get_sensors_list) {
        *list = NULL;
        return 0;
    }

    pthread_mutex_lock(&g_lock);
    if (g_merged_list != NULL) {
        *list = g_merged_list;
        int n = g_merged_count;
        pthread_mutex_unlock(&g_lock);
        return n;
    }

    const struct sensor_t* real_list = NULL;
    int real_count = g_real_hmi->get_sensors_list(g_real_hmi, &real_list);
    if (real_count <= 0 || !real_list) {
        pthread_mutex_unlock(&g_lock);
        *list = real_list;
        return real_count;
    }

    int max_handle = 0;
    for (int i = 0; i < real_count; i++) {
        if (real_list[i].handle > max_handle) {
            max_handle = real_list[i].handle;
        }
        if (real_list[i].type == SENSOR_TYPE_ACCELEROMETER && g_accel_handle < 0) {
            g_accel_handle = real_list[i].handle;
        }
        if (real_list[i].type == SENSOR_TYPE_GYROSCOPE && g_gyro_handle < 0) {
            g_gyro_handle = real_list[i].handle;
        }
        if (real_list[i].type == SENSOR_TYPE_LIGHT && g_light_handle < 0) {
            g_light_handle = real_list[i].handle;
        }
    }

    g_car_scene_handle  = (max_handle < 0x7000) ? (max_handle + 100) : (max_handle + 1);
    g_car_motion_handle = g_car_scene_handle + 1;
    g_cct_handle        = g_car_motion_handle + 1;
    g_shaking_handle    = g_cct_handle + 1;

    g_merged_list = (struct sensor_t*)calloc((size_t)(real_count + 4), sizeof(struct sensor_t));
    if (!g_merged_list) {
        pthread_mutex_unlock(&g_lock);
        *list = real_list;
        return real_count;
    }

    memcpy(g_merged_list, real_list, (size_t)real_count * sizeof(struct sensor_t));

    /* Virtual Sensor 1: OPLUS Car Scene (33171091) */
    struct sensor_t* s_scene = &g_merged_list[real_count];
    s_scene->name               = "OPLUS Car Scene (CK8nB)";
    s_scene->vendor             = "OPLUS";
    s_scene->version            = 1;
    s_scene->handle             = g_car_scene_handle;
    s_scene->type               = SENSOR_TYPE_CAR_SCENE;
    s_scene->maxRange           = 10.0f;
    s_scene->resolution         = 1.0f;
    s_scene->power              = 0.1f;
    s_scene->minDelay           = 0;
    s_scene->maxDelay           = 0;
    s_scene->stringType         = "oplus.sensor.car_scene";
    s_scene->requiredPermission = "";
    s_scene->flags              = SENSOR_FLAG_ON_CHANGE_MODE;

    /* Virtual Sensor 2: OPLUS Car Motion (33171092) */
    struct sensor_t* s_motion = &g_merged_list[real_count + 1];
    s_motion->name               = "OPLUS Car Motion (CK8nB)";
    s_motion->vendor             = "OPLUS";
    s_motion->version            = 1;
    s_motion->handle             = g_car_motion_handle;
    s_motion->type               = SENSOR_TYPE_CAR_MOTION;
    s_motion->maxRange           = 100.0f;
    s_motion->resolution         = 0.01f;
    s_motion->power              = 0.5f;
    s_motion->minDelay           = 20000;   /* 50 Hz */
    s_motion->maxDelay           = 200000;  /* 5 Hz */
    s_motion->stringType         = "oplus.sensor.car_motion";
    s_motion->requiredPermission = "";
    s_motion->flags              = SENSOR_FLAG_CONTINUOUS_MODE;

    /* Virtual Sensor 3: OPLUS Ambient CCT (33171001) for Adaptive Tone */
    struct sensor_t* s_cct = &g_merged_list[real_count + 2];
    s_cct->name               = "OPLUS Ambient CCT (CK8nB)";
    s_cct->vendor             = "OPLUS";
    s_cct->version            = 1;
    s_cct->handle             = g_cct_handle;
    s_cct->type               = SENSOR_TYPE_CCT;
    s_cct->maxRange           = 20000.0f;
    s_cct->resolution         = 1.0f;
    s_cct->power              = 0.1f;
    s_cct->minDelay           = 0;
    s_cct->maxDelay           = 0;
    s_cct->stringType         = "oplus.sensor.cct";
    s_cct->requiredPermission = "";
    s_cct->flags              = SENSOR_FLAG_ON_CHANGE_MODE;

    /* Virtual Sensor 4: OPLUS Shaking (33171085) for Shake to Launch */
    struct sensor_t* s_shake = &g_merged_list[real_count + 3];
    s_shake->name               = "OPLUS Shaking (CK8nB)";
    s_shake->vendor             = "OPLUS";
    s_shake->version            = 1;
    s_shake->handle             = g_shaking_handle;
    s_shake->type               = SENSOR_TYPE_SHAKING;
    s_shake->maxRange           = 10.0f;
    s_shake->resolution         = 1.0f;
    s_shake->power              = 0.2f;
    s_shake->minDelay           = 0;
    s_shake->maxDelay           = 0;
    s_shake->stringType         = "oplus.sensor.shaking";
    s_shake->requiredPermission = "";
    s_shake->flags              = SENSOR_FLAG_ON_CHANGE_MODE | SENSOR_FLAG_WAKE_UP;

    g_merged_count = real_count + 4;
    LOGI("Merged sensors: real=%d + 4 virtual (scene=%d, motion=%d, cct=%d, shaking=%d; accel=%d, gyro=%d, light=%d)",
         real_count, g_car_scene_handle, g_car_motion_handle, g_cct_handle, g_shaking_handle,
         g_accel_handle, g_gyro_handle, g_light_handle);

    *list = g_merged_list;
    int n = g_merged_count;
    pthread_mutex_unlock(&g_lock);
    return n;
}

static int wrap_set_operation_mode(unsigned int mode) {
    if (!ensure_real_loaded()) return -ENOSYS;
    if (g_real_hmi->set_operation_mode) {
        return g_real_hmi->set_operation_mode(mode);
    }
    return 0;
}

/* ---- Device Callbacks ---- */

static inline void update_virtual_active_locked(wrapper_poll_device_t* w) {
    bool active = w->car_scene_active || w->car_motion_active || w->cct_active ||
                  w->shaking_active || w->pending_scene_emit || w->pending_cct_emit ||
                  w->pending_flush_scene > 0 || w->pending_flush_motion > 0 ||
                  w->pending_flush_cct > 0 || w->pending_flush_shaking > 0;
    atomic_store_explicit(&w->any_virtual_active, active, memory_order_release);
}

static void sync_hw_sensors_locked(wrapper_poll_device_t* w) {
    update_virtual_active_locked(w);
    if (!w->real_dev || !w->real_dev->activate) return;
    bool need_imu = w->car_scene_active || w->car_motion_active;
    bool need_accel = need_imu || w->shaking_active;

    if (g_accel_handle >= 0) {
        bool want = w->fw_accel_active || need_accel;
        if (want && need_accel && !w->fw_accel_active && w->real_dev->batch) {
            w->real_dev->batch(w->real_dev, g_accel_handle, 0, 20000000LL, 0);
        }
        w->real_dev->activate(w->real_dev, g_accel_handle, want ? 1 : 0);
    }
    if (g_gyro_handle >= 0) {
        bool want = w->fw_gyro_active || need_imu;
        if (want && need_imu && !w->fw_gyro_active && w->real_dev->batch) {
            w->real_dev->batch(w->real_dev, g_gyro_handle, 0, 20000000LL, 0);
        }
        w->real_dev->activate(w->real_dev, g_gyro_handle, want ? 1 : 0);
    }
    if (g_light_handle >= 0) {
        bool want = w->fw_light_active || w->cct_active;
        if (want && w->cct_active && !w->fw_light_active && w->real_dev->batch) {
            w->real_dev->batch(w->real_dev, g_light_handle, 0, 200000000LL, 0);
        }
        w->real_dev->activate(w->real_dev, g_light_handle, want ? 1 : 0);
    }
}

static int wrap_activate(sensors_poll_device_1_t* dev, int sensor_handle, int enabled) {
    wrapper_poll_device_t* w = (wrapper_poll_device_t*)dev;
    pthread_mutex_lock(&g_lock);

    if (sensor_handle == g_car_scene_handle) {
        w->car_scene_active = (enabled != 0);
        if (w->car_scene_active) {
            w->pending_scene_emit = true;
        }
        sync_hw_sensors_locked(w);
        LOGI("activate(car_scene=%d) -> %d", sensor_handle, enabled);
        pthread_mutex_unlock(&g_lock);
        return 0;
    }

    if (sensor_handle == g_car_motion_handle) {
        w->car_motion_active = (enabled != 0);
        if (w->car_motion_active) {
            w->grav_init = false;
            w->filt_x = 0.0f;
            w->filt_y = 0.0f;
            w->last_motion_ns = 0;
        }
        sync_hw_sensors_locked(w);
        LOGI("activate(car_motion=%d) -> %d", sensor_handle, enabled);
        pthread_mutex_unlock(&g_lock);
        return 0;
    }

    if (sensor_handle == g_cct_handle) {
        w->cct_active = (enabled != 0);
        if (w->cct_active) {
            w->pending_cct_emit = true;
            w->last_cct_ns = 0;
        }
        sync_hw_sensors_locked(w);
        LOGI("activate(cct=%d) -> %d", sensor_handle, enabled);
        pthread_mutex_unlock(&g_lock);
        return 0;
    }

    if (sensor_handle == g_shaking_handle) {
        w->shaking_active = (enabled != 0);
        if (w->shaking_active) {
            w->s_grav_init = false;
            w->shake_in_peak = false;
            w->shake_peak_count = 0;
            w->shake_last_peak_ns = 0;
        }
        sync_hw_sensors_locked(w);
        LOGI("activate(shaking=%d) -> %d", sensor_handle, enabled);
        pthread_mutex_unlock(&g_lock);
        return 0;
    }

    if (sensor_handle == g_accel_handle) {
        w->fw_accel_active = (enabled != 0);
        if (!enabled && (w->car_scene_active || w->car_motion_active || w->shaking_active)) {
            pthread_mutex_unlock(&g_lock);
            return 0;
        }
    } else if (sensor_handle == g_gyro_handle) {
        w->fw_gyro_active = (enabled != 0);
        if (!enabled && (w->car_scene_active || w->car_motion_active)) {
            pthread_mutex_unlock(&g_lock);
            return 0;
        }
    } else if (sensor_handle == g_light_handle) {
        w->fw_light_active = (enabled != 0);
        if (!enabled && w->cct_active) {
            pthread_mutex_unlock(&g_lock);
            return 0;
        }
    }

    pthread_mutex_unlock(&g_lock);
    return w->real_dev->activate(w->real_dev, sensor_handle, enabled);
}

static int wrap_setDelay(sensors_poll_device_1_t* dev, int sensor_handle, int64_t ns) {
    wrapper_poll_device_t* w = (wrapper_poll_device_t*)dev;
    if (sensor_handle == g_car_scene_handle || sensor_handle == g_cct_handle || sensor_handle == g_shaking_handle) return 0;
    if (sensor_handle == g_car_motion_handle) {
        pthread_mutex_lock(&g_lock);
        w->motion_period_ns = (ns < 18000000LL) ? 18000000LL : ns;
        pthread_mutex_unlock(&g_lock);
        return 0;
    }
    if (w->real_dev->setDelay) {
        return w->real_dev->setDelay(w->real_dev, sensor_handle, ns);
    }
    return 0;
}

static int wrap_batch(sensors_poll_device_1_t* dev, int sensor_handle, int flags,
                      int64_t sampling_period_ns, int64_t max_report_latency_ns) {
    wrapper_poll_device_t* w = (wrapper_poll_device_t*)dev;
    if (sensor_handle == g_car_scene_handle || sensor_handle == g_cct_handle || sensor_handle == g_shaking_handle) return 0;
    if (sensor_handle == g_car_motion_handle) {
        pthread_mutex_lock(&g_lock);
        w->motion_period_ns = (sampling_period_ns < 18000000LL) ? 18000000LL : sampling_period_ns;
        pthread_mutex_unlock(&g_lock);
        return 0;
    }
    if (w->real_dev->batch) {
        return w->real_dev->batch(w->real_dev, sensor_handle, flags,
                                  sampling_period_ns, max_report_latency_ns);
    }
    return 0;
}

static int wrap_flush(sensors_poll_device_1_t* dev, int sensor_handle) {
    wrapper_poll_device_t* w = (wrapper_poll_device_t*)dev;
    if (sensor_handle == g_car_scene_handle) {
        pthread_mutex_lock(&g_lock);
        w->pending_flush_scene++;
        update_virtual_active_locked(w);
        pthread_mutex_unlock(&g_lock);
        return 0;
    }
    if (sensor_handle == g_car_motion_handle) {
        pthread_mutex_lock(&g_lock);
        w->pending_flush_motion++;
        update_virtual_active_locked(w);
        pthread_mutex_unlock(&g_lock);
        return 0;
    }
    if (sensor_handle == g_cct_handle) {
        pthread_mutex_lock(&g_lock);
        w->pending_flush_cct++;
        update_virtual_active_locked(w);
        pthread_mutex_unlock(&g_lock);
        return 0;
    }
    if (sensor_handle == g_shaking_handle) {
        pthread_mutex_lock(&g_lock);
        w->pending_flush_shaking++;
        update_virtual_active_locked(w);
        pthread_mutex_unlock(&g_lock);
        return 0;
    }
    if (w->real_dev->flush) {
        return w->real_dev->flush(w->real_dev, sensor_handle);
    }
    return -EINVAL;
}

static int wrap_inject_sensor_data(sensors_poll_device_1_t* dev, const sensors_event_t* data) {
    wrapper_poll_device_t* w = (wrapper_poll_device_t*)dev;
    if (w->real_dev->inject_sensor_data) {
        return w->real_dev->inject_sensor_data(w->real_dev, data);
    }
    return -EINVAL;
}

static int wrap_register_direct_channel(sensors_poll_device_1_t* dev,
                                        const struct sensors_direct_mem_t* mem,
                                        int channel_handle) {
    wrapper_poll_device_t* w = (wrapper_poll_device_t*)dev;
    if (w->real_dev->register_direct_channel) {
        return w->real_dev->register_direct_channel(w->real_dev, mem, channel_handle);
    }
    return -EINVAL;
}

static int wrap_config_direct_report(sensors_poll_device_1_t* dev, int sensor_handle,
                                     int channel_handle,
                                     const struct sensors_direct_cfg_t* config) {
    wrapper_poll_device_t* w = (wrapper_poll_device_t*)dev;
    if (sensor_handle == g_car_scene_handle ||
        sensor_handle == g_car_motion_handle ||
        sensor_handle == g_cct_handle ||
        sensor_handle == g_shaking_handle) {
        return -EINVAL;
    }
    if (w->real_dev->config_direct_report) {
        return w->real_dev->config_direct_report(w->real_dev, sensor_handle, channel_handle, config);
    }
    return -EINVAL;
}

static void emit_flush_event(sensors_event_t* ev, int handle) {
    memset(ev, 0, sizeof(*ev));
    ev->version          = (int32_t)sizeof(sensors_event_t);
    ev->sensor           = 0;
    ev->type             = SENSOR_TYPE_META_DATA;
    ev->timestamp        = now_boottime_ns();
    ev->meta_data.what   = META_DATA_FLUSH_COMPLETE;
    ev->meta_data.sensor = handle;
}

static int wrap_poll(sensors_poll_device_1_t* dev, sensors_event_t* data, int count) {
    wrapper_poll_device_t* w = (wrapper_poll_device_t*)dev;
    if (count <= 0 || !data) return -EINVAL;

    /* Lock-free check before poll (avoid reserving tail slots when inactive) AND after poll
     * (so activation/flush occurring while blocked in real_dev->poll is handled immediately). */
    bool inactive_before = !atomic_load_explicit(&w->any_virtual_active, memory_order_acquire);
    int reserve = inactive_before ? 0 : ((count >= 8) ? 4 : ((count >= 6) ? 3 : ((count >= 4) ? 2 : 0)));
    int n = w->real_dev->poll(w->real_dev, data, count - reserve);
    if (n < 0) return n;
    if (!atomic_load_explicit(&w->any_virtual_active, memory_order_acquire)) {
        return n;
    }

    pthread_mutex_lock(&g_lock);

    bool active = w->car_scene_active || w->car_motion_active || w->cct_active ||
                  w->shaking_active || w->pending_scene_emit || w->pending_cct_emit ||
                  w->pending_flush_scene > 0 || w->pending_flush_motion > 0 ||
                  w->pending_flush_cct > 0 || w->pending_flush_shaking > 0;
    if (!active) {
        pthread_mutex_unlock(&g_lock);
        return n;
    }

    /* Track real LIGHT reading only when virtual CCT sensor needs it */
    bool have_light = false;
    int64_t light_ts = 0;
    if (w->cct_active || w->pending_cct_emit) {
        for (int i = 0; i < n; i++) {
            if (data[i].type == SENSOR_TYPE_LIGHT) {
                float raw_lux = data[i].data[0];
                if (raw_lux < 0.0f) raw_lux = 0.0f;
                if (!w->lux_init) {
                    w->filt_lux = raw_lux;
                    w->lux_init = true;
                } else {
                    w->filt_lux = 0.70f * w->filt_lux + 0.30f * raw_lux;
                }
                light_ts = data[i].timestamp;
                have_light = true;
            }
        }
    }

    int out = n;

    /* 1. Flush-complete metadata events if requested */
    while (w->pending_flush_scene > 0 && out < count) {
        emit_flush_event(&data[out++], g_car_scene_handle);
        w->pending_flush_scene--;
    }
    while (w->pending_flush_motion > 0 && out < count) {
        emit_flush_event(&data[out++], g_car_motion_handle);
        w->pending_flush_motion--;
    }
    while (w->pending_flush_cct > 0 && out < count) {
        emit_flush_event(&data[out++], g_cct_handle);
        w->pending_flush_cct--;
    }
    while (w->pending_flush_shaking > 0 && out < count) {
        emit_flush_event(&data[out++], g_shaking_handle);
        w->pending_flush_shaking--;
    }

    /* 2. Emit CAR_SCENE (33171091) immediately on activation */
    if (w->pending_scene_emit && out < count) {
        sensors_event_t* ev = &data[out++];
        memset(ev, 0, sizeof(*ev));
        ev->version   = (int32_t)sizeof(sensors_event_t);
        ev->sensor    = g_car_scene_handle;
        ev->type      = SENSOR_TYPE_CAR_SCENE;
        ev->timestamp = now_boottime_ns();
        ev->data[0]   = 0.0f;
        ev->data[1]   = 1.0f; /* int scene state: 1 = active in-vehicle */
        w->pending_scene_emit = false;
    }

    /* 3. Emit virtual CCT (33171001) for Adaptive Tone from real LIGHT events */
    if (w->cct_active && (have_light || (w->pending_cct_emit && w->lux_init)) && out < count) {
        int64_t ts = (light_ts > 0) ? light_ts : now_boottime_ns();
        float lux = w->filt_lux;
        float cct = lux_to_cct(lux);
        bool rate_ok = (w->last_cct_ns == 0) || ((ts - w->last_cct_ns) >= 250000000LL);
        bool changed = w->pending_cct_emit ||
                       (fabsf(cct - w->last_emitted_cct) >= 35.0f) ||
                       (fabsf(lux - w->last_emitted_lux) >= 10.0f);

        if (w->pending_cct_emit || (rate_ok && changed)) {
            sensors_event_t* ev = &data[out++];
            memset(ev, 0, sizeof(*ev));
            ev->version   = (int32_t)sizeof(sensors_event_t);
            ev->sensor    = g_cct_handle;
            ev->type      = SENSOR_TYPE_CCT;
            ev->timestamp = ts;
            ev->data[0]   = cct;      /* Ambient CCT in Kelvin (> 0) */
            ev->data[7]   = 0.3127f;  /* CIE x fallback */
            ev->data[8]   = 0.3290f;  /* CIE y fallback */
            ev->data[9]   = lux;      /* Ambient lux (>= 0) */
            ev->data[10]  = 1.0f;     /* Confidence: valid (not proximity-blocked) */
            w->last_emitted_cct = cct;
            w->last_emitted_lux = lux;
            w->last_cct_ns      = ts;
            w->pending_cct_emit = false;
        }
    }

    /* 4. Feed real accel/gyro events into AntiDizzy filter */
    bool have_accel = false;
    float last_ax = 0.0f, last_ay = 0.0f, last_az = 9.81f;
    int64_t last_ts = 0;

    if (w->car_motion_active) {
        for (int i = 0; i < n; i++) {
            if (data[i].type == SENSOR_TYPE_GYROSCOPE) {
                w->gyro_x = data[i].data[0];
                w->gyro_y = data[i].data[1];
                w->gyro_z = data[i].data[2];
            } else if (data[i].type == SENSOR_TYPE_ACCELEROMETER) {
                last_ax = data[i].data[0];
                last_ay = data[i].data[1];
                last_az = data[i].data[2];
                last_ts = data[i].timestamp;
                have_accel = true;

                if (!w->grav_init) {
                    w->gx = last_ax;
                    w->gy = last_ay;
                    w->gz = last_az;
                    w->grav_init = true;
                } else {
                    const float alpha = 0.90f;
                    w->gx = alpha * w->gx + (1.0f - alpha) * last_ax;
                    w->gy = alpha * w->gy + (1.0f - alpha) * last_ay;
                    w->gz = alpha * w->gz + (1.0f - alpha) * last_az;
                }
            }
        }
    }

    /* 5. Emit CAR_MOTION (33171092) at requested cadence */
    if (w->car_motion_active && have_accel && out < count) {
        int64_t ts = (last_ts > 0) ? last_ts : now_boottime_ns();
        int64_t min_gap = (w->motion_period_ns > 0) ? w->motion_period_ns : 18000000LL;
        if (w->last_motion_ns == 0 || (ts - w->last_motion_ns) >= min_gap) {
            float raw_x = (last_ax - w->gx) + 0.35f * w->gyro_z;
            float raw_y = (last_ay - w->gy) + 0.35f * w->gyro_x;
            w->filt_x = 0.80f * w->filt_x + 0.20f * raw_x;
            w->filt_y = 0.80f * w->filt_y + 0.20f * raw_y;

            sensors_event_t* ev = &data[out++];
            memset(ev, 0, sizeof(*ev));
            ev->version   = (int32_t)sizeof(sensors_event_t);
            ev->sensor    = g_car_motion_handle;
            ev->type      = SENSOR_TYPE_CAR_MOTION;
            ev->timestamp = ts;
            ev->data[0]   = 0.0f;
            ev->data[1]   = raw_x;
            ev->data[2]   = raw_y;
            ev->data[3]   = 1.0f;      /* status = valid */
            ev->data[4]   = w->filt_x;
            ev->data[5]   = w->filt_y;
            ev->data[6]   = 0.0f;
            ev->data[7]   = 0.0f;
            ev->data[8]   = last_ax;
            ev->data[9]   = last_ay;
            ev->data[10]  = last_az;
            w->last_motion_ns = ts;
        }
    }

    /* 6. Double-chop / double-shake detector for SHAKING (33171085) */
    if (w->shaking_active && out < count) {
        for (int i = 0; i < n && out < count; i++) {
            if (data[i].type != SENSOR_TYPE_ACCELEROMETER) continue;
            float ax = data[i].data[0];
            float ay = data[i].data[1];
            float az = data[i].data[2];
            int64_t ts = (data[i].timestamp > 0) ? data[i].timestamp : now_boottime_ns();

            if (!w->s_grav_init) {
                w->s_gx = ax; w->s_gy = ay; w->s_gz = az;
                w->s_grav_init = true;
                continue;
            }
            const float alpha = 0.85f;
            w->s_gx = alpha * w->s_gx + (1.0f - alpha) * ax;
            w->s_gy = alpha * w->s_gy + (1.0f - alpha) * ay;
            w->s_gz = alpha * w->s_gz + (1.0f - alpha) * az;

            float lx = ax - w->s_gx;
            float ly = ay - w->s_gy;
            float lz = az - w->s_gz;
            float lin = sqrtf(lx * lx + ly * ly + lz * lz);

            /* True 2-shake (double-chop) detector:
             * A single shake produces accel+decel peaks within <250 ms; requiring a >=260 ms
             * inter-chop refractory gap (up to 750 ms) with >=22.0 m/s^2 threshold ensures
             * 1 shake NEVER triggers, while 2 distinct chops fire reliably with 1.8 s cooldown. */
            if (!w->shake_in_peak && lin >= 22.0f) {
                w->shake_in_peak = true;
                if (w->shake_last_fire_ns == 0 || (ts - w->shake_last_fire_ns) >= 1800000000LL) {
                    if (w->shake_peak_count == 0 || (ts - w->shake_last_peak_ns) > 750000000LL) {
                        w->shake_peak_count = 1;
                        w->shake_last_peak_ns = ts;
                    } else if ((ts - w->shake_last_peak_ns) >= 260000000LL) {
                        w->shake_peak_count++;
                        w->shake_last_peak_ns = ts;
                    }
                    if (w->shake_peak_count >= 2) {
                        sensors_event_t* ev = &data[out++];
                        memset(ev, 0, sizeof(*ev));
                        ev->version   = (int32_t)sizeof(sensors_event_t);
                        ev->sensor    = g_shaking_handle;
                        ev->type      = SENSOR_TYPE_SHAKING;
                        ev->timestamp = ts;
                        ev->data[0]   = 1.0f;
                        ev->data[1]   = 1.0f;
                        w->shake_last_fire_ns = ts;
                        w->shake_peak_count   = 0;
                        LOGI("ShakeQuickLaunch (33171085) fired (double-chop lin=%.1f)", lin);
                    }
                }
            } else if (w->shake_in_peak && lin < 9.0f) {
                w->shake_in_peak = false;
            }
        }
    }

    update_virtual_active_locked(w);
    pthread_mutex_unlock(&g_lock);
    return out;
}

static int wrap_close(struct hw_device_t* device) {
    wrapper_poll_device_t* w = (wrapper_poll_device_t*)device;
    int rc = 0;
    if (w->real_dev && w->real_dev->common.close) {
        rc = w->real_dev->common.close(&w->real_dev->common);
    }
    free(w);
    return rc;
}

static int wrap_open(const struct hw_module_t* module, const char* id,
                     struct hw_device_t** device) {
    if (!ensure_real_loaded() || !g_real_hmi->common.methods || !g_real_hmi->common.methods->open) {
        return -ENOSYS;
    }

    struct hw_device_t* real_hw_dev = NULL;
    int rc = g_real_hmi->common.methods->open(&g_real_hmi->common, id, &real_hw_dev);
    if (rc != 0 || !real_hw_dev) {
        LOGE("real open(%s) failed: %d", id ? id : "null", rc);
        return rc;
    }

    wrapper_poll_device_t* w = (wrapper_poll_device_t*)calloc(1, sizeof(wrapper_poll_device_t));
    if (!w) {
        if (real_hw_dev->close) real_hw_dev->close(real_hw_dev);
        return -ENOMEM;
    }
    atomic_init(&w->any_virtual_active, false);

    w->real_dev = (sensors_poll_device_1_t*)real_hw_dev;
    w->motion_period_ns = 20000000LL; /* 50 Hz default */

    w->dev.common.tag     = HARDWARE_DEVICE_TAG;
    w->dev.common.version = real_hw_dev->version;
    w->dev.common.module  = (struct hw_module_t*)module;
    w->dev.common.close   = wrap_close;

    w->dev.activate                = wrap_activate;
    w->dev.setDelay                = wrap_setDelay;
    w->dev.poll                    = wrap_poll;
    w->dev.batch                   = wrap_batch;
    w->dev.flush                   = wrap_flush;
    w->dev.inject_sensor_data      = wrap_inject_sensor_data;
    w->dev.register_direct_channel = wrap_register_direct_channel;
    w->dev.config_direct_report    = wrap_config_direct_report;

    *device = &w->dev.common;
    LOGI("Opened wrapped sensors device v2.4 (version=0x%x)", real_hw_dev->version);
    return 0;
}

static struct hw_module_methods_t g_module_methods = {
    .open = wrap_open,
};

struct sensors_module_t HAL_MODULE_INFO_SYM __attribute__((visibility("default"))) = {
    .common = {
        .tag                = HARDWARE_MODULE_TAG,
        .module_api_version = 1,
        .hal_api_version    = 0,
        .id                 = SENSORS_HARDWARE_MODULE_ID,
        .name               = "CK8nB Motion Assist + Adaptive Tone Sensors Wrapper",
        .author             = "Holycamp / CK8nB ColorOS 17 Port",
        .methods            = &g_module_methods,
        .dso                = NULL,
        .reserved           = {0},
    },
    .get_sensors_list   = wrap_get_sensors_list,
    .set_operation_mode = wrap_set_operation_mode,
};
