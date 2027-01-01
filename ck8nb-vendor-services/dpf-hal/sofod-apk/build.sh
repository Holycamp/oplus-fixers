#!/bin/bash
# Builds sofod.apk with the Android SDK that ships on GitHub's ubuntu runners (no gradle needed).
set -euo pipefail
cd "$(dirname "$0")"
SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:?set ANDROID_HOME}}"
BT=$(ls -d "$SDK"/build-tools/* | sort -V | tail -1)
AJ="$SDK/platforms/android-34/android.jar"
[ -f "$AJ" ] || AJ=$(ls -d "$SDK"/platforms/android-*/android.jar | sort -V | tail -1)
echo "build-tools: $BT  android.jar: $AJ"
rm -rf build out && mkdir -p build/classes build/dex out
"$BT/aapt2" compile --dir res -o build/res.zip
"$BT/aapt2" link -o build/base.apk -I "$AJ" --manifest AndroidManifest.xml \
    --min-sdk-version 31 --target-sdk-version 34 build/res.zip
javac --release 8 -cp "$AJ" -d build/classes $(find src -name '*.java')
"$BT/d8" --release --min-api 31 --lib "$AJ" --output build/dex $(find build/classes -name '*.class')
(cd build/dex && zip -q -j ../base.apk classes.dex)
"$BT/zipalign" -f 4 build/base.apk build/aligned.apk
keytool -genkeypair -keystore build/ks.jks -storepass ck8nb123 -keypass ck8nb123 -alias k \
    -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=ck8nb" >/dev/null 2>&1
"$BT/apksigner" sign --ks build/ks.jks --ks-pass pass:ck8nb123 --key-pass pass:ck8nb123 \
    --out out/sofod.apk build/aligned.apk
ls -l out/sofod.apk
