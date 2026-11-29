# Vectrabot chat handoff

Use this file to continue the previous Vectrabot session. It is outside both git repos on purpose. Do not commit it. Do not copy passwords, API keys, or the bot tool token into a new chat, a commit, memory, or this file.

Date of this handoff: 2026-11-28.

## What the user wants

Vectrabot is a cloud AI-coding workspace. Clients are pure cloud clients. Work runs inside an E2B sandbox, not on the person's PC.

- Phone app: Kotlin in `vectrabot/app`. Package stays `com.openmausbot.companion`. The owner renames it later. Flutter in `cloud-infra/apps/mobile` is only a feature reference.
- PC app must match the phone: same bots, terminal, preview, desktop takeover, settings.
- Cloud-infra is the site, API, and gateway: accounts, Razorpay, pause, and wake. One login on https://infra.xibeai.in. Gateway API is also at https://cloud-inf.xibeai.in.
- Supercharge CLI only, through ACP inside the sandbox.
- Idle pause and wake stay in the Node gateway.
- Do not put the host on port 8788. That port is the wake doorbell. The host listens on 8790 inside the sandbox.
- Never write "Maus" or "OpenMaus" in new code, UI, comments, or commits.
- Never add LICENSE files.
- Never print or commit secrets. Never change Vercel or Coolify env.
- `cloud-infra/VECTRABOT_HOSTING.md` is untracked and must never be committed.
- Leave untracked `cloud-infra/.agents/` and `skills-lock.json` alone.
- Small local commits. Push only when the user says push.
- No git tags. A `v*` tag triggers `.github/workflows/desktop.yml`.
- Keep PC and Android bot behavior identical.
- Coolify gateway redeploy is user-approved only: Dockerfile, base directory `/apps/gateway`, Redeploy without cache.
- Do not switch the product to `@e2b/desktop` `Sandbox.create()`.
- Do not shut the laptop down.
- Do not start another Coolify redeploy, template rebuild, sandbox recreate, or git push unless the user asks.

## Repos

- Product: `/mnt/main-ssd/home-data/codes/supercharge/vectrabot`
  Remote: https://github.com/supercharge-cli/vectrabot
  Go module: `vectra.dev/sandbox-host` under `vectrabot/backend`
- Cloud: `/mnt/main-ssd/home-data/codes/supercharge/cloud-infra`
  Remote: https://github.com/supercharge-cli/cloud-infra.git
- Git identity comes from the existing repo config.

## E2B account

Correct E2B account is `admin@superchargeai.in`, team Anish's Project (`anishs-project-34f4`). Do not use the iotserver24 E2B account or its template ids.

Create sandboxes by template id, not by a short alias.

Sold sizes and Anish's Project template ids:

- 2c: `diljnuuwzgantt0rcxnn`
- 4c: `40fipp0lkda0llck7a8l`
- 8c: `e9audeqyndp3nl2pq72z`
- 16c: `zaz2e9qaa8inkpoa6rf3`
- Base alias `supercharge-full-sandbox` = `x94hl27wiqwv7rr3duiv`

Preview public URL form: `https://{port}-{sandboxId}.e2b.app`

The app test login email is `iotserver24@gmail.com`. The password was given in chat on 2026-11-27. Do not store it or repeat it. After sandbox or host changes, recreate the test workspace: `POST /api/auth/login`, Bearer, `DELETE` the current instance, `POST /api/instances`. The account has one free workspace.

Last live test workspace:

- Instance: `TDAj_xUhz9`
- Sandbox: `ithlozy0d8hh2bxdgo004`
- Status when last checked: running

Deleted earlier: `E2YyB_hxhc` / `izvlwfqwd3hw790envgcc`, and before that `RJK0RKEhVD`.

## What is already shipped vs local only

Last pushed product commit mentioned before the later local work: vectrabot `1dd9b07` (desktop turn, type, takeover). Cloud-infra `4c77a4a` forces desktop handoff even if another viewer holds it. Later web commits `c180c27` (drop site chat UI) and the gateway pin `6ef1a9f` were pushed. An earlier Coolify redeploy the user said was running was the previous pin (`c709742` / cloud-infra `e8d1f00`), not `6ef1a9f`.

