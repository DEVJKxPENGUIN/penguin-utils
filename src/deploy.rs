use crate::{
    actions,
    command::{root, strings, Poll, Runner},
    git::Repository,
    kube, pause,
    ui::{Event, Row, State},
    DeployArgs,
};
use anyhow::{Context, Result};
use std::{
    sync::{atomic::AtomicBool, mpsc::Sender, Arc},
    time::Duration,
};

fn send(tx: &Sender<Event>, event: Event) {
    let _ = tx.send(event);
}

pub fn run(args: DeployArgs, tx: &Sender<Event>, cancel: Arc<AtomicBool>) -> Result<()> {
    let r = Runner::new(cancel);
    send(tx, Event::Stage(0, "Git·인증·배포 대상 확인".into()));
    let repo = Repository::inspect(&r, &root()?, &args.remote, !args.dry_run)?;
    let env = args.environment;
    let _lock = repo.lock(&r, env)?;
    let branch = env.branch();
    send(
        tx,
        Event::Title(format!(
            "{} · {} → {}{}",
            repo.remote.slug(),
            repo.feature,
            env.name(),
            if args.dry_run { " · 점검" } else { "" }
        )),
    );
    send(
        tx,
        Event::Log(format!("소스 스냅샷 · {} · {}", repo.feature, repo.sha)),
    );
    if !args.dry_run {
        r.run(
            "git",
            &strings(&["var", "GIT_AUTHOR_IDENT"]),
            Some(&repo.root),
        )
        .context("Git 작성자 설정을 확인하세요")?;
        r.run(
            "git",
            &strings(&["var", "GIT_COMMITTER_IDENT"]),
            Some(&repo.root),
        )?;
    }
    let workflow = args
        .workflow
        .clone()
        .unwrap_or_else(|| format!("{}-docker-image.yml", env.name()));
    let workflow_id = actions::preflight(&r, &repo.remote, &branch, &workflow)?;
    send(
        tx,
        Event::Log(format!("workflow · {workflow} · #{workflow_id}")),
    );
    let contexts = if args.context.is_empty() {
        env.contexts()
    } else {
        args.context.clone()
    };
    let mut clusters = kube::discover(
        &r,
        &contexts,
        &args.argo_namespace,
        env,
        &repo.remote.project,
        &args.app,
        tx,
    )?;
    if args.dry_run {
        send(
            tx,
            Event::Log("사전 점검 완료 · merge/push/sync를 실행하지 않았습니다".into()),
        );
        return Ok(());
    }
    send(tx, Event::Stage(1, format!("최신 {branch} 가져오기")));
    let sha = repo.merge_push(&r, &branch, |step| {
        if step == "merge" {
            send(
                tx,
                Event::Stage(2, format!("임시 worktree · {} --no-ff", repo.feature)),
            );
        } else if step == "push" {
            send(tx, Event::Stage(3, format!("{branch} · 일반 push")));
        } else if step == "pushed" {
            send(
                tx,
                Event::Log(format!("push 완료 · {branch} · 원격 SHA 검증 중")),
            );
        } else if let Some(sha) = step.strip_prefix("sha:") {
            send(tx, Event::Log(format!("머지 커밋 · {sha}")));
        }
    })?;
    send(
        tx,
        Event::Log(format!(
            "push 검증 완료 · {branch} · {sha} · worktree 삭제 완료"
        )),
    );
    let timeout = Duration::from_secs(args.timeout);
    let interval = Duration::from_secs(args.poll_interval);
    let poll = Poll { timeout, interval };
    send(tx, Event::Stage(4, format!("{workflow} · {sha}")));
    actions::watch(&r, &repo.remote, &branch, &sha, workflow_id, poll, tx)
        .context("빌드 확인 실패 · push된 변경은 유지됩니다")?;
    send(
        tx,
        Event::Stage(5, "Argo CD 자동 동기화 및 새 이미지 rollout 대기".into()),
    );
    kube::watch(
        &r,
        &mut clusters,
        kube::Target {
            namespace: &args.argo_namespace,
            project: &repo.remote.project,
            environment: env,
            sha: &sha,
        },
        poll,
        tx,
    )
    .context("배포 확인 실패 · push와 빌드는 완료되었습니다")?;
    send(
        tx,
        Event::Log(format!(
            "배포 완료 · {} · {} · {sha}",
            repo.remote.project,
            env.name()
        )),
    );
    Ok(())
}

pub fn demo(tx: &Sender<Event>, cancel: &AtomicBool) -> Result<()> {
    send(
        tx,
        Event::Title("kakao-billing-dev/evian · feature/example → sandbox · DEMO".into()),
    );
    send(
        tx,
        Event::Log("데모 · 실제 Git·네트워크 명령은 실행하지 않습니다".into()),
    );
    for (i, detail) in [
        "Git·인증·클러스터 점검",
        "최신 branch_sandbox 가져오기",
        "feature/example --no-ff 머지",
        "branch_sandbox push",
        "Actions 실행 #6731",
        "HN·GS 자동 동기화",
    ]
    .iter()
    .enumerate()
    {
        send(tx, Event::Stage(i, detail.to_string()));
        let count = if i >= 4 { 12 } else { 4 };
        for n in 0..count {
            if i == 4 {
                send(
                    tx,
                    Event::Rows(
                        [
                            "prepare",
                            "build-image / evian-zero",
                            "build-image / evian-payment",
                            "deploy / billing-manifests",
                        ]
                        .iter()
                        .enumerate()
                        .map(|(j, name)| Row {
                            name: name.to_string(),
                            state: if j * 3 <= n {
                                State::Done
                            } else {
                                State::Running
                            },
                            detail: if j * 3 <= n {
                                "success"
                            } else {
                                "in_progress · Docker build & push"
                            }
                            .into(),
                        })
                        .collect(),
                    ),
                );
            }
            if i == 5 {
                send(
                    tx,
                    Event::Rows(
                        ["sandbox-hn", "sandbox-gs"]
                            .iter()
                            .flat_map(|site| {
                                ["evian-zero", "evian-web", "evian-util"]
                                    .iter()
                                    .map(move |role| format!("{site} / sandbox-{role}"))
                            })
                            .enumerate()
                            .map(|(j, name)| Row {
                                name,
                                state: if j * 2 <= n {
                                    State::Done
                                } else {
                                    State::Running
                                },
                                detail: if j * 2 <= n {
                                    "Synced / Healthy · Rollout 2/2 · 새 이미지 준비 완료"
                                } else {
                                    "Progressing · Rollout 1/2 · 새 이미지 대기"
                                }
                                .into(),
                            })
                            .collect(),
                    ),
                );
            }
            pause(cancel, Duration::from_millis(240))?;
        }
    }
    send(
        tx,
        Event::Log("데모 배포 완료 · 2 clusters · 6 roles · sandbox-abcdef1234".into()),
    );
    Ok(())
}
