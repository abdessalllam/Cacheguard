<p align="center">
  <img src="assets/logo.svg" width="72" height="72" alt="CacheGuard logo">
</p>

<h1 align="center">CacheGuard</h1>

<p align="center">
  Blocks prompt-cache keepalive timers in Google Antigravity.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <img src="https://img.shields.io/badge/rust-zero%20deps-orange.svg" alt="Zero-Dependency Rust">
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey.svg" alt="macOS, Linux, and Windows">
</p>

---

CacheGuard is an Antigravity plugin (`hooks.json` + `rules/AGENTS.md`) backed by a single zero-dependency Rust binary. It denies `schedule` calls that exist only to keep a prompt cache warm, on every model.

CacheGuard used to force 75-second heartbeats on Gemini Helium. It no longer does.

## Why No Heartbeat

Helium's prompt cache goes cold within minutes, so a heartbeat looks like it should pay. A replay of the old policy over real Antigravity background waits (Helium root sessions, context `>= 80k`) says it does not:

| Wait length | Heartbeat result |
| :--- | :--- |
| Under 90s | Spends about 10x what it saves |
| 90s to 5m | Saves about 2x what it spends |
| 5m to 10m | About even |
| Over 10m | Pays for beats and still misses |
| **All waits** | **Spends 99.6% of what it saves** |

The sample is small (five long-running sessions over four days). The replay assumes cached input costs `0.05` of uncached input; at `0.1`, heartbeats lose. It also favors the heartbeat by assuming every beat keeps the cache warm.

## Cache Retention by Idle Gap

Token-weighted hit rate at `>= 80k` context, measured on Antigravity sessions from before a keepalive plugin was installed. Helium covers four days, Neon and Hydrogen about five weeks.

| Gap between turns | Helium | Neon | Hydrogen |
| :--- | :---: | :---: | :---: |
| `0-60s` | `99.1%` | `99.2%` | `99.3%` |
| `60-90s` | `96.5%` | `98.3%` | `98.0%` |
| `90-120s` | `77.7%` | `97.8%` | `97.5%` |
| `120-150s` | `46.4%` | `95.9%` | `97.4%` |
| `150-180s` | `32.9%` | `95.9%` | `92.0%` |
| `3-5m` | `22.2%` | `93.5%` | `96.1%` |
| `5-10m` | `4.8%` | `91.5%` | `72.9%` |
| `10-30m` | `1.6%` | `84.2%` | `42.7%` |
| `> 30m` | `0.0%` | `44.8%` | `10.3%` |

For waits of several minutes, Neon keeps far more of the cache than Helium. Price and output quality were not compared.

## What Gets Denied

A `schedule` call is denied when its `Prompt`:

- starts with `[cacheguard`, `[cache-keepalive`, or `cacheguard-keepalive`;
- says nothing but `keepalive`, `cache keepalive`, `cacheguard keepalive`, `heartbeat`, `cache heartbeat`, `reply keepalive`, or `keep cache warm` (case, punctuation, and counters are ignored);
- starts with `keep the prompt cache warm` or `keep prompt cache warm`.

Everything else passes untouched, including reminders that only mention those words and HTTP or TCP keepalive checks.

## Install

Requires `rustc` (`1.70+`) and Google Antigravity (`agy`).

### macOS and Linux

```bash
git clone https://github.com/abdessalllam/cacheguard.git ~/.gemini/config/plugins/cacheguard
~/.gemini/config/plugins/cacheguard/scripts/build.sh
agy plugin validate ~/.gemini/config/plugins/cacheguard --strict
```

### Windows (PowerShell)

```powershell
git clone https://github.com/abdessalllam/cacheguard.git "$env:USERPROFILE\.gemini\config\plugins\cacheguard"
powershell -NoProfile -ExecutionPolicy Bypass -File "$env:USERPROFILE\.gemini\config\plugins\cacheguard\scripts\build.ps1"
agy plugin validate "$env:USERPROFILE\.gemini\config\plugins\cacheguard" --strict
```

### Verify the Hook

Antigravity ignores a hook that is missing or crashes, so an unbuilt install does nothing and reports nothing. The command for your platform must print a `deny` decision.

```bash
echo '{"toolCall":{"name":"schedule","args":{"Prompt":"keepalive"}}}' | ~/.gemini/config/plugins/cacheguard/hooks/cacheguard PreToolUse
```

```powershell
'{"toolCall":{"name":"schedule","args":{"Prompt":"keepalive"}}}' | & "$env:USERPROFILE\.gemini\config\plugins\cacheguard\hooks\cacheguard.exe" PreToolUse
```

Antigravity snapshots `hooks.json` at conversation start, so start a new conversation after installing or updating. After an update, pull and build again. Toggle CacheGuard on or off from **Plugins > Installed** to enable or disable both the hook and `rules/AGENTS.md` together.

## Test

The test suite compiles `hooks/cacheguard.rs` with `rustc -D warnings` and runs all 11 tests against both the fresh build and the compiled binary in `hooks/` (22 total):

```bash
# macOS / Linux
python3 tests/test_cacheguard.py -v

# Windows
python tests\test_cacheguard.py -v
```

## Limits

- **Intent:** the hook reads the prompt, not the purpose. A reworded keepalive timer gets through; `rules/AGENTS.md` tells the model not to arm one.
- **Single cross-platform `hooks.json`:** the hook command runs `./hooks/cacheguard PreToolUse || hooks\cacheguard.exe PreToolUse`. On Windows `cmd /c`, the fallback writes one lookup error to `stderr` before invoking `hooks\cacheguard.exe`; `stdout` stays clean JSON and the exit code stays `0`.

## License

[MIT](LICENSE)
