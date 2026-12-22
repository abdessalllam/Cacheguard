# CacheGuard

CacheGuard enforces bounded, break-even, auto-cancelling cache-keepalive timers for Gemini Helium active background waits in root sessions and blocks money-losing or runaway keepalive schedules on all models:

- **Gemini Helium (`ctx >= 80k`, root session, active non-daemon wait):** Once a non-daemon `run_command`, `invoke_subagent`, `run_workflow`, `send_message`, or `swarm` task runs in the background (`fullyIdle = false`), arm one auto-cancelling timer: `schedule(DurationSeconds=75, TimerCondition="any", Prompt="[cacheguard N/MAX] ...")` with `IsDaemon=false`.
- **Context-derived break-even caps (Helium, per active-wait window):** `3` beats at `80k-149k`, `4` at `150k-299k`, `5` at `300k-499k`, and `6` at `500k+` (max `MAX + 2` total arms per wait window).
- **Subagents, Neon, Hydrogen, Flash-Lite, and non-Helium models:** Do not arm cache-keepalive timers (subagents stay short; Neon and Hydrogen stay 84-100% warm across 10-30m waits so 2-request heartbeats lose money; Flash-Lite cold misses cost less than a heartbeat).
- **Hard guardrails:** Do not use `CronExpression` for cache-keepalive (crons do not auto-cancel), do not set `IsDaemon=true`, do not arm while idle or for `IsDaemon=true` servers, set `TimerCondition` to `"any"` or an active wait sender ID, and do not arm parallel or duplicate timers.
- **Wakeup discipline:** On an intermediate `[cacheguard N/MAX]` wakeup (`N < MAX`), call `schedule(...)` to arm beat `N+1` with no other tools and reply `keepalive`. On the final beat (`N == MAX`), run `0` tools and reply `keepalive`.
