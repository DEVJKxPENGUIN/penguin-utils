# penguin

Rust로 만든 개발 유틸리티 CLI입니다. `ratatui` 전체 화면에서 Git → GitHub Actions → Argo CD 배포 과정을 실시간으로 표시합니다. 터미널이 아닌 출력이나 `--plain`에서는 ANSI 제어 문자 없이 텍스트로 출력합니다.

```sh
cd /path/to/penguin  # 소스 저장소 경로
./install.sh
penguin demo

# 프로젝트 저장소 안에서 실행
cd ~/git/evian
penguin doctor sandbox
penguin deploy sandbox
penguin deploy beta
```

`doctor`와 `deploy --dry-run`은 인증, workflow 존재 여부, 두 클러스터의 앱·workload 조회 권한을 검사합니다. 원격 브랜치를 변경하거나 sync를 실행하지 않습니다. 로컬 저장소에는 배포 중복 방지용 `.git/penguin-deploy.lock` 파일이 생기며 OS 파일 잠금은 종료 시 해제됩니다.

## 설치

소스 저장소를 받은 뒤 `./install.sh`를 실행하면 release 빌드 후 `/usr/local/bin/penguin`에 바이너리 심볼릭 링크를 만듭니다. 어느 디렉터리에서 스크립트를 실행하든 동작하며, 설치 단계에 권한이 필요할 때만 `sudo`를 사용합니다. 스크립트 전체를 sudo로 실행할 필요는 없습니다. Homebrew formula 등록이나 설치는 수행하지 않습니다.

```sh
# 기본 설치 또는 소스 변경 후 재빌드·재설치
./install.sh

# 관리자 권한 없이 다른 경로에 설치 (해당 경로를 PATH에 추가)
./install.sh --bin-dir "$HOME/.local/bin"

# 현재 머신용으로 빌드된 바이너리가 있을 때 빌드 생략
./install.sh --skip-build
```

기존 penguin 심볼릭 링크는 교체하고 일반 파일·디렉터리는 덮어쓰지 않습니다. 빌드에 실패하면 기존 링크를 유지합니다. 링크가 이 소스 디렉터리의 `target/release/penguin`을 가리키므로 설치 후 저장소를 이동하거나 삭제하면 다시 설치해야 합니다. 이 스크립트는 소스 또는 빌드된 바이너리와 함께 배포해야 하며, 스크립트 단독으로 소스를 다운로드하지 않습니다.

Rust/Cargo는 빌드 전에 설치돼 있어야 합니다. Git·gh·kubectl과 사용자 인증은 별도로 준비해야 하며, `argocd`는 선택 사항입니다. 현재 셸이 이전 명령 경로를 기억하면 zsh에서 `rehash`를 실행한 뒤 `type -a penguin`로 확인하세요.

## 요구 도구와 인증

- Rust/Cargo: 빌드 시 필요. 실행 바이너리는 Rust 설치 없이 사용할 수 있습니다.
- `git`, `gh`, `kubectl`: PATH에 있어야 합니다. `argocd`는 선택 사항입니다.
- `gh auth login --hostname gitbill.devel.kakao.com`: 기존 사용자 인증을 사용합니다. 토큰을 코드·URL·파일·로그에 저장하지 않습니다.
- Kubernetes: 기존 kubeconfig와 사용자 RBAC를 사용합니다. 기존 context와 namespace를 변경하지 않습니다.
- Git 작성자와 커미터가 설정돼 있어야 합니다. 저장소의 hooks·서명 설정은 그대로 적용되며 대화형 입력이 필요한 설정은 오류/시간 초과로 종료될 수 있습니다.

