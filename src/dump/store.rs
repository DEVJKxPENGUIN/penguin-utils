use super::{
    config::{self, Backend, Paths, Profile},
    model::{self, Batch, Meta, Scope},
    wide,
};
use crate::command::{strings, Runner};
use anyhow::{bail, Context, Result};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

pub struct Store {
    pub meta: Meta,
    paths: Paths,
    profile: Profile,
    file: Option<File>,
    runner: Runner,
}
impl Store {
    pub fn create(paths: Paths, profile: Profile, scope: Scope, id: String) -> Result<Self> {
        let version = if scope.mode == "memory" { 3 } else { 1 };
        Self::create_version(paths, profile, scope, id, version)
    }
    fn create_version(
        paths: Paths,
        profile: Profile,
        scope: Scope,
        id: String,
        version: u32,
    ) -> Result<Self> {
        config::private_dir(&paths.root)?;
        config::private_dir(&paths.catalog())?;
        let at = model::millis(std::time::SystemTime::now());
        let meta = Meta {
            version,
            id,
            scope,
            profile_id: profile.id.clone(),
            backend: profile.store.name().into(),
            started_at_ms: at,
            updated_at_ms: at,
            finished_at_ms: None,
            status: "open".into(),
            batches: 0,
            points: 0,
            committed_bytes: 0,
        };
        let mut store = Self {
            meta,
            paths,
            profile,
            file: None,
            runner: Runner::new(Arc::new(AtomicBool::new(false))),
        };
        if matches!(store.profile.store, Backend::File) {
            config::private_dir(&store.paths.dumps())?;
            let dir = store.paths.dumps().join(&store.meta.id);
            config::private_dir(&dir)?;
            let mut file = config::private_file(&dir.join("data.csv"))?;
            let header = if store.meta.version >= 2 {
                wide::header_for(store.meta.version)
            } else {
                model::HEADER.into()
            };
            file.write_all(header.as_bytes())?;
            file.sync_data()?;
            store.meta.committed_bytes = header.len() as u64;
            store.file = Some(file);
        } else {
            if let Backend::Sqlite { path } = &store.profile.store {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                if !path.exists() {
                    drop(config::private_file(path)?);
                }
            }
            store.sql("CREATE TABLE IF NOT EXISTS penguin_dump_sessions (id VARCHAR(100) PRIMARY KEY, meta LONGTEXT NOT NULL); CREATE TABLE IF NOT EXISTS penguin_dump_batches (session_id VARCHAR(100) NOT NULL, seq BIGINT NOT NULL, payload LONGTEXT NOT NULL, PRIMARY KEY(session_id,seq));")?;
            if store.meta.version >= 2 {
                store.sql(&wide::sql_schema_for(store.meta.version))?;
            }
        }
        store.save_meta()?;
        Ok(store)
    }
    fn literal(&self, text: &str) -> String {
        literal(text, matches!(self.profile.store, Backend::Mysql { .. }))
    }
    fn sql(&self, sql: &str) -> Result<String> {
        sql_run(&self.runner, &self.profile.store, sql)
    }
    pub fn append(&mut self, batch: &Batch) -> Result<()> {
        let mut next = self.meta.clone();
        if next.version >= 2 && next.batches == 0 {
            next.started_at_ms = next.started_at_ms.min(batch.captured_at_ms);
        }
        next.batches += 1;
        let rows = if next.version >= 2 {
            wide::rows(&next.scope, batch)
        } else {
            vec![]
        };
        next.points += if next.version >= 2 {
            rows.len()
        } else {
            batch.points.len()
        } as u64;
        next.updated_at_ms = next.updated_at_ms.max(batch.captured_at_ms);
        let payload = if next.version >= 2 {
            serde_json::to_string(&rows)?
        } else {
            serde_json::to_string(batch)?
        };
        let limit = if next.version >= 3 { 16 } else { 2 };
        if payload.len() > limit * 1024 * 1024 {
            bail!("단일 dump 블록이 {limit}MiB를 초과했습니다");
        }
        if let Some(file) = &mut self.file {
            let csv = if next.version >= 2 {
                wide::csv_for(
                    next.version,
                    &next.id,
                    next.batches,
                    &next.scope,
                    batch.captured_at_ms,
                    &rows,
                )
            } else {
                model::csv(&next.id, next.batches, &next.scope, batch)
            };
            file.write_all(csv.as_bytes())?;
            file.sync_data()?;
            next.committed_bytes += csv.len() as u64;
            config::atomic_json(&self.paths.dumps().join(&next.id).join("meta.json"), &next)?;
        } else {
            let insert = if next.version >= 2 {
                wide::sql_insert_for(
                    next.version,
                    &next.id,
                    next.batches,
                    batch.captured_at_ms,
                    &rows,
                    |v| self.literal(v),
                )
            } else {
                format!(
                    "INSERT INTO penguin_dump_batches(session_id,seq,payload) VALUES({},{},{});",
                    self.literal(&next.id),
                    next.batches,
                    self.literal(&payload)
                )
            };
            let sql = format!(
                "{} {} REPLACE INTO penguin_dump_sessions(id,meta) VALUES({},{}); COMMIT;",
                begin(&self.profile.store),
                insert,
                self.literal(&next.id),
                self.literal(&serde_json::to_string(&next)?)
            );
            self.sql(&sql)?;
        }
        self.meta = next;
        config::atomic_json(
            &self.paths.catalog().join(format!("{}.json", self.meta.id)),
            &self.meta,
        )?;
        Ok(())
    }
    fn save_meta(&self) -> Result<()> {
        if self.file.is_some() {
            config::atomic_json(
                &self.paths.dumps().join(&self.meta.id).join("meta.json"),
                &self.meta,
            )?;
        } else {
            self.sql(&format!(
                "REPLACE INTO penguin_dump_sessions(id,meta) VALUES({},{});",
                self.literal(&self.meta.id),
                self.literal(&serde_json::to_string(&self.meta)?)
            ))?;
        }
        config::atomic_json(
            &self.paths.catalog().join(format!("{}.json", self.meta.id)),
            &self.meta,
        )
    }
    pub fn finish(&mut self, failed: bool) -> Result<()> {
        self.meta.status = if failed { "partial" } else { "closed" }.into();
        self.meta.finished_at_ms = Some(model::millis(std::time::SystemTime::now()));
        self.save_meta()
    }
}

