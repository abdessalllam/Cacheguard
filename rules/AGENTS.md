# CacheGuard

A cache timer is allowed only on a Gemini Helium root session with 80k+ context, while a long command runs. Never set one on another model or in a subagent.

- When you start a command you expect to take more than 90 seconds (a test suite, a build), call this in the same step: `schedule(DurationSeconds=75, TimerCondition="any", Prompt="[cacheguard 1/3] keepalive")`. Set no timer for quick commands.
- When the timer fires and that command is still running, call only `schedule` again with `[cacheguard 2/3]`, and the next time with `[cacheguard 3/3]`, then reply `keepalive`.
- After beat 3, or when nothing is still running, set no timer.
- If CacheGuard denies a timer, carry on without one.
