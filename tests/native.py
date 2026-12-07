"""Offline ephemeral-container lifecycle and NMT/mapping dump round trips."""
import csv
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import unittest
from memory import FIXTURE, Session, PENGUIN

HANDLER=r'''
state_path=root/"debug-state.json"
state=json.loads(state_path.read_text()) if state_path.exists() else {"entries":[],"stopped":[]}
if "patch" in a:
 if cfg.get("debug_forbidden"):fail("Forbidden: ephemeralcontainers")
 patch=json.loads(a[a.index("-p")+1]);state["entries"]=patch[-1]["value"];state_path.write_text(json.dumps(state));print("pod/patched");sys.exit(0)
if "get" in a and a[a.index("get")+1]=="pod":
 name=a[a.index("get")+2];p=pod(name,"rs-web");p["metadata"]["resourceVersion"]="123"
 p["spec"]["ephemeralContainers"]=state["entries"]
 p["status"]["ephemeralContainerStatuses"]=[{"name":e["name"],"state":{"running":{}}} for e in state["entries"]]
 emit(p)
if "exec" in a and a[a.index("-c")+1].startswith("penguin-jdk-"):
 name=a[a.index("-c")+1]
 if "touch /tmp/penguin-memory-debug/stop" in a[-1]:
  state["stopped"].append(name);state_path.write_text(json.dumps(state));sys.exit(0)
 if cfg.get("attach_failure"):nmt="AttachNotSupportedException"
 else:nmt="Total: reserved=2048KB, committed=%sKB\n- Thread (reserved=512KB, committed=256KB)"%cfg.get("nmt_kb",1024)
 print("---NMT---\n"+nmt+"\n---MAPPINGS---")
 if cfg.get("smaps_unavailable"):print("SMAPS_UNAVAILABLE")
 else:print("1000-3000 rw-p 00000000 00:00 0\nRss: %s kB\nPss: 4 kB\nAnonymous: 4 kB\nPrivate_Dirty: 4 kB\n4000-6000 ---p 00000000 00:00 0\nRss: 0 kB\nPss: 0 kB\nAnonymous: 0 kB"%cfg.get("rss_kb",4))
 print("PENGUIN_SMAPS_END\n---FLAGS---\n-XX:MaxHeapSize=1073741824\n---THREADS---\n\"worker-1\" #1\n---END---\nPENGUIN_NATIVE_END")
 sys.exit(0)
'''
NATIVE=FIXTURE.replace('if a[:2]==["config","view"]:',HANDLER+'\nif a[:2]==["config","view"]:')
NATIVE=NATIVE.replace('print("PID 1\\n---STATUS---','print("PID 1\\nIDENTITY 1 1000 1000 123\\n---STATUS---')
NATIVE=NATIVE.replace('sample("system_cpu_count",48)','sample("system_cpu_count",48)\n  sample("jvm_info",1,version="25.0.1+8",vendor="Azul")')