지원 원격 URL은 `github-secure.kakaocorp.com`, `gitbill.devel.kakao.com`의 HTTP(S)/SSH 형식이며 프로젝트 이름은 `evian`, `tahiti`, `bahama`입니다. 기존 Kakao Git 인증 경로에 맞춰 Git 전송과 `gh api`는 `gitbill.devel.kakao.com`을 사용합니다. 원래 remote 설정은 바꾸지 않습니다. fetch URL과 push URL이 다른 저장소를 가리키거나 URL이 여러 개면 종료합니다.

## 배포 동작

1. 현재 저장소의 브랜치가 `feature/*`인지 확인하고 HEAD 커밋을 고정합니다. 미커밋·미추적 파일이 있으면 종료합니다.
2. GitHub workflow와 HN/GS 클러스터의 앱·실제 workload 조회 권한을 먼저 확인합니다.
3. 최신 원격 `branch_sandbox` 또는 `branch_beta`를 fetch합니다. 저장소별 파일 잠금으로 penguin 중복 실행을 막습니다.
4. 임시 detached worktree에서 고정한 피쳐 커밋을 `--no-ff`로 머지합니다. 원래 작업 디렉터리와 브랜치는 유지합니다.
5. 충돌 시 파일명을 표시하고 push 없이 종료합니다. 성공·실패·Ctrl-C 모두 임시 worktree를 제거합니다. 이미 포함된 피쳐는 새 빌드 없이 종료합니다.
6. `HEAD:refs/heads/branch_<환경>`만 일반 push하고 원격 SHA를 검증합니다. force push나 충돌 자동 해결, 동시 변경에 대한 자동 재머지는 하지 않습니다.
7. workflow ID, 브랜치, `push` 이벤트, **정확한 머지 SHA**가 일치하는 Actions 실행만 추적합니다. job과 실행 중 step을 화면에 표시합니다. 빌드 실패 시 배포 감시는 시작하지 않습니다.
8. Argo CD 자동 동기화를 기다립니다. 앱의 `Synced`/`Healthy`와 함께 **해당 소스 커밋의 이미지**와 실제 workload 준비 상태를 확인합니다.

push 뒤 빌드 실패, 배포 실패, 시간 초과 또는 취소가 발생해도 이미 push된 커밋은 유지됩니다. SHA와 Actions 링크는 종료 후 터미널에도 남깁니다. push 중 연결이 끊기면 성공 여부가 불명확할 수 있으므로 로그의 SHA와 원격 브랜치를 확인하세요. 프로세스를 강제 종료하거나 머신이 종료되면 정리 코드가 실행될 수 없습니다. 이 경우 `git worktree list`로 남은 `penguin-deploy-*` worktree를 확인해 정리하세요.

## 빌드·클러스터·서비스 매핑

| 환경 | 대상 브랜치 | 기본 workflow | 기본 Kubernetes context |
| --- | --- | --- | --- |
| sandbox | `branch_sandbox` | `sandbox-docker-image.yml` | `billing-sandbox-hn-context`, `billing-sandbox-gs-context` |
| beta | `branch_beta` | `beta-docker-image.yml` | `billing-beta-hn-context`, `billing-beta-gs-context` |

workflow 파일은 **대상 브랜치에서 존재하는지** 검사합니다. 예전 이름의 workflow 기록이 있어도 기본 파일의 workflow ID만 감시합니다. 이름을 바꿨다면 `--workflow`로 지정하세요.

각 context에서 `<환경>-<프로젝트>-*` Application을 모두 찾아 추적합니다. `rbac`처럼 workload가 없는 앱도 동기화·건강 상태를 표시하되, 전체 대상 중 실제 workload가 최소 하나는 있어야 합니다. 시작 시 발견한 workload는 일시적으로 Argo 상태 목록에서 빠져도 계속 확인합니다. 앱이 삭제되거나 권한·API 조회에 실패하면 완료로 간주하지 않습니다. 시작 후 새로 생성된 Application은 이번 실행 대상에 추가하지 않습니다.

