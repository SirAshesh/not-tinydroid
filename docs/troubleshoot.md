# Troubleshooting

This guide covers step-by-step actions to diagnose and resolve common issues when building, running, or testing apps and games on Tinydroid.

## 1. Gather Logs First

Before changing settings or reporting a bug, collect the exact error message:

1. **Check `tinydroid.log`**:
   - On Windows, open `storage\tinydroid.log` next to `tinydroid.exe` (or `%LOCALAPPDATA%\Tinydroid\tinydroid.log` if the program folder is read-only).
   - On Linux, logs are printed to standard output/error.
   - Look for `FATAL EXCEPTION`, `crash:`, `SecurityException`, `native code stopped`, or `Volley` errors near the bottom of the file.
2. **Capture live `logcat` over ADB**:
   - Launch Tinydroid with ADB enabled:
     ```text
     tinydroid.exe --adb 5555
     ```
   - Connect and clear old logs, reproduce the issue, then dump `logcat`:
     ```text
     adb connect 127.0.0.1:5555
     adb -s 127.0.0.1:5555 logcat -c
     adb -s 127.0.0.1:5555 logcat -d
     ```
3. **Run the built-in self-check (Windows)**:
   - Unpack `tinydroid-v<version>-check.zip` into the program folder and run `Check.cmd` (or `tinydroid.exe --check`).
   - Review `storage\check.txt` for failing subsystems.

---

## 2. Startup and Build Issues

### Tinydroid refuses to start or closes immediately

1. Verify you are running on a physical 64-bit Windows 10 (1803+) or Linux x86-64 host (glibc 2.35+). Tinydroid does not run inside virtual machines, WSL, or containers.
2. Make sure another instance of Tinydroid is not already running (only one instance is allowed per computer).
3. On Windows, if SmartScreen shows "Windows protected your PC", select **More info** -> **Run anyway**.
4. If Windows Defender quarantines the archive (`Trojan:Script/Wacatac.B!ml`), verify the file or build from source as described in [building.md](building.md).
5. Ensure the folder containing `tinydroid.exe` has `image/` next to it and is writable.

### `cargo build` fails on Windows (`dlltool.exe` or `gcc.exe` not found)

When building with the `stable-x86_64-pc-windows-gnu` toolchain, Cargo requires a full MinGW-w64 toolchain (`gcc.exe`, `dlltool.exe`, `windres.exe`) to compile SQLite (`tinydroid-core`) and `windows-sys`.

1. Install MinGW-w64 (for example, WinLibs `x86_64-posix-seh` extracted to `C:\mingw64`).
2. Add `C:\mingw64\bin` to your `PATH` environment variable.
3. Open a new terminal and verify:
   ```powershell
   gcc --version
   dlltool --version
   windres --version
   ```
4. Re-run the build:
   ```powershell
   cargo build --profile quick -p tinydroid
   ```

---

## 3. ADB Connection Issues

### `adb: device '127.0.0.1:5555' not found` or connection refused

1. Confirm Tinydroid was started with `--adb 5555` (or `--adb` on Linux).
2. Reconnect explicitly in the same session:
   ```text
   adb connect 127.0.0.1:5555
   adb devices -l
   ```
3. If ADB hangs or reports `cannot connect to daemon`, restart the ADB server:
   ```text
   adb kill-server
   adb start-server
   adb connect 127.0.0.1:5555
   ```
4. Always target the device explicitly when multiple entries appear:
   ```text
   adb -s 127.0.0.1:5555 shell pm list packages -3
   ```

---

## 4. microG and Google Play Games Sign-In Issues

### Sign-in dialog ("Allow to sign you in" / "ALLOW AND SHARE") repeats in an infinite loop

This happens when the Google account does not have a Google Play Games profile yet. Google returns HTTP `404` for `https://www.googleapis.com/games/v1/players/me`, and microG disables automatic profile creation (`game_allow_create_player`) by default.

