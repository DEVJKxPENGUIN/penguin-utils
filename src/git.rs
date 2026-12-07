use crate::{
    command::{strings, Runner},
    config::{matches_pattern, Github},
};
use anyhow::{bail, Context, Result};
use fs2::FileExt;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};

pub fn parse_sha(value: &str) -> Result<String> {
    if value.len() != 40 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("40자리 전체 커밋 SHA를 지정하세요");
    }
    Ok(value.to_ascii_lowercase())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub owner: String,
    pub project: String,
    pub host: String,
    base: Option<url::Url>,
}

impl Remote {
    pub fn resolve(runner: &Runner, cwd: &Path, remote: &str, github: &Github) -> Result<Self> {
        let fetch = runner.run(
            "git",
            &strings(&["remote", "get-url", "--all", "--", remote]),
            Some(cwd),
        )?;
        let push = runner.run(
            "git",
            &strings(&["remote", "get-url", "--push", "--all", "--", remote]),
            Some(cwd),
        )?;
        if fetch.lines().count() != 1 || push.lines().count() != 1 {
            bail!("fetch/push URL은 각각 하나여야 합니다");
        }
        let parsed = Self::parse(&fetch, github)?;
        if Self::parse(&push, github)? != parsed {
            bail!("fetch와 push 저장소가 다릅니다");
        }
        Ok(parsed)
    }

    fn parse(raw: &str, github: &Github) -> Result<Self> {
        let normalized = if raw.contains("://") {
            raw.to_string()
        } else if let Some((host, path)) = raw.split_once(':') {
            format!("ssh://{host}/{path}")
        } else {
            bail!("GitHub 원격 저장소 URL이 필요합니다");
        };
        let url = url::Url::parse(&normalized).context("원격 URL 형식 오류")?;
        if !matches!(url.scheme(), "http" | "https" | "ssh")
            || url.port().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            bail!("원격 URL은 포트·쿼리·fragment가 없는 HTTP(S) 또는 SSH 형식이어야 합니다");
        }
        let host = url.host_str().context("원격 URL에 호스트가 없습니다")?;
        let base = github.git_base_url.as_ref().filter(|base| {
            base.host_str() == Some(host)
                || github
                    .remote_host_aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(host))
        });
        let path = url.path().trim_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let parts: Vec<_> = path.split('/').collect();
        if parts.len() != 2
            || parts.iter().any(|s| {
                matches!(*s, "" | "." | "..")
                    || !s
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            })
        {
            bail!("원격 저장소의 owner/project 경로를 확인하세요");
        }
        Ok(Self {
            owner: parts[0].into(),
            project: parts[1].into(),
            host: base.and_then(|url| url.host_str()).unwrap_or(host).into(),
            base: base.cloned(),
        })
    }
    fn transport(&self, remote_name: &str) -> String {
        self.base.as_ref().map_or_else(
            || remote_name.into(),
            |base| format!("{base}{}.git", self.slug()),
        )
    }
    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.project)
    }
}

pub struct Repository {
    pub root: PathBuf,
    pub feature: String,
    pub sha: String,
    pub remote: Remote,
    pub remote_name: String,
}

impl Repository {
    pub fn inspect(
        runner: &Runner,
        cwd: &Path,
        remote: &str,
        source_pattern: Option<&str>,
        github: &Github,
    ) -> Result<Self> {
        let root = PathBuf::from(runner.run(
            "git",
            &strings(&["rev-parse", "--show-toplevel"]),
            Some(cwd),
        )?);
        let feature = runner.run("git", &strings(&["branch", "--show-current"]), Some(&root))?;
        if let Some(pattern) = source_pattern
            .filter(|pattern| feature.is_empty() || !matches_pattern(pattern, &feature))
        {
            bail!("현재 브랜치는 {pattern}과 일치해야 합니다 (현재: {feature})");
        }
        let sha = runner.run("git", &strings(&["rev-parse", "HEAD"]), Some(&root))?;
        let parsed = Remote::resolve(runner, &root, remote, github)?;
        Ok(Self {
            root,
            feature,
            sha,
            remote: parsed,
            remote_name: remote.into(),
        })
    }

    pub fn lock(&self, runner: &Runner, branch: &str, phase: &str) -> Result<File> {
        let path = common_dir(runner, &self.root)?.join(format!(
            "penguin-deploy-{}.lock",
            ref_key(&self.remote, branch)
        ));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        file.try_lock_exclusive().with_context(|| {
            format!("이 저장소에서 같은 브랜치를 대상으로 penguin deploy {phase}가 실행 중입니다")
        })?;
        Ok(file)
    }

