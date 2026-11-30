FROM rust:1.94-bookworm
ENV DEBIAN_FRONTEND=noninteractive
# E2B's builder does not always inherit the base image PATH, so pin it.
ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

# Build deps from the repo Dockerfile plus common native crate needs.
RUN apt-get update && apt-get install -y --no-install-recommends \
      git curl ca-certificates pkg-config libssl-dev build-essential \
      clang cmake protobuf-compiler zstd jq unzip xz-utils \
      python3 make g++ perl nasm \
    && rm -rf /var/lib/apt/lists/*

# Native libraries pulled in by in-graph crates: libdbus-sys (via keyring ->
# dbus-secret-service), plus the X11/Wayland/GL stack for arboard,
# wl-clipboard-rs and eframe/egui in supercharge-desktop.
RUN apt-get update && apt-get install -y --no-install-recommends \
      libdbus-1-dev \
      libx11-dev libxcb1-dev libxkbcommon-dev libfontconfig1-dev \
      libwayland-dev libgl1-mesa-dev libegl1-mesa-dev \
      libgtk-3-dev libatk1.0-dev libgdk-pixbuf-2.0-dev \
      libpipewire-0.3-dev libasound2-dev \
    && rm -rf /var/lib/apt/lists/*

# supercharge-app ships a Tauri 2 shell (supercharge-app/src-tauri), so the
# template must compile webkit2gtk/libsoup apps and package them.
RUN apt-get update && apt-get install -y --no-install-recommends \
      libwebkit2gtk-4.1-dev libjavascriptcoregtk-4.1-dev libsoup-3.0-dev \
      libayatana-appindicator3-dev librsvg2-dev patchelf file desktop-file-utils \
    && rm -rf /var/lib/apt/lists/*

# rust-toolchain.toml pins 1.94.0; install it up front so a repo build does not
# stall on a rustup download.
RUN /usr/local/cargo/bin/rustup toolchain install 1.94.0 \
      --profile default \
      --component rustfmt --component clippy \
      --target x86_64-unknown-linux-gnu --target aarch64-unknown-linux-gnu
# The base image's default toolchain differs from the pin; give it the same
# components so `cargo fmt`/`clippy` work before the repo pin takes effect.
RUN /usr/local/cargo/bin/rustup component add rustfmt clippy \
 && /usr/local/cargo/bin/rustup target add aarch64-unknown-linux-gnu
# Installing the pinned toolchain leaves no default; point rustup at it so
# `rustc`/`cargo` resolve outside a repo, then the repo pin matches anyway.
RUN /usr/local/cargo/bin/rustup default 1.94.0

# Node 22 (supercharge-site is Next; supercharge-app is Vite) and bun.
RUN curl -fsSL https://deb.nodesource.com/setup_22.x | bash - \
 && apt-get install -y --no-install-recommends nodejs \
 && rm -rf /var/lib/apt/lists/*
# bun lives in a root-owned dir; install to /usr/local/bun so any user can run it.
ENV BUN_INSTALL=/usr/local/bun
RUN curl -fsSL https://bun.sh/install | bash \
 && chmod -R a+rx /usr/local/bun

# The runtime PATH does not inherit ENV, and rustup proxies need RUSTUP_HOME.
# Link the real toolchain binaries so rustc/cargo work with no env at all.
RUN TC=/usr/local/rustup/toolchains/1.94.0-x86_64-unknown-linux-gnu/bin \
 && for f in "$TC"/*; do ln -sf "$f" "/usr/local/bin/$(basename "$f")"; done
RUN ln -sf /usr/local/bun/bin/bun /usr/local/bin/bun \
 && ln -sf /usr/local/bun/bin/bunx /usr/local/bin/bunx
# Login shells get the crypto/rustup homes too.
RUN { \
      echo 'export RUSTUP_HOME=/usr/local/rustup'; \
      echo 'export CARGO_HOME=/usr/local/cargo'; \
      echo 'export BUN_INSTALL=/usr/local/bun'; \
      echo 'export PATH=/usr/local/cargo/bin:/usr/local/bun/bin:$PATH'; \
    } > /etc/profile.d/rust.sh

# rust-toolchain.toml (copied with the repo) must not trigger a rustup download;
# the pinned 1.94.0 toolchain is already installed above.

RUN rustc --version && cargo --version && rustfmt --version && cargo clippy --version \
 && node --version && bun --version && rustup target list --installed
WORKDIR /home/user
