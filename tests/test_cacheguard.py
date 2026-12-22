#!/usr/bin/env python3
import concurrent.futures
import json
import os
import pathlib
import subprocess
import tempfile
import time
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
EXE = ".exe" if os.name == "nt" else ""
SRC = str(REPO_ROOT / "hooks" / "cacheguard.rs")
INSTALLED_BIN = str(REPO_ROOT / "hooks" / f"cacheguard{EXE}")


def run_hook(binary, event, payload):
    proc = subprocess.run(
        [binary, event],
        input=json.dumps(payload),
        text=True,
        capture_output=True,
        timeout=5,
        check=True,
    )
    return json.loads(proc.stdout.strip())


def append_jsonl(path, obj):
    with open(path, "a") as fh:
        fh.write(json.dumps(obj) + "\n")


def write_planner(path, model, in_tok, cache_tok, step_idx=10, truncate=True):
    mode = "w" if truncate else "a"
    with open(path, mode) as fh:
        fh.write(
            json.dumps(
                {
                    "type": "PLANNER_RESPONSE",
                    "step_index": step_idx,
                    "created_at": "2026-12-22T02:53:30Z",
                    "source": "MODEL",
                    "status": "DONE",
                    "model": model,
                    "input_tokens": in_tok,
                    "cache_read_tokens": cache_tok,
                    "output_tokens": 120,
                    "content": "",
                }
            )
            + "\n"
        )


def write_generic(path, step_idx, status="DONE", content="", error=None):
    obj = {
        "type": "GENERIC",
        "step_index": step_idx,
        "created_at": "2026-12-22T02:53:31Z",
        "source": "TOOL",
        "status": status,
        "content": content,
    }
    if error is not None:
        obj["error"] = error
    append_jsonl(path, obj)


def write_user_input(path, step_idx, content="next prompt"):
    append_jsonl(
        path,
        {
            "type": "USER_INPUT",
            "step_index": step_idx,
            "created_at": "2026-12-22T02:54:10Z",
            "source": "USER",
            "status": "DONE",
            "content": content,
        },
    )


def write_sys_msg(path, step_idx, content):
    append_jsonl(
        path,
        {
            "type": "SYSTEM_MESSAGE",
            "step_index": step_idx,
            "created_at": "2026-12-22T02:54:00Z",
            "source": "SYSTEM",
            "status": "DONE",
            "content": content,
        },
    )


def agy_msg(sender, body):
    return (
        "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n"
        "<SYSTEM_MESSAGE>\n"
        f"[Message] timestamp=2026-12-22T02:54:00Z sender={sender} "
        f"priority=MESSAGE_PRIORITY_HIGH content={body}\n"
        "</SYSTEM_MESSAGE>"
    )