    fn git(&self, runner: &Runner, args: &[&str], cwd: Option<&Path>) -> Result<String> {
        let mut all = Vec::new();
        if let Some(base) = &self.remote.base {
            let exe = std::env::current_exe()?;
            let credential_helper = format!(
                "credential.helper=!{} __git-credential {} {}",
                shell_quote(&exe.to_string_lossy()),
                shell_quote(&self.remote.host),
                shell_quote(base.scheme()),
            );
            all.extend(strings(&[
                "-c",
                "credential.helper=",
                "-c",
                &credential_helper,
            ]));
        }
        all.extend(strings(args));
        runner.run("git", &all, Some(cwd.unwrap_or(&self.root)))
    }

    pub fn merge_push(
        &self,
        runner: &Runner,
        target: &str,
        notify: impl Fn(&str),
    ) -> Result<String> {
        let receipt = push_receipt(runner, &self.root, &self.remote, target)?;
        let transport = self.remote.transport(&self.remote_name);
        let tracking = format!("refs/remotes/{}/{target}", self.remote_name);
        self.git(
            runner,
            &[
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                &transport,
                &format!("refs/heads/{target}:{tracking}"),
            ],
            None,
        )?;
        let base = runner.run("git", &strings(&["rev-parse", &tracking]), Some(&self.root))?;
        let mut worktree = Worktree::create(runner, &self.root, &base)?;
        notify("merge");
        let sha = worktree.merge(runner, &self.sha, &self.feature, target)?;
        if sha == base {
            bail!(
                "피쳐가 이미 배포 브랜치에 포함돼 있습니다. 새 push와 빌드를 생성하지 않았습니다"
            );
        }
        notify(&format!("sha:{sha}"));
        notify("push");
        // Normal push rejects concurrent remote updates; never force or retry a merge.
        self.git(
            runner,
            &[
                "push",
                "--porcelain",
                "--",
                &transport,
                &format!("HEAD:refs/heads/{target}"),
            ],
            Some(&worktree.path()),
        )
        .context("push 실패 · 응답 유실 시 원격에 반영됐을 수 있으므로 원격 SHA를 확인하세요")?;
        let record = write_receipt(&receipt, &sha);
        notify("pushed");
        record
            .with_context(|| format!("push 완료 · 감시용 SHA 기록 실패 · --watch --sha {sha}"))?;
        let remote = self.git(
            runner,
            &[
                "ls-remote",
                "--",
                &transport,
                &format!("refs/heads/{target}"),
            ],
            None,
        )?;
        if remote.split_whitespace().next() != Some(sha.as_str()) {
            bail!("push 후 원격 SHA가 달라졌습니다. 동시 배포 여부를 확인하세요. 이번 머지: {sha}");
        }
        worktree
            .cleanup()
            .context("push 완료, 임시 worktree 정리 실패")?;
        Ok(sha)
    }
}

fn common_dir(runner: &Runner, cwd: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(runner.run(
        "git",
        &strings(&["rev-parse", "--path-format=absolute", "--git-common-dir"]),
        Some(cwd),
    )?))
}

fn ref_key(remote: &Remote, branch: &str) -> String {
    let key = format!(
        "{}/{}/{}",
        remote.host,
        remote.slug().to_ascii_lowercase(),
        branch
    );
    url::form_urlencoded::byte_serialize(key.as_bytes()).collect()
}

fn push_receipt(runner: &Runner, cwd: &Path, remote: &Remote, branch: &str) -> Result<PathBuf> {
    Ok(common_dir(runner, cwd)?.join(format!("penguin-deploy-{}.sha", ref_key(remote, branch))))
}

pub fn last_push(
    runner: &Runner,
    cwd: &Path,
    remote: &Remote,
    branch: &str,
) -> Result<Option<String>> {
    let path = push_receipt(runner, cwd, remote, branch)?;
    let record = match fs::read_to_string(&path) {
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && remote.base.is_some()
                && !branch.contains('/') =>
        {
            let repo = remote.slug().to_ascii_lowercase().replace('/', "%2F");
            fs::read_to_string(path.with_file_name(format!("penguin-deploy-{repo}-{branch}.sha")))
        }
        record => record,
    };
    match record {
        Ok(contents) => parse_sha(contents.trim()).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("마지막 배포 SHA 읽기 실패"),
    }
}