Host source changes after that push, including per-bot desktops and `vectra-bot`, are local and were not deployed. The running VM will not do the latest host behavior until a user-approved gateway redeploy, and each bot picks it up the next time its agent starts.

Installed clients at the end of the chat:

- PC RPM: `vectrabot-1.0.12-1.x86_64`. The user must quit and relaunch the PC app to load a new build. Package query name is lowercase `vectrabot`. Unsigned install: `pkexec rpm -Uvh --nosignature --replacepkgs ABSOLUTE_PATH`.
- Phone: `1.5.10` debug APK installed on emulator `emulator-5556` and `MainActivity` was started.
- APK path: `vectrabot/app/app/build/outputs/apk/debug/app-debug.apk`
- Launch: `adb -s emulator-5556 shell am start -n com.openmausbot.companion/.MainActivity`
- AVD name: `VectraPhone`. adb often dies; restart adb and wait for boot.
- Tauri `frontendDist` is `../../frontend`, so the RPM embeds that folder at build time. A 0.29s Rust rebuild does not re-embed frontend if cargo considers assets unchanged. A version bump that recompiles does. Do not start `npm run build:rpm` in the same step as version-file edits.
- Version files: desktop `package.json`, both version fields in `package-lock`, `Cargo.toml`, `tauri.conf.json`, and the `vectrabot` package in `Cargo.lock`. Phone `appVersionName` in `app/app/build.gradle.kts`.

## Chat UI that is in 1.0.12 / 1.5.10

The user rejected showing tool names, thinking, to-dos, and file-change cards. Status is only the bot face pulsing plus `{bot name} is working`. Do not say "Working · Ns" and do not narrate the tool name.

- PC `frontend/app.js`: `renderChat` skips kinds `tool`, `thought`, `todo`, `changes`. `upsertMessage` must also drop those kinds while a turn is running, or live tool cards still appear. That was the bug.
- Images appear only when they are part of the assistant message (markdown or shot path). Do not mount every private `desktop_observe` image through `turnShotNodes`.
- Shot row: up to 3 previews, 168×112, one line. Extras become a dark `+N` tile. Click opens a black fullscreen viewer with close, count, horizontal scroll-snap, previous/next, arrow keys, Escape, and a thumbnail strip.
- Phone `BotsChat.kt`: same kind filter. `ShotFan` is stacked/rotated cards plus "N images". Tap opens a full-screen `Dialog` with horizontal scroll, arrows, and a thumbnail strip. `WorkingRow` is the face pulse plus "{name} is working".
- Share a screenshot only when the bot chooses to put it in the reply, or the user asked to see the screen.

## Per-bot desktops (the last request)

The user rejected sharing Chief's desktop. Verbatim intent: each bot has a different desktop screen so bots do not disturb each other, and each screen must actually work.

Implemented in host source, tested with `go test` on `TestE2BAgentEnvPointsAtDesktopController|TestSandbox`, not deployed.

`vectrabot/backend/botrun.go` `ensureBotDesktop`:

- Start `/opt/vectra/browser-runtime/start.sh` (or `VECTRABOT_DESKTOP_START`) with `SUPERAGENT_DESKTOP_BOT_ID` set to that bot only if the script exists.
- `releaseDeadDisplay` runs only for owner `main`. It was releasing display `:99` when other bots started.
- Main bot: display `:99`, Chrome CDP 9222, VNC 5900, noVNC 6080. Image sidecar is `127.0.0.1:9223` in the live image. CLI `desktop_observe` defaults to 9224 if `SUPERAGENT_BROWSER_SIDECAR_PORT` is unset. Only the main bot may swap 9223/9224 when its port is down.
- Other bots: runtime `/tmp/supercharge-browser/bots/{id}`, slot 1–300 written to a `slot` file, display `99+slot`, CDP `12000+slot`, VNC `10000+slot`, noVNC `11000+slot`, sidecar `13000+slot`, separate browser profile and handoff JSON.
- If a non-main slot file is missing, slot is `1 + sum(owner runes) % 300`. A non-main bot must never fall back onto 9223 or 9224.
- `e2bAgentEnv(botID)` sets `DISPLAY`, `XAUTHORITY`, `DBUS_SESSION_BUS_ADDRESS`, `SUPERAGENT_BROWSER_SIDECAR_PORT`, and `VECTRA_BROWSER_OWNER` from that desktop.
- `clipboard_test.go` expects `e2bAgentEnv("bad bot!")` to end with `VECTRA_BROWSER_OWNER=badbot`.

