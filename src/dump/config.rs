use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case")]
pub enum Backend {
    File,
    Sqlite {
        path: PathBuf,
    },
    Mysql {
        host: String,
        port: u16,
        database: String,
        user: String,
        password: String,
        #[serde(default = "tls_default")]
        ssl_mode: String,
        #[serde(default)]
        ssl_ca: Option<PathBuf>,
    },
}
fn tls_default() -> String {
    "REQUIRED".into()
}
impl Backend {
    pub fn name(&self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Sqlite { .. } => "sqlite",
            Self::Mysql { .. } => "mysql",
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    #[serde(flatten)]
    pub store: Backend,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub version: u32,
    pub active_profile: String,
    pub profiles: Vec<Profile>,
}
impl Config {
    pub fn active(&self) -> Result<Profile> {
        self.profiles
            .iter()
            .find(|p| p.id == self.active_profile)
            .cloned()
            .context("active_profile에 해당하는 dump 저장소가 없습니다")
    }
    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            bail!("지원하지 않는 dump config version");
        }
        self.active()?;
        for p in &self.profiles {
            if p.id.is_empty() || !p.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                bail!("잘못된 dump profile id");
            }
            match &p.store {
                Backend::Mysql {
                    host,
                    database,
                    user,
                    password,
                    ssl_mode,
                    ssl_ca,
                    ..
                } => {
                    if host.is_empty() || database.is_empty() || user.is_empty() {
                        bail!("MySQL host/database/user가 필요합니다");
                    }
                    for v in [host, database, user, password, ssl_mode] {
                        if v.contains(['\0', '\r', '\n']) {
                            bail!("DB 설정에 줄바꿈이나 NUL은 사용할 수 없습니다");
                        }
                    }
                    if !["REQUIRED", "VERIFY_CA", "VERIFY_IDENTITY"].contains(&ssl_mode.as_str()) {
                        bail!("MySQL ssl_mode는 REQUIRED/VERIFY_CA/VERIFY_IDENTITY 중 하나여야 합니다");
                    }
                    if ssl_ca.as_ref().is_some_and(|p| !p.is_absolute()) {
                        bail!("ssl_ca는 절대 경로여야 합니다");
                    }
                }
                Backend::Sqlite { path } => {
                    if !path.is_absolute() {
                        bail!("SQLite path는 절대 경로여야 합니다");
                    }
                }
                Backend::File => {}
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Paths {
    pub root: PathBuf,
}
impl Paths {
    pub fn discover() -> Result<Self> {
        let root = if let Some(p) = std::env::var_os("PENGUIN_CONFIG_DIR") {
            PathBuf::from(p)
        } else {
            PathBuf::from(std::env::var_os("HOME").context("HOME을 찾을 수 없습니다")?)
                .join(".penguin")
        };
        Ok(Self {
            root: if root.is_absolute() {
                root
            } else {
                std::env::current_dir()?.join(root)
            },
        })
    }
    pub fn config(&self) -> PathBuf {
        self.root.join("config.json")
    }
    pub fn dumps(&self) -> PathBuf {
        self.root.join("dump")
    }
    pub fn catalog(&self) -> PathBuf {
        self.root.join("catalog")
    }
    pub fn load(&self) -> Result<Config> {
        let file = OpenOptions::new()
            .read(true)
            .open(self.config())
            .with_context(|| {
                format!(
                    "{} 설정이 없습니다. penguin dump config를 실행하세요",
                    self.config().display()
                )
            })?;
        let config: Config = serde_json::from_reader(file).context("dump config JSON 해석 실패")?;
        config.validate()?;
        Ok(config)
    }
    pub fn save(&self, c: &Config) -> Result<()> {
        c.validate()?;
        private_dir(&self.root)?;
        atomic_json(&self.config(), c)
    }
}

pub fn private_dir(path: &Path) -> Result<()> {
    let exists = path.exists();
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        if !exists {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}
pub fn private_file(path: &Path) -> Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).read(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .context("파일 생성 실패 (기존 파일은 덮어쓰지 않습니다)")
}
pub fn atomic_json(path: &Path, v: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("상위 디렉터리가 없습니다")?;
    private_dir(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut tmp, v)?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn prompt(label: &str, default: &str) -> Result<String> {
    print!(
        "{label}{}: ",
        if default.is_empty() {
            String::new()
        } else {
            format!(" [{default}]")
        }
    );
    io::stdout().flush()?;
    let line = input_line(true)?;
    let v = line.trim();
    Ok(if v.is_empty() {
        default.to_string()
    } else {
        v.into()
    })
}
fn password() -> Result<String> {
    print!("Password (화면에 표시하지 않음): ");
    io::stdout().flush()?;
    input_line(false)
}
fn input_line(show: bool) -> Result<String> {
    use crossterm::{
        event::{self, Event, KeyCode, KeyModifiers},
        terminal::{disable_raw_mode, enable_raw_mode},
    };
    enable_raw_mode()?;
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = disable_raw_mode();
        }
    }
    let _restore = Restore;
    let mut value = String::new();
    loop {
        if let Event::Key(k) = event::read()? {
            match k.code {
                KeyCode::Enter => break,
                KeyCode::Esc => bail!("설정 취소됨"),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    bail!("설정 취소됨")
                }
                KeyCode::Backspace => {
                    if let Some(c) = value.pop() {
                        if show {
                            for _ in 0..ratatui::text::Line::from(c.to_string()).width() {
                                print!("\x08 \x08");
                            }
                            io::stdout().flush()?;
                        }
                    }
                }
                KeyCode::Char(c) => {
                    value.push(c);
                    if show {
                        print!("{c}");
                        io::stdout().flush()?;
                    }
                }
                _ => {}
            }
        }
    }
    print!("\r\n");
    io::stdout().flush()?;
    Ok(value)
}
fn absolute(input: &str) -> Result<PathBuf> {
    let p = if let Some(p) = input.strip_prefix("~/") {
        PathBuf::from(std::env::var_os("HOME").context("HOME 없음")?).join(p)
    } else {
        PathBuf::from(input)
    };
    Ok(if p.is_absolute() {
        p
    } else {
        std::env::current_dir()?.join(p)
    })
}

