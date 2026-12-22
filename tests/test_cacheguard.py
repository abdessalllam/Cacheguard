#!/usr/bin/env python3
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

DENIED = "disabled on every model"
MODELS = (
    "gemini-helium-xhigh",
    "gemini-4-neon-xhigh",
    "gemini-4-hydrogen-high",
    "gemini-3.5-flash-lite",
    "claude-sonnet-5-6",
    "",
)
TAGGED_PROMPTS = (
    "[cacheguard 1/3] beat",
    "[CacheGuard 2/3]",
    "cacheguard-keepalive",
    "[cache-keepalive] ping",
    "Cache-Keepalive",
)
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
TIMER = {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}


def run_raw(binary, args, raw):
    proc = subprocess.run([binary, *args], input=raw, capture_output=True, timeout=5, check=True)
    return json.loads(proc.stdout)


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

    def tearDown(self):
        self.tmp.cleanup()

    def payload(self, name, args, event="PreToolUse", model="gemini-helium-xhigh", root_cid="conv-1"):
        return {
            "artifactDirectoryPath": self.adir,
            "conversationId": "conv-1",
            "rootConversationId": root_cid,
            "hookEventName": event,
            "modelName": model,
            "transcriptPath": self.transcript,
            "stepIdx": 4,
            "toolCall": {"id": "t1", "name": name, "args": args},
        }

    def hook(self, event, payload):
        return run_raw(self.bin_path, [event], json.dumps(payload).encode())

    def assert_denied(self, result, context=None):
        self.assertEqual(result.get("decision"), "deny", context)
        self.assertIn(DENIED, result.get("reason", ""), context)

    def test_tagged_keepalive_denied_on_every_model_and_session(self):
        for model in MODELS:
            for root_cid in ("conv-1", "root-0"):
                for prompt in TAGGED_PROMPTS:
                    args = {**TIMER, "Prompt": prompt}
                    res = self.hook("PreToolUse", self.payload("schedule", args, model=model, root_cid=root_cid))
                    self.assert_denied(res, (model, root_cid, prompt))

    def test_every_timer_shape_is_denied(self):
        for extra in (
            {"DurationSeconds": 45},
            {"DurationSeconds": "75"},
            {"DurationSeconds": 600},
            {"CronExpression": "*/1 * * * *"},
            {"IsDaemon": True},
            {"TimerCondition": "never"},
        ):
            args = {**TIMER, **extra}
            self.assert_denied(self.hook("PreToolUse", self.payload("schedule", args)), extra)

    def test_untagged_keepalive_timers_are_denied(self):
        for prompt in UNTAGGED_TIMERS:
            args = {"CronExpression": "* * * * *", "IsDaemon": True, "Prompt": prompt}
            res = self.hook("PreToolUse", self.payload("schedule", args, model="gemini-4-neon-xhigh"))
            self.assert_denied(res, prompt)

    def test_unrelated_schedules_and_other_tools_pass(self):
        for prompt in MENTIONS_ONLY:
            args = {"CronExpression": "0 * * * *", "IsDaemon": True, "Prompt": prompt}
            self.assertEqual(self.hook("PreToolUse", self.payload("schedule", args)), {}, prompt)
        command = {"CommandLine": "grep -r cache-keepalive .", "Prompt": "[cacheguard 1/3]"}
        self.assertEqual(self.hook("PreToolUse", self.payload("run_command", command)), {})

    def test_backgrounded_work_never_forces_a_heartbeat(self):
        with open(self.transcript, "w") as fh:
            fh.write(
                json.dumps(
                    {
                        "type": "PLANNER_RESPONSE",
                        "step_index": 1,
                        "model": "gemini-helium-xhigh",
                        "input_tokens": 3000,
                        "cache_read_tokens": 117000,
                    }
                )
                + "\n"
            )
        command = self.payload("run_command", {"CommandLine": "pytest"})
        self.assertEqual(self.hook("PreToolUse", command), {})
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

    def test_escaped_and_oversized_tags_are_still_denied(self):
        template = json.dumps(self.payload("schedule", {**TIMER, "Prompt": "PLACEHOLDER"}))
        for escaped in ("\\u005bcacheguard 1/3]", "\\uD800\\u0063ache-keepalive", "[cacheguard \\ud83d\\ude00"):
            raw = template.replace("PLACEHOLDER", escaped).encode()
            self.assert_denied(run_raw(self.bin_path, ["PreToolUse"], raw), escaped)
        huge = {**TIMER, "Prompt": "[cacheguard 1/3] " + "x" * 1_000_000}
        self.assert_denied(self.hook("PreToolUse", self.payload("schedule", huge)))

    def test_event_name_comes_from_payload_without_an_argument(self):
        raw = json.dumps(self.payload("schedule", TIMER)).encode()
        self.assert_denied(run_raw(self.bin_path, [], raw))
        raw = json.dumps(self.payload("schedule", TIMER, event="Stop")).encode()
        self.assertEqual(run_raw(self.bin_path, [], raw), {})

    def test_hooks_json_registers_only_the_schedule_guard(self):
        with open(REPO_ROOT / "hooks.json") as fh:
            events = json.load(fh)["cacheguard"]
        self.assertEqual(list(events), ["PreToolUse"])
        self.assertEqual([entry["matcher"] for entry in events["PreToolUse"]], ["schedule"])

    def test_hooks_json_shell_command_dispatches_on_host_os(self):
        if not os.path.exists(INSTALLED_BIN):
            self.skipTest("Installed binary not built")
        with open(REPO_ROOT / "hooks.json") as fh:
            command = json.load(fh)["cacheguard"]["PreToolUse"][0]["hooks"][0]["command"]
        shell_argv = ["cmd", "/c", command] if os.name == "nt" else ["sh", "-c", command]
        proc = subprocess.run(
            shell_argv,
            cwd=str(REPO_ROOT),
            input=json.dumps(self.payload("schedule", TIMER)),
            text=True,
            capture_output=True,
            timeout=5,
            check=True,
        )
        self.assert_denied(json.loads(proc.stdout))


class InstalledBinaryTests(CacheGuardTests):
    TARGET_BIN = INSTALLED_BIN


if __name__ == "__main__":
    unittest.main()