fn begin(backend: &Backend) -> &'static str {
    if matches!(backend, Backend::Mysql { .. }) {
        "START TRANSACTION;"
    } else {
        "BEGIN IMMEDIATE;"
    }
}
fn literal(text: &str, mysql: bool) -> String {
    let hex = hex(text.as_bytes());
    if mysql {
        format!("CONVERT(X'{hex}' USING utf8mb4)")
    } else {
        format!("CAST(X'{hex}' AS TEXT)")
    }
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|v| format!("{v:02X}")).collect()
}
fn unhex(s: &str) -> Result<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        bail!("잘못된 DB dump 응답");
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).context("DB hex 해석 실패"))
        .collect()
}
fn ini(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}
fn sql_run(r: &Runner, backend: &Backend, sql: &str) -> Result<String> {
    let output = match backend {
        Backend::Sqlite { path } => r.input(
            "sqlite3",
            &strings(&[
                "-batch",
                "-bail",
                "-noheader",
                "-separator",
                "\t",
                &path.to_string_lossy(),
            ]),
            &format!(".timeout 5000\n{sql}\n"),
            &[],
            Duration::from_secs(15),
        )?,
        Backend::Mysql {
            host,
            port,
            database,
            user,
            password,
            ssl_mode,
            ssl_ca,
        } => {
            let mut credentials = tempfile::NamedTempFile::new()?;
            writeln!(
                credentials,
                "[client]\nhost={}\nport={}\nuser={}\npassword={}\nssl-mode={}\nconnect-timeout=5",
                ini(host),
                port,
                ini(user),
                ini(password),
                ssl_mode
            )?;
            if let Some(path) = ssl_ca {
                writeln!(credentials, "ssl-ca={}", ini(&path.to_string_lossy()))?;
            }
            credentials.flush()?;
            let args = vec![
                format!("--defaults-file={}", credentials.path().display()),
                "--no-login-paths".into(),
                "--batch".into(),
                "--raw".into(),
                "--skip-column-names".into(),
                "--default-character-set=utf8mb4".into(),
                format!("--database={database}"),
            ];
            r.input("mysql", &args, sql, &[], Duration::from_secs(15))?
        }
        Backend::File => bail!("파일 저장소에는 SQL을 실행할 수 없습니다"),
    };
    if !output.success {
        // SQL client stderr may echo a query payload or connection information.
        // Return a category, never credentials/SQL or proxy configuration.
        bail!(
            "{} 저장소 명령 실패 · {}",
            backend.name(),
            model::error_kind(&output.error)
        );
    }
    Ok(output.text)
}

