# CacheGuard

Do not use `schedule` to keep a prompt cache warm, on any model. While a background task, subagent, or workflow runs, end your turn and wait for it.

CacheGuard denies `schedule` calls whose `Prompt` is a cache-keepalive or heartbeat timer. Reminders and checks for real work are unaffected.