pub fn configure(paths: &Paths) -> Result<()> {
    use std::io::IsTerminal;
    if !io::stdin().is_terminal() {
        bail!("저장소 설정은 터미널에서 penguin dump config로 실행하세요");
    }
    println!("시계열 dump 저장소: 1 파일(CSV), 2 SQLite, 3 MySQL");
    let backend = match prompt("선택", "1")?.as_str() {
        "1" => Backend::File,
        "2" => Backend::Sqlite {
            path: absolute(&prompt(
                "SQLite 파일",
                &paths.root.join("dump.sqlite3").to_string_lossy(),
            )?)?,
        },
        "3" => {
            let host = prompt("Host", "localhost")?;
            let port = prompt("Port", "3306")?
                .parse()
                .context("올바른 port가 필요합니다")?;
            let database = prompt("Database (기존 DB)", "penguin")?;
            let user = prompt("User", "")?;
            let password = password()?;
            let ssl_mode = prompt("TLS mode (REQUIRED/VERIFY_CA/VERIFY_IDENTITY)", "REQUIRED")?;
            let ca = prompt("CA 파일 (미지정 시 Enter)", "")?;
            Backend::Mysql {
                host,
                port,
                database,
                user,
                password,
                ssl_mode,
                ssl_ca: if ca.is_empty() {
                    None
                } else {
                    Some(absolute(&ca)?)
                },
            }
        }
        _ => bail!("1, 2, 3 중 하나를 선택하세요"),
    };
    let mut c = if paths.config().exists() {
        paths.load()?
    } else {
        Config {
            version: 1,
            active_profile: String::new(),
            profiles: vec![],
        }
    };
    let id = format!("{}-{}", backend.name(), super::new_id());
    c.profiles.push(Profile {
        id: id.clone(),
        store: backend,
    });
    c.active_profile = id;
    paths.save(&c)?;
    println!(
        "저장: {} (권한 0600) · 기존 profile은 과거 dump export를 위해 유지합니다",
        paths.config().display()
    );
    Ok(())
}