1. Close the game and return to the Tinydroid home screen.
2. Open `storage/data/user/0/com.google.android.gms/shared_prefs/com.google.android.gms_preferences.xml`.
3. Add or set the following entry inside `<map>...</map>`:
   ```xml
   <boolean name="game_allow_create_player" value="true" />
   ```
4. Save the file and relaunch the game. microG will automatically register a Play Games profile and complete sign-in without repeating the prompt.

### Google sign-in WebView shows "400. That's an error." or "401 (Bad Request)"

This occurs when OAuth consent cookies (`__Host-*`, `__Secure-*`, and session cookies such as `SID`/`LSID`/`OCAK`) are sent to Chromium/WebView2 without `secure: true` or with a non-root path such as `/o/oauth2/v2`, causing `Network.setCookies` to fail with `Invalid cookie fields` or dropping cookies across the redirect to `/signin/oauth/v3/consent`.

1. Update to the latest Tinydroid build containing the WebView cookie sanitization fix (`host/src/web.rs`, `host/src/win/web.rs`, and `java/tinydroid/WebCookies.java`) and rebuild:
   ```powershell
   cargo build --profile quick -p tinydroid
   ```
2. If the app was previously closed while the broken consent page was open, delete its saved state file at `storage/data/system/state/<package-name>`.
3. Restart Tinydroid. The consent page will now load properly with working Cancel/Allow controls.

### Games prompt for Google Play Games sign-in when opened

Games that bundle the Google Play Games v2 SDK (such as Clash of Clans) invoke `GamesConnectService.signIn()` automatically at startup, even if Google login is optional for gameplay.

1. If you do not want to link a Google account to that game, press **Back** (or **Cancel**) on the sign-in/consent screen to dismiss it and continue straight into the game.
2. If closing the app during a sign-in screen left it stuck on reopen, delete `storage/data/system/state/<package-name>` before launching again.
3. For games you already authorized (such as Hill Climb Racing), leave `auth_manager_trust_google` at its default (`true`) so silent auto-sign-in continues without re-prompting on every launch.

### `androidId=0`, push notifications fail, or Firebase/online games fail to initialize

1. Open **microG Settings** from the Tinydroid home screen.
2. Open **Google device registration** and toggle **Register device** to **On**.
3. Go back, open **Cloud Messaging**, and toggle it **On**.
4. Open **Self-Check** and verify that signature spoofing and permissions are checked.
5. Relaunch the game and verify in `logcat` that `androidId=` now shows a non-zero hex value.

### `SecurityException: UID [10085] is not related to packageName [...] (seems to be com.google.android.gms)`

This indicates a mismatch in cross-Realm Binder calling PID/UID reporting between the game and microG.

1. Pull the latest repository changes and rebuild `tinydroid`:
   ```powershell
   cargo build --profile quick -p tinydroid
   ```
2. Stop the running Tinydroid process before rebuilding so the executable can be overwritten.
3. Restart `tinydroid.exe --adb 5555` and relaunch the game.

### `ClassCastException` or `BadParcelableException` right after Google Sign-In

If you modified `java/tinydroid/` sources (such as `Atm.java`, `Am.java`, `Realm.java`, `Sys.java`, or `MicroG.java`), rebuild the framework DEX so the runtime image uses your updated Java classes:

1. Ensure the Android build tools are set up (see [building.md](building.md)).
2. Run:
   ```bash
   tools/dev/java.sh
   ```
3. Restart Tinydroid.

---

## 5. App and Game Crashes, Freezes, or Blank Screens

### App stops immediately or crashes randomly

1. Test with JIT disabled to rule out an ARM64 JIT translation bug:
   ```text
   tinydroid.exe --no-jit
   ```
2. Test with memory packing disabled to rule out a page-packing issue:
   ```text
   tinydroid.exe --no-pack
   ```
3. If either flag fixes the crash, note which flag worked and include `storage/tinydroid.log` when reporting the bug.

### Blank screen or broken 3D graphics

