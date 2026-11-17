"""Offline PTY coverage for `penguin k8s memory`; only fixture kubectl is executed."""
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import struct
import subprocess
import tempfile
import termios
import time
import unittest

PENGUIN = Path(__file__).resolve().parents[1] / "target/debug/penguin"
FIXTURE = r'''#!/usr/bin/env python3
import json,os,pathlib,sys,time,urllib.parse
root=pathlib.Path(os.environ["PENGUIN_MEMORY_FIXTURE"])
cfg=json.loads((root/"config.json").read_text())
a=sys.argv[1:]
with (root/"calls.jsonl").open("a") as f: f.write(json.dumps(a)+"\n")
def emit(d):print(json.dumps(d));sys.exit(0)
def fail(s):print(s,file=sys.stderr);sys.exit(1)
def meta(name,uid,owner=None):
 d={"name":name,"namespace":"demo-ns","uid":uid}
 if owner:d["ownerReferences"]=[{"uid":owner,"controller":True}]
 return d
def work(name,kind="Deployment"):return {"kind":kind,"metadata":meta(name,name+"-uid")}
def pod(name,owner):
 return {"metadata":meta(name,name+"-uid",owner),"spec":{"nodeName":"node-1","containers":[{"name":"web","resources":{"limits":{"memory":"3Gi"},"requests":{"memory":"3Gi","cpu":"1"}},"env":[{"name":"JAVA_OPTS","value":"-Xmx1G -Xms1G -XX:MaxMetaspaceSize=256M -Dpassword=HIDDEN_SECRET"}]}]},"status":{"phase":"Running","containerStatuses":[{"name":"web","containerID":"containerd://"+name,"restartCount":0,"state":{"running":{"startedAt":"2026-01-01T00:00:00Z"}}}]}}
if a[:2]==["config","view"]:emit({"current-context":"ctx-a","contexts":[{"name":"ctx-a","context":{"cluster":"cluster-a"}},{"name":"ctx-b","context":{"cluster":"cluster-b"}}]})
if "--context" not in a:fail("context is required")
if "exec" in a:
 if cfg.get("slow_exec"):time.sleep(25)
 if cfg.get("exec_failure"):fail("Error from server (BadRequest): Upgrade request required")
 print("PID 1\n---STATUS---\nName: java\nVmRSS: 2750000 kB\nRssAnon: 2700000 kB\nThreads: 614\n---SMAPS---\nPss: 2740000 kB\n---CGROUP---\n0::/\n---MEMORY---\nmemory.current\n3000000000\nanon 2800000000\nfile 200000000")
 if "VM.native_memory" in a[-1]:print('---FLAGS---\n-XX:MaxHeapSize=1073741824 -XX:ThreadStackSize=1024 -XX:ActiveProcessorCount=48\n---NMT---\nNative memory tracking is not enabled\n---THREADS---\n"http-nio-6542-exec-1" #1\n"http-nio-6542-exec-2" #2\n"apm-worker-1" #3')
 sys.exit(0)
if "--raw" in a:
 path=a[a.index("--raw")+1];q=urllib.parse.parse_qs(urllib.parse.urlparse(path).query)["query"][0]
 if cfg.get("policy_block"):fail("proxyconnect tcp: Unavailable For Legal Reasons")
 if q=="vector(1)":emit({"status":"success","data":{"resultType":"vector","result":[{"metric":{},"value":[time.time(),"1"]}]}})
 if cfg.get("query_failure"):fail("Prometheus temporarily unavailable")
 results=[]
 def sample(metric,value,**labels):results.append({"metric":{"__name__":metric,"namespace":"demo-ns","pod":"memory-app-abc-1",**labels},"value":[time.time(),str(value)]})
 if not cfg.get("no_metrics"):
  sample("container_memory_working_set_bytes",2766*1048576,container="web")
  sample("container_memory_rss",2721*1048576,container="web")
  sample("container_memory_cache",309*1048576,container="web")
  sample("container_memory_usage_bytes",3071*1048576,container="web")
  sample("container_threads",614,container="web")
  sample("container_memory_rss",999999*1048576)
  for job in ["a","b"]:
   sample("jvm_memory_used_bytes",400*1048576,area="heap",id="G1 Old Gen",job=job)
   sample("jvm_memory_committed_bytes",1024*1048576,area="heap",id="G1 Old Gen",job=job)
  sample("jvm_memory_max_bytes",1073741824,area="heap",id="G1 Old Gen")
  sample("jvm_memory_used_bytes",210*1048576,area="nonheap",id="Metaspace")
  sample("jvm_memory_committed_bytes",320*1048576,area="nonheap",id="Metaspace")
  sample("jvm_buffer_memory_used_bytes",12.5*1048576,id="direct")
  sample("jvm_threads_live_threads",563)
  sample("system_cpu_count",48)
  results.append({"metric":{"__name__":"container_memory_working_set_bytes","namespace":"demo-ns","pod":"roll-app-abc-1","container":"web"},"value":[time.time(),"524288000"]})
 emit({"status":"success","data":{"resultType":"vector","result":results}})
if "get" not in a:fail("only get/exec are allowed")
resource=a[a.index("get")+1]
if resource=="services":
 names=[] if cfg.get("no_prometheus") else ["prometheus-blue"]
 if cfg.get("two_prometheuses"):names.append("prometheus-green")
 emit({"items":[{"metadata":{"name":n,"namespace":"observability"},"spec":{"ports":[{"name":"http","port":9090}]}} for n in names]})
if resource=="namespaces":emit({"items":[{"metadata":{"name":"demo-ns"}}]})
if resource in ["deployments.apps","rollouts.argoproj.io"]:
 if resource=="rollouts.argoproj.io" and cfg.get("no_rollout_crd"):fail('error: the server doesn\'t have a resource type "rollouts"')
 kind="Rollout" if resource.startswith("rollouts") else "Deployment"
 names=["roll-app"] if kind=="Rollout" else ["idle-app","memory-app"]
 index=a.index(resource)+1
 if index<len(a) and not a[index].startswith("-"):emit(work(a[index],kind))
 emit({"items":[work(n,kind) for n in names]})
if resource=="replicasets.apps":emit({"items":[{"metadata":meta("memory-app-abc","rs-web","memory-app-uid")},{"metadata":meta("roll-app-abc","rs-roll","roll-app-uid")},{"metadata":meta("idle-app-abc","rs-idle","idle-app-uid")}]})
if resource=="pods":emit({"items":[pod("memory-app-abc-1","rs-web"),pod("roll-app-abc-1","rs-roll"),pod("idle-app-abc-1","rs-idle")]})
fail("unexpected call "+repr(a))
'''


