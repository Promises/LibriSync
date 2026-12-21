# Multi-stage Dockerfile for LibriSync React Native + Rust build
# Force AMD64 platform for better compatibility with Android NDK
FROM --platform=linux/amd64 ubuntu:22.04 as builder

# Prevent interactive prompts during package installation
ENV DEBIAN_FRONTEND=noninteractive
ENV TZ=UTC

# Install system dependencies
RUN apt-get update && apt-get install -y \
    curl \
    wget \
    git \
    unzip \
    build-essential \
    pkg-config \
    libssl-dev \
    python3 \
    python3-pip \
    openjdk-17-jdk \
    && rm -rf /var/lib/apt/lists/*

# Set Java environment variables
ENV JAVA_HOME=/usr/lib/jvm/java-17-openjdk-amd64
ENV PATH=$PATH:$JAVA_HOME/bin

# Install Node.js 20.x
RUN curl -fsSL https://deb.nodesource.com/setup_20.x | bash - \
    && apt-get install -y nodejs \
    && rm -rf /var/lib/apt/lists/*

# Install Rust
ENV RUSTUP_HOME=/usr/local/rustup
ENV CARGO_HOME=/usr/local/cargo
ENV PATH=/usr/local/cargo/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain stable \
    && chmod -R a+w /usr/local/rustup /usr/local/cargo

# Install Android SDK command line tools
ENV ANDROID_SDK_ROOT=/opt/android-sdk
ENV ANDROID_HOME=/opt/android-sdk
ENV PATH=$PATH:$ANDROID_SDK_ROOT/cmdline-tools/latest/bin:$ANDROID_SDK_ROOT/platform-tools

RUN mkdir -p $ANDROID_SDK_ROOT/cmdline-tools \
    && cd $ANDROID_SDK_ROOT/cmdline-tools \
    && wget https://dl.google.com/android/repository/commandlinetools-linux-11076708_latest.zip \
    && unzip commandlinetools-linux-*.zip \
    && rm commandlinetools-linux-*.zip \
    && mv cmdline-tools latest

# Accept Android SDK licenses and install required packages
RUN yes | $ANDROID_SDK_ROOT/cmdline-tools/latest/bin/sdkmanager --licenses --sdk_root=$ANDROID_SDK_ROOT || true
RUN $ANDROID_SDK_ROOT/cmdline-tools/latest/bin/sdkmanager --sdk_root=$ANDROID_SDK_ROOT --verbose \
    "platform-tools" \
    "platforms;android-34" \
    "build-tools;34.0.0" \
    "ndk;29.0.14206865" \
    "cmake;3.22.1" || (cat /root/.android/logs/*.log && exit 1)

# Set NDK environment variable
ENV ANDROID_NDK_HOME=$ANDROID_SDK_ROOT/ndk/29.0.14206865
ENV ANDROID_NDK_ROOT=$ANDROID_SDK_ROOT/ndk/29.0.14206865
ENV PATH=$PATH:$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin

# Install Rust Android targets
RUN rustup target add \
    aarch64-linux-android \
    armv7-linux-androideabi \
    i686-linux-android \
    x86_64-linux-android

# Build arguments for git clone
ARG GIT_REPO
ARG GIT_BRANCH=main
ARG BUILD_TYPE=debug

# Build argument for app version (extracted from git tag in CI/CD)
ARG APP_VERSION=""

# Build arguments for signing (optional, only used for release builds)
ARG KEYSTORE_FILE=""
ARG KEYSTORE_PASSWORD=""
ARG KEY_ALIAS=""
ARG KEY_PASSWORD=""

# Create working directory
WORKDIR /app

# Clone the repository instead of copying local files
# This ensures the build is reproducible and doesn't depend on local files/credentials
RUN if [ -n "$GIT_REPO" ]; then \
        echo "Cloning from git: $GIT_REPO (branch: $GIT_BRANCH)"; \
        git clone --branch "$GIT_BRANCH" --depth 1 "$GIT_REPO" . && \
        echo "Git clone complete"; \
    else \
        echo "ERROR: GIT_REPO build arg is required"; \
        echo "Usage: docker build --build-arg GIT_REPO=<repo-url> --build-arg GIT_BRANCH=<branch> ."; \
        exit 1; \
    fi

# Install Node.js dependencies
RUN npm ci

# Set APP_VERSION, GITHUB_RELEASE and ENABLE_SERVER_MODE as environment variables
# (read by app.config.js). Connected mode is on unless ENABLE_SERVER_MODE=false.
ARG APP_VERSION
ARG GITHUB_RELEASE=""
ARG ENABLE_SERVER_MODE=""
ENV APP_VERSION=${APP_VERSION}
ENV GITHUB_RELEASE=${GITHUB_RELEASE}
ENV ENABLE_SERVER_MODE=${ENABLE_SERVER_MODE}

# Save FFmpeg-Kit AAR before Expo prebuild wipes it
RUN if [ -f android/app/libs/ffmpeg-kit.aar ]; then \
        cp android/app/libs/ffmpeg-kit.aar /tmp/ffmpeg-kit.aar && \
        echo "Saved ffmpeg-kit.aar ($(du -h /tmp/ffmpeg-kit.aar | cut -f1))"; \
    fi

# Generate native Android project with Expo prebuild
# This creates the android directory structure (will wipe existing android/)
RUN npx expo prebuild --platform android --clean

# Restore FFmpeg-Kit AAR after prebuild
RUN mkdir -p android/app/libs && \
    if [ -f /tmp/ffmpeg-kit.aar ]; then \
        cp /tmp/ffmpeg-kit.aar android/app/libs/ && \
        echo "Restored ffmpeg-kit.aar to android/app/libs/"; \
    else \
        echo "Warning: ffmpeg-kit.aar not found, build may fail"; \
    fi

# Note: Dynamic versioning is handled by plugins/withGradleVersioning.js during expo prebuild

# Build Rust libraries for Android AFTER prebuild
# This ensures .so files are copied to the generated android directory
RUN chmod +x ./scripts/build-rust-android-docker.sh \
    && ./scripts/build-rust-android-docker.sh

# Set up signing for release builds
ARG BUILD_TYPE
ARG KEYSTORE_FILE
ARG KEYSTORE_PASSWORD
ARG KEY_ALIAS
ARG KEY_PASSWORD
RUN if [ "$BUILD_TYPE" = "release" ] && [ -n "$KEYSTORE_FILE" ]; then \
        echo "Setting up release signing..."; \
        echo "$KEYSTORE_FILE" | base64 -d > android/app/librisync-release.keystore && \
        ls -lh android/app/librisync-release.keystore && \
        echo "MYAPP_UPLOAD_STORE_FILE=librisync-release.keystore" > android/keystore.properties && \
        echo "MYAPP_UPLOAD_STORE_PASSWORD=$KEYSTORE_PASSWORD" >> android/keystore.properties && \
        echo "MYAPP_UPLOAD_KEY_ALIAS=$KEY_ALIAS" >> android/keystore.properties && \
        echo "MYAPP_UPLOAD_KEY_PASSWORD=$KEY_PASSWORD" >> android/keystore.properties && \
        echo "✓ Signing configuration created"; \
    fi

# Build Android APK or AAB based on BUILD_TYPE and BUNDLE_TYPE.
# The per-ABI split build packages five APKs (the universal one ~220 MB, with the
# camera/ML Kit natives since v0.0.36) and runs out of Expo's default 2 GB Gradle heap:
# on GitHub runners :app:packageRelease failed once and hung until the 6 h job limit the
# next time. It gets 6 GB (runners have 16), a stack trace, and a 1 h limit so a stall
# fails the job instead of hanging it. The AAB build is fine at the default.
# The leading newline matters: the generated gradle.properties has none at its end, so a
# plain append glued this onto `android.enableMinifyInReleaseBuilds=true`. That lost the
# heap setting *and* turned R8 off in the GitHub APKs (v0.0.37; v0.0.38 ran out of memory).
ARG BUNDLE_TYPE=apk
RUN if [ "$BUILD_TYPE" = "release" ] && [ "$BUNDLE_TYPE" = "aab" ]; then \
        echo "Building release AAB..."; \
        cd android && ./gradlew bundleRelease; \
    elif [ "$BUILD_TYPE" = "release" ]; then \
        echo "Building release APKs (per ABI + universal)..."; \
        cd android && \
        printf '\norg.gradle.jvmargs=-Xmx6g -XX:MaxMetaspaceSize=1g\n' >> gradle.properties && \
        timeout 3600 ./gradlew assembleRelease -PabiSplits=true --stacktrace; \
    else \
        echo "Building debug APK..."; \
        cd android && ./gradlew assembleDebug; \
    fi

# Final stage - lighter image with just the build artifacts
FROM --platform=linux/amd64 ubuntu:22.04

# Install minimal runtime dependencies
RUN apt-get update && apt-get install -y \
    curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Copy build artifacts from builder (APK and/or AAB)
COPY --from=builder /app/android/app/build/outputs/ /app/build/outputs/
COPY --from=builder /app/package.json /app/

# Create a volume for output
VOLUME /output

# Command to copy build artifacts to output directory
CMD ["sh", "-c", "mkdir -p /output && find /app/build/outputs -name '*.apk' -o -name '*.aab' | while read f; do cp \"$f\" /output/; done && ls -lh /output/ && echo 'Build artifacts copied to /output/'"]
