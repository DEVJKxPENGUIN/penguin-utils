use crate::{
    command::{strings, Poll, Runner},
    git::Remote,
    pause,
    ui::{Event, Row, State},
};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::{sync::mpsc::Sender, time::Instant};

fn api(runner: &Runner, remote: &Remote, endpoint: &str) -> Result<Value> {
    let response = runner
        .run(
            "gh",
            &strings(&["api", "--hostname", &remote.host, endpoint]),
            None,
        )
        .with_context(|| {
            format!(
                "GitHub API 조회 실패 · gh auth login --hostname {} 으로 인증을 확인하세요",
                remote.host
            )
        })?;
    serde_json::from_str(&response).context("GitHub API JSON 해석 실패")
}

pub fn default_branch(runner: &Runner, remote: &Remote) -> Result<String> {
    let repository = api(runner, remote, &format!("repos/{}", remote.slug()))?;
    repository["default_branch"]
        .as_str()
        .filter(|branch| !branch.is_empty())
        .map(str::to_owned)
        .context("원격 기본 브랜치를 찾을 수 없습니다. --branch로 지정하세요")
}

pub fn branch_head(runner: &Runner, remote: &Remote, branch: &str) -> Result<String> {
    let branch_path = branch.split('/').map(encode).collect::<Vec<_>>().join("/");
    let reference = api(
        runner,
        remote,
        &format!("repos/{}/git/ref/heads/{branch_path}", remote.slug()),
    )?;
    crate::git::parse_sha(
        reference["object"]["sha"]
            .as_str()
            .context("원격 브랜치 SHA 없음")?,
    )
}

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

pub fn preflight(runner: &Runner, remote: &Remote, branch: &str, workflow: &str) -> Result<u64> {
    if !workflow.ends_with(".yml") && !workflow.ends_with(".yaml") {
        bail!("workflow 파일은 .yml 또는 .yaml이어야 합니다");
    }
    if !workflow
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        bail!("workflow는 경로 없이 파일명만 지정하세요");
    }
    let slug = remote.slug();
    let reference = encode(branch);
    api(
        runner,
        remote,
        &format!("repos/{slug}/contents/.github/workflows/{workflow}?ref={reference}"),
    )?;
    let value = api(
        runner,
        remote,
        &format!("repos/{slug}/actions/workflows/{workflow}"),
    )?;
    if value["state"].as_str() != Some("active") {
        bail!("배포 workflow가 활성 상태가 아닙니다");
    }
    value["id"].as_u64().context("workflow ID가 없습니다")
}

pub fn matching_run<'a>(
    runs: &'a [Value],
    sha: &str,
    branch: &str,
    workflow: u64,
) -> Option<&'a Value> {
    runs.iter()
        .filter(|r| {
            r["head_sha"] == sha
                && r["head_branch"] == branch
                && r["event"] == "push"
                && r["workflow_id"] == workflow
        })
        .max_by_key(|r| r["id"].as_u64().unwrap_or(0))
}

pub fn watch(
    runner: &Runner,
    remote: &Remote,
    branch: &str,
    sha: &str,
    workflow: u64,
    poll: Poll,
    tx: &Sender<Event>,
) -> Result<()> {
    let Poll { timeout, interval } = poll;
    let start = Instant::now();
    let slug = remote.slug();
    let branch_query = encode(branch);
    let mut run_id = None;
    let mut announced = false;
    loop {
        if start.elapsed() > timeout {
            bail!("Actions 빌드 제한 시간 초과 · push된 SHA: {sha}");
        }
        let run = if let Some(id) = run_id {
            api(runner, remote, &format!("repos/{slug}/actions/runs/{id}"))?
        } else {
            let listing = api(runner, remote, &format!("repos/{slug}/actions/workflows/{workflow}/runs?branch={branch_query}&head_sha={sha}&event=push&per_page=100"))?;
            match matching_run(
                listing["workflow_runs"]
                    .as_array()
                    .context("workflow_runs 없음")?,
                sha,
                branch,
                workflow,
            ) {
                Some(run) => {
                    run_id = run["id"].as_u64();
                    run.clone()
                }
                None => {
                    let _ = tx.send(Event::Detail("push한 커밋의 Actions 실행 생성 대기".into()));
                    pause(&runner.cancel, interval)?;
                    continue;
                }
            }
        };
        if !announced {
            let _ = tx.send(Event::Log(format!(
                "Actions #{} · {}",
                run_id.unwrap_or(0),
                run["html_url"].as_str().unwrap_or("")
            )));
            announced = true;
        }
        let id = run_id.context("Actions run ID 없음")?;
        let mut page = 1;
        let mut rows = vec![];
        loop {
            let jobs = api(
                runner,
                remote,
                &format!("repos/{slug}/actions/runs/{id}/jobs?per_page=100&page={page}"),
            )?;
            let items = jobs["jobs"].as_array().context("jobs 없음")?;
            for job in items {
                let status = job["status"].as_str().unwrap_or("queued");
                let conclusion = job["conclusion"].as_str();
                let state = if status == "completed" {
                    if matches!(conclusion, Some("success" | "skipped")) {
                        State::Done
                    } else {
                        State::Failed
                    }
                } else {
                    State::Running
                };
                let step = job["steps"]
                    .as_array()
                    .and_then(|steps| steps.iter().find(|s| s["status"] == "in_progress"))
                    .and_then(|s| s["name"].as_str())
                    .unwrap_or("");
                rows.push(Row {
                    name: job["name"].as_str().unwrap_or("job").into(),
                    state,
                    detail: format!("{} {step}", conclusion.unwrap_or(status)),
                });
            }
            if items.len() < 100 {
                break;
            }
            page += 1;
        }
        let _ = tx.send(Event::Rows(rows));
        let _ = tx.send(Event::Detail(format!(
            "Actions #{} · {}",
            id,
            run["status"].as_str().unwrap_or("waiting")
        )));
        if run["status"] == "completed" {
            if run["conclusion"] != "success" {
                bail!("Actions 실패: {} · {}", run["conclusion"], run["html_url"]);
            }
            return Ok(());
        }
        pause(&runner.cancel, interval)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn pins_workflow_branch_event_and_exact_sha() {
        let runs = vec![
            json!({"id":99,"head_sha":"old","head_branch":"branch_sandbox","event":"push","workflow_id":1}),
            json!({"id":98,"head_sha":"new","head_branch":"branch_beta","event":"push","workflow_id":1}),
            json!({"id":97,"head_sha":"new","head_branch":"branch_sandbox","event":"pull_request","workflow_id":1}),
            json!({"id":96,"head_sha":"new","head_branch":"branch_sandbox","event":"push","workflow_id":2}),
            json!({"id":10,"head_sha":"new","head_branch":"branch_sandbox","event":"push","workflow_id":1}),
        ];
        assert_eq!(
            matching_run(&runs, "new", "branch_sandbox", 1).unwrap()["id"],
            10
        );
        assert!(matching_run(&runs, "absent", "branch_sandbox", 1).is_none());
    }
}
