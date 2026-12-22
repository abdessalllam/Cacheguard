<p align="center">
  <img src="assets/logo.svg" width="72" height="72" alt="CacheGuard logo">
</p>

<h1 align="center">CacheGuard</h1>

<p align="center">
  Allows a short, capped cache-keepalive timer during long Gemini Helium commands, and blocks the rest.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <img src="https://img.shields.io/badge/rust-zero%20deps-orange.svg" alt="Zero-Dependency Rust">
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey.svg" alt="macOS, Linux, and Windows">
</p>

---

CacheGuard is an Antigravity plugin (`hooks.json` + `rules/AGENTS.md`) backed by a single zero-dependency Rust binary.

- **The rule** asks Helium to set one 75-second timer in the same step that starts a long command, for at most 3 beats (about 5 minutes).
- **The hook** allows that timer and denies every other cache timer. It never forces one.

## When a Timer Is Allowed

All of these must hold:

- `Prompt` starts with `[cacheguard 1/3]`, `[cacheguard 2/3]`, or `[cacheguard 3/3]`;
- `DurationSeconds` is `75` and `TimerCondition` is `any`, with no `CronExpression` and no `IsDaemon`;
- the session is a root session on Gemini Helium with at least `80k` context, read from the newest response in the transcript;
- no other timer was allowed in the last 75 seconds;
- fewer than 3 beats were allowed since the last non-daemon `run_command`.

If the transcript cannot be read or the timer cannot be recorded, the timer is denied.

## What Counts as a Cache Timer

A `schedule` call is checked when its `Prompt`:

- starts with `[cacheguard`, `[cache-keepalive`, or `cacheguard-keepalive`;
- says nothing but `keepalive`, `cache keepalive`, `cacheguard keepalive`, `heartbeat`, `cache heartbeat`, `reply keepalive`, or `keep cache warm` (case, punctuation, and counters are ignored);
- starts with `keep the prompt cache warm` or `keep prompt cache warm`.

Everything else passes untouched, including reminders that only mention those words and HTTP or TCP keepalive checks.

## Why This Shape

Replays over real Antigravity background waits (Helium root sessions, context `>= 80k`), as a share of Helium root spend. Positive means the heartbeat saved tokens.

| Heartbeat rule | Cached input at `0.05` | Cached input at `0.1` |
| :--- | :---: | :---: |
| Forced by a hook once a wait starts | `+0.0%` | `-7.8%` |
| Set once the command reports it is in the background | `+3.0%` | `-2.7%` |
| **Set in the same step as the command** | **`+5.6%`** | **`+1.3%`** |

The timer set with the command costs almost nothing on a short wait, because the finishing command cancels it before it fires.

These are estimates, not live measurements. The sample is small (five long-running sessions over four days), and the replay assumes that every beat keeps the cache warm, that the model sets a timer only for commands that do go to the background, and that a cancelled timer costs nothing.

## Cache Retention by Idle Gap

Token-weighted hit rate at `>= 80k` context, measured on Antigravity sessions with no keepalive timers forced. Helium covers four days, Neon and Hydrogen about five weeks.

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

The test suite compiles `hooks/cacheguard.rs` with `rustc -D warnings` and runs all 20 tests against both the fresh build and the compiled binary in `hooks/` (40 total):

```bash
# macOS / Linux
python3 tests/test_cacheguard.py -v

# Windows
python tests\test_cacheguard.py -v
```

## Limits

- **The model decides.** A hook cannot set a timer, so savings depend on Helium following `rules/AGENTS.md`.
- **Stray timers:** if a command finishes without going to the background, its timer still fires once.
- **Nothing running:** the hook does not check that a command is still running. The 3-beat limit bounds the cost.
- **Polling:** any non-daemon `run_command` restarts the beat count.
- **Intent:** the hook reads the prompt, not the purpose. A reworded timer gets through.
- **Single cross-platform `hooks.json`:** the hook command runs `./hooks/cacheguard PreToolUse || hooks\cacheguard.exe PreToolUse`. On Windows `cmd /c`, the fallback writes one lookup error to `stderr` before invoking `hooks\cacheguard.exe`; `stdout` stays clean JSON and the exit code stays `0`.

## License

[MIT](LICENSE)
