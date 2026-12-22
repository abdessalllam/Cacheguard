#!/usr/bin/env python3
import concurrent.futures
import json
import os
import pathlib
import subprocess
import tempfile
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
EXE = ".exe" if os.name == "nt" else ""
SRC = str(REPO_ROOT / "hooks" / "cacheguard.rs")
INSTALLED_BIN = str(REPO_ROOT / "hooks" / f"cacheguard{EXE}")

HELIUM = "gemini-helium-xhigh"
UNTAGGED_TIMERS = (
    "keepalive",
    " Keep-Alive. ",
    "keepalive 2/3",
    "heartbeat",
    "Cache heartbeat",
    "Reply keepalive",
    "cacheguard keepalive",
    "Keep cache warm",
    "Keep the prompt cache warm while the build runs",
)
MENTIONS_ONLY = (
    "Review the cache-keepalive logs",
    "Summarize today's [cacheguard] denials",
    "Check HTTP keepalive timeout on prod",
    "TCP keepalive check",
    "Review cache keepalive docs",
    "Check the heartbeat monitor",
    "Add a cron to keep the cache warm for the website",
    "\u041f\u0440\u043e\u0432\u0435\u0440\u0438\u0442\u044c heartbeat",
    "\u0641\u062d\u0635 keepalive",
    "",
)
TIMER = {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/3] keepalive"}


def run_raw(binary, args, raw):
    proc = subprocess.run([binary, *args], input=raw, capture_output=True, timeout=5, check=True)
    return json.loads(proc.stdout)


def planner(model=HELIUM, context=120_000):
    return {
        "type": "PLANNER_RESPONSE",
        "step_index": 1,
        "model": model,
        "input_tokens": 3000,
        "cache_read_tokens": context - 3000,
    }


