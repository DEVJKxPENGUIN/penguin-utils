use crate::command::{strings, Runner};
use anyhow::{bail, Context, Result};
use fs2::FileExt;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub owner: String,
    pub project: String,
}

impl Remote {
    pub fn parse(raw: &str) -> Result<Self> {
        let normalized = if raw.contains("://") {
            raw.to_string()
        } else if let Some((host, path)) = raw.split_once(':') {
            format!("ssh://{host}/{path}")
        } else {
            bail!("github-secure 또는 gitbill 원격 저장소가 필요합니다");
        };
        let url = url::Url::parse(&normalized).context("원격 URL 형식 오류")?;
        if !matches!(url.scheme(), "http" | "https" | "ssh")
            || !matches!(
                url.host_str(),
                Some("github-secure.kakaocorp.com" | "gitbill.devel.kakao.com")
            )
        {
            bail!("지원 호스트: github-secure.kakaocorp.com, gitbill.devel.kakao.com");
        }
        if url.port().is_some() || url.query().is_some() || url.fragment().is_some() {
            bail!("포트·쿼리·fragment가 있는 원격 URL은 지원하지 않습니다");
        }
        let path = url.path().trim_matches('/').trim_end_matches(".git");
        let parts: Vec<_> = path.split('/').collect();
        if parts.len() != 2
            || parts.iter().any(|s| {
                s.is_empty()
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
        })
    }
    pub fn transport(&self) -> String {
        format!(
            "http://gitbill.devel.kakao.com/{}/{}.git",
            self.owner, self.project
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
        require_feature: bool,
    ) -> Result<Self> {
        let root = PathBuf::from(runner.run(
            "git",
            &strings(&["rev-parse", "--show-toplevel"]),
            Some(cwd),
        )?);
        let feature = runner.run("git", &strings(&["branch", "--show-current"]), Some(&root))?;
        if require_feature && (!feature.starts_with("feature/") || feature.len() <= 8) {
            bail!("현재 브랜치는 feature/*여야 합니다 (현재: {feature})");
        }
        let sha = runner.run("git", &strings(&["rev-parse", "HEAD"]), Some(&root))?;
        let fetch = runner.run(
            "git",
            &strings(&["remote", "get-url", "--all", remote]),
            Some(&root),
        )?;
        let push = runner.run(
            "git",
            &strings(&["remote", "get-url", "--push", "--all", remote]),
            Some(&root),
        )?;
        if fetch.lines().count() != 1 || push.lines().count() != 1 {
            bail!("fetch/push URL은 각각 하나여야 합니다");
        }
        let parsed = Remote::parse(&fetch)?;
        if Remote::parse(&push)? != parsed {
            bail!("fetch와 push 저장소가 다릅니다");
        }
        if !["evian", "tahiti", "bahama"].contains(&parsed.project.as_str()) {
            bail!("현재 지원 프로젝트: evian, tahiti, bahama");
        }
        Ok(Self {
            root,
            feature,
            sha,
            remote: parsed,
            remote_name: remote.into(),
        })
    }

    pub fn lock(&self, runner: &Runner, environment: crate::Environment) -> Result<File> {
        let common = runner.run(
            "git",
            &strings(&["rev-parse", "--path-format=absolute", "--git-common-dir"]),
            Some(&self.root),
        )?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(Path::new(&common).join(format!("penguin-deploy-{}.lock", environment.name())))?;
        file.try_lock_exclusive().with_context(|| {
            format!(
                "이 저장소에서 다른 penguin deploy {}가 실행 중입니다",
                environment.name()
            )
        })?;
        Ok(file)
    }

    fn git(&self, runner: &Runner, args: &[&str], cwd: Option<&Path>) -> Result<String> {
        let exe = std::env::current_exe()?;
        let credential_helper = format!(
            "credential.helper=!{} __git-credential",
            shell_quote(&exe.to_string_lossy())
        );
        let mut all = strings(&["-c", "credential.helper=", "-c", &credential_helper]);
        all.extend(strings(args));
        runner.run("git", &all, Some(cwd.unwrap_or(&self.root)))
    }

    pub fn merge_push(
        &self,
        runner: &Runner,
        target: &str,
        notify: impl Fn(&str),
    ) -> Result<String> {
        let transport = self.remote.transport();
        let tracking = format!("refs/remotes/{}/{target}", self.remote_name);
        self.git(
            runner,
            &[
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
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
                &transport,
                &format!("HEAD:refs/heads/{target}"),
            ],
            Some(&worktree.path()),
        )
        .context("push 실패 · 응답 유실 시 원격에 반영됐을 수 있으므로 원격 SHA를 확인하세요")?;
        notify("pushed");
        let remote = self.git(
            runner,
            &["ls-remote", &transport, &format!("refs/heads/{target}")],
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
    if std::env::args().nth(2).as_deref() != Some("get") {
        return Ok(());
    }
    let mut input = String::new();
    std::io::stdin().take(16384).read_to_string(&mut input)?;
    let field = |name| {
        input
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{name}=")))
    };
    if field("host") != Some("gitbill.devel.kakao.com") || field("protocol") != Some("http") {
        return Ok(());
    }
    let token = std::process::Command::new("gh")
        .args(["auth", "token", "--hostname", "gitbill.devel.kakao.com"])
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
                "https://github-secure.kakaocorp.com/team/evian.git",
            ],
        );
        let repo = Repository::inspect(&r, t.path(), "origin", true).unwrap();
        let mut other = Repository::inspect(&r, t.path(), "origin", true).unwrap();
        let wt = Worktree::create(&r, t.path(), &base).unwrap();
        other.root = wt.path();
        let sandbox = repo.lock(&r, crate::Environment::Sandbox).unwrap();
        let beta = other.lock(&r, crate::Environment::Beta).unwrap();
        assert!(other.lock(&r, crate::Environment::Sandbox).is_err());
        assert!(repo.lock(&r, crate::Environment::Beta).is_err());
        drop(sandbox);
        let _sandbox = other.lock(&r, crate::Environment::Sandbox).unwrap();
        drop(beta);
        let _beta = repo.lock(&r, crate::Environment::Beta).unwrap();
    }

    #[test]
    fn accepts_enterprise_urls_and_rejects_lookalikes() {
        for s in [
            "git@github-secure.kakaocorp.com:team/evian.git",
            "https://user:pass@github-secure.kakaocorp.com/team/evian.git",
            "http://gitbill.devel.kakao.com/team/evian.git",
        ] {
            assert_eq!(Remote::parse(s).unwrap().slug(), "team/evian");
            assert!(!Remote::parse(s).unwrap().transport().contains("pass"));
        }
        for s in [
            "https://github-secure.kakaocorp.com.evil/team/evian",
            "https://evil/team/evian",
            "https://github-secure.kakaocorp.com/a/b/c",
        ] {
            assert!(Remote::parse(s).is_err());
        }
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
