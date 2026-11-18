"""Offline end-to-end tests: real local Git, fixture gh/kubectl/argocd.

Run after `cargo build`: python3 tests/integration.py
No enterprise network requests or cluster mutations are made.
"""
import fcntl
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time
import unittest

PENGUIN = Path(os.environ.get("PENGUIN_TEST_BIN", Path(__file__).resolve().parents[1] / "target/debug/penguin"))
GIT = shutil.which("git")

FIXTURE = r'''#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys, time
a=sys.argv[1:]; tool=pathlib.Path(sys.argv[0]).name
root=pathlib.Path(os.environ["PENGUIN_FIXTURE"])
cfg=json.loads((root/"fixture.json").read_text()); env=os.environ.get("PENGUIN_DEPLOY_ENV",cfg["environment"]); project=cfg["project"]
real=cfg["git"]; bare=str(root/"remote.git"); branch="branch_"+env
def emit(v): print(json.dumps(v)); sys.exit(0)
def sha(): return subprocess.check_output([real,"--git-dir",bare,"rev-parse",branch],text=True).strip()
with (root/"calls.jsonl").open("a") as f: f.write(json.dumps([tool,a])+"\n")
if tool=="git":
    if "fetch" in a and cfg.get("concurrent_fetch"):
        (root/("fetching-"+env)).touch()
        until=time.monotonic()+10
        while not all((root/("fetching-"+e)).exists() for e in ("sandbox","beta")):
            if time.monotonic()>until:
                print("other environment never reached fetch",file=sys.stderr);sys.exit(1)
            time.sleep(0.05)
    if "merge" in a and cfg.get("slow_merge"):
        (root/"merging").touch(); time.sleep(30)
    if "push" in a and cfg.get("reject_push"):
        print("! [rejected] non-fast-forward",file=sys.stderr);sys.exit(1)
    a=[bare if s==f"http://gitbill.devel.kakao.com/team/{project}.git" else s for s in a]
    os.execv(real,[real]+a)
if tool=="gh":
    endpoint=a[-1]
    if cfg.get("auth_failure"):
        print("HTTP 401: Bad credentials",file=sys.stderr);sys.exit(1)
    if "/contents/" in endpoint: emit({"name":"workflow.yml"})
    if "/jobs?" in endpoint: emit({"jobs":[{"name":"build-image","status":"completed","conclusion":"success"}]})
    run={"id":42,"workflow_id":7,"head_sha":sha(),"head_branch":branch,"event":"push","status":"completed","conclusion":"failure" if cfg.get("build_failure") else "success","html_url":"https://github-secure.kakaocorp.com/team/project/actions/runs/42"}
    if "/runs?" in endpoint:
        old=dict(run,id=999,head_sha="0"*40)
        emit({"workflow_runs":[old,run]})
    if "/actions/runs/42" in endpoint: emit(run)
    if "/actions/workflows/" in endpoint: emit({"id":7,"state":"active"})
if tool=="argocd":
    print("core mode unavailable in fixture",file=sys.stderr);sys.exit(1)
if tool=="kubectl":
    if "config" in a: emit({"contexts":[{"name":"fixture","context":{}}]})
    if cfg.get("cluster_failure"):
        print("Forbidden",file=sys.stderr);sys.exit(1)
    if "applications.argoproj.io" in a:
        emit({"items":[{"metadata":{"name":f"{env}-{project}-web"},"status":{"sync":{"status":"Synced"},"health":{"status":"Healthy"},"resources":[{"kind":"Rollout","name":project+"-web","namespace":"default"}]}}]})
    tag=cfg["original_sha"] if cfg.get("stale_image") else sha()
    emit({"kind":"Rollout","metadata":{"generation":2},"spec":{"replicas":2,"template":{"spec":{"containers":[{"image":f"registry/{project}-web:{env}-{tag[:10]}"}]}}},"status":{"observedGeneration":"2","phase":"Healthy","replicas":2,"updatedReplicas":2,"readyReplicas":2,"availableReplicas":2,"currentPodHash":"new","stableRS":"new","conditions":[{"type":"Completed","status":"True"}]}})
print("unexpected fixture call",tool,a,file=sys.stderr);sys.exit(1)
'''


class DeploymentTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="penguin-e2e-")
        self.root = Path(self.tmp.name)
        self.repo = self.root / "source"
        self.repo.mkdir()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        for tool in ("git", "gh", "kubectl", "argocd"):
            p = self.bin / tool
            p.write_text(FIXTURE)
            p.chmod(0o755)
        self.cfg = {"git": GIT, "environment": "sandbox", "project": "evian"}
        self.git("init", "-b", "branch_sandbox")
        self.git("config", "user.name", "Penguin Test")
        self.git("config", "user.email", "penguin@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        self.git("config", "core.hooksPath", "/dev/null")
        (self.repo / "file").write_text("base\n")
        self.git("add", "file")
        self.git("commit", "-m", "base")
        self.base = self.git("rev-parse", "HEAD")
        self.cfg["original_sha"] = self.base
        subprocess.run([GIT, "clone", "--bare", str(self.repo), str(self.root / "remote.git")], check=True, capture_output=True)
        self.git("remote", "add", "origin", "https://github-secure.kakaocorp.com/team/evian.git")
        self.git("checkout", "-b", "feature/test")
        (self.repo / "file").write_text("feature\n")
        self.git("commit", "-am", "feature")
        self.feature = self.git("rev-parse", "HEAD")

    def tearDown(self):
        self.tmp.cleanup()

    def git(self, *args):
        return subprocess.check_output([GIT, "-C", str(self.repo), *args], text=True, stderr=subprocess.DEVNULL).strip()

    def remote_sha(self):
        return subprocess.check_output([GIT, "--git-dir", str(self.root / "remote.git"), "rev-parse", "branch_" + self.cfg["environment"]], text=True).strip()

    def environment(self):
        (self.root / "fixture.json").write_text(json.dumps(self.cfg))
        return dict(os.environ, PATH=str(self.bin) + os.pathsep + os.environ["PATH"], PENGUIN_FIXTURE=str(self.root))

    def run_penguin(self, *args):
        return subprocess.run([str(PENGUIN), "deploy", self.cfg["environment"], "--plain", "--poll-interval", "1", "--timeout", "1", *args], cwd=self.repo, env=self.environment(), capture_output=True, text=True, timeout=35)

    def assert_clean(self):
        self.assertEqual(self.git("branch", "--show-current"), "feature/test")
        self.assertEqual(self.git("rev-parse", "HEAD"), self.feature)
        self.assertEqual(self.git("status", "--porcelain"), "")
        self.assertEqual(self.git("worktree", "list", "--porcelain").count("worktree "), 1)

    def calls(self):
        p = self.root / "calls.jsonl"
        return [json.loads(line) for line in p.read_text().splitlines()] if p.exists() else []

    def test_success_for_three_projects_and_both_environments(self):
        # Separate fixtures keep every merge and remote independent.
        for project, env in [("evian", "sandbox"), ("tahiti", "sandbox"), ("bahama", "sandbox"), ("evian", "beta"), ("tahiti", "beta"), ("bahama", "beta")]:
            with self.subTest(project=project, environment=env):
                if (project, env) != ("evian", "sandbox"):
                    self.tearDown()
                    self.setUp()
                self.cfg.update(project=project, environment=env)
                self.git("remote", "set-url", "origin", f"https://github-secure.kakaocorp.com/team/{project}.git")
                if env == "beta":
                    subprocess.run([GIT, "--git-dir", str(self.root / "remote.git"), "branch", "branch_beta", self.base], check=True)
                result = self.run_penguin()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                merged = self.remote_sha()
                parents = self.git("show", "-s", "--format=%P", merged)
                self.assertEqual(parents, self.base + " " + self.feature)
                self.assertIn("push 검증 완료", result.stdout)
                self.assertIn("2/2 앱 준비", result.stdout)
                self.assert_clean()

    def test_sandbox_and_beta_deploy_concurrently(self):
        subprocess.run([GIT, "--git-dir", str(self.root / "remote.git"), "branch", "branch_beta", self.base], check=True)
        self.cfg["concurrent_fetch"] = True
        env = self.environment()
        processes = []
        try:
            for target in ("sandbox", "beta"):
                processes.append(subprocess.Popen(
                    [str(PENGUIN), "deploy", target, "--plain", "--poll-interval", "1", "--timeout", "10"],
                    cwd=self.repo, env=dict(env, PENGUIN_DEPLOY_ENV=target),
                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True))
            for process in processes:
                out, err = process.communicate(timeout=35)
                self.assertEqual(process.returncode, 0, out + err)
            for target in ("sandbox", "beta"):
                self.cfg["environment"] = target
                self.assertEqual(self.git("show", "-s", "--format=%P", self.remote_sha()), self.base + " " + self.feature)
            self.assert_clean()
        finally:
            for process in processes:
                if process.poll() is None:
                    process.kill()
                process.communicate()

    def test_sandbox_lock_allows_beta_but_rejects_another_sandbox(self):
        subprocess.run([GIT, "--git-dir", str(self.root / "remote.git"), "branch", "branch_beta", self.base], check=True)
        with (self.repo / ".git/penguin-deploy-sandbox.lock").open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            result = self.run_penguin()
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("penguin deploy sandbox가 실행 중", result.stdout + result.stderr)
            self.assertFalse(any(t != "git" or any(cmd in a for cmd in ("fetch", "merge", "push")) for t, a in self.calls()))
            self.cfg["environment"] = "beta"
            result = self.run_penguin()
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(self.git("show", "-s", "--format=%P", self.remote_sha()), self.base + " " + self.feature)
        self.assert_clean()

    def test_deploy_preserves_staged_unstaged_and_untracked_changes(self):
        (self.repo / "file").write_text("staged local change\n")
        (self.repo / "staged-only").write_text("staged new file\n")
        self.git("add", "file", "staged-only")
        (self.repo / "file").write_text("unstaged local change\n")
        (self.repo / "untracked").write_text("untracked local file\n")
        before = [self.git(*args) for args in [
            ("status", "--porcelain"), ("diff", "--binary"), ("diff", "--cached", "--binary")]]
        result = self.run_penguin()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        merged = self.remote_sha()
        self.assertEqual(self.git("show", "-s", "--format=%P", merged), self.base + " " + self.feature)
        self.assertEqual(self.git("show", merged + ":file"), "feature")
        self.assertEqual(self.git("ls-tree", "--name-only", merged), "file")
        after = [self.git(*args) for args in [
            ("status", "--porcelain"), ("diff", "--binary"), ("diff", "--cached", "--binary")]]
        self.assertEqual(after, before)
        self.assertEqual((self.repo / "file").read_text(), "unstaged local change\n")
        self.assertEqual((self.repo / "staged-only").read_text(), "staged new file\n")
        self.assertEqual((self.repo / "untracked").read_text(), "untracked local file\n")
        self.assertEqual(self.git("branch", "--show-current"), "feature/test")
        self.assertEqual(self.git("rev-parse", "HEAD"), self.feature)
        self.assertEqual(self.git("worktree", "list", "--porcelain").count("worktree "), 1)

    def test_conflict_stops_before_push(self):
        self.git("checkout", "branch_sandbox")
        (self.repo / "file").write_text("conflict\n")
        self.git("commit", "-am", "target change")
        self.git("push", str(self.root / "remote.git"), "branch_sandbox")
        target = self.remote_sha()
        self.git("checkout", "feature/test")
        result = self.run_penguin()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("머지 충돌", result.stdout)
        self.assertEqual(self.remote_sha(), target)
        self.assertFalse(any(t == "git" and "push" in a for t, a in self.calls()))
        self.assert_clean()

    def test_rejected_push_stops_without_force_or_build_watch(self):
        self.cfg["reject_push"] = True
        result = self.run_penguin()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.remote_sha(), self.base)
        self.assertFalse(any("--force" in a and "push" in a for _, a in self.calls()))
        self.assertFalse(any(t == "gh" and "/runs?" in a[-1] for t, a in self.calls()))
        self.assert_clean()

    def test_preflight_failure_never_pushes(self):
        for key in ("auth_failure", "cluster_failure"):
            with self.subTest(key=key):
                self.cfg[key] = True
                result = self.run_penguin()
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(self.remote_sha(), self.base)
                self.cfg[key] = False
        self.assert_clean()

    def test_failed_build_preserves_push_and_skips_deployment_watch(self):
        self.cfg["build_failure"] = True
        result = self.run_penguin()
        self.assertNotEqual(result.returncode, 0)
        self.assertNotEqual(self.remote_sha(), self.base)
        self.assertIn("Actions 실패", result.stdout)
        self.assertNotIn("[6 / 6]", result.stdout)
        self.assert_clean()

    def test_healthy_old_image_does_not_pass(self):
        self.cfg["stale_image"] = True
        result = self.run_penguin()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("새 이미지 대기", result.stdout)
        self.assertIn("배포 확인 제한 시간 초과", result.stdout)
        self.assert_clean()

    def test_dry_run_and_invalid_feature_do_not_push(self):
        result = self.run_penguin("--dry-run")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.remote_sha(), self.base)
        self.git("checkout", "branch_sandbox")
        result = self.run_penguin()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("feature/*", result.stdout)
        self.assertEqual(self.remote_sha(), self.base)

    def test_cancel_during_merge_cleans_worktree(self):
        self.cfg["slow_merge"] = True
        proc = subprocess.Popen([str(PENGUIN), "deploy", "sandbox", "--plain"], cwd=self.repo, env=self.environment(), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            until = time.monotonic() + 20
            while not (self.root / "merging").exists() and time.monotonic() < until:
                time.sleep(0.05)
            self.assertTrue((self.root / "merging").exists())
            proc.send_signal(signal.SIGINT)
            out, err = proc.communicate(timeout=10)
            self.assertNotEqual(proc.returncode, 0, out + err)
            self.assertEqual(self.remote_sha(), self.base)
            self.assert_clean()
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.communicate()


if __name__ == "__main__":
    unittest.main(verbosity=2)
