<p align="center">
  <img src="assets/logo.svg" width="72" height="72" alt="CacheGuard logo">
</p>

<h1 align="center">CacheGuard</h1>

<p align="center">
  Break-even prompt-cache keepalive hooks and runaway-timer guardrails for Google Antigravity.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <img src="https://img.shields.io/badge/rust-zero%20deps-orange.svg" alt="Zero-Dependency Rust">
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey.svg" alt="macOS, Linux, and Windows">
</p>

---

CacheGuard is an Antigravity plugin (`hooks.json` + `rules/AGENTS.md`) backed by a single zero-dependency Rust binary (~20 ms per hook call). It keeps Gemini Helium's 2-minute sliding prompt cache warm during active background waits up to a context-derived break-even cap, and blocks heartbeats on models where heartbeats lose tokens.

## Why

Gemini 4 models use implicit prompt caching with a sliding TTL. Measured across five days of Antigravity sessions at `>= 80k` context, cache retention diverges by model family:

| Gap between turns | Gemini Helium | Gemini 4 Neon | Gemini 4 Hydrogen |
| :--- | :---: | :---: | :---: |
| `0-60s` | `99.3%` | `99.5%` | `99.7%` |
| `60-90s` | `98.6%` | `98.0%` | `100.0%` |
| `90-120s` | `86.8%` | `98.1%` | `100.0%` |
| `120-150s` | `50.0%` | `96.6%` | `100.0%` |
| `3-5m` | `20.3-27.2%` | `91.7-95.7%` | `100.0%` |
| `5-10m` | `3.7%` | `90.4%` | `100.0%` |
| `10-30m` | `1.5%` | `83.9%` | `86.7%` |
| `> 30m` | `0.0%` | `39.8%` | `n/a` |

Heartbeats are not free. Official Gemini 4 caching docs specify that turns adding fewer than `2,050` tokens re-process the trailing `2,050` tokens at standard input rates. Each one-shot `schedule` re-arm also sends two model calls: one wakeup call to invoke `schedule` and one call to finish the turn.

On Neon and Hydrogen, 5-minute and 10-minute heartbeats spend 1.5x to 4.8x more tokens than the expected cold misses on waits under 30 minutes. On Helium, 75-second heartbeats pay off on multi-minute waits up to a context-dependent ceiling, then cost more than taking one cold miss.

## Break-Even Math (Gemini Helium)

Assuming `cache_read / input = 0.05`, `output / input = 5.0`, `2,800` uncached input tokens per small turn, and `150-450` output tokens per request (2 requests per beat):

| Context | Cold-miss savings | Cost per beat (2 reqs) | Break-even | CacheGuard cap | Coverage |
| :--- | :---: | :---: | :---: | :---: | :---: |
| `80k` | `73.3k` units | `14.8k-17.8k` | `4.1-4.9` beats | **`3` beats** | ~3m 45s |
| `150k` | `139.8k` units | `21.8k-24.8k` | `5.6-6.4` beats | **`4` beats** | ~5m 00s |
| `300k` | `282.3k` units | `36.8k-39.8k` | `7.1-7.7` beats | **`5` beats** | ~6m 15s |
| `500k` | `472.3k` units | `56.8k-59.8k` | `7.9-8.3` beats | **`6` beats** | ~7m 30s |

Every tier caps fired beats below break-even and caps total arms (including auto-cancelled retries) at `cap + 2`.

## Policy Matrix

| Session | `Stop` hook | `PreToolUse` on `[cacheguard]` / `[cache-keepalive]` |
| :--- | :--- | :--- |
| **Helium root (`ctx >= 80k`, active wait)** | Enforces `75s` one-shot timer (`TimerCondition="any"`) | Allows `45-90s`, `IsDaemon=false`, valid `TimerCondition`, under cap |
| **Helium (`ctx < 80k`)** | No-op | Denies |
| **Neon & Hydrogen** | No-op | Denies (native 10-30m TTL costs less) |
| **Flash-Lite** | No-op | Denies (`$0.30/1M` input; cold miss costs less) |
| **Subagents (`conversationId != rootConversationId`)** | No-op | Denies (root session owns long waits) |
| **Other models** | No-op | Denies |
| **Unrelated `schedule` calls** | No-op | Passes `{}` untouched (including HTTP/TCP keepalive checks) |

## Lifecycle Flow

```text
  PreToolUse (run_command / run_workflow)
  PostToolUse (invoke_subagent / send_message / swarm)
        |
        v
  [ locked per-conversation wait table (flock / LockFileEx) ]
        |
        +---> Stop (fullyIdle=false, Helium root, ctx >= 80k)
        |       1. Scan transcript backwards (128 KB -> 8 MB)
        |       2. Prune finished/denied cmds, replied subagents, expired waits (10m TTL)
        |       3. Count fired keepalive [Message] beats since wait start
        |       4. If wait live, no timer live, under cap -> return decision: "continue"
        |
        +---> PreToolUse (schedule with [cacheguard] / [cache-keepalive])
        |       Blocks: crons, IsDaemon=true, non-Helium, subagents, ctx < 80k,
        |               idle arming, invalid TimerCondition, parallel duplicates, over-cap.
        |       Valid calls return {} so Antigravity keeps normal permission checks.
        |
        +---> Stop (fullyIdle=true)
                Resets wait table and beat counters.
```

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

Antigravity snapshots `hooks.json` at conversation start, so new sessions pick up CacheGuard once built. Toggle CacheGuard on or off from **Plugins > Installed** to enable or disable both the hooks and `rules/AGENTS.md` together.

## Test

The test suite compiles `hooks/cacheguard.rs` with `rustc -D warnings` and runs all 19 tests against both the fresh build and the compiled binary in `hooks/` (38 total):

```bash
# macOS / Linux
python3 tests/test_cacheguard.py -v

# Windows
python tests\test_cacheguard.py -v
```

Coverage includes multi-subagent spawns, exact ID boundary matching (`task-2` vs `task-21`), denied commands alongside `IsDaemon: true` servers, 12-thread `flock` / `LockFileEx` concurrency, `> 256 KB` transcripts, parallel `schedule` deduplication, strict `TimerCondition` validation, string-typed arguments, JSON surrogate parsing, and live `sh -c` / `cmd /c` `hooks.json` command dispatch.

## Trade-Offs and Limits

- **Short waits (`10-60s`):** At the 10-second backgrounding threshold, no hook can predict whether a command finishes in 20 seconds or 4 minutes. Short Helium commands pay one arming turn whose timer cancels once the command exits.
- **Waits past coverage (`> 6-10 min`):** Waits that outlive the break-even cap pay the beat chain plus one cold miss. Run long builds and test gates on Neon or Hydrogen.
- **`continuationActive` across wakeups:** Antigravity docs describe `continuationActive` as resetting on a new user message. CacheGuard's wakeup prompt tells Helium to call `schedule` for beat `N+1` inside the wakeup turn without depending on a second `Stop` continuation.
- **Single cross-platform `hooks.json`:** Each hook command runs `./hooks/cacheguard <Event> || hooks\cacheguard.exe <Event>`. On Windows `cmd /c`, the fallback writes one lookup error to `stderr` before invoking `hooks\cacheguard.exe`; `stdout` stays clean JSON and the exit code stays `0`.

## License

[MIT](LICENSE)
