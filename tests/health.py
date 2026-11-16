"""Offline cluster health TUI tests; all Kubernetes/Prometheus responses are fixtures."""
import subprocess
import unittest
from memory import FIXTURE, PENGUIN, Session

HEALTH = r'''
def obj(name,kind,uid=None):return {"kind":kind,"metadata":meta(name,uid or name+"-uid")}
def active(name,kind,owner,limit="1000Mi"):
 p=pod(name,"unused")
 p["metadata"]["ownerReferences"]=[{"uid":owner+"-uid","kind":kind,"name":owner,"controller":True}]
 p["spec"]["containers"][0]["resources"]={"limits":{"memory":limit}} if limit else {}
 return p
if "--raw" in a:
 path=a[a.index("--raw")+1];q=urllib.parse.parse_qs(urllib.parse.urlparse(path).query)["query"][0]
 if q!="vector(1)":
  if cfg.get("query_failure"):fail("Prometheus temporarily unavailable")
  results=[]
  def s(name,value,**labels):results.append({"metric":{"__name__":name,**labels},"value":[time.time(),str(value)]})
  if "health_root_cpu_avg" in q:
   if not cfg.get("no_node_metrics"):
    s("health_root_cpu_now",1,node="node-a",cpu="total")
    s("health_root_cpu_avg",8.5,node="node-a",cpu="total")
    s("health_root_cpu_ts",time.time(),node="node-a",cpu="total")
  else:
   for name,value in [("container_memory_working_set_bytes",100*1048576),("health_memory_avg",950*1048576),("health_memory_ts",time.time())]:
    s(name,value,namespace="demo-ns",pod="memory-app-abc-1",container="web")
   if not cfg.get("no_node_metrics"):
    for name,value in [("container_memory_working_set_bytes",5000*1048576),("health_memory_avg",9500*1048576),("health_memory_ts",time.time())]:s(name,value,node="node-a",id="/")
  emit({"status":"success","data":{"resultType":"vector","result":results}})
if "get" in a:
 resource=a[a.index("get")+1]
 if resource=="nodes":emit({"items":[{"metadata":{"name":"node-a"},"status":{"capacity":{"cpu":"10","memory":"12000Mi"},"allocatable":{"memory":"10000Mi"},"addresses":[{"address":"10.0.0.1","type":"InternalIP"}],"conditions":[{"type":"Ready","status":"True"}]}}]})
 if resource=="deployments.apps":emit({"items":[obj("memory-app","Deployment")]})
 if resource=="rollouts.argoproj.io":emit({"items":[obj("roll-app","Rollout")]})
 if resource=="statefulsets.apps":emit({"items":[obj("state-app","StatefulSet")]})
 if resource=="daemonsets.apps":emit({"items":[obj("daemon-app","DaemonSet")]})
 if resource=="jobs.batch":emit({"items":[obj("job-app","Job")]})
 if resource=="replicasets.apps":emit({"items":[{"metadata":meta("memory-app-abc","rs-web","memory-app-uid")}]})
 if resource=="pods":
  web=pod("memory-app-abc-1","rs-web");web["spec"]["containers"][0]["resources"]={"limits":{"memory":"1000Mi"}}
  job=active("job-app-pod","Job","job-app");job["status"]["phase"]="Succeeded"
  emit({"items":[web,active("state-app-0","StatefulSet","state-app"),active("daemon-app-pod","DaemonSet","daemon-app",None),job]})
'''
HEALTH_FIXTURE = FIXTURE.replace('if a[:2]==["config","view"]:', HEALTH + '\nif a[:2]==["config","view"]:')


class HealthSession(Session):
    def __init__(self, config=None, rows=60, columns=180, options=()):
        super().__init__(config, rows, columns, command=["k8s", "health", *options], fixture=HEALTH_FIXTURE)

    def reports(self):
        return [c for c in self.calls() if "nodes" in c]

    def enter_dashboard(self):
        self.wait(lambda: b"ctx-a" in self.data)
        self.send(b"\r")
        if self.config.get("two_prometheuses"):
            self.wait(lambda: b"prometheus-green:9090" in self.data)
            self.send(b"\r")
        self.wait(lambda: any("jobs.batch" in c for c in self.calls()))
        self.wait(lambda: any("--raw" in c and "health_root_cpu_avg" in c[-1] for c in self.calls()))
        self.pump(0.6)


class HealthTests(unittest.TestCase):
    def test_all_workloads_nodes_refresh_and_no_exec(self):
        s = HealthSession({"two_prometheuses": True})
        try:
            s.enter_dashboard()
            s.wait(lambda: s.contains("95.0%"))
            self.assertTrue(s.contains("100.0MiB"))
            s.send(b"2")
            s.wait(lambda: s.contains("85.0%"))  # Actual CPU cores / physical capacity.
            s.send(b"3")
            s.wait(lambda: s.contains("StatefulSet"))
            self.assertTrue(s.contains("daemon-app"))
            self.assertTrue(s.contains("job-app"))
            self.assertTrue(s.contains("roll-app"))  # Even zero-replica workloads remain visible.
            self.assertFalse(any("exec" in c for c in s.calls()))
            self.assertFalse(any("namespaces" in c for c in s.calls()))  # Whole-cluster scan.
            count = len(s.reports())
            s.send(b"r")
            s.wait(lambda: len(s.reports()) > count)
            count = len(s.reports())
            s.wait(lambda: len(s.reports()) > count, timeout=10)
            queries = [c[-1] for c in s.calls() if "--raw" in c]
            self.assertTrue(any("avg_over_time" in q for q in queries))
            for c in s.calls():
                for mutation in ("apply", "use-context", "set-context", "delete", "patch"):
                    self.assertNotIn(mutation, c)
        finally:
            status, _, restored = s.close()
        self.assertEqual(status, 0)
        self.assertTrue(restored)

    def test_failed_refresh_keeps_old_report_and_marks_it_unconfirmed(self):
        s = HealthSession()
        try:
            s.enter_dashboard()
            s.config["query_failure"] = True
            s.save()
            s.send(b"r")
            s.wait(lambda: s.contains("Prometheus temporarily unavailable"))
            self.assertTrue(s.contains("현재 건강성 미확인"))
            self.assertTrue(s.contains("memory-app"))
        finally:
            status, _, restored = s.close()
        self.assertEqual(status, 0)
        self.assertTrue(restored)

    def test_small_terminal_and_detail_scroll(self):
        s = HealthSession(rows=12, columns=40)
        try:
            s.enter_dashboard()
            s.send(b"3/memory-app\r\r\x1b[F\x1b[6~")
        finally:
            status, data, restored = s.close()
        self.assertEqual(status, 0)
        self.assertNotIn(b"panicked", data)
        self.assertTrue(restored)

    def test_invalid_thresholds_fail_before_any_cluster_access(self):
        for options in (("--node-cpu-warning", "95"), ("--app-memory-critical", "NaN"), ("--node-memory-critical", "101")):
            result = subprocess.run([str(PENGUIN), "k8s", "health", *options], capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("warning < critical", result.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
