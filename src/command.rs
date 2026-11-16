use anyhow::{bail, Context, Result};
use std::{
    ffi::OsString,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct Runner {
    pub cancel: Arc<AtomicBool>,
}

#[derive(Clone, Copy)]
pub struct Poll {
    pub timeout: Duration,
    pub interval: Duration,
}

pub struct Output {
    pub success: bool,
    pub text: String,
    pub error: String,
}

impl Runner {
    pub fn new(cancel: Arc<AtomicBool>) -> Self {
        Self { cancel }
    }
    pub fn run(&self, program: &str, args: &[String], cwd: Option<&Path>) -> Result<String> {
        let out = self.output(program, args, cwd, &[], Duration::from_secs(90))?;
        if !out.success {
            bail!("{program} 실패: {}", clean(&out.error));
        }
        Ok(out.text.trim().to_string())
    }
    pub fn output(
        &self,
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
        env: &[(OsString, OsString)],
        timeout: Duration,
    ) -> Result<Output> {
        self.execute(program, args, cwd, env, timeout, None)
    }
    pub fn input(
        &self,
        program: &str,
        args: &[String],
        input: &str,
        env: &[(OsString, OsString)],
        timeout: Duration,
    ) -> Result<Output> {
        self.execute(
            program,
            args,
            None,
            env,
            timeout,
            Some(input.as_bytes().to_vec()),
        )
    }
    fn execute(
        &self,
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
        env: &[(OsString, OsString)],
        timeout: Duration,
        input: Option<Vec<u8>>,
    ) -> Result<Output> {
        if self.cancel.load(Ordering::SeqCst) {
            bail!("취소됨");
        }
        let mut cmd = Command::new(program);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        cmd.args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("GH_PROMPT_DISABLED", "1")
            .env("NO_COLOR", "1");
        cmd.envs(env.iter().cloned());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("{program} 실행 불가 · 설치와 PATH를 확인하세요"))?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let writer = input.map(|input| {
            let mut stream = child.stdin.take().unwrap();
            std::thread::spawn(move || stream.write_all(&input))
        });
        let out = std::thread::spawn(move || drain(stdout));
        let err = std::thread::spawn(move || drain(stderr));
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Ok(status);
            }
            if self.cancel.load(Ordering::SeqCst) || start.elapsed() > timeout {
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                break Err(anyhow::anyhow!(
                    "{program}: {}",
                    if self.cancel.load(Ordering::SeqCst) {
                        "취소됨 (원격 변경 여부를 확인하세요)"
                    } else {
                        "명령 제한 시간 초과"
                    }
                ));
            }
            std::thread::sleep(Duration::from_millis(80));
        };
        // Readers drain concurrently so large kubectl / gh responses cannot fill pipes.
        let text = out.join().unwrap_or_default();
        let error = err.join().unwrap_or_default();
        if let Some(writer) = writer {
            let _ = writer.join();
        }
        Ok(Output {
            success: status?.success(),
            text,
            error,
        })
    }
}

fn drain(mut stream: impl Read) -> String {
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    while let Ok(n) = stream.read(&mut chunk) {
        if n == 0 {
            break;
        }
        if bytes.len() < 8 * 1024 * 1024 {
            bytes.extend_from_slice(&chunk[..n]);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Strip terminal control characters from external command output.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .take(3000)
        .collect()
}

pub fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).into()).collect()
}
pub fn root() -> Result<PathBuf> {
    std::env::current_dir().context("현재 디렉터리 조회 실패")
}

pub fn policy_denied(error: &str) -> bool {
    error.contains("Unavailable For Legal Reasons")
        || error.contains("ERR_ACCESS_DENIED")
        || (error.contains("451") && (error.contains("CONNECT") || error.contains("X-Squid-Error")))
}