fn write_receipt(path: &Path, sha: &str) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Git 디렉터리 없음")?)?;
    writeln!(file, "{sha}")?;
    file.persist(path)?;
    Ok(())
}

struct Worktree {
    root: PathBuf,
    temp: tempfile::TempDir,
    removed: bool,
}
impl Worktree {
    fn create(runner: &Runner, root: &Path, base: &str) -> Result<Self> {
        let temp = tempfile::Builder::new()
            .prefix("penguin-deploy-")
            .tempdir()?;
        let worktree = Self {
            root: root.into(),
            temp,
            removed: false,
        };
        runner.run(
            "git",
            &strings(&[
                "worktree",
                "add",
                "--detach",
                &worktree.path().to_string_lossy(),
                base,
            ]),
            Some(root),
        )?;
        Ok(worktree)
    }
    fn path(&self) -> PathBuf {
        self.temp.path().join("tree")
    }
    fn merge(&self, runner: &Runner, sha: &str, feature: &str, target: &str) -> Result<String> {
        if let Err(error) = runner.run(
            "git",
            &strings(&[
                "merge",
                "--no-ff",
                "--no-edit",
                "-m",
                &format!("배포: {feature} → {target}"),
                sha,
            ]),
            Some(&self.path()),
        ) {
            let fresh = Runner::new(Arc::new(AtomicBool::new(false)));
            let conflicts = fresh
                .run(
                    "git",
                    &strings(&["diff", "--name-only", "--diff-filter=U"]),
                    Some(&self.path()),
                )
                .unwrap_or_default();
            if !conflicts.is_empty() {
                bail!("머지 충돌 · push하지 않았습니다:\n{conflicts}");
            }
            return Err(error).context("머지 실패 · push하지 않았습니다");
        }
        runner.run("git", &strings(&["rev-parse", "HEAD"]), Some(&self.path()))
    }
    fn cleanup(&mut self) -> Result<()> {
        if self.removed {
            return Ok(());
        }
        let runner = Runner::new(Arc::new(AtomicBool::new(false)));
        runner.run(
            "git",
            &strings(&[
                "worktree",
                "remove",
                "--force",
                &self.path().to_string_lossy(),
            ]),
            Some(&self.root),
        )?;
        self.removed = true;
        Ok(())
    }
}
impl Drop for Worktree {
    fn drop(&mut self) {
        if !self.removed {
            let _ = self.cleanup();
        }
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn credential() -> Result<()> {
    let mut args = std::env::args().skip(2);
    let host = args.next().context("credential 호스트 없음")?;
    let scheme = args.next().context("credential 프로토콜 없음")?;
    if args.next().as_deref() != Some("get") {
        return Ok(());
    }
    let mut input = String::new();
    std::io::stdin().take(16384).read_to_string(&mut input)?;
    let field = |name| {
        input
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{name}=")))
    };
    if field("host") != Some(host.as_str()) || field("protocol") != Some(scheme.as_str()) {
        return Ok(());
    }
    let token = std::process::Command::new("gh")
        .args(["auth", "token", "--hostname", &host])
        .output()?;
    if !token.status.success() {
        bail!("gh 인증을 갱신하세요");
    }
    let token = String::from_utf8(token.stdout)?;
    let token = token.trim();
    if token.is_empty() || token.contains(['\n', '\r']) {
        bail!("잘못된 토큰 형식");
    }
    writeln!(
        std::io::stdout(),
        "username=x-access-token\npassword={token}\n"
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn runner() -> Runner {
        Runner::new(Arc::new(AtomicBool::new(false)))
    }
    fn git(r: &Runner, p: &Path, args: &[&str]) -> String {
        r.run("git", &strings(args), Some(p)).unwrap()
    }
    fn fixture() -> (tempfile::TempDir, Runner, String, String) {
        let t = tempfile::tempdir().unwrap();
        let r = runner();
        let p = t.path();
        git(&r, p, &["init", "-b", "branch_sandbox"]);
        git(&r, p, &["config", "user.name", "Penguin Test"]);
        git(&r, p, &["config", "user.email", "penguin@example.invalid"]);
        std::fs::write(p.join("file"), "base\n").unwrap();
        git(&r, p, &["add", "file"]);
        git(&r, p, &["commit", "-m", "base"]);
        let base = git(&r, p, &["rev-parse", "HEAD"]);
        git(&r, p, &["checkout", "-b", "feature/test"]);
        std::fs::write(p.join("file"), "feature\n").unwrap();
        git(&r, p, &["commit", "-am", "feature"]);
        let feature = git(&r, p, &["rev-parse", "HEAD"]);
        (t, r, base, feature)
    }
    #[test]
    fn deployment_locks_are_per_environment_and_shared_across_worktrees() {
        let (t, r, base, _) = fixture();
        git(
            &r,
            t.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://github.example.test/team/app.git",
            ],
        );
        let repo = Repository::inspect(
            &r,
            t.path(),
            "origin",
            Some("feature/*"),
            &Github::default(),
        )
        .unwrap();
        let mut other = Repository::inspect(
            &r,
            t.path(),
            "origin",
            Some("feature/*"),
            &Github::default(),
        )
        .unwrap();
        let wt = Worktree::create(&r, t.path(), &base).unwrap();
        other.root = wt.path();
        let sandbox = repo.lock(&r, "deploy/staging", "sandbox").unwrap();
        let beta = other.lock(&r, "deploy/beta", "beta").unwrap();
        assert!(other.lock(&r, "deploy/staging", "another-phase").is_err());
        assert!(repo.lock(&r, "deploy/beta", "beta").is_err());
        drop(sandbox);
        let _sandbox = other.lock(&r, "deploy/staging", "another-phase").unwrap();
        drop(beta);
        let _beta = repo.lock(&r, "deploy/beta", "beta").unwrap();
    }

    #[test]
    fn maps_only_configured_hosts_and_keeps_other_remotes() {
        let github: Github = serde_json::from_value(serde_json::json!({
            "git_base_url": "https://api.example.test",
            "remote_host_aliases": ["github.example.test"]
        }))
        .unwrap();
        for value in [
            "git@github.example.test:team/app.git",
            "https://user:pass@github.example.test/team/app.git",
            "https://api.example.test/team/app.git",
        ] {
            let remote = Remote::parse(value, &github).unwrap();
            assert_eq!(remote.slug(), "team/app");
            assert_eq!(remote.host, "api.example.test");
            assert_eq!(
                remote.transport("origin"),
                "https://api.example.test/team/app.git"
            );
        }
        for host in ["github.example.test.evil", "github.com"] {
            let remote = Remote::parse(&format!("https://{host}/team/app"), &github).unwrap();
            assert_eq!(remote.host, host);
            assert_eq!(remote.transport("origin"), "origin");
        }
        assert!(Remote::parse("https://github.com/a/b/c", &github).is_err());
    }
    #[test]
    fn merge_has_two_parents_and_worktree_is_removed() {
        let (t, r, base, feature) = fixture();
        let path;
        {
            let mut wt = Worktree::create(&r, t.path(), &base).unwrap();
            path = wt.path();
            let sha = wt
                .merge(&r, &feature, "feature/test", "branch_sandbox")
                .unwrap();
            let parents = git(&r, &path, &["show", "-s", "--format=%P", &sha]);
            assert_eq!(parents, format!("{base} {feature}"));
            wt.cleanup().unwrap();
        }
        assert!(!path.exists());
        assert_eq!(
            git(&r, t.path(), &["branch", "--show-current"]),
            "feature/test"
        );
        assert_eq!(
            git(&r, t.path(), &["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1
        );
    }
    #[test]
    fn conflict_cleans_worktree_and_preserves_branch() {
        let (t, r, base, feature) = fixture();
        git(&r, t.path(), &["checkout", "branch_sandbox"]);
        std::fs::write(t.path().join("file"), "target\n").unwrap();
        git(&r, t.path(), &["commit", "-am", "target"]);
        let target = git(&r, t.path(), &["rev-parse", "HEAD"]);
        assert_ne!(base, target);
        git(&r, t.path(), &["checkout", "feature/test"]);
        let path;
        {
            let wt = Worktree::create(&r, t.path(), &target).unwrap();
            path = wt.path();
            assert!(wt
                .merge(&r, &feature, "feature/test", "branch_sandbox")
                .unwrap_err()
                .to_string()
                .contains("충돌"));
        }
        assert!(!path.exists());
        assert_eq!(git(&r, t.path(), &["rev-parse", "branch_sandbox"]), target);
        assert_eq!(git(&r, t.path(), &["rev-parse", "HEAD"]), feature);
        assert_eq!(
            git(&r, t.path(), &["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1
        );
    }
}
