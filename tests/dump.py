"""Time-series storage and CSV export through real TUI/SQLite and optional local MySQL.

PENGUIN_TEST_MYSQL_PORT enables a disposable local MySQL test database named
penguin_dump_test with empty-password root. No enterprise services are contacted.
"""
import csv
import json
import os
from pathlib import Path
import stat
import io
import sqlite3
import subprocess
import termios
import unittest
from memory import FIXTURE, PENGUIN, Session
from health import HEALTH_FIXTURE

MEMORY = FIXTURE.replace('sample("container_memory_working_set_bytes",2766*1048576', 'sample("container_memory_working_set_bytes",cfg.get("memory_mib",2766)*1048576')
HEALTH = HEALTH_FIXTURE.replace('("container_memory_working_set_bytes",100*1048576)', '("container_memory_working_set_bytes",cfg.get("memory_mib",100)*1048576)')


class DumpSession(Session):
    def __init__(self, backend="file", mode="memory", automatic=True, invalid=False, command=None):
        def environment(root):
            config_root = root / "penguin"
            config_root.mkdir()
            profile = {"id": "test-profile", "backend": backend}
            if backend == "sqlite":
                path = root / "record.sqlite3"
                if invalid: path.mkdir()
                profile["path"] = str(path)
            if backend == "mysql":
                profile.update(host="127.0.0.1", port=int(os.environ["PENGUIN_TEST_MYSQL_PORT"]), database=os.environ.get("PENGUIN_TEST_MYSQL_DATABASE","penguin_dump_test"), user="root", password="", ssl_mode="REQUIRED")
            cfg = {"version": 1, "active_profile": "test-profile", "profiles": [profile]}
            (config_root / "config.json").write_text(json.dumps(cfg))
            return {"PENGUIN_CONFIG_DIR": str(config_root)}
        super().__init__(command=command or ["k8s", mode, *( ["--dump"] if automatic else [])], fixture=MEMORY if mode=="memory" else HEALTH, extra_env=environment, temporary_cwd=True)

    def metas(self):
        return [json.loads(p.read_text()) for p in (self.root / "penguin/catalog").glob("*.json")]

    def completed(self):
        return self.metas() and all(m["status"] == "closed" for m in self.metas())

    def has_value(self, metric, value):
        if not self.metas(): return False
        meta = self.metas()[0]
        if meta["backend"] == "file":
            path = self.root / "penguin/dump" / meta["id"] / "data.csv"
            with path.open("rb") as f: text = f.read(meta["committed_bytes"]).decode()
            rows=list(csv.DictReader(io.StringIO(text)))
            if meta["version"]>=2:
                column={"container_memory_working_set_bytes":"working_set_bytes","container_memory_rss":"rss_bytes"}[metric]
                return any(r[column] and float(r[column])==value for r in rows)
            return any(r["metric"] == metric and r["value"] and float(r["value"]) == value for r in rows)
        with sqlite3.connect(self.root / "record.sqlite3") as db:
            payloads = db.execute("select payload from penguin_dump_batches where session_id=?", (meta["id"],)).fetchall()
        return any(p["metric"] == metric and p["value"] == value for (payload,) in payloads for p in json.loads(payload)["points"])

    def restart(self, command):
        if self.process.poll() is None: self.send(b"q")
        self.process.wait(timeout=8)
        self.pump(0.2)
        if termios.tcgetattr(self.slave) != self.initial: raise AssertionError("Terminal not restored")
        self.data.clear()
        self.process = subprocess.Popen([str(PENGUIN), *command], stdin=self.slave, stdout=self.slave, stderr=self.slave, env=self.environment, cwd=self.cwd)

    def enter_health(self):
        self.wait(lambda: b"ctx-a" in self.data)
        self.send(b"\r")
        self.wait(lambda: any("--raw" in c and "health_root_cpu_avg" in c[-1] for c in self.calls()))
        self.pump(0.6)

    def export_cli(self):
        meta = self.metas()[0]
        result = subprocess.run([str(PENGUIN), "dump", "export", meta["id"]], env=self.environment, cwd=self.root, capture_output=True, text=True, timeout=30)
        if result.returncode: raise AssertionError(result.stdout + result.stderr)
        path = self.root / f'penguin-{meta["scope"]["mode"]}-{meta["id"]}.csv'
        with path.open(newline="") as f: return list(csv.DictReader(f))


