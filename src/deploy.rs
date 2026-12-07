use crate::{
    actions,
    command::{root, strings, Poll, Runner},
    config::{self, Cluster, Settings},
    git::{self, Remote, Repository},
    kube, pause,
    ui::{Event, Row, State},
    DeployArgs,
};
use anyhow::{bail, Context, Result};
use std::{
    sync::{atomic::AtomicBool, mpsc::Sender, Arc},
    time::Duration,
};

fn send(tx: &Sender<Event>, event: Event) {
    let _ = tx.send(event);
}

pub fn run(
    args: DeployArgs,
    settings: Settings,
    tx: &Sender<Event>,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let r = Runner::new(cancel);
    send(tx, Event::Stage(0, "Git·인증·배포 대상 확인".into()));
    let cwd = root()?;
    let phase = settings.phase(&args.phase)?;
    let env = phase.phase.as_str();
    let source_pattern = if args.watch || args.dry_run {
        None
    } else {
        Some(phase.git_source_branch.as_deref()
            .with_context(|| format!("{env} 배포 조회에는 --watch를 지정하세요 · 머지에는 git-source-branch와 git-target-branch가 필요합니다"))?)
    };
    let repo = if args.watch {
        None
    } else {
        Some(Repository::inspect(
            &r,
            &cwd,
            &args.remote,
            source_pattern,
            &settings.github,
        )?)
    };
    let remote = match &repo {
        Some(repo) => repo.remote.clone(),
        None => Remote::resolve(&r, &cwd, &args.remote, &settings.github)?,
    };
    let configured_branch = phase.git_target_branch.as_deref();
    let branch = match args.branch.as_deref().or(configured_branch) {
        Some(branch) => branch.to_owned(),
        None => actions::default_branch(&r, &remote)?,
    };
    r.run(
        "git",
        &strings(&["check-ref-format", &format!("refs/heads/{branch}")]),
        Some(&cwd),
    )
    .context("대상 브랜치 이름이 올바르지 않습니다")?;
    let _lock = match (&repo, source_pattern) {
        (Some(repo), Some(_)) => Some(repo.lock(&r, &branch, env)?),
        _ => None,
    };
    let watch_sha = if args.watch {
        let mut sha = args.sha.clone();
        if sha.is_none() && configured_branch == Some(branch.as_str()) {
            sha = git::last_push(&r, &cwd, &remote, &branch)?;
        }
        Some(match sha {
            Some(sha) => sha,
            None => actions::branch_head(&r, &remote, &branch)?,
        })
    } else {
        None
    };
    send(
        tx,
        Event::Title(format!(
            "{} · {} → {}{}",
            remote.slug(),
            repo.as_ref().map_or(branch.as_str(), |repo| &repo.feature),
            env,
            if args.dry_run { " · 점검" } else { "" }
        )),
    );
    if let Some(sha) = &watch_sha {
        send(tx, Event::Log(format!("감시 대상 · {branch} · {sha}")));
    }
    if let Some(repo) = &repo {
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
    }
    let configured_app = phase.argocd_app.as_deref().filter(|_| args.app.is_empty());
    let project = args
        .image_project
        .as_deref()
        .or_else(|| configured_app.and_then(|app| settings.rules.project_from_app(env, app)))
        .unwrap_or(&remote.project);
    let workflow = args
        .workflow
        .clone()
        .unwrap_or_else(|| config::render(&settings.rules.workflow, env, &remote.project));
    let workflow_id = actions::preflight(
        &r,
        &remote,
        watch_sha.as_deref().unwrap_or(&branch),
        &workflow,
    )?;
    send(
        tx,
        Event::Log(format!("workflow · {workflow} · #{workflow_id}")),
    );
    let contexts = if args.context.is_empty() {
        phase.clusters.clone()
    } else {
        args.context
            .iter()
            .map(|context| {
                phase
                    .clusters
                    .iter()
                    .find(|cluster| &cluster.kubectl_context == context)
                    .cloned()
                    .unwrap_or_else(|| Cluster {
                        dc: None,
                        kubectl_context: context.clone(),
                    })
            })
            .collect()
    };
    if contexts.is_empty() {
        bail!("{env}의 clusters 또는 --context를 지정하세요");
    }
    let app_patterns = settings
        .rules
        .argocd_apps
        .iter()
        .map(|pattern| config::render(pattern, env, project))
        .collect::<Vec<_>>();
    let image_names = settings
        .rules
        .image_names
        .iter()
        .map(|pattern| config::render(pattern, env, project))
        .collect::<Vec<_>>();
    let image_tag = config::render(&settings.rules.image_tag, env, project);
    let target = kube::Target {
        namespace: &args.argo_namespace,
        app_patterns: &app_patterns,
        image_names: &image_names,
        image_tag: &image_tag,
        watch_only: args.watch,
    };
    let apps = match configured_app {
        Some(app) => vec![app.to_owned()],
        None => args.app,
    };
    let clusters = if args.watch {
        None
    } else {
        Some(kube::discover(&r, &contexts, target, &apps, tx)?)
    };
    if args.dry_run {
        send(
            tx,
            Event::Log("사전 점검 완료 · merge/push/sync를 실행하지 않았습니다".into()),
        );
        return Ok(());
    }
    let sha = if let Some(repo) = &repo {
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
        sha
    } else {
        watch_sha.context("감시할 커밋 SHA 없음")?
    };
    let timeout = Duration::from_secs(args.timeout);
    let interval = Duration::from_secs(args.poll_interval);
    let poll = Poll { timeout, interval };
    let actions_stage = if args.watch { 1 } else { 4 };
    send(
        tx,
        Event::Stage(actions_stage, format!("{workflow} · {sha}")),
    );
    actions::watch(&r, &remote, &branch, &sha, workflow_id, poll, tx).context("빌드 확인 실패")?;
    send(
        tx,
        Event::Stage(
            actions_stage + 1,
            "Argo CD 자동 동기화 및 새 이미지 rollout 대기".into(),
        ),
    );
    let mut clusters = match clusters {
        Some(clusters) => clusters,
        None => kube::discover(&r, &contexts, target, &apps, tx)
            .context("Actions 성공 · Argo CD 조회 대상과 --context를 확인하세요")?,
    };
    kube::watch(&r, &mut clusters, target, &sha, poll, tx)
        .context("배포 확인 실패 · push와 빌드는 완료되었습니다")?;
    send(
        tx,
        Event::Log(format!("배포 완료 · {} · {} · {sha}", remote.project, env)),
    );
    Ok(())
}

pub fn demo(tx: &Sender<Event>, cancel: &AtomicBool) -> Result<()> {
    send(
        tx,
        Event::Title("example/web · feature/example → sandbox · DEMO".into()),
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
        "두 클러스터 자동 동기화",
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
                            "build-image / web-worker",
                            "build-image / web-api",
                            "deploy / deployment-manifests",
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
                        ["sandbox-east", "sandbox-west"]
                            .iter()
                            .flat_map(|site| {
                                ["web-worker", "web-http", "web-admin"]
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
