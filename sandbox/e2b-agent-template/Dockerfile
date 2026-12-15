# syntax=docker/dockerfile:1
# Supercharge interactive agent template for Vectra Cloud / E2B.
# Build context: sandbox/e2b-agent-template (binaries staged by prepare-e2b-agent-assets.sh).
FROM ubuntu:24.04

ENV DEBIAN_FRONTEND=noninteractive
ENV PLAYWRIGHT_BROWSERS_PATH=/opt/ms-playwright

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates openssl curl git git-lfs jq openssh-client libsqlite3-0 \
    python3 python3-venv build-essential xz-utils tar ripgrep fd-find fzf tree \
    tmux lsof psmisc unzip zip wget rsync procps less sudo acl util-linux \
    fonts-liberation libasound2t64 libatk-bridge2.0-0t64 libatk1.0-0t64 \
    libcups2t64 libdbus-1-3 libdrm2 libgbm1 libgtk-3-0t64 libnspr4 libnss3 \
    libx11-xcb1 libxcomposite1 libxdamage1 libxrandr2 xdg-utils \
    xvfb x11vnc novnc websockify xauth x11-utils x11-xserver-utils \
    xfce4-session xfwm4 xfdesktop4 xfce4-panel xfce4-settings xfce4-terminal thunar \
    dbus-x11 xdotool wmctrl xclip libgtk-3-bin python3-pil python3-xlib \
    fonts-noto-core fonts-noto-cjk fonts-noto-color-emoji \
    && rm -rf /var/lib/apt/lists/*
RUN ln -sf /usr/bin/fdfind /usr/local/bin/fd

RUN curl -fsSL https://cli.github.com/packages/githubcli-archive-keyring.gpg \
      -o /usr/share/keyrings/githubcli-archive-keyring.gpg \
    && chmod go+r /usr/share/keyrings/githubcli-archive-keyring.gpg \
    && echo "deb [arch=$(dpkg --print-architecture) signed-by=/usr/share/keyrings/githubcli-archive-keyring.gpg] https://cli.github.com/packages stable main" \
      > /etc/apt/sources.list.d/github-cli.list \
    && apt-get update && apt-get install -y --no-install-recommends gh \
    && rm -rf /var/lib/apt/lists/*

RUN curl -fsSL https://deb.nodesource.com/setup_20.x | bash - \
    && apt-get update && apt-get install -y --no-install-recommends nodejs \
    && rm -rf /var/lib/apt/lists/*
RUN corepack enable && corepack prepare pnpm@latest --activate
RUN curl -fsSL https://bun.sh/install | BUN_INSTALL=/usr/local bash
RUN curl -LsSf https://astral.sh/uv/install.sh | env UV_INSTALL_DIR=/usr/local/bin sh

COPY browser-runtime /opt/vectra/browser-runtime
RUN npm install --omit=dev --prefix /opt/vectra/browser-runtime \
    && npx --prefix /opt/vectra/browser-runtime playwright install chromium \
    && chmod +x /opt/vectra/browser-runtime/start.sh

RUN set -e; \
    if ! id -u user >/dev/null 2>&1; then \
      if getent passwd 1000 >/dev/null 2>&1; then \
        existing="$(getent passwd 1000 | cut -d: -f1)"; \
        [ "$existing" = user ] || usermod -l user -d /home/user -m "$existing" || true; \
      else \
        useradd -m -u 1000 -s /bin/bash user; \
      fi; \
    fi; \
    mkdir -p /home/user/workspace /home/user/.cache /home/user/.supercharge/browser-profile /home/user/.supercharge/state; \
    cp -a /root/.cache/. /home/user/.cache/ 2>/dev/null || true; \
    chown -R user:$(id -gn user) /home/user

# Public installer places the latest CLI on PATH. The daemon is the matching
# release asset; the installer script only ships the terminal binary.
ARG SUPERCHARGE_VERSION=1.4.81
RUN curl -fsSL https://www.superchargeai.in/install.sh | \
      env SUPERCHARGE_BIN_DIR=/usr/local/bin SUPERCHARGE_NO_MODIFY_PATH=1 \
      SUPERCHARGE_VERSION=${SUPERCHARGE_VERSION} HOME=/root bash \
    && curl -fsSL --retry 5 -o /usr/local/bin/supercharge-superagent-server \
      "https://github.com/supercharge-cli/supercharge-releases/releases/download/v${SUPERCHARGE_VERSION}/supercharge-superagent-server-linux-x86_64" \
    && chmod +x /usr/local/bin/supercharge /usr/local/bin/supercharge-superagent-server \
    && ln -sfn /usr/local/bin/supercharge /usr/local/bin/sc
RUN mkdir -p /tmp/vectra-chat
COPY vectra-chat/Cargo.toml vectra-chat/Cargo.lock /tmp/vectra-chat/
COPY vectra-chat/src /tmp/vectra-chat/src
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends pkg-config libsqlite3-dev; \
    RUSTUP_HOME=/tmp/rustup CARGO_HOME=/tmp/cargo \
      sh -c 'curl --proto =https --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal --default-toolchain 1.94.0'; \
    PATH=/tmp/cargo/bin:$PATH CARGO_HOME=/tmp/cargo RUSTUP_HOME=/tmp/rustup \
      cargo build --locked --release --manifest-path /tmp/vectra-chat/Cargo.toml; \
    install -m 0755 /tmp/vectra-chat/target/release/vectra-chat /usr/local/bin/vectra-chat; \
    /usr/local/bin/vectra-chat --version; \
    for profile in /root/.profile /root/.bashrc /root/.bash_profile /root/.zshenv; do \
      if [ -f "$profile" ]; then sed -i '\|/tmp/cargo/env|d' "$profile"; fi; \
    done; \
    rm -rf /tmp/vectra-chat /tmp/cargo /tmp/rustup; \
    apt-get purge -y --auto-remove pkg-config libsqlite3-dev; \
    rm -rf /var/lib/apt/lists/*
COPY wake-http /opt/vectra/wake-http
COPY entrypoint.sh /opt/vectra/entrypoint.sh
# Isolated Plugin API: pinned Node 22 runtime (>=22.16), the root-only
# controller, and checksum-verified server/bridge bundles. The sudoers entry
# allows the sandbox user to run exactly this controller as root and nothing else.
COPY plugin-api /opt/vectra/plugin-api
RUN arch="$(dpkg --print-architecture)" \
    && case "$arch" in amd64) node_arch=x64;; arm64) node_arch=arm64;; *) exit 1;; esac \
    && curl -fsSL --retry 5 -o /tmp/node.tar.xz \
      "https://nodejs.org/dist/v22.20.0/node-v22.20.0-linux-${node_arch}.tar.xz" \
    && mkdir -p /opt/vectra/plugin-api/node \
    && tar -xJf /tmp/node.tar.xz -C /opt/vectra/plugin-api/node --strip-components=1 \
    && rm -f /tmp/node.tar.xz \
    && printf '%s\n' \
      'user ALL=(root) NOPASSWD: /opt/vectra/plugin-api/node/bin/node /opt/vectra/plugin-api/control.mjs' \
      > /etc/sudoers.d/vectra-plugin-control \
    && chmod 0440 /etc/sudoers.d/vectra-plugin-control \
    && visudo -c
RUN chmod +x /usr/local/bin/supercharge-superagent-server /usr/local/bin/supercharge \
    /opt/vectra/entrypoint.sh /opt/vectra/wake-http/start.sh \
    /opt/vectra/wake-http/server.py \
    /opt/vectra/browser-runtime/start.sh \
    && chmod -R go-w /opt/vectra/plugin-api \
    && mkdir -p /var/lib/superagent /var/lib/superagent/plugin-control /run/vectra-plugin-bindings \
    && echo "${SUPERCHARGE_VERSION}" > /var/lib/superagent/e2b-version \
    && chown -R user:$(id -gn user) /var/lib/superagent /opt/vectra/wake-http /opt/vectra/browser-runtime /home/user \
    && chown root:root /var/lib/superagent/plugin-control /opt/vectra/plugin-api \
    && chmod -R go-w /var/lib/superagent/plugin-control /opt/vectra/plugin-api \
    && chmod 0711 /var/lib/superagent/plugin-control \
    && chmod 0711 /run/vectra-plugin-bindings \
    && chown root:root /run/vectra-plugin-bindings

USER user
WORKDIR /home/user
ENV PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
ENV SUPERAGENT_BIND=0.0.0.0:8790
ENV SUPERAGENT_DAEMON_WORKDIR=/home/user/workspace
ENV SUPERAGENT_SHARE_WORKSPACE_ROOT=/home/user/workspace
ENV SUPERAGENT_MEDIA_ROOT=/home/user/workspace/.superagent-media
ENV SUPERAGENT_MEMORY_STATE=/home/user/.supercharge/state/memory.json
ENV SUPERAGENT_SESSION_STATE=/home/user/.supercharge/state/sessions.json
ENV SUPERAGENT_BOT_STATE=/home/user/.supercharge/state/bots.json
ENV SUPERAGENT_BOT_QUEUE_STATE=/home/user/.supercharge/state/bot-queue.json
ENV SUPERAGENT_BOT_MAINTENANCE_STATE=/home/user/.supercharge/state/bot-maintenance
ENV SUPERAGENT_JOB_STATE=/home/user/.supercharge/state/jobs.json
ENV SUPERAGENT_SCHEDULE_STATE=/home/user/.supercharge/state/schedules.json
ENV SUPERAGENT_CONTROL_STATE=/home/user/.supercharge/state/controls.json
ENV SUPERAGENT_GATEWAY_STATE=/home/user/.supercharge/state/gateway-state.json
ENV SUPERAGENT_E2B_SESSION_STATE=/home/user/.supercharge/state/e2b-sessions.json
ENV SUPERAGENT_E2B_WORKSPACE_ROOT=/home/user/workspace
ENV SUPERCHARGE_E2B_IMAGE_VERSION=${SUPERCHARGE_VERSION}
ENV SUPERCHARGE_RUNTIME_MODE=e2b
ENV SUPERAGENT_AGENT_BINARY=/usr/local/bin/supercharge
ENV SUPERAGENT_DAEMON_COMMAND=/usr/local/bin/supercharge-superagent-server
ENV SUPERAGENT_PROVIDER=pollinations
ENV SUPERAGENT_MODEL=kimi-code
ENV SUPERAGENT_PROVIDER_BASE_URL=https://gen.pollinations.ai/v1
ENV SUPERAGENT_PROVIDER_FORMAT=openai
ENV SUPERAGENT_PROVIDER_API_KEY_ENV=POLLINATIONS_API_KEY
ENV SUPERAGENT_PROVIDER_CONFIG_PATH=/home/user/.supercharge/provider-config.toml
ENV SUPERAGENT_WAKE_PORT=8788
ENV SUPERAGENT_BROWSER_CONTROL_ENABLED=true
ENV SUPERCHARGE_RUNTIME_MODE=e2b
ENV SUPERAGENT_BROWSER_SIDECAR_PORT=9223
ENV SUPERAGENT_BROWSER_PROFILE_DIR=/home/user/.supercharge/browser-profile
ENV DISPLAY=:99
ENV XAUTHORITY=/tmp/supercharge-browser/Xauthority
ENV DBUS_SESSION_BUS_ADDRESS=unix:path=/tmp/supercharge-browser/bus
ENV SUPERCHARGE_DESKTOP_PROTOCOL=1

EXPOSE 8788 8790 9223 5900 6080
ENTRYPOINT ["/opt/vectra/entrypoint.sh"]