class DumpTests(unittest.TestCase):
    def test_first_dump_creates_config_then_records(self):
        s = Session(command=["k8s", "memory", "--dump"], fixture=MEMORY,
                    extra_env=lambda root: {"PENGUIN_CONFIG_DIR": str(root / "penguin")}, temporary_cwd=True)
        try:
            s.wait(lambda: s.contains("선택"))
            s.send(b"\r")
            s.enter_detail()
            s.wait(lambda: bool(list((s.root / "penguin/catalog").glob("*.json"))))
            cfg=json.loads((s.root / "penguin/config.json").read_text())
            self.assertEqual(cfg["profiles"][0]["backend"], "file")
        finally:
            status, _, restored=s.close()
        self.assertEqual(status, 0)
        self.assertTrue(restored)

    def test_file_dump_records_increase_and_list_tui_exports_csv(self):
        s = DumpSession()
        try:
            s.enter_detail()
            s.wait(lambda: bool(s.metas()) and s.metas()[0]["points"] > 0)
            s.config["memory_mib"] = 2800
            s.save()
            s.send(b"r")
            s.wait(lambda: s.has_value("container_memory_working_set_bytes",2800*1048576))
            s.pump(0.5)
            s.send(b"d")
            s.wait(s.completed)
            meta = s.metas()[0]
            source = s.root / "penguin/dump" / meta["id"] / "data.csv"
            self.assertTrue(source.exists())
            s.restart(["dump"])
            s.wait(lambda: meta["id"].encode() in s.data)
            s.send(b"\r")
            exported = s.root / f'penguin-memory-{meta["id"]}.csv'
            s.wait(exported.exists)
            with exported.open(newline="") as f: rows = list(csv.DictReader(f))
            values = [float(r["working_set_bytes"]) for r in rows if r["working_set_bytes"]]
            self.assertIn(2766*1048576, values)
            self.assertIn(2800*1048576, values)
            self.assertNotIn("metric",rows[0])
            self.assertIn("heap_used_bytes",rows[0])
            self.assertIn("metaspace_used_bytes",rows[0])
            self.assertIn("nmt_thread_committed_bytes",rows[0])
            self.assertEqual(len(rows),len({(r["tick"],r["pod"],r["container"]) for r in rows}))
            self.assertTrue(any(r["proc_rss_bytes"] for r in rows))
            self.assertTrue(all(r["captured_at_utc"].endswith("Z") for r in rows))
            self.assertNotIn("HIDDEN_SECRET", exported.read_text())
            self.assertEqual(stat.S_IMODE(exported.stat().st_mode), 0o600)
        finally:
            status, _, restored = s.close()
        self.assertEqual(status, 0)
        self.assertTrue(restored)

    def test_health_sqlite_manual_toggle_exports_raw_node_and_app_metrics(self):
        s = DumpSession(backend="sqlite", mode="health", automatic=False)
        try:
            s.enter_health()
            self.assertFalse(s.metas())
            s.send(b"d")
            s.wait(lambda: bool(s.metas()) and s.metas()[0]["points"] > 0)
            s.config["memory_mib"] = 200
            s.save()
            s.send(b"r")
            s.wait(lambda: s.has_value("container_memory_working_set_bytes",200*1048576))
            s.pump(0.4)
            s.send(b"d")
            s.wait(s.completed)
            rows = s.export_cli()
            metrics = {r["metric"] for r in rows}
            self.assertIn("health_root_cpu_avg", metrics)
            self.assertIn("node_memory_allocatable_bytes", metrics)
            self.assertIn("memory_limit_bytes", metrics)
            values = [float(r["value"]) for r in rows if r["metric"] == "container_memory_working_set_bytes" and r["pod"] == "memory-app-abc-1"]
            self.assertIn(100*1048576, values)
            self.assertIn(200*1048576, values)
        finally:
            status, _, restored = s.close()
        self.assertEqual(status, 0)
        self.assertTrue(restored)

    def test_storage_failure_is_visible_without_stopping_collection(self):
        s = DumpSession(backend="sqlite", invalid=True)
        try:
            s.enter_detail()
            s.wait(lambda: s.contains("dump 오류"))
            self.assertTrue(s.contains("2.70GiB") or s.contains("2766.0MiB"))
        finally:
            status, _, restored = s.close()
        self.assertEqual(status, 1)
        self.assertTrue(restored)

    def test_config_wizard_masks_password_and_keeps_old_profiles(self):
        s = DumpSession(command=["dump", "config"])
        secret = "synthetic-test-password!"
        try:
            s.wait(lambda: s.contains("선택")); s.send(b"3\r")
            for label, value in [("Host",b"\r"),("Port",b"\r"),("Database",b"\r"),("User",b"test-user\r"),("Password",secret.encode()+b"\r"),("TLS mode",b"\r"),("CA 파일",b"\r")]:
                s.wait(lambda label=label: s.contains(label)); s.send(value)
            s.wait(lambda: s.process.poll() is not None)
            self.assertNotIn(secret.encode(), s.data)
            config_path = s.root / "penguin/config.json"
            cfg = json.loads(config_path.read_text())
            self.assertEqual(len(cfg["profiles"]), 2)
            self.assertEqual(cfg["profiles"][-1]["password"], secret)
            self.assertEqual(stat.S_IMODE(config_path.stat().st_mode), 0o600)
        finally:
            status, _, restored = s.close()
        self.assertEqual(status, 0)
        self.assertTrue(restored)

    @unittest.skipUnless(os.environ.get("PENGUIN_TEST_MYSQL_PORT"), "Optional disposable local MySQL not supplied")
    def test_mysql_round_trip_with_actual_tls_server(self):
        s = DumpSession(backend="mysql")
        try:
            s.enter_detail()
            s.wait(lambda: bool(s.metas()) and s.metas()[0]["points"] > 0)
            s.send(b"d")
            s.wait(s.completed)
            rows = s.export_cli()
            self.assertTrue(any(r["heap_committed_bytes"] for r in rows))
            self.assertTrue(any(r["working_set_bytes"] for r in rows))
            self.assertTrue(any(r["proc_rss_bytes"] for r in rows))
            self.assertEqual(len(rows),len({(r["tick"],r["pod"],r["container"]) for r in rows}))
        finally:
            status, _, restored = s.close()
        self.assertEqual(status, 0)
        self.assertTrue(restored)


if __name__ == "__main__": unittest.main(verbosity=2)