class CacheGuardTests(unittest.TestCase):
    TARGET_BIN = None

    @classmethod
    def setUpClass(cls):
        if cls.TARGET_BIN is None:
            cls.build_tmp = tempfile.TemporaryDirectory()
            cls.built_bin = os.path.join(cls.build_tmp.name, f"cacheguard_built{EXE}")
            subprocess.run(
                ["rustc", "-D", "warnings", "-O", "-C", "strip=symbols", SRC, "-o", cls.built_bin],
                check=True,
                capture_output=True,
                text=True,
                timeout=60,
            )
            cls.bin_path = cls.built_bin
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
        os.makedirs(self.adir, exist_ok=True)
        self.tf = os.path.join(self.tmp.name, "transcript.jsonl")

    def tearDown(self):
        self.tmp.cleanup()

    def hook(self, event, payload):
        return run_hook(self.bin_path, event, payload)

    def common(self, cid="conv-1", model="auto", event="Stop", root_cid=None):
        return {
            "artifactDirectoryPath": self.adir,
            "conversationId": cid,
            "rootConversationId": root_cid if root_cid is not None else cid,
            "cwd": "/workspace/project",
            "hookEventName": event,
            "lastUserInput": "Run the suite",
            "modelName": model,
            "transcriptPath": self.tf,
            "workspacePaths": ["/workspace/project"],
        }

    def pre_payload(self, cid, step_idx, tc_id, name, args, model="auto", root_cid=None):
        return {
            **self.common(cid, model, "PreToolUse", root_cid=root_cid),
            "stepIdx": step_idx,
            "toolCall": {"id": tc_id, "name": name, "args": args},
        }

    def post_payload(self, cid, step_idx, tc_id, name, args, result="", error="", model="auto", root_cid=None):
        return {
            **self.common(cid, model, "PostToolUse", root_cid=root_cid),
            "stepIdx": step_idx,
            "result": result,
            "error": error,
            "toolCall": {"id": tc_id, "name": name, "args": args},
        }

    def stop_payload(self, cid, fully_idle=False, term="NO_TOOL_CALL", cont=False, model="auto", root_cid=None):
        return {
            **self.common(cid, model, "Stop", root_cid=root_cid),
            "executionNum": 1 if cont else 0,
            "terminationReason": term,
            "error": "",
            "fullyIdle": fully_idle,
            "continuationActive": cont,
        }

    def test_helium_first_bg_cmd_stop_and_neutral_pretooluse_passthrough(self):
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 120_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload("conv-h1", 2, "c1", "run_command", {"CommandLine": "pytest"}))
        write_generic(self.tf, 2, status="RUNNING", content="Tool is running as a background task with task id: conv-h1/task-2.")

        res = self.hook("Stop", self.stop_payload("conv-h1", fully_idle=False))
        self.assertEqual(res.get("decision"), "continue")
        self.assertIn("DurationSeconds=75", res.get("reason", ""))
        self.assertIn("cap 3 beats", res.get("reason", ""))
        self.assertIn("call only schedule", res.get("reason", ""))
        self.assertNotIn("...", res.get("reason", ""))

        sched_args = {
            "DurationSeconds": 75,
            "TimerCondition": "any",
            "Prompt": "[cacheguard 1/3] call only schedule next",
        }
        self.assertEqual(self.hook("PreToolUse", self.pre_payload("conv-h1", 4, "s1", "schedule", sched_args)), {})

        self.hook(
            "PostToolUse",
            self.post_payload(
                "conv-h1",
                4,
                "s1",
                "schedule",
                sched_args,
                result="Tool is running as a background task with task id: conv-h1/task-4.\nTask Description: Timer: 1m 15s",
            ),
        )
        write_generic(self.tf, 4, status="RUNNING")
        st_path = os.path.join(self.adir, "scratch", ".cacheguard_state_conv-h1.json")
        with open(st_path) as fh:
            self.assertEqual(json.load(fh)["armed_task_id"], "conv-h1/task-4")
        self.assertEqual(self.hook("Stop", self.stop_payload("conv-h1", fully_idle=False)), {})

    def test_multi_subagent_invoke_tracks_all_ids(self):
        cid = "conv-multi"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 140_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload(cid, 2, "d1", "run_command", {"CommandLine": "npm run dev", "IsDaemon": True}))
        sub1 = "11111111-1111-4111-8111-111111111111"
        sub2 = "22222222-2222-4222-8222-222222222222"
        multi_result = json.dumps({"subagents": [{"conversationId": sub1}, {"conversationId": sub2}]})
        self.hook(
            "PostToolUse",
            self.post_payload(cid, 3, "a1", "invoke_subagent", {"Subagents": [{"Role": "A"}, {"Role": "B"}]}, result=multi_result),
        )
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)).get("decision"), "continue")

        write_sys_msg(self.tf, 5, agy_msg(sub1, "Subagent A done; cache-keepalive checked."))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)).get("decision"), "continue")

        write_sys_msg(self.tf, 7, agy_msg(sub2, "Subagent B done."))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        pre_idle = self.hook(
            "PreToolUse",
            self.pre_payload(cid, 8, "s1", "schedule", {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}),
        )
        self.assertEqual(pre_idle.get("decision"), "deny")
        self.assertIn("active non-daemon", pre_idle.get("reason", ""))

    def test_exact_id_boundaries_prevent_prefix_collisions(self):
        cid = "conv-pfx"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 140_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload(cid, 2, "c2", "run_command", {"CommandLine": "slow-build"}))
        write_generic(self.tf, 2, status="RUNNING")
        write_sys_msg(self.tf, 22, agy_msg(f"{cid}/task-21", f'Task id "{cid}/task-21" finished with result: ok'))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)).get("decision"), "continue")

        write_sys_msg(self.tf, 23, agy_msg(f"{cid}/task-2", f'Task id "{cid}/task-2" finished with result: ok'))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        self.hook("PostToolUse", self.post_payload(cid, 30, "sw1", "swarm", {"action": "add", "name": "worker-1", "brief": "x"}))
        write_sys_msg(self.tf, 31, agy_msg("board", "@worker-10 finished"))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)).get("decision"), "continue")
        write_sys_msg(self.tf, 32, agy_msg("board", "@worker-1 finished"))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

    def test_subagent_sessions_never_force_or_allow_keepalives(self):
        root_cid = "root-0000"
        child_cid = "child-1111"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 200_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload(child_cid, 2, "c1", "run_command", {"CommandLine": "pytest"}, root_cid=root_cid))
        self.hook("PostToolUse", self.post_payload(child_cid, 3, "m1", "send_message", {"Recipient": root_cid, "Message": "done"}, root_cid=root_cid))
        self.assertEqual(self.hook("Stop", self.stop_payload(child_cid, fully_idle=False, root_cid=root_cid)), {})

        pre = self.hook(
            "PreToolUse",
            self.pre_payload(
                child_cid,
                4,
                "s1",
                "schedule",
                {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/4]"},
                root_cid=root_cid,
            ),
        )
        self.assertEqual(pre.get("decision"), "deny")
        self.assertIn("disabled inside subagents", pre.get("reason", ""))

    def test_fire_and_forget_send_message_pruned_on_new_user_turn(self):
        cid = "conv-msg"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 140_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload(cid, 2, "d1", "run_command", {"CommandLine": "npm run dev", "IsDaemon": True}))
        self.hook("PostToolUse", self.post_payload(cid, 3, "m1", "send_message", {"Recipient": "peer-99", "Message": "fyi"}))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)).get("decision"), "continue")

        write_user_input(self.tf, 5, "next task")
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

    def test_parallel_schedules_denied_and_false_beat_ignored(self):
        cid = "conv-par"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 120_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload(cid, 2, "c1", "run_command", {"CommandLine": "gate"}))
        write_generic(self.tf, 2, status="RUNNING")

        sched = {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}
        self.assertEqual(self.hook("PreToolUse", self.pre_payload(cid, 3, "s1", "schedule", sched)), {})
        dup_par = self.hook("PreToolUse", self.pre_payload(cid, 4, "s2", "schedule", sched))
        self.assertEqual(dup_par.get("decision"), "deny")
        self.assertIn("already live or being armed", dup_par.get("reason", ""))

        self.hook("PostToolUse", self.post_payload(cid, 3, "s1", "schedule", sched, result=f"task id: {cid}/task-3"))
        write_generic(self.tf, 3, status="RUNNING")

        write_sys_msg(self.tf, 5, agy_msg("sub-reviewer", "Found bug in /task-99 for cacheguard plugin"))
        st_path = os.path.join(self.adir, "scratch", f".cacheguard_state_{cid}.json")
        self.hook("Stop", self.stop_payload(cid, fully_idle=False))
        with open(st_path) as fh:
            self.assertEqual(json.load(fh)["beats_fired"], 0)

    def test_timer_condition_must_match_active_wait_and_case_preserved(self):
        cid = "conv-cond"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 120_000, step_idx=1)
        sub_id = "SubAgent-ABC-123"
        self.hook(
            "PostToolUse",
            self.post_payload(cid, 2, "a1", "invoke_subagent", {"Role": "X"}, result='{"conversationId":"' + sub_id + '"}'),
        )

        bad_cond = self.hook(
            "PreToolUse",
            self.pre_payload(cid, 3, "s1", "schedule", {"DurationSeconds": 75, "TimerCondition": "typo-id", "Prompt": "[cacheguard 1/3]"}),
        )
        self.assertEqual(bad_cond.get("decision"), "deny")
        self.assertIn("match an active wait sender ID", bad_cond.get("reason", ""))

        good_args = {"DurationSeconds": 75, "TimerCondition": sub_id, "Prompt": "[cacheguard 1/3]"}
        self.assertEqual(self.hook("PreToolUse", self.pre_payload(cid, 4, "s2", "schedule", good_args)), {})
        self.hook("PostToolUse", self.post_payload(cid, 4, "s2", "schedule", good_args, result=f"task id: {cid}/task-4"))

        write_sys_msg(self.tf, 5, agy_msg("other-sender", "noise"))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        write_sys_msg(self.tf, 6, agy_msg(sub_id, "finished"))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

    def test_tight_arm_cap_max_beats_plus_2(self):
        cid = "conv-armcap"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 100_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload(cid, 2, "c1", "run_command", {"CommandLine": "build"}))
        write_generic(self.tf, 2, status="RUNNING")
        sched = {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}
        for i in range(5):
            step = 10 + i * 3
            self.assertEqual(self.hook("PreToolUse", self.pre_payload(cid, step, f"s{i}", "schedule", sched)), {})
            self.hook("PostToolUse", self.post_payload(cid, step, f"s{i}", "schedule", sched, result=f"task id: {cid}/task-{step}"))
            write_sys_msg(self.tf, step + 1, agy_msg(f"{cid}/task-2", "Background command is still running after 30s"))

        deny6 = self.hook("PreToolUse", self.pre_payload(cid, 40, "s6", "schedule", sched))
        self.assertEqual(deny6.get("decision"), "deny")
        self.assertIn("hard cap reached", deny6.get("reason", ""))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

    def test_denied_run_command_with_daemon_is_pruned_via_transcript_status(self):
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 180_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload("conv-den", 2, "d1", "run_command", {"CommandLine": "npm run dev", "IsDaemon": True}))
        self.hook("PreToolUse", self.pre_payload("conv-den", 3, "c-denied", "run_command", {"CommandLine": "rm -rf /tmp/x"}))
        write_generic(self.tf, 3, status="ERROR", error="tool call denied by pre-tool hook: Delete guard")
        self.assertEqual(self.hook("Stop", self.stop_payload("conv-den", fully_idle=False)), {})

    def test_neon_hydrogen_flashlite_and_unknown_blocked_and_never_forced(self):
        for model, expected_err in [
            ("gemini-4-neon-xhigh", "Neon and Hydrogen"),
            ("gemini-4-hydrogen-high", "Neon and Hydrogen"),
            ("gemini-3.5-flash-lite", "Flash-Lite"),
            ("Gemini 3.5 Flash Lite", "Flash-Lite"),
            ("claude-sonnet-5-6", "only allowed on Gemini Helium"),
        ]:
            cid = f"conv-{model.replace(' ', '_')}"
            write_planner(self.tf, model, 3000, 300_000, step_idx=1)
            self.hook("PreToolUse", self.pre_payload(cid, 2, "c1", "run_command", {"CommandLine": "gate"}))
            write_generic(self.tf, 2, status="RUNNING")
            self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {}, msg=model)
            pre = self.hook(
                "PreToolUse",
                self.pre_payload(cid, 3, "s1", "schedule", {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}),
            )
            self.assertEqual(pre.get("decision"), "deny", msg=model)
            self.assertIn(expected_err, pre.get("reason", ""), msg=model)

    def test_helium_dynamic_caps_and_final_beat_prompt(self):
        for ctx, expected_cap in [(79_000, 0), (80_000, 3), (150_000, 4), (300_000, 5), (500_000, 6)]:
            cid = f"conv-cap-{ctx}"
            write_planner(self.tf, "gemini-helium-xhigh", 3000, ctx - 3000, step_idx=1)
            self.hook("PreToolUse", self.pre_payload(cid, 2, "c1", "run_command", {"CommandLine": "build"}))
            write_generic(self.tf, 2, status="RUNNING")
            res = self.hook("Stop", self.stop_payload(cid, fully_idle=False))
            if expected_cap == 0:
                self.assertEqual(res, {})
                pre = self.hook(
                    "PreToolUse",
                    self.pre_payload(cid, 3, "s1", "schedule", {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}),
                )
                self.assertEqual(pre.get("decision"), "deny")
                self.assertIn("context >= 80k", pre.get("reason", ""))
            else:
                self.assertEqual(res.get("decision"), "continue")
                self.assertIn(f"cap {expected_cap} beats", res.get("reason", ""))

        cid = "conv-final"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 100_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload(cid, 2, "c1", "run_command", {"CommandLine": "build"}))
        write_generic(self.tf, 2, status="RUNNING")
        write_sys_msg(self.tf, 5, agy_msg(f"{cid}/task-4", "[cacheguard 1/3] beat 1"))
        write_sys_msg(self.tf, 8, agy_msg(f"{cid}/task-7", "[cacheguard 2/3] beat 2"))
        res_final = self.hook("Stop", self.stop_payload(cid, fully_idle=False))
        self.assertEqual(res_final.get("decision"), "continue")
        self.assertIn("Final beat (cap reached): run 0 tools", res_final.get("reason", ""))

    def test_fired_beat_cap_non_vacuous_and_poll_cannot_reset(self):
        cid = "conv-fired"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 100_000, step_idx=10)
        self.hook("PreToolUse", self.pre_payload(cid, 11, "c1", "run_command", {"CommandLine": "long-build"}))
        write_generic(self.tf, 11, status="RUNNING")

        sched_args = {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}
        self.hook("PostToolUse", self.post_payload(cid, 12, "sc", "schedule", sched_args, result="Wait cancelled (agent already has undelivered messages)."))
        write_sys_msg(self.tf, 13, "Stop hook blocked termination: CacheGuard keepalive required... [cacheguard 1/3]")

        for beat, arm_step, fire_step in [(1, 14, 16), (2, 18, 20)]:
            args = {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": f"[cacheguard {beat}/3]"}
            self.assertEqual(self.hook("PreToolUse", self.pre_payload(cid, arm_step, f"s{beat}", "schedule", args)), {})
            self.hook("PostToolUse", self.post_payload(cid, arm_step, f"s{beat}", "schedule", args, result=f"task id: {cid}/task-{arm_step}"))
            write_generic(self.tf, arm_step, status="RUNNING")
            write_sys_msg(self.tf, fire_step, agy_msg(f"{cid}/task-{arm_step}", f"[cacheguard {beat}/3]"))

        self.hook("PreToolUse", self.pre_payload(cid, 30, "poll1", "run_command", {"CommandLine": "echo poll"}))
        self.hook("PostToolUse", self.post_payload(cid, 30, "poll1", "run_command", {"CommandLine": "echo poll"}))

        args3 = {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 3/3]"}
        self.assertEqual(self.hook("PreToolUse", self.pre_payload(cid, 31, "s3", "schedule", args3)), {})
        self.hook("PostToolUse", self.post_payload(cid, 31, "s3", "schedule", args3, result=f"task id: {cid}/task-31"))
        write_sys_msg(self.tf, 33, agy_msg(f"{cid}/task-31", "[cacheguard 3/3]"))

        deny4 = self.hook("PreToolUse", self.pre_payload(cid, 35, "s4", "schedule", {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 4/3]"}))
        self.assertEqual(deny4.get("decision"), "deny")
        self.assertIn("hard cap reached (3 fired beats", deny4.get("reason", ""))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        self.hook("Stop", self.stop_payload(cid, fully_idle=True))
        self.hook("PreToolUse", self.pre_payload(cid, 50, "c2", "run_command", {"CommandLine": "build-2"}))
        write_generic(self.tf, 50, status="RUNNING")
        self.assertEqual(self.hook("PreToolUse", self.pre_payload(cid, 51, "sn", "schedule", args3)), {})

    def test_no_duplicate_live_timers_and_manage_task_kill_exact_id(self):
        cid = "conv-dup"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 120_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload(cid, 2, "c1", "run_command", {"CommandLine": "build-1"}))
        write_generic(self.tf, 2, status="RUNNING")
        sched = {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}
        self.hook("PostToolUse", self.post_payload(cid, 3, "s1", "schedule", sched, result=f"task id: {cid}/task-3"))
        write_generic(self.tf, 3, status="RUNNING")

        self.hook("PreToolUse", self.pre_payload(cid, 6, "c2", "run_command", {"CommandLine": "build-2"}))
        self.hook("PreToolUse", self.pre_payload(cid, 7, "c3", "run_command", {"CommandLine": "build-3"}))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        dup = self.hook("PreToolUse", self.pre_payload(cid, 8, "s2", "schedule", sched))
        self.assertEqual(dup.get("decision"), "deny")
        self.assertIn("already live", dup.get("reason", ""))

        self.hook("PostToolUse", self.post_payload(cid, 9, "k1", "manage_task", {"Action": "kill", "TaskId": f"{cid}/task-999"}))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        self.hook("PostToolUse", self.post_payload(cid, 10, "k2", "manage_task", {"Action": "kill", "TaskId": f"{cid}/task-3"}))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)).get("decision"), "continue")

    def test_crons_denied_outright_and_unrelated_keepalive_allowed(self):
        cid = "conv-cron"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 120_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload(cid, 2, "c1", "run_command", {"CommandLine": "build"}))
        write_generic(self.tf, 2, status="RUNNING")

        for bad_args, expected_substr in [
            ({"CronExpression": "*/1 * * * *", "IsDaemon": False, "MaxIterations": 3, "Prompt": "[cacheguard] kill after 19:35"}, "CronExpression is forbidden"),
            ({"DurationSeconds": 75, "IsDaemon": True, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}, "IsDaemon=false"),
            ({"DurationSeconds": 75, "Prompt": "[cacheguard 1/3]"}, "TimerCondition='any'"),
            ({"DurationSeconds": 75, "TimerCondition": "never", "Prompt": "[cacheguard 1/3]"}, "TimerCondition='any'"),
            ({"DurationSeconds": 44, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}, "outside [45, 90]"),
            ({"DurationSeconds": 91, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}, "outside [45, 90]"),
        ]:
            pre = self.hook("PreToolUse", self.pre_payload(cid, 3, "b", "schedule", bad_args))
            self.assertEqual(pre.get("decision"), "deny", f"Expected deny for {bad_args}")
            self.assertIn(expected_substr, pre.get("reason", ""), f"Wrong reason for {bad_args}")

        for idx, ok_dur in enumerate((45, 90, "75")):
            sub_cid = f"conv-dur-{idx}"
            self.hook("PreToolUse", self.pre_payload(sub_cid, 2, "c1", "run_command", {"CommandLine": "build"}))
            pre = self.hook(
                "PreToolUse",
                self.pre_payload(sub_cid, 4, "ok", "schedule", {"DurationSeconds": ok_dur, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}),
            )
            self.assertEqual(pre, {}, f"Expected passthrough for DurationSeconds={ok_dur}")

        for prompt in ("Check HTTP keepalive timeout on prod", "Review cache keepalive docs"):
            unrelated = self.hook(
                "PreToolUse",
                self.pre_payload(cid, 5, "u1", "schedule", {"CronExpression": "0 * * * *", "IsDaemon": True, "Prompt": prompt}),
            )
            self.assertEqual(unrelated, {}, msg=prompt)

    def test_large_transcript_over_256kb_still_enforces(self):
        cid = "conv-big"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 140_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload(cid, 2, "c1", "run_command", {"CommandLine": "gate"}))
        write_generic(self.tf, 2, status="RUNNING")
        pad = "x" * 10_000
        for si in range(3, 33):
            write_generic(self.tf, si, status="DONE", content=pad)
        self.assertGreater(os.path.getsize(self.tf), 256_000)
        res = self.hook("Stop", self.stop_payload(cid, fully_idle=False))
        self.assertEqual(res.get("decision"), "continue")
        self.assertIn("DurationSeconds=75", res.get("reason", ""))

    def test_concurrent_hooks_preserve_all_waits_with_flock(self):
        cid = "conv-conc"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 120_000, step_idx=1)

        def start_cmd(i):
            self.hook("PreToolUse", self.pre_payload(cid, 10 + i, f"id-{i}", "run_command", {"CommandLine": f"cmd-{i}"}))

        with concurrent.futures.ThreadPoolExecutor(max_workers=12) as ex:
            list(ex.map(start_cmd, range(12)))

        st_path = os.path.join(self.adir, "scratch", f".cacheguard_state_{cid}.json")
        with open(st_path) as fh:
            st = json.load(fh)
        self.assertEqual(len(st["pending_waits"]), 12)

        def finish_cmd(i):
            self.hook("PostToolUse", self.post_payload(cid, 10 + i, f"id-{i}", "run_command", {"CommandLine": f"cmd-{i}"}))

        with concurrent.futures.ThreadPoolExecutor(max_workers=12) as ex:
            list(ex.map(finish_cmd, range(11)))

        with open(st_path) as fh:
            st_after = json.load(fh)
        self.assertEqual(list(st_after["pending_waits"].keys()), ["id-11"])

    def test_string_typed_args_workflows_send_message_swarm_and_kills(self):
        cid = "conv-misc"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 120_000, step_idx=1)

        self.hook("PreToolUse", self.pre_payload(cid, "2", "d1", "run_command", {"CommandLine": "srv", "IsDaemon": "true"}))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        self.hook("PreToolUse", self.pre_payload(cid, 3, "wf1", "run_workflow", {"Description": "fast"}))
        self.hook("PostToolUse", self.post_payload(cid, 3, "wf1", "run_workflow", {"Description": "fast"}, result="Workflow finished: OK"))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        self.hook("PreToolUse", self.pre_payload(cid, 4, "", "run_workflow", {"Description": "slow"}))
        self.hook("PostToolUse", self.post_payload(cid, 4, "", "run_workflow", {"Description": "slow"}, result=f"Tool is running as a background task with task id: {cid}/task-4."))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)).get("decision"), "continue")
        write_sys_msg(self.tf, 5, agy_msg(f"{cid}/task-4", f'Task id "{cid}/task-4" finished with result: ok'))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        self.hook("PostToolUse", self.post_payload(cid, 6, "m1", "send_message", {"Recipient": "sub-abc", "Message": "go"}))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)).get("decision"), "continue")
        write_sys_msg(self.tf, 7, agy_msg("sub-abc", "done"))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        self.hook("PostToolUse", self.post_payload(cid, 8, "m2", "send_message", {"Recipient": "sub-def", "Message": "go"}))
        self.hook("PostToolUse", self.post_payload(cid, 9, "mk1", "manage_subagents", {"Action": "kill", "ConversationIds": ["sub-def"]}))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        self.hook("PostToolUse", self.post_payload(cid, 10, "sw1", "swarm", {"action": "add", "name": "worker-1", "brief": "do x"}))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)).get("decision"), "continue")
        self.hook("PostToolUse", self.post_payload(cid, 11, "sw2", "swarm", {"action": "kill", "name": "worker-1"}))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

    def test_continuation_cancel_ttl_corrupt_and_parser_hardening(self):
        cid = "conv-p3"
        write_planner(self.tf, "gemini-helium-xhigh", 3000, 120_000, step_idx=1)
        self.hook("PreToolUse", self.pre_payload(cid, 2, "", "run_command", {"CommandLine": "a"}))
        self.hook("PreToolUse", self.pre_payload(cid, 3, "", "run_command", {"CommandLine": "b"}))
        st_path = os.path.join(self.adir, "scratch", f".cacheguard_state_{cid}.json")
        with open(st_path) as fh:
            self.assertEqual(len(json.load(fh)["pending_waits"]), 2)

        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False, cont=True)), {})

        sched = {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"}
        self.hook("PostToolUse", self.post_payload(cid, 7, "s2", "schedule", sched, result=f"task id: {cid}/task-7"))
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False, term="USER_CANCELED")), {})
        with open(st_path) as fh:
            self.assertEqual(json.load(fh)["armed_at"], 0)

        with open(st_path) as fh:
            st = json.load(fh)
        for w in st["pending_waits"].values():
            w["started_at"] = time.time() - 700
        with open(st_path, "w") as fh:
            json.dump(st, fh)
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        with open(st_path, "w") as fh:
            fh.write("{corrupt")
        self.assertEqual(self.hook("Stop", self.stop_payload(cid, fully_idle=False)), {})

        for bad_raw in ("{bad json", '{"Prompt":"\\u+041"}'):
            proc = subprocess.run([self.bin_path, "Stop"], input=bad_raw, text=True, capture_output=True, timeout=5, check=True)
            self.assertEqual(json.loads(proc.stdout.strip()), {})

        surr_raw = json.dumps(
            self.pre_payload(cid, 20, "sx", "schedule", {"CronExpression": "*/1 * * * *", "Prompt": "PLACEHOLDER"})
        ).replace("PLACEHOLDER", "\\uD800\\u0063ache-keepalive")
        proc = subprocess.run([self.bin_path, "PreToolUse"], input=surr_raw, text=True, capture_output=True, timeout=5, check=True)
        out = json.loads(proc.stdout.strip())
        self.assertEqual(out.get("decision"), "deny")
        self.assertIn("CronExpression is forbidden", out.get("reason", ""))

    def test_hooks_json_shell_command_dispatches_on_host_os(self):
        if not os.path.exists(INSTALLED_BIN):
            self.skipTest("Installed binary not built")
        with open(REPO_ROOT / "hooks.json") as fh:
            cfg = json.load(fh)
        cmd_str = cfg["cacheguard"]["PreToolUse"][0]["hooks"][0]["command"]
        write_planner(self.tf, "gemini-4-neon-xhigh", 3000, 300_000, step_idx=1)
        payload = self.pre_payload(
            "conv-shell",
            2,
            "s1",
            "schedule",
            {"DurationSeconds": 75, "TimerCondition": "any", "Prompt": "[cacheguard 1/3]"},
        )
        shell_argv = ["cmd", "/c", cmd_str] if os.name == "nt" else ["sh", "-c", cmd_str]
        proc = subprocess.run(
            shell_argv,
            cwd=str(REPO_ROOT),
            input=json.dumps(payload),
            text=True,
            capture_output=True,
            timeout=5,
            check=True,
        )
        out = json.loads(proc.stdout.strip())
        self.assertEqual(out.get("decision"), "deny")
        self.assertIn("Neon and Hydrogen", out.get("reason", ""))


class InstalledBinaryTests(CacheGuardTests):
    TARGET_BIN = INSTALLED_BIN


if __name__ == "__main__":
    unittest.main()