class NativeTests(unittest.TestCase):
    def session(self,backend="file",config=None):
        def env(root):
            directory=root/"penguin";directory.mkdir()
            profile={"id":"test","backend":backend}
            if backend=="sqlite":profile["path"]=str(root/"dump.sqlite3")
            if backend=="mysql":profile.update(host="127.0.0.1",port=int(os.environ["PENGUIN_TEST_MYSQL_PORT"]),database="penguin_native_test",user="root",password="",ssl_mode="REQUIRED")
            (directory/"config.json").write_text(json.dumps({"version":1,"active_profile":"test","profiles":[profile]}))
            (directory/"settings.json").write_text(json.dumps({
                "jvm_debug": {"image": "registry.example.test/azul/zulu-openjdk:{major}-latest"}
            }))
            return {"PENGUIN_CONFIG_DIR":str(directory)}
        return Session(config=config,fixture=NATIVE,command=["k8s","memory","--dump"],extra_env=env,temporary_cwd=True)
    def meta(self,s):
        paths=list((s.root/"penguin/catalog").glob("*.json"))
        return json.loads(paths[0].read_text()) if paths else None
    def test_reuses_targeted_debug_container_and_exports_numeric_deltas_and_mappings(self):
        for backend in ["file","sqlite"]+(["mysql"]if os.environ.get("PENGUIN_TEST_MYSQL_PORT")else[]):
            with self.subTest(backend=backend):
                s=self.session(backend)
                try:
                    s.enter_detail()
                    s.wait(lambda:self.meta(s) and self.meta(s)["points"]>=1)
                    s.config.update(nmt_kb=1100,rss_kb=6);s.save();s.send(b"r")
                    s.wait(lambda:self.meta(s)["points"]>=2)
                    patches=[c for c in s.calls()if "patch"in c];self.assertEqual(len(patches),1)
                    entry=json.loads(patches[0][patches[0].index("-p")+1])[-1]["value"][-1]
                    self.assertEqual(entry["targetContainerName"],"web")
                    self.assertEqual(entry["securityContext"]["runAsUser"],1000)
                    self.assertEqual(entry["securityContext"]["capabilities"]["add"],["SYS_PTRACE"])
                    self.assertEqual(entry["image"], "registry.example.test/azul/zulu-openjdk:25.0.1-25.30")
                    s.send(b"d");s.wait(lambda:self.meta(s)["status"]=="closed")
                    meta=self.meta(s);self.assertEqual(meta["version"],3)
                    result=subprocess.run([str(PENGUIN),"dump","export",meta["id"]],env=s.environment,cwd=s.root,capture_output=True,text=True,timeout=20)
                    self.assertEqual(result.returncode,0,result.stderr)
                    with (s.root/f'penguin-memory-{meta["id"]}.csv').open(newline="") as f:rows=list(csv.DictReader(f))
                    self.assertTrue(any(float(r["nmt_total_committed_delta_bytes"])==76*1024 for r in rows))
                    self.assertTrue(any(float(r["mapping_rss_delta_bytes"])==2048 for r in rows))
                    self.assertEqual(len(json.loads(rows[-1]["mappings_json"])),2)
                    self.assertEqual(rows[-1]["nmt_mapping_attribution"],"nmt_detail_unavailable")
                    self.assertEqual(len(rows),len({(r["tick"],r["pod"],r["container"])for r in rows}))
                    if backend=="sqlite":
                        with sqlite3.connect(s.root/"dump.sqlite3")as db:self.assertEqual(db.execute("select max(mapping_rss_delta_bytes) from penguin_memory_samples_v3").fetchone()[0],2048)
                finally:
                    status,_,restored=s.close()
                self.assertEqual(status,0);self.assertTrue(restored)
    def test_attach_and_mapping_failures_remain_unknown(self):
        s=self.session(config={"attach_failure":True,"smaps_unavailable":True})
        try:
            s.enter_detail();s.wait(lambda:self.meta(s) and self.meta(s)["points"]>=1)
            meta=self.meta(s)
            with (s.root/"penguin/dump"/meta["id"]/"data.csv").open(newline="")as f:row=list(csv.DictReader(f))[-1]
            self.assertEqual(row["nmt_status"],"attach_failed");self.assertEqual(row["smaps_status"],"unavailable")
            self.assertEqual(row["mapping_rss_bytes"],"");self.assertEqual(row["nmt_total_committed_bytes"],"")
        finally:status,_,restored=s.close()
        self.assertEqual(status,0);self.assertTrue(restored)
    def test_forbidden_creation_is_not_repeated_each_refresh(self):
        s=self.session(config={"debug_forbidden":True})
        try:
            s.enter_detail();s.wait(lambda:self.meta(s) and self.meta(s)["points"]>=1)
            s.send(b"r");s.wait(lambda:self.meta(s)["points"]>=2)
            self.assertEqual(sum("patch"in c for c in s.calls()),1)
        finally:status,_,restored=s.close()
        self.assertEqual(status,0);self.assertTrue(restored)

if __name__=="__main__":unittest.main(verbosity=2)