1. Verify your GPU driver is up to date and supports OpenGL ES / Vulkan cleanly.
2. Check `tinydroid.log` for the line `gl: the graphics card draws:` to confirm hardware acceleration is active rather than software rendering.
3. If a game checks raw GPU vendor/renderer strings and refuses to render, test with:
   ```powershell
   $env:TINYDROID_GL_PASSTHROUGH_STRINGS = "1"
   .\tinydroid.exe
   ```
4. If the game is a split APK (`.xapk` / `.apks` / `.apkm`), reinstall it through Aurora Store or by dropping the full archive onto the Tinydroid window so all native `arm64-v8a` splits and asset packs are installed.

### Game blocked by anti-cheat or integrity checks

1. Check `tinydroid.log` for:
   - `pc libpairipcore.so+`: Google Play's PairIP protection requires a second process via `fork`, which is not supported.
   - `libanogs.so` / `libanort.so`: Enable diagnostic syscall tracing to inspect failing probes:
     ```powershell
     $env:TINYDROID_TRACE_SYSCALL = "anogs"
     .\tinydroid.exe --adb 5555
     ```
2. Try switching the device profile if a game rejects the default profile:
   ```text
   tinydroid.exe --device-profile mi11
   tinydroid.exe --device-profile pixel5
   ```
   Or supply a custom `device.prop` via `--device-config <path>`.
3. Games requiring hardware-backed Google Play Integrity / SafetyNet attestation may still refuse to run because microG Device Attestation is off by default and requires DroidGuard.

### Corrupted app cache or stale data

1. Clear the app's data via ADB:
   ```text
   adb -s 127.0.0.1:5555 shell pm clear <package.name>
   ```
2. If the issue persists, uninstall and reinstall the app:
   ```text
   adb -s 127.0.0.1:5555 uninstall <package.name>
   ```

---

## 6. Network, Clock, and Web Login Problems

### App reports "No internet connection"

1. On Windows, check the network toggle button at the bottom of the Tinydroid window and make sure network access is allowed.
2. On Linux, launch with `--net` (and do not pass `--offline`).
3. Verify your host firewall or proxy is not blocking `tinydroid`.

### SSL/TLS errors, OAuth token failures, or event timers out of sync

1. Check that your host operating system date, time, and time zone are accurate.
2. Sync your system clock with an NTP server and restart Tinydroid.

### Web login (Facebook, Discord, Google Custom Tabs) fails to open

1. Check `logcat` for `CustomTabsClient: Unable to find any Custom Tabs packages`.
2. Install a lightweight Android browser (such as Fennec or FOSS Browser) inside Tinydroid if a game requires an external browser/Custom Tabs handler to complete OAuth redirects.

---

## 7. Known Hardware and Platform Limitations

Some game or app failures are caused by intentionally omitted hardware features rather than bugs:

- **No camera, microphone, GPS/location, Bluetooth, NFC, or motion sensors (gyroscope/accelerometer)**: Games requiring tilt steering, AR, voice chat, or GPS will not function properly.
- **One app runs at a time**: Background services from other non-peer apps do not stay alive after switching apps.
- **In-app purchases and some ad SDKs**: Google Play Billing is disabled in microG by default, and some ad networks log `Unknown method` warnings. Most free-to-play games remain playable, though store/rewarded-ad buttons may do nothing.

---

## 8. Preparing a Bug Report

When opening an issue, include:

1. Tinydroid version or commit hash (`git rev-parse --short HEAD`).
2. Host OS, CPU, and GPU (also printed near the top of `tinydroid.log`).
3. App/game name, package ID, and exact version (`adb shell dumpsys package <pkg> | grep versionName`).
4. Steps to reproduce and whether `--no-jit` or `--no-pack` changed the result.
5. Relevant excerpts from `storage/tinydroid.log` and `adb logcat -d`. Remove any personal account emails, OAuth tokens (`Auth=ya29...`, `Token=aas_et...`), or private URLs before sharing logs publicly.
