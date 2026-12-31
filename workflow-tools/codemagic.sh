#!/bin/bash
set -euo pipefail
test "$(git rev-parse HEAD)" = "$CM_COMMIT"
test "$CM_BRANCH" = "build/idared-264-codemagic"
[[ "$CM_BUILD_ID" =~ ^[0-9a-f]{24}$ ]]
python3 -B workflow-tools/receipt.py
xcodebuild -version | grep -Fx 'Xcode 26.3'
export RUNNER_TEMP="$(mktemp -d)"
export CMAKE="$PWD/vendor/cmake/bin/cmake"
export CARGO_TARGET_DIR="$PWD/.cargo-target/host"
export IOS_CARGO_TARGET_DIR="$PWD/.cargo-target/ios"
export GITHUB_SHA="$CM_COMMIT"
unset GITHUB_RUN_ID
DEV_BUNDLE_ID=com.bookieart1.idared32bit.dev
DEV_DISPLAY_NAME='iDared Dev'
DEVELOPMENT_VERSION=2.64
ARTIFACT_SUFFIX=''
git submodule update --init --recursive
printf 'Codemagic build %s' "$CM_BUILD_ID" > "$RUNNER_TEMP/provider.txt"
if ! command -v rustup >/dev/null; then
  curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
  source "$HOME/.cargo/env"
fi

# Download CMake 3.31.6
curl -fSL --retry 3 -O "https://github.com/Kitware/CMake/releases/download/v3.31.6/cmake-3.31.6-macos-universal.tar.gz"

# Extract CMake 3.31.6
tar xzf "cmake-3.31.6-macos-universal.tar.gz" -C vendor && mv "vendor/cmake-3.31.6-macos-universal/CMake.app/Contents/" vendor/cmake

# Download LLVM 12
curl -fSL --retry 3 -O "https://github.com/llvm/llvm-project/releases/download/llvmorg-12.0.0/clang+llvm-12.0.0-x86_64-apple-darwin.tar.xz"