class Session:
    def __init__(self, config=None, rows=60, columns=180, command=None, fixture=None, extra_env=None, temporary_cwd=False):
        self.tmp = tempfile.TemporaryDirectory(prefix="penguin-memory-test-")
        self.root = Path(self.tmp.name)
        self.config = config or {}
        self.save()
        binary = self.root / "kubectl"
        binary.write_text(fixture or FIXTURE)
        binary.chmod(0o755)
        self.master, self.slave = pty.openpty()
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
        self.initial = termios.tcgetattr(self.slave)
        env = dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ["PATH"], PENGUIN_MEMORY_FIXTURE=str(self.root))
        if extra_env: env.update(extra_env(self.root) if callable(extra_env) else extra_env)
        self.environment = env
        self.cwd = self.root if temporary_cwd else None
        self.process = subprocess.Popen([str(PENGUIN), *(command or ["k8s", "memory", "--no-debug-container"])], stdin=self.slave, stdout=self.slave, stderr=self.slave, env=env, cwd=self.cwd)
        self.data = bytearray()

    def save(self):
        (self.root / "config.json").write_text(json.dumps(self.config))

    def pump(self, seconds=0.15):
        until = time.monotonic() + seconds
        while time.monotonic() < until:
            if select.select([self.master], [], [], 0.04)[0]:
                try:
                    self.data.extend(os.read(self.master, 65536))
                except OSError:
                    break

    def wait(self, predicate, timeout=12):
        until = time.monotonic() + timeout
        while time.monotonic() < until:
            self.pump()
            if predicate():
                self.pump(0.25)
                return
            if self.process.poll() is not None:
                break
        raise AssertionError("Timed out; terminal tail: " + self.data.decode(errors="replace")[-3000:])

    def send(self, keys):
        os.write(self.master, keys)
        self.pump(0.25)

    def calls(self):
        path = self.root / "calls.jsonl"
        return [json.loads(x) for x in path.read_text().splitlines()] if path.exists() else []

    def contains(self, text):
        # Ratatui moves the cursor over blank cells instead of writing literal spaces.
        plain = re.sub(rb'\x1b\[[0-?]*[ -/]*[@-~]', b'', self.data).decode(errors="replace")
        return "".join(text.split()) in "".join(plain.split())

    def snapshots(self):
        return [c for c in self.calls() if "deployments.apps" in c and "memory-app" in c]

    def enter_detail(self):
        self.wait(lambda: b"ctx-a" in self.data)
        self.send(b"\r")
        if self.config.get("two_prometheuses"):
            self.wait(lambda: b"prometheus-green:9090" in self.data)
            self.send(b"\r")
        self.wait(lambda: b"demo-ns" in self.data)
        self.send(b"\r")
        self.wait(lambda: b"memory-app" in self.data and b"roll-app" in self.data)
        # The unmonitored deployment is excluded; monitored deployment sorts first.
        if b"idle-app" in self.data:
            raise AssertionError("Unmonitored workload was shown")
        self.send(b"\r")
        self.wait(lambda: self.contains("2.70 GiB") or self.contains("2766.0 MiB"))
        self.wait(lambda: any("exec" in c for c in self.calls()))
        self.pump(0.4)

    def close(self):
        if self.process.poll() is None:
            self.send(b"q")
        self.process.wait(timeout=5)
        self.pump(0.15)
        restored = termios.tcgetattr(self.slave) == self.initial
        status = self.process.returncode
        data = bytes(self.data)
        os.close(self.master)
        os.close(self.slave)
        self.tmp.cleanup()
        return status, data, restored