`sandbox/browser-runtime/start.sh` already has this slot design. The host env wiring is what was restored after the rejected shared-desktop attempt.

Known gap still in source: `sandboxBrief()` in `vectrabot/backend/sandbox_id.go` still tells every bot to type with `DISPLAY=:99 xdotool`. That is Chief's display. A non-main bot needs its own `DISPLAY` value. The brief does say the bot has its own desktop and must not use another bot's display, and must not put a screenshot in chat unless the person asked or the bot is showing a result they asked for.

Desktop control facts from live tests on the old host:

- `desktop_action` body uses `action`, not `type`.
- Stale frame returns 409. Header `x-vectra-browser-owner`.
- `desktop_action` type often inserts only `^M`. Real typing that worked: `DISPLAY=:99 xdotool type --delay 12 -- 'text' && DISPLAY=:99 xdotool key Return`. That typed `echo vectra-live-check` and the terminal printed `vectra-live-check`.
- The workspace model was `vectra-pollinations`. It did not reliably read an attached JPEG even when the line was visible on the screenshot.
- Screenshot download: `GET {host}/v1/chat-images/{id}` with the host session bearer.
- Site handoff steal is in cloud-infra `4c77a4a` and in the clients. Takeover must force the desktop even if another viewer holds it.
- Phone stays portrait. Rotate only the desktop picture, not the whole app. On-screen keyboard exists because the device keyboard would not open.

## Creating bots

`vectra_bot` inside the Supercharge CLI always fails because it needs a persistent Supercharge conversation. Chief must use local HTTP.

Host writes an executable `vectra-bot` next to the tool token at startup (`installVectraBot` in `bot_tool.go`, called from `main.go`). Commands:

- `vectra-bot list`
- `vectra-bot create "Name" "instructions"`

Only Chief creates bots. `botIntro` tells Chief this. Do not print the token. New threads get `botIntro`. Already-primed threads do not.

Live test created bot Browser, id `bot_1f876e634340574f`, on thread `thr_357f9e8ccf55b6a2` of Chief. First call failed because `/home/user/.vectrabot/bot-tool-token` did not exist. A request with an empty tool header creates the file and returns unauthorized. A second POST with the token created the bot. Do not recreate or print that token. `/tmp/vb-host.json` and `/tmp/vb-cloud-prefs.xml` were deleted after the test.

## Product rules already decided

- Chief is the main bot and can create specialist bots.
- Chat runs in always-approve. No Default / Plan / Ask switcher in the composer.
- Sign-in is one panel. If the account has exactly one workspace, open it. Do not show a workspace picker.
- Sign-in must survive app updates on phone and PC.
- Local transcript should open fast. Do not wait on the sandbox for history every time.
- AI preview links must use the `.e2b.app` form above.
- Plugins from the old app are still wanted in this app.
- Website is payment, sandbox create, auth, and API. Dashboard must not open agent chat. Marketplace and chat API routes were not deleted.
- File listing, download, and AI image sharing stay.
- User signs into the emulator app themselves.

## How to continue

1. Read this file.
2. If the user says deploy or push, commit the local host desktop work in small commits, pin the new vectrabot SHA in the gateway Dockerfile, push, then Coolify redeploy from `/apps/gateway` without cache. Then restart each bot runtime (new thread or runtime replace) and prove a non-main bot gets its own display, sidecar, and a working `desktop_observe`. Before that, fix the `DISPLAY=:99` sentence in `sandboxBrief` so it uses that bot's display.
3. If the user does not say deploy, leave the live VM on the old host. Do not recreate `TDAj_xUhz9` unless they ask.
4. Do not print the E2B API key, the test password, or the bot tool token.