현재 세 프로젝트의 workflow에서 사용하는 `<환경>-<Git short SHA>` 이미지 태그 규칙을 사용합니다. 프로젝트 이름 또는 `<프로젝트>-`로 시작하는 컨테이너 이미지가 모두 해당 머지 SHA를 가리켜야 합니다. APM 등 다른 이미지 이름의 sidecar는 이 검사에서 제외합니다. 이미지 이름/태그 규칙을 변경하면 `src/kube.rs`의 매핑도 수정해야 합니다.

Rollout은 observed generation, replica 수, `Healthy`, `Completed`, stable/current Pod hash를 확인합니다. Deployment, StatefulSet, DaemonSet, Job도 지원합니다. CronJob은 새 템플릿만으로 실행 성공을 증명할 수 없으므로 자동 성공 처리하지 않고 제한 시간까지 상태를 표시합니다. 별도 파드 HTTP 점검이나 컨테이너 레지스트리 digest 검증은 수행하지 않습니다.

## Argo CD 조회

로그인된 Argo CD 계정이나 관리자 비밀정보를 가져오는 대신, 기존 Kubernetes 인증으로 `argocd --core`가 가능한지 확인합니다. 권한 `0600`의 임시 kubeconfig에 namespace를 설정하고 별도 임시 Argo config를 사용합니다. 기존 설정은 변경하지 않고 종료 시 임시 파일을 삭제합니다.

core 모드가 없거나 지원되지 않으면 `kubectl get applications.argoproj.io`와 실제 workload 조회로 상태를 표시합니다. core 모드가 되더라도 실제 workload 준비 여부는 kubectl로 확인합니다. 정책 접근 거부는 다른 경로로 재시도하지 않고 종료합니다. sync, refresh, rollout promote 같은 클러스터 변경 명령은 실행하지 않습니다.

## 옵션과 화면

```sh
penguin deploy sandbox --dry-run
penguin deploy beta --timeout 2400 --poll-interval 5
penguin deploy sandbox --context billing-sandbox-hn-context
penguin deploy sandbox --app sandbox-evian-web --app sandbox-evian-util
penguin deploy sandbox --workflow sandbox-docker-image.yml --remote origin --plain
penguin deploy --help
```

기본은 HN/GS의 모든 role을 추적합니다. `--context` 또는 `--app`을 명시하면 그 대상으로 좁힙니다. `--timeout`은 빌드와 배포 각각에 적용됩니다(기본 30분). 개별 외부 명령에는 별도 제한 시간이 있습니다. `↑`/`↓`로 상태 표를 스크롤하고 `q`/`Esc`/`Ctrl-C`로 취소합니다. 애니메이션은 약 12fps이고 API 조회는 기본 5초 간격이라 서로 독립적으로 작동합니다. `penguin demo`로 실제 변경 없이 전체 화면을 볼 수 있습니다.

## 검증과 확장

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
python3 tests/integration.py
python3 tests/tui.py
python3 tests/install.py
```

통합 테스트는 로컬 bare Git 저장소에서 실제 merge/push를 수행하고 `gh`, `kubectl`, `argocd`만 fixture로 대체합니다. 실제 서비스에 배포하지 않습니다. 세 프로젝트×두 환경, 충돌, push 거부, 인증·클러스터 오류, 빌드 실패, 오래된 Healthy 이미지, dry-run, 브랜치 제한, 취소 시 worktree 정리를 검사합니다.

PTY 테스트는 실제 전체 화면 애니메이션, `q` 취소, 작은 터미널, 종료 후 화면·입력 모드 복구를 검사합니다.

명령 추가는 `src/main.rs`의 `Commands`, 진행 화면은 `src/ui.rs`, 배포 orchestration은 `src/deploy.rs`, Git·Actions·Kubernetes 처리는 각각 분리된 모듈에서 확장할 수 있습니다.

참고: [Argo CD core](https://argo-cd.readthedocs.io/en/stable/operator-manual/core/), [Ratatui rendering](https://ratatui.rs/concepts/rendering/).