class CacheGuardTests(unittest.TestCase):
    TARGET_BIN = None

    @classmethod
    def setUpClass(cls):
        if cls.TARGET_BIN is None:
            cls.build_tmp = tempfile.TemporaryDirectory()
            cls.bin_path = os.path.join(cls.build_tmp.name, f"cacheguard_built{EXE}")
            subprocess.run(
                ["rustc", "-D", "warnings", "-O", "-C", "strip=symbols", SRC, "-o", cls.bin_path],
                check=True,
                capture_output=True,
                text=True,
                timeout=60,
            )
        else:
            if not os.path.exists(cls.TARGET_BIN):
                raise unittest.SkipTest("Run scripts/build.sh (or scripts/build.ps1 on Windows) first")
            cls.build_tmp = None
            cls.bin_path = cls.TARGET_BIN

    @classmethod
    def tearDownClass(cls):
        if cls.build_tmp is not None:
            cls.build_tmp.cleanup()

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.adir = os.path.join(self.tmp.name, "artifacts")
        os.makedirs(self.adir)
        self.transcript = os.path.join(self.tmp.name, "transcript.jsonl")
        self.state = os.path.join(self.adir, "scratch", ".cacheguard_state_conv-1.json")
        self.write_transcript(planner())

    def tearDown(self):
        self.tmp.cleanup()

    def write_transcript(self, *entries):
        with open(self.transcript, "w") as fh:
            for entry in entries:
                fh.write(json.dumps(entry) + "\n")

    def payload(self, name, args, event="PreToolUse", root_cid="conv-1"):
        return {
            "artifactDirectoryPath": self.adir,
            "conversationId": "conv-1",
            "rootConversationId": root_cid,
            "hookEventName": event,
            "modelName": "auto",
            "transcriptPath": self.transcript,
            "stepIdx": 4,
            "toolCall": {"id": "t1", "name": name, "args": args},
        }

    def hook(self, event, payload):
        return run_raw(self.bin_path, [event], json.dumps(payload).encode())

    def arm(self, extra=None, root_cid="conv-1"):
        return self.hook("PreToolUse", self.payload("schedule", {**TIMER, **(extra or {})}, root_cid=root_cid))

    def command(self, **extra):
        return self.hook("PreToolUse", self.payload("run_command", {"CommandLine": "pytest", **extra}))

    def let_timer_expire(self):
        with open(self.state) as fh:
            state = json.load(fh)
        state["armed_at"] -= 76
        with open(self.state, "w") as fh:
            json.dump(state, fh)

    def assert_denied(self, result, expected, context=None):
        self.assertEqual(result.get("decision"), "deny", context)
        self.assertIn(expected, result.get("reason", ""), context)

    def forget_timer(self):
        if os.path.exists(self.state):
            os.remove(self.state)

    def test_bounded_timer_is_allowed_on_long_context_helium_root(self):
        for model in (HELIUM, "gemini-helium-tiered-xhigh", "Gemini Helium (XHigh)"):
            for extra in ({}, {"DurationSeconds": "75", "TimerCondition": "Any", "IsDaemon": False}):
                self.forget_timer()
                self.write_transcript(planner(model, 80_000))
                self.assertEqual(self.arm(extra), {}, (model, extra))

    def test_timer_denied_outside_long_context_helium_root(self):
        for model in ("gemini-4-neon-xhigh", "gemini-4-hydrogen-high", "gemini-3.5-flash-lite", "claude-sonnet-5-6"):
            self.write_transcript(planner(HELIUM), planner(model))
            self.assert_denied(self.arm(), "only for Gemini Helium", model)
        self.write_transcript(planner(context=79_999))
        self.assert_denied(self.arm(), "only for Gemini Helium", "short context")
        self.write_transcript(planner())
        self.assert_denied(self.arm(root_cid="root-0"), "only for Gemini Helium", "subagent")

    def test_newest_model_decides(self):
        self.write_transcript(planner("gemini-4-neon-xhigh"), planner(HELIUM))
        self.assertEqual(self.arm(), {})

    def test_unreadable_transcript_denies(self):
        spoof = {"type": "GENERIC", "content": json.dumps(planner())}
        for entries in ((), (spoof,), ("PLANNER_RESPONSE",)):
            self.write_transcript(*entries)
            self.assert_denied(self.arm(), "only for Gemini Helium", entries)
        os.remove(self.transcript)
        self.assert_denied(self.arm(), "only for Gemini Helium", "missing")

    def test_model_is_found_behind_large_tool_output(self):
        filler = {"type": "GENERIC", "content": "x" * 100_000}
        self.write_transcript(planner(), *[filler] * 30)
        self.assertEqual(self.arm(), {})

    def test_every_other_timer_shape_is_denied(self):
        for extra in (
            {"DurationSeconds": 45},
            {"DurationSeconds": 76},
            {"DurationSeconds": 600},
            {"DurationSeconds": None},
            {"DurationSeconds": "abc"},
            {"TimerCondition": "never"},
            {"TimerCondition": ""},
            {"TimerCondition": "conv-1/task-2"},
            {"IsDaemon": True},
            {"IsDaemon": "true"},
            {"CronExpression": "*/1 * * * *"},
            {"CronExpression": 1},
            {"Prompt": "[cacheguard 0/3]"},
            {"Prompt": "[cacheguard 4/3]"},
            {"Prompt": "[cacheguard 1/4]"},
            {"Prompt": "[cacheguard] wait"},
            {"Prompt": "[cache-keepalive 1/3]"},
            {"Prompt": "keepalive"},
        ):
            self.assert_denied(self.arm(extra), "must be schedule", extra)
        self.assertEqual(self.arm(), {}, "a denied shape must not use up the timer")

    def test_three_beats_then_a_new_command_starts_over(self):
        for beat in (1, 2, 3):
            self.assertEqual(self.arm({"Prompt": f"[cacheguard {beat}/3] keepalive"}), {}, beat)
            self.let_timer_expire()
        self.assert_denied(self.arm(), "3 beats")
        self.command(IsDaemon=True)
        self.assert_denied(self.arm(), "3 beats", "a daemon is not a new wait")
        self.assertEqual(self.command(), {})
        self.assertEqual(self.arm(), {})

    def test_no_second_timer_while_one_is_pending(self):
        self.assertEqual(self.arm(), {})
        self.assert_denied(self.arm(), "already pending")
        self.command()
        self.assert_denied(self.arm(), "already pending")
        self.let_timer_expire()
        self.assertEqual(self.arm(), {})

    def test_parallel_timers_allow_exactly_one(self):
        with concurrent.futures.ThreadPoolExecutor(max_workers=12) as pool:
            results = list(pool.map(lambda _: self.arm(), range(12)))
        self.assertEqual(results.count({}), 1, results)

    def test_timer_denied_when_it_cannot_be_recorded(self):
        with open(os.path.join(self.adir, "scratch"), "w") as fh:
            fh.write("not a directory")
        self.assert_denied(self.arm(), "could not record")

    def test_corrupt_state_recovers(self):
        os.makedirs(os.path.dirname(self.state))
        with open(self.state, "w") as fh:
            fh.write("{corrupt")
        self.assertEqual(self.arm(), {})

    def test_untagged_keepalive_timers_are_denied(self):
        for prompt in UNTAGGED_TIMERS:
            args = {"CronExpression": "* * * * *", "IsDaemon": True, "Prompt": prompt}
            self.assert_denied(self.hook("PreToolUse", self.payload("schedule", args)), "must be schedule", prompt)

    def test_unrelated_schedules_and_commands_pass(self):
        for prompt in MENTIONS_ONLY:
            args = {"CronExpression": "0 * * * *", "IsDaemon": True, "Prompt": prompt}
            self.assertEqual(self.hook("PreToolUse", self.payload("schedule", args)), {}, prompt)
        self.assertEqual(self.command(Prompt="[cacheguard 1/3]"), {})
        self.assertFalse(os.path.exists(self.state), "commands must not create state")

    def test_backgrounded_work_never_forces_a_heartbeat(self):
        self.assertEqual(self.command(), {})
        stop = {
            **self.payload("run_command", {}, event="Stop"),
            "fullyIdle": False,
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": False,
        }
        self.assertEqual(self.hook("Stop", stop), {})
        self.assertEqual(os.listdir(self.adir), [])

    def test_other_events_are_inert(self):
        for event in ("PostToolUse", "Stop", "SessionStart"):
            self.assertEqual(self.hook(event, self.payload("schedule", TIMER, event=event)), {}, event)

    def test_hostile_input_passes_without_crashing(self):
        cases = [
            b"",
            b"{bad json",
            b"[]",
            b'"schedule"',
            b"\xff\xfe",
            b"[" * 100_000,
            b'{"toolCall":null}',
            b'{"toolCall":{"name":"schedule"}}',
            b'{"toolCall":{"name":"schedule","args":"[cacheguard"}}',
            b'{"toolCall":{"name":"schedule","args":{"Prompt":"\\u+041"}}}',
            json.dumps(self.payload("schedule", TIMER)).encode() + b"x",
        ]
        for prompt in (7, None, ["[cacheguard"], {"a": "[cacheguard"}):
            cases.append(json.dumps(self.payload("schedule", {"Prompt": prompt})).encode())
        for raw in cases:
            self.assertEqual(run_raw(self.bin_path, ["PreToolUse"], raw), {}, raw[:80])

    def test_escaped_and_oversized_tags_are_still_checked(self):
        template = json.dumps(self.payload("schedule", {**TIMER, "DurationSeconds": 600, "Prompt": "PLACEHOLDER"}))
        for escaped in ("\\u005bcacheguard 1/3]", "\\uD800\\u0063ache-keepalive", "[cacheguard \\ud83d\\ude00"):
            raw = template.replace("PLACEHOLDER", escaped).encode()
            self.assert_denied(run_raw(self.bin_path, ["PreToolUse"], raw), "must be schedule", escaped)
        huge = {"Prompt": "[cacheguard 1/3] " + "x" * 1_000_000, "DurationSeconds": 600}
        self.assert_denied(self.arm(huge), "must be schedule")

    def test_event_name_comes_from_payload_without_an_argument(self):
        raw = json.dumps(self.payload("schedule", {**TIMER, "DurationSeconds": 600})).encode()
        self.assert_denied(run_raw(self.bin_path, [], raw), "must be schedule")
        raw = json.dumps(self.payload("schedule", TIMER, event="Stop")).encode()
        self.assertEqual(run_raw(self.bin_path, [], raw), {})

    def test_hooks_json_registers_no_stop_or_post_hook(self):
        with open(REPO_ROOT / "hooks.json") as fh:
            events = json.load(fh)["cacheguard"]
        self.assertEqual(list(events), ["PreToolUse"])
        self.assertEqual([entry["matcher"] for entry in events["PreToolUse"]], ["run_command|schedule"])

    def test_hooks_json_shell_command_dispatches_on_host_os(self):
        if not os.path.exists(INSTALLED_BIN):
            self.skipTest("Installed binary not built")
        with open(REPO_ROOT / "hooks.json") as fh:
            command = json.load(fh)["cacheguard"]["PreToolUse"][0]["hooks"][0]["command"]
        shell_argv = ["cmd", "/c", command] if os.name == "nt" else ["sh", "-c", command]
        proc = subprocess.run(
            shell_argv,
            cwd=str(REPO_ROOT),
            input=json.dumps(self.payload("schedule", {**TIMER, "DurationSeconds": 600})),
            text=True,
            capture_output=True,
            timeout=5,
            check=True,
        )
        self.assert_denied(json.loads(proc.stdout), "must be schedule")


class InstalledBinaryTests(CacheGuardTests):
    TARGET_BIN = INSTALLED_BIN


if __name__ == "__main__":
    unittest.main()
