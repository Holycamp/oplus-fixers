#pragma once

#ifndef OPLUS_DECIMAL_HOST_TEST
#include <jni.h>
#endif

namespace oplus_decimal {

// Entry point called strictly inside com.android.systemui after Zygote specialization.
bool InstallSystemUiHooks(JNIEnv* env);

// Core decimal trigger logic (exact equivalent of ChargeLevelAndLogoView.updateChargeAnim
// Dalvik offsets 003f..0069 when !isSuperVooc && level < 100).
// Exposed for host C++ unit testing.
bool TriggerDecimalIfNeeded(JNIEnv* env, jobject view_this);

}  // namespace oplus_decimal