# Extract LLVM 12
tar -xf clang+llvm-12.0.0-x86_64-apple-darwin.tar.xz && mkdir tests/llvm && mv clang+llvm-12.0.0-x86_64-apple-darwin/* tests/llvm

# Get common iPhone OS 3.0 SDK fixtures
(cd "$CM_BUILD_DIR/tests" && curl -fSL --retry 3 https://github.com/touchHLE/common-3.0-sdk/releases/latest/download/common-3.0.sdk-macOS-universal.tar.gz | tar xzv)

# Install the x86_64 macOS Rust target
rustup target add x86_64-apple-darwin

# Verify global picker settings and legacy preference handling
swiftc -swift-version 5 iphone/iDared32bit/PickerSessionSettings.swift tests/PickerSessionSettingsTests.swift -o "$RUNNER_TEMP/picker-tests"
"$RUNNER_TEMP/picker-tests"


# Compile and run the library tests
  cargo test --locked -p touchHLE_version --lib --target x86_64-apple-darwin
  cargo test --locked --lib --target x86_64-apple-darwin -- --test-threads=1


# Verify reviewed emulator sources before archive
set -euo pipefail
git submodule status --recursive > "$RUNNER_TEMP/dependency-revisions.txt"
test -s "$RUNNER_TEMP/dependency-revisions.txt"
if grep -v '^ ' "$RUNNER_TEMP/dependency-revisions.txt"; then exit 1; fi
git diff --exit-code --ignore-submodules=none HEAD -- src iphone vendor tests Cargo.lock Cargo.toml build.rs .cargo OPTIONS_HELP.txt touchHLE_default_options.txt Config.xcconfig touchHLE.xcodeproj dev-scripts .gitmodules dylibs touchHLE_fonts Options.txt res Games
git ls-tree HEAD -- src iphone vendor tests Cargo.lock Cargo.toml build.rs .cargo OPTIONS_HELP.txt touchHLE_default_options.txt Config.xcconfig touchHLE.xcodeproj dev-scripts .gitmodules dylibs touchHLE_fonts Options.txt res Games | diff -u workflow-tools/reviewed-runtime.txt -
python3 -X utf8 workflow-tools/release-parity.py HEAD | tee "$RUNNER_TEMP/release-checks.txt"
swiftc -swift-version 5 iphone/iDared32bit/PickerSessionSettings.swift tests/PickerSessionSettingsTests.swift -o "$RUNNER_TEMP/picker-tests"
"$RUNNER_TEMP/picker-tests"


# Install the iOS Rust target
rustup target add aarch64-apple-ios

# Verify CMake version
"$CMAKE" --version


# Build the separate iDared Dev app without signing
set -euo pipefail
started_at=$(date +%s)
xcodebuild archive \
  -project iphone/iDared32bit.xcodeproj \
  -scheme "iDared 32bit" \
  -configuration Release \
  -sdk iphoneos \
  -destination "generic/platform=iOS" \
  -archivePath "$RUNNER_TEMP/iDared32bit.xcarchive" \
  PRODUCT_BUNDLE_IDENTIFIER="$DEV_BUNDLE_ID" \
  INFOPLIST_KEY_CFBundleDisplayName="$DEV_DISPLAY_NAME" \
  INFOPLIST_KEY_CFBundleName="$DEV_DISPLAY_NAME" \
  "OTHER_LDFLAGS=\$(inherited) -Wl,-sectcreate,__TEXT,__idared,$RUNNER_TEMP/provider.txt" \
  "GITHUB_SHA=$CM_COMMIT" \
  CODE_SIGNING_ALLOWED=NO \
  CODE_SIGNING_REQUIRED=NO \
  CODE_SIGN_IDENTITY="" \
  CARGO_TARGET_DIR="$IOS_CARGO_TARGET_DIR" \
  2>&1 | tee "$RUNNER_TEMP/idared-xcodebuild.log"


# Verify separate identity and package the unsigned IPA
set -euo pipefail

APP_PATH="$RUNNER_TEMP/iDared32bit.xcarchive/Products/Applications/iDared 32bit.app"
ACTUAL_BUNDLE_ID="$(plutil -extract CFBundleIdentifier raw "$APP_PATH/Info.plist")"
ACTUAL_DISPLAY_NAME="$(plutil -extract CFBundleDisplayName raw "$APP_PATH/Info.plist")"
ACTUAL_VERSION="$(plutil -extract CFBundleShortVersionString raw "$APP_PATH/Info.plist")"

test -d "$APP_PATH"
test "$ACTUAL_BUNDLE_ID" = "$DEV_BUNDLE_ID"
test "$ACTUAL_DISPLAY_NAME" = "$DEV_DISPLAY_NAME"
test "$ACTUAL_VERSION" = "$DEVELOPMENT_VERSION"
test ! -e "$APP_PATH/embedded.mobileprovision"

if codesign -dv "$APP_PATH" >/dev/null 2>&1; then
  echo "The app was unexpectedly signed."
  exit 1
fi

test ! -e build/Payload
mkdir -p build/Payload
cp -R "$APP_PATH" build/Payload/

(
  cd build
  /usr/bin/zip -qry "iDared-Dev-$DEVELOPMENT_VERSION$ARTIFACT_SUFFIX.ipa" Payload
)

test -s "build/iDared-Dev-$DEVELOPMENT_VERSION$ARTIFACT_SUFFIX.ipa"
shasum -a 256 "build/iDared-Dev-$DEVELOPMENT_VERSION$ARTIFACT_SUFFIX.ipa"


# Inspect the packaged app and compare its defaults with the reviewed revision
set -euo pipefail
git diff --exit-code HEAD -- Cargo.lock Cargo.toml src iphone touchHLE.xcodeproj touchHLE_default_options.txt .gitmodules dylibs touchHLE_fonts Options.txt res Games
python3 workflow-tools/archive-check.py "build/iDared-Dev-$DEVELOPMENT_VERSION$ARTIFACT_SUFFIX.ipa" "$GITHUB_SHA" "$CM_BUILD_ID" "$DEVELOPMENT_VERSION" | tee "$RUNNER_TEMP/archive-receipt.json"


# Preserve native crash symbol identity
set -euo pipefail
ARCHIVE="$RUNNER_TEMP/iDared32bit.xcarchive"
mkdir -p build/native-symbols
cp "$RUNNER_TEMP/dependency-revisions.txt" "$RUNNER_TEMP/archive-receipt.json" "$RUNNER_TEMP/release-checks.txt" workflow-tools/reviewed-runtime.txt workflow-tools/review264.json build/native-symbols/
cp -R "$ARCHIVE/dSYMs" build/native-symbols/
test -n "$(find build/native-symbols/dSYMs -name '*.dSYM' -print -quit)"
{
  echo "commit=$GITHUB_SHA"
  echo "provider=Codemagic build=$CM_BUILD_ID"
  dwarfdump --uuid "$ARCHIVE/Products/Applications/iDared 32bit.app/iDared 32bit"
  find build/native-symbols/dSYMs -name '*.dSYM' -exec dwarfdump --uuid {} \;
} > build/native-symbols/identity.txt
cat build/native-symbols/identity.txt
(
  cd build/native-symbols
  /usr/bin/zip -qry "../iDared-Dev-$DEVELOPMENT_VERSION$ARTIFACT_SUFFIX-native-symbols.zip" .
)
test -s "build/iDared-Dev-$DEVELOPMENT_VERSION$ARTIFACT_SUFFIX-native-symbols.zip"


python3 -B workflow-tools/receipt.py
mkdir verified
cp build/iDared-Dev-2.64.ipa build/iDared-Dev-2.64-native-symbols.zip verified/