pub fn catalog(paths: &Paths) -> Result<Vec<Meta>> {
    if !paths.catalog().exists() {
        return Ok(vec![]);
    }
    let mut all = vec![];
    for item in fs::read_dir(paths.catalog())? {
        let path = item?.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let m: Meta = serde_json::from_reader(File::open(&path)?)
            .with_context(|| format!("dump 목록 손상: {}", path.display()))?;
        valid_id(&m.id)?;
        if !matches!(m.scope.mode.as_str(), "memory" | "health") || ![1, 2, 3].contains(&m.version)
        {
            bail!("지원하지 않는 dump metadata");
        }
        all.push(m);
    }
    all.sort_by(|a, b| b.started_at_ms.cmp(&a.started_at_ms).then(b.id.cmp(&a.id)));
    Ok(all)
}
pub fn valid_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 100 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        bail!("잘못된 dump id");
    }
    Ok(())
}

pub fn export(paths: &Paths, meta: &Meta, destination: &Path, r: &Runner) -> Result<u64> {
    valid_id(&meta.id)?;
    if destination.try_exists()? {
        bail!(
            "기존 export 파일은 덮어쓰지 않습니다: {}",
            destination.display()
        );
    }
    let mut output = tempfile::NamedTempFile::new_in(
        destination.parent().context("export 디렉터리가 없습니다")?,
    )?;
    let result = (|| {
        if meta.backend == "file" {
            let dir = paths.dumps().join(&meta.id);
            let meta: Meta = serde_json::from_reader(File::open(dir.join("meta.json"))?)?;
            // Only copy the committed prefix. Live appends/crash tails cannot produce partial CSV rows.
            let mut input = File::open(dir.join("data.csv"))?.take(meta.committed_bytes);
            let mut bytes = 0;
            let mut chunk = [0; 65536];
            loop {
                if r.cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    bail!("Export 취소됨");
                }
                let n = input.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                output.write_all(&chunk[..n])?;
                bytes += n as u64;
            }
            if bytes != meta.committed_bytes {
                bail!("dump 파일이 기록된 길이보다 짧습니다");
            }
            output.as_file().sync_all()?;
            return Ok(meta.points);
        }
        let c = paths.load()?;
        let p = c
            .profiles
            .iter()
            .find(|p| p.id == meta.profile_id)
            .context("이 dump의 저장소 profile이 config에 없습니다")?;
        let mysql = matches!(p.store, Backend::Mysql { .. });
        let encoded = sql_run(
            r,
            &p.store,
            &format!(
                "SELECT HEX(meta) FROM penguin_dump_sessions WHERE id={};",
                literal(&meta.id, mysql)
            ),
        )?;
        let current: Meta = serde_json::from_slice(&unhex(&encoded)?)?;
        if current.version >= 2 {
            output.write_all(wide::header_for(current.version).as_bytes())?;
            let mut points = 0;
            for seq in 1..=current.batches {
                let response = sql_run(
                    r,
                    &p.store,
                    &wide::sql_select_for(current.version, &meta.id, seq, |v| literal(v, mysql)),
                )?;
                for line in response.lines() {
                    let (at, row) = decode_wide_row(current.version, line)?;
                    output.write_all(
                        wide::csv_for(
                            current.version,
                            &current.id,
                            seq,
                            &current.scope,
                            at,
                            &[row],
                        )
                        .as_bytes(),
                    )?;
                    points += 1;
                }
            }
            output.as_file().sync_all()?;
            return Ok(points);
        }
        output.write_all(model::HEADER.as_bytes())?;
        let mut points = 0;
        for seq in 1..=current.batches {
            let payload=sql_run(r,&p.store,&format!("SELECT HEX(payload) FROM penguin_dump_batches WHERE session_id={} AND seq={seq};",literal(&meta.id,mysql)))?;
            let batch: Batch = serde_json::from_slice(&unhex(&payload)?)?;
            points += batch.points.len() as u64;
            output.write_all(model::csv(&current.id, seq, &current.scope, &batch).as_bytes())?;
        }
        output.as_file().sync_all()?;
        Ok(points)
    })();
    let count = result?;
    output.persist_noclobber(destination).map_err(|e| e.error)?;
    Ok(count)
}

