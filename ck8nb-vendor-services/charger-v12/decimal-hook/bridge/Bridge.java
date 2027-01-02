package oplus.decimal.bridge;

import java.lang.reflect.Method;

/**
 * Minimal in-memory LSPlant trampoline compiled into a ~1 KB DEX byte array
 * embedded inside liboplus_decimal_hook.so (loaded via InMemoryDexClassLoader).
 * Zero APKs or JARs on disk. All logic is fail-open inside try/catch.
 */
public final class Bridge {
    public static volatile Method origAppOnCreate;
    public static volatile Method origUpdateChargeAnim;

    public static native void nativeOnAppCreated(Object app);
    public static native void nativeAfterUpdateChargeAnim(Object viewThis);

    public Object hookAppOnCreate(Object[] args) throws Throwable {
        Object ret = origAppOnCreate.invoke(args[0], args[1]);
        try {
            nativeOnAppCreated(args[1]);
        } catch (Throwable ignored) {
        }
        return ret;
    }

    public Object hookUpdateChargeAnim(Object[] args) throws Throwable {
        Object ret = origUpdateChargeAnim.invoke(args[0], args[1]);
        try {
            nativeAfterUpdateChargeAnim(args[0]);
        } catch (Throwable ignored) {
        }
        return ret;
    }
}