class MemoryTests(unittest.TestCase):
    def test_summary_hides_raw_details_and_number_keys_open_them(self):
        s=Session()
        try:
            s.enter_detail()
            self.assertTrue(s.contains("Anonymous"))
            self.assertTrue(s.contains("GC live / Direct"))
            self.assertFalse(s.contains("http-nio-#-exec-#"))
            self.assertFalse(s.contains("ThreadStackSize"))
            before=len([c for c in s.calls()if "exec"in c])
            s.send(b"2");s.send(b"3");s.send(b"4");s.send(b"\x1b[F")
            s.wait(lambda:s.contains("http-nio-#-exec-#"))
            self.assertEqual(len([c for c in s.calls()if "exec"in c]),before)
            s.send(b"1")
        finally:status,_,restored=s.close()
        self.assertEqual(status,0);self.assertTrue(restored)

    def test_scrolling_kb_diagnostics_repaints_the_physical_screen(self):
        fixture=FIXTURE.replace("Native memory tracking is not enabled", "Total: reserved=2048KB, committed=1024KB\\n- Class (reserved=512KB, committed=256KB)").replace("VmRSS: 2750000", "VmRSS:\\t2750000")
        s=Session(fixture=fixture,rows=24,columns=80)
        try:
            s.enter_detail()
            s.send(b"4")
            before=s.data.count(b"\x1b[2J")
            for keys in [b"\x1b[F",b"\x1b[H",b"\x1b[6~",b"\x1b[5~",b"j",b"k"]:
                s.send(keys)
            self.assertGreaterEqual(s.data.count(b"\x1b[2J")-before,4)
        finally:
            status,data,restored=s.close()
        self.assertEqual(status,0)
        self.assertNotIn(b"panicked",data)
        self.assertTrue(restored)

    def test_full_navigation_multiple_prometheuses_refresh_and_diagnostics(self):
        s = Session({"two_prometheuses": True})
        try:
            s.enter_detail()
            self.assertIn(b"90.0%", s.data)
            self.assertFalse(s.contains("999999.0 MiB"))
            self.assertNotIn(b"HIDDEN_SECRET", s.data)
            self.assertTrue(s.contains("400.0 MiB"))  # Duplicate scrape jobs are deduplicated.
            before = len(s.snapshots())
            s.send(b"r")
            s.wait(lambda: len(s.snapshots()) > before)
            before = len(s.snapshots())
            s.wait(lambda: len(s.snapshots()) > before, timeout=9)  # Automatic 5s refresh.
            s.send(b"4")
            s.send(b"\x1b[F")  # End: expose exec/NMT/thread groups.
            s.wait(lambda: s.contains("http-nio-#-exec-#"))
            before = len([c for c in s.calls() if "exec" in c and "VM.native_memory" in c[-1]])
            s.send(b"D")
            s.wait(lambda: len([c for c in s.calls() if "exec" in c and "VM.native_memory" in c[-1]]) > before)
            for call in s.calls():
                self.assertNotIn("use-context", call)
                self.assertNotIn("set-context", call)
                self.assertNotIn("apply", call)
        finally:
            status, data, restored = s.close()
        self.assertEqual(status, 0)
        self.assertTrue(restored)
        self.assertIn(b"\x1b[?1049l", data)

    def test_exec_failure_keeps_prometheus_screen_and_no_rollout_crd_is_ok(self):
        s = Session({"exec_failure": True, "no_rollout_crd": True})
        # This case has only the deployment, so use a separate navigation sequence.
        try:
            s.wait(lambda: b"ctx-a" in s.data)
            s.send(b"\r")
            s.wait(lambda: b"demo-ns" in s.data)
            s.send(b"\r")
            s.wait(lambda: b"memory-app" in s.data)
            self.assertNotIn(b"idle-app", s.data)
            s.send(b"\r")
            s.wait(lambda: s.contains("2.70 GiB") or s.contains("2766.0 MiB"))
            s.wait(lambda: any("exec" in c for c in s.calls()))
            s.pump(0.5)
            s.send(b"4")
            s.send(b"\x1b[F")
            s.wait(lambda: s.contains("Upgrade request required"))
        finally:
            status, _, restored = s.close()
        self.assertEqual(status, 0)
        self.assertTrue(restored)

    def test_cancel_slow_exec_restores_terminal_promptly(self):
        s = Session({"slow_exec": True})
        start = time.monotonic()
        try:
            s.enter_detail()
            start = time.monotonic()
        finally:
            status, _, restored = s.close()
        self.assertLess(time.monotonic() - start, 3)
        self.assertEqual(status, 0)
        self.assertTrue(restored)

    def test_small_terminal_and_empty_prometheus(self):
        s = Session({"no_prometheus": True}, rows=10, columns=30)
        try:
            s.wait(lambda: b"ctx-a" in s.data)
            s.send(b"\r")
            s.wait(lambda: any("services" in c for c in s.calls()))
            s.pump(0.5)
        finally:
            status, data, restored = s.close()
        self.assertEqual(status, 0)
        self.assertNotIn(b"panicked", data)
        self.assertTrue(restored)

    def test_small_terminal_detail_scroll_does_not_panic(self):
        s = Session(rows=10, columns=30)
        try:
            s.wait(lambda: b"ctx-a" in s.data)
            s.send(b"\r")
            s.wait(lambda: any("namespaces" in c for c in s.calls()))
            s.pump(0.5)
            s.send(b"\r")
            s.wait(lambda: any("replicasets.apps" in c for c in s.calls()))
            s.pump(0.5)
            s.send(b"\r")
            s.wait(lambda: any("exec" in c for c in s.calls()))
            s.send(b"\x1b[6~\x1b[F\x1b[H")
        finally:
            status, data, restored = s.close()
        self.assertEqual(status, 0)
        self.assertNotIn(b"panicked", data)
        self.assertTrue(restored)

    def test_policy_block_stops_discovery_without_another_route(self):
        s = Session({"two_prometheuses": True, "policy_block": True})
        try:
            s.wait(lambda: b"ctx-a" in s.data)
            s.send(b"\r")
            s.wait(lambda: b"Unavailable For Legal Reasons" in s.data)
            self.assertEqual(len([c for c in s.calls() if "--raw" in c]), 1)
        finally:
            status, _, restored = s.close()
        self.assertEqual(status, 0)
        self.assertTrue(restored)


if __name__ == "__main__":
    unittest.main(verbosity=2)