fn decode_wide_row(version: u32, line: &str) -> Result<(u64, wide::Row)> {
    let fields: Vec<_> = line.split('\t').collect();
    let metrics = wide::columns_for(version);
    let original = 1 + wide::SQL_TEXT.len() + wide::SQL_TIME.len() + metrics.len() + 2;
    let expected = original + usize::from(version >= 3);
    if fields.len() != expected {
        bail!("memory dump DB 행의 컬럼 수가 다릅니다");
    }
    let at = fields[0].parse()?;
    let strings = fields[1..9]
        .iter()
        .map(|s| String::from_utf8(unhex(s)?).context("DB UTF-8 해석 실패"))
        .collect::<Result<Vec<_>>>()?;
    let optional = |s: &str| -> Result<Option<u64>> {
        if s.is_empty() || s == "NULL" {
            Ok(None)
        } else {
            Ok(Some(s.parse()?))
        }
    };
    let mut row = wide::Row {
        namespace: strings[0].clone(),
        workload: strings[1].clone(),
        pod: strings[2].clone(),
        container: strings[3].clone(),
        container_id: strings[4].clone(),
        node: strings[5].clone(),
        status: strings[6].clone(),
        runtime_scope: strings[7].clone(),
        evaluation_at_ms: optional(fields[9])?,
        proc_sample_at_ms: optional(fields[10])?,
        jcmd_sample_at_ms: optional(fields[11])?,
        ..wide::Row::default()
    };
    for (name, value) in metrics.iter().zip(&fields[12..12 + metrics.len()]) {
        if !value.is_empty() && *value != "NULL" {
            let v: f64 = value.parse()?;
            if v.is_finite() {
                row.metrics.insert(name.clone(), v);
            }
        }
    }
    row.metric_status = serde_json::from_slice(&unhex(fields[original - 2])?)?;
    row.extras = serde_json::from_slice(&unhex(fields[original - 1])?)?;
    if version >= 3 {
        row.native = serde_json::from_slice(&unhex(fields[original])?)?;
    }
    Ok((at, row))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hex_literals_round_trip_injection_strings() {
        let value = "a'\\; DROP TABLE x; --\n한글";
        assert_eq!(unhex(&hex(value.as_bytes())).unwrap(), value.as_bytes());
        assert!(!literal(value, true).contains("DROP"));
        assert!(valid_id("../../x").is_err());
    }
    fn scope() -> Scope {
        Scope {
            mode: "health".into(),
            context: "ctx".into(),
            prometheus: "monitoring/prometheus:9090".into(),
            namespace: "default".into(),
            workload: "Rollout/web".into(),
        }
    }
    fn fixture(backend: &str) -> (tempfile::TempDir, Paths, Profile) {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: temp.path().join("config"),
        };
        let profile = Profile {
            id: "test-profile".into(),
            store: if backend == "file" {
                Backend::File
            } else {
                Backend::Sqlite {
                    path: temp.path().join("db.sqlite3"),
                }
            },
        };
        paths
            .save(&config::Config {
                version: 1,
                active_profile: profile.id.clone(),
                profiles: vec![profile.clone()],
            })
            .unwrap();
        (temp, paths, profile)
    }
    fn batch(value: f64) -> Batch {
        Batch {
            captured_at_ms: 123456,
            points: vec![
                model::Point::gauge("jvm_memory_used_bytes", Some(value), "bytes"),
                model::Point::gauge("missing", None, "bytes"),
            ],
        }
    }
    #[test]
    fn file_export_is_consistent_during_capture_and_ignores_crash_tail() {
        let (_tmp, paths, profile) = fixture("file");
        let mut s = Store::create(paths.clone(), profile, scope(), "test-1".into()).unwrap();
        s.append(&batch(1.0)).unwrap();
        s.append(&batch(2.0)).unwrap();
        let output = paths.root.join("export.csv");
        let r = Runner::new(Arc::new(AtomicBool::new(false)));
        assert_eq!(export(&paths, &s.meta, &output, &r).unwrap(), 4);
        let text = fs::read_to_string(&output).unwrap();
        assert_eq!(text.lines().count(), 5);
        assert!(text.contains(",1,bytes,"));
        assert!(text.contains(",2,bytes,"));
        assert!(export(&paths, &s.meta, &output, &r).is_err());
        s.file.as_mut().unwrap().write_all(b"partial,csv").unwrap();
        s.file.as_mut().unwrap().flush().unwrap();
        let dest = paths.root.join("export2.csv");
        export(&paths, &s.meta, &dest, &r).unwrap();
        assert_eq!(fs::read_to_string(dest).unwrap(), text);
        s.finish(false).unwrap();
        assert_eq!(catalog(&paths).unwrap()[0].status, "closed");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(paths.config()).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    #[test]
    fn sqlite_round_trip_keeps_numeric_time_series_and_errors() {
        if std::process::Command::new("sqlite3")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let (_tmp, paths, profile) = fixture("sqlite");
        let mut s = Store::create(paths.clone(), profile, scope(), "test-2".into()).unwrap();
        s.append(&batch(1048576.0)).unwrap();
        s.append(&batch(2097152.0)).unwrap();
        s.append(&Batch::new(vec![model::Point::error("upgrade_required")]))
            .unwrap();
        s.finish(false).unwrap();
        let dest = paths.root.join("sqlite.csv");
        let r = Runner::new(Arc::new(AtomicBool::new(false)));
        assert_eq!(export(&paths, &s.meta, &dest, &r).unwrap(), 5);
        let text = fs::read_to_string(dest).unwrap();
        assert!(text.contains("1048576"));
        assert!(text.contains("2097152"));
        assert!(text.contains("upgrade_required"));
        assert_eq!(text.lines().count(), 6);
    }
    #[test]
    fn memory_wide_versions_have_one_row_per_tick_and_real_sql_metric_columns() {
        for (backend, version) in [("file", 2), ("sqlite", 2), ("file", 3), ("sqlite", 3)] {
            let (_tmp, paths, profile) = fixture(backend);
            let mut scope = scope();
            scope.mode = "memory".into();
            let mut s =
                Store::create_version(paths.clone(), profile, scope, "wide-1".into(), version)
                    .unwrap();
            for (at, value) in [(100, 100.0), (200, 200.0)] {
                let mut points = vec![];
                for (metric, v) in [
                    ("container_memory_working_set_bytes", value),
                    ("container_memory_rss", value - 10.0),
                ] {
                    let mut p = model::Point::gauge(metric, Some(v), "bytes");
                    p.namespace = "default".into();
                    p.pod = "web-pod".into();
                    p.container = "web".into();
                    p.container_id = "cid".into();
                    points.push(p);
                }
                s.append(&Batch {
                    captured_at_ms: at,
                    points,
                })
                .unwrap();
            }
            s.finish(false).unwrap();
            assert_eq!(s.meta.version, version);
            assert_eq!(s.meta.points, 2);
            assert_eq!(s.meta.batches, 2);
            let dest = paths.root.join("wide.csv");
            let r = Runner::new(Arc::new(AtomicBool::new(false)));
            assert_eq!(export(&paths, &s.meta, &dest, &r).unwrap(), 2);
            let text = fs::read_to_string(dest).unwrap();
            assert_eq!(text.lines().count(), 3);
            assert!(text
                .lines()
                .next()
                .unwrap()
                .contains(",working_set_bytes,rss_bytes,"));
            assert!(!text.lines().next().unwrap().contains(",metric,"));
            if backend == "sqlite" {
                assert_eq!(
                    s.sql(&format!(
                        "SELECT working_set_bytes FROM {} WHERE seq=2;",
                        if version >= 3 {
                            "penguin_memory_samples_v3"
                        } else {
                            "penguin_memory_samples"
                        }
                    ))
                    .unwrap()
                    .trim()
                    .parse::<f64>()
                    .unwrap(),
                    200.0
                );
                assert_eq!(
                    s.sql("SELECT COUNT(*) FROM penguin_dump_batches;")
                        .unwrap()
                        .trim(),
                    "0"
                );
            }
        }
    }
    #[test]
    fn legacy_memory_dumps_keep_their_original_long_format() {
        for backend in ["file", "sqlite"] {
            let (_tmp, paths, profile) = fixture(backend);
            let mut s = Store::create(paths.clone(), profile, scope(), "legacy-1".into()).unwrap();
            s.meta.scope.mode = "memory".into();
            s.append(&batch(100.0)).unwrap();
            s.finish(false).unwrap();
            let dest = paths.root.join("old.csv");
            let r = Runner::new(Arc::new(AtomicBool::new(false)));
            assert_eq!(export(&paths, &s.meta, &dest, &r).unwrap(), 2);
            let text = fs::read_to_string(dest).unwrap();
            assert!(text.lines().next().unwrap().contains(",metric,value,"));
            assert_eq!(text.lines().count(), 3);
        }
    }
}
