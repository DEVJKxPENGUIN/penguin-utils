# penguin

GitHub Actions와 Argo CD로 배포를 추적하고, Kubernetes의 메모리와 클러스터 상태를 터미널에서 확인하는 CLI입니다. 진단 결과는 시계열로 기록하고 CSV로 내보낼 수 있습니다.

| 명령 | 용도 |
| --- | --- |
| `penguin demo` | 실제 접속 없이 배포 진행 화면을 미리 보기 |
| `penguin doctor <phase>` | GitHub 인증, workflow, Kubernetes·Argo CD 조회 권한 점검 |
| `penguin deploy <phase>` | 현재 커밋을 배포 브랜치에 머지·푸시하고 Actions와 Argo CD 추적 |
| `penguin deploy <phase> --watch` | 이미 푸시한 커밋의 빌드와 배포 상태 조회 |
| `penguin k8s memory` | 앱의 Pod·컨테이너 메모리, JVM, NMT와 매핑 RSS 분석 |
| `penguin k8s health` | 클러스터 전체 앱 메모리와 노드 CPU·메모리 점검 |
| `penguin dump config` | 시계열 기록을 저장할 파일·SQLite·MySQL 설정 |
| `penguin dump` | 기록 목록 조회와 CSV 내보내기 |
| `penguin dump export <dump-id>` | 특정 기록을 현재 디렉터리에 CSV로 내보내기 |

[설치](#설치) · [설정 파일](#설정-파일) · [배포](#배포) · [메모리 분석](#kubernetes-메모리-분석) · [클러스터 건강성](#kubernetes-클러스터-건강성) · [시계열 dump](#시계열-dump-기록과-csv-export) · [문제 해결](#문제-해결)

## 설치

소스 저장소에서 다음 명령을 실행합니다. 빌드에는 Rust와 Cargo가 필요합니다.

```sh
cargo --version
./install.sh
penguin --version
penguin demo
```

`./install.sh`는 release 바이너리를 빌드하고 `/usr/local/bin/penguin`에 `target/release/penguin`을 가리키는 심볼릭 링크를 만듭니다. 링크 설치에 권한이 필요할 때만 `sudo`를 사용합니다. 업데이트할 때는 같은 소스 저장소에서 `./install.sh`를 다시 실행하세요. 저장소를 이동하면 새 경로에서 다시 설치해야 합니다.

| 설치 옵션 | 동작 |
| --- | --- |
| `--bin-dir "$HOME/.local/bin"` | 링크를 지정한 절대 경로에 설치합니다. 셸의 `PATH`에 그 디렉터리를 추가하세요. |
| `--skip-build` | 이미 빌드된 실행 파일에 링크를 만듭니다. |
| `--help` | 설치 옵션을 확인합니다. |

기능별 준비 사항은 다음과 같습니다.

| 기능 | 필요한 도구와 권한 |
| --- | --- |
| 데모 | `penguin` 실행 파일 |
| 배포와 사전 점검 | `git`, `gh`, `kubectl`, 대상 프로젝트의 Git clone, GitHub Actions 조회 권한, 대상 클러스터의 Argo CD 앱·workload 조회 권한. `argocd`는 선택 사항입니다. |
| 머지·푸시 | 배포 도구와 조회 권한에 더해 Git 작성자·커미터 설정, 대상 브랜치 푸시 권한. 저장소의 Git hook과 서명 설정이 적용됩니다. |
| Kubernetes memory·health | 대화형 터미널, `kubectl`, 대상 kubeconfig context, Prometheus Service 조회·proxy 권한. 각 기능의 추가 권한은 해당 절에서 확인할 수 있습니다. |
| Dump | 파일 저장은 로컬 쓰기 권한, SQLite는 `sqlite3`, MySQL은 MySQL 8 계열 `mysql`과 DB 접속 권한이 필요합니다. |

GitHub 인증은 실제 Actions를 조회할 호스트에서 설정합니다. 예를 들어 GitHub.com은 `gh auth login --hostname github.com`을 사용합니다. Kubernetes 인증과 context 목록은 기존 kubeconfig를 사용합니다. `penguin --help`와 `penguin deploy --help`에서 설치된 바이너리의 명령과 옵션을 확인할 수 있습니다.

## 설정 파일

`settings.json`은 배포 phase와 이름 규칙, GitHub 호스트 매핑, Prometheus 클러스터 라벨, JVM 진단 이미지를 설정합니다. 명령을 실행할 때 다음 순서로 파일 하나를 선택합니다.

1. `--config <파일>`을 지정하면 그 파일을 읽습니다.
2. `PENGUIN_CONFIG_DIR`이 설정되어 있으면 그 디렉터리의 `settings.json`을 읽습니다.
3. 기본 경로는 `~/.penguin/settings.json`입니다.

`--config`로 지정한 파일은 그 실행에서 전체 설정으로 사용합니다. 배포와 `doctor`에는 대상 phase가 필요합니다. `k8s memory`와 `k8s health`는 파일이 없는 경우 기본값으로 실행합니다. 데모는 내장 예시를 사용합니다. Dump 저장소 설정은 `penguin dump config`로 관리하며, 같은 기본 디렉터리의 `config.json`에 저장합니다. 별도 dump 저장소나 기록 디렉터리를 선택할 때는 `PENGUIN_CONFIG_DIR`을 사용합니다.

### settings.json 예제

아래는 `staging`에서 머지·푸시하고 `production`에서 이미 푸시된 배포를 감시하는 예제입니다. `kubectl config get-contexts -o name`으로 확인한 실제 context 이름으로 바꿔 저장하세요. `github` 블록은 호스트 매핑 예시이며, GitHub.com을 그대로 쓰면 생략할 수 있습니다.

```json
{
  "github": {
    "git_base_url": "https://git.example.com",
    "remote_host_aliases": ["github.example.com"]
  },
  "rules": {
    "workflow": "{phase}-docker-image.yml",
    "argocd-apps": ["{phase}-{project}", "{phase}-{project}-*"],
    "image-names": ["{project}", "{project}-*"],
    "image-tag": "{phase}-{short-sha}"
  },
  "phases": [
    {
      "phase": "staging",
      "git-target-branch": "deploy/staging",
      "git-source-branch": "feature/*",
      "clusters": [
        {"dc": "east", "kubectl-context": "staging-east"},
        {"dc": "west", "kubectl-context": "staging-west"}
      ]
    },
    {
      "phase": "production",
      "clusters": [
        {"dc": "east", "kubectl-context": "production-east"}
      ]
    }
  ],
  "prometheus": {
    "extra_cluster_labels": ["site_cluster"]
  },
  "jvm_debug": {
    "image": "azul/zulu-openjdk:{major}-latest"
  }
}
```

### GitHub 호스트

| 키 | 기본값 | 적용 방식 |
| --- | --- | --- |
| `github.git_base_url` | Git remote 설정 사용 | 매핑 대상 remote의 Git 전송에 사용할 HTTP(S) 호스트 주소입니다. 이 주소의 호스트를 Actions를 조회하는 `gh api` 호스트로도 사용합니다. URL에는 호스트까지만 적습니다. |
| `github.remote_host_aliases` | 빈 배열 | `git_base_url`과 같은 서비스를 가리키는 remote 호스트 목록입니다. 호스트 이름만 적으며, 별칭을 지정할 때는 `git_base_url`도 필요합니다. |

위 예시에서 `git@github.example.com:team/web.git`의 Git 전송 주소는 `https://git.example.com/team/web.git`이고, 인증은 `gh auth login --hostname git.example.com`으로 준비합니다. 별칭과 일치하지 않는 다른 호스트는 각자의 remote와 인증을 사용합니다. Fetch URL과 push URL은 같은 저장소를 가리켜야 합니다.

### Phase와 클러스터

| 키 | 필수 여부 | 적용 방식 |
| --- | --- | --- |
| `phases[].phase` | 필수 | 명령에서 쓰는 고유한 phase 이름입니다. 영문자, 숫자, `-`, `_`, `.`을 사용할 수 있습니다. |
| `phases[].git-target-branch` | 선택 | 머지 배포 대상 또는 감시할 원격 브랜치입니다. 생략한 phase는 원격 기본 브랜치(예: `main` 또는 `master`)를 감시합니다. |
| `phases[].git-source-branch` | 선택 | 머지·푸시를 허용하는 **현재 로컬 브랜치** 패턴입니다. `feature/*`처럼 `*`를 쓰거나 브랜치 이름을 정확히 적을 수 있습니다. 이 값을 지정할 때는 `git-target-branch`도 필요합니다. |
| `phases[].argocd-app` | 선택 | 조회할 Argo CD Application의 정확한 이름입니다. 생략하면 `rules.argocd-apps`에 맞는 앱을 찾습니다. |
| `phases[].clusters` | 필수 배열 | 한 phase를 감시할 kubeconfig context 목록입니다. 매번 CLI에서 context를 줄 경우 빈 배열과 `--context`를 함께 사용할 수 있습니다. |
| `phases[].clusters[].kubectl-context` | 필수 | kubeconfig에 등록된 context 이름입니다. 같은 phase에서 각 context는 한 번씩 지정합니다. |
| `phases[].clusters[].dc` | 선택 | 진행 화면에 표시할 이름입니다. 생략하면 context 이름을 표시합니다. |

브랜치 두 항목을 함께 설정하면 `penguin deploy <phase>`로 머지·푸시할 수 있습니다. 두 항목 중 대상 브랜치만 있으면 지정한 브랜치를 감시하고, 둘 다 생략하면 기본 브랜치를 감시합니다. 같은 phase 이름으로 서로 다른 배포 방식이나 앱 이름을 쓰는 레포는 `--config`로 파일을 선택합니다. 배포 브랜치로 머지하는 레포와 `main`에 직접 푸시하는 레포가 각각 그 예입니다.

### Workflow, 앱, 이미지 규칙

| 키 | 기본값 | 적용 방식 |
| --- | --- | --- |
| `rules.workflow` | `{phase}-docker-image.yml` | 대상 레포의 `.github/workflows/` 아래에서 감시할 파일 이름입니다. `.yml`과 `.yaml`을 지원합니다. |
| `rules.argocd-apps` | `["{phase}-{project}", "{phase}-{project}-*"]` | 각 context에서 자동 탐색할 Argo CD 앱 이름 패턴입니다. |
| `rules.image-names` | `["{project}", "{project}-*"]` | workload에서 검사할 컨테이너 이미지의 마지막 이름 부분입니다. 예를 들어 `registry.example.com/team/web-api:staging-a1b2c3d`에서는 `web-api`를 비교합니다. |
| `rules.image-tag` | `{phase}-{short-sha}` | 대상 커밋이 배포됐는지 확인하는 이미지 태그 규칙입니다. `{short-sha}`를 한 번 넣어야 하며 실제 태그는 최소 7자리의 16진수 SHA 접두사와 일치해야 합니다. |

`{phase}`는 선택한 phase, `{project}`의 기본값은 Git remote의 레포 이름입니다. 앱·이미지 패턴의 `*`는 임의의 문자열과 일치합니다. 예를 들어 `web`의 `staging`을 실행하면 `staging-docker-image.yml`을 조회하고 `staging-web` 및 `staging-web-*` 앱에서 `web` 또는 `web-*` 이미지의 태그를 확인합니다.

레포 이름이 `utility-server`이고 앱과 이미지가 `prod-utility`·`utility`라면 해당 레포 설정의 `prod` 항목에 `"argocd-app": "prod-utility"`를 추가합니다. 지정한 앱을 정확히 조회하고, 기본 `{phase}-{project}` 규칙에서 얻은 `utility`를 이미지 검사에 사용합니다. Workflow 파일 이름의 `{project}`는 Git 레포 이름인 `utility-server`를 사용합니다.

### Prometheus와 JVM 진단

| 키 | 기본값 | 적용 방식 |
| --- | --- | --- |
| `prometheus.extra_cluster_labels` | 빈 배열 | 내장 `cluster` 라벨과 함께 확인할 Prometheus 라벨 이름입니다. 예를 들어 `["site_cluster"]`를 추가하면 메모리 분석의 클러스터 혼입 검사, health 집계·검사, 새 dump의 라벨 기록에 반영됩니다. |
| `jvm_debug.image` | `azul/zulu-openjdk:{major}-latest` | JVM 진단용 임시 컨테이너 이미지입니다. `{major}`가 있으면 `jvm_info`의 Java major 버전(17 이상)으로 치환합니다. 특정 이미지를 고정할 때는 완전한 이미지와 태그를 적습니다. |

Zulu 버전에 맞추기 위한 내장 예외가 있습니다. `jvm_info`의 버전이 `25.0.1`로 시작하면 이미지 템플릿의 `{major}-latest`를 `25.0.1-25.30`으로 치환합니다. 한 번의 실행에서 다른 이미지를 사용하려면 `penguin k8s memory --debug-image <이미지:태그>`를 사용합니다.

### 명령줄 옵션과 설정의 우선순위

`deploy`에서 `--workflow`, `--context`, `--app`을 지정하면 해당 실행에서 설정값을 덮어씁니다. `--context`와 `--app`은 여러 번 지정할 수 있습니다. `--watch --branch`는 phase의 대상 브랜치 선택을 덮어쓰고, `--watch --sha`는 감시할 전체 SHA를 선택합니다. `--watch --image-project`는 이름 규칙에 사용할 프로젝트 이름을 지정하고, `--argo-namespace`의 기본값은 `argocd`입니다.

## 배포

대상 앱의 Git 저장소에서 실행합니다. 예제의 `staging`과 `production`은 설정 파일에 정의한 phase 이름입니다.

| 실행 방식 | 사용 시점 | 수행 작업 |
| --- | --- | --- |
| `penguin doctor staging` | 첫 배포 전이나 인증·context를 바꿨을 때 | GitHub workflow와 대상 앱·workload 조회 사전 점검 |
| `penguin deploy staging --dry-run` | 실제 배포에 쓸 앱·context 옵션까지 점검할 때 | 지정한 옵션으로 같은 사전 점검 |
| `penguin deploy staging` | 현재 커밋을 배포 브랜치에 올릴 때 | 머지·푸시 후 해당 커밋의 Actions와 롤아웃 추적 |
| `penguin deploy production --watch` | 직접 푸시했거나 기존 감시 화면에 다시 연결할 때 | Actions와 Argo CD 상태 조회 |

### 머지·푸시 과정

1. 현재 저장소의 브랜치가 `git-source-branch` 패턴과 일치하는지 확인하고 HEAD 커밋을 고정합니다. 커밋된 HEAD만 배포하며, 스테이징·미커밋 변경과 미추적 파일은 배포에 포함하지 않고 그대로 보존합니다.
2. GitHub workflow와 대상 클러스터의 앱·실제 workload 조회 권한을 먼저 확인합니다.
3. 설정의 `git-target-branch`를 fetch합니다. 같은 원격 저장소와 대상 브랜치의 파일 잠금을 worktree 간에 공유합니다.
4. 임시 detached worktree에서 고정한 피쳐 커밋을 `--no-ff`로 머지합니다. 원래 작업 디렉터리와 브랜치는 유지합니다.
5. 충돌 시 파일명을 표시하고 push 없이 종료합니다. 성공·실패·Ctrl-C 모두 임시 worktree를 제거합니다. 이미 포함된 피쳐는 새 빌드 없이 종료합니다.
6. `HEAD:refs/heads/<대상 브랜치>`를 일반 push하고 원격 SHA를 검증합니다. force push나 충돌 자동 해결, 동시 변경에 대한 자동 재머지는 하지 않습니다.
7. workflow ID, 브랜치, `push` 이벤트, **정확한 머지 SHA**가 일치하는 Actions 실행만 추적합니다. job과 실행 중 step을 화면에 표시합니다. 빌드 실패 시 배포 감시는 시작하지 않습니다.
8. Argo CD 자동 동기화를 기다립니다. 앱의 `Synced`/`Healthy`와 함께 **해당 소스 커밋의 이미지**와 실제 workload 준비 상태를 확인합니다.

push 뒤 빌드 실패, 배포 실패, 시간 초과 또는 취소가 발생해도 이미 push된 커밋은 유지됩니다. SHA와 Actions 링크는 종료 후 터미널에도 남깁니다. push 중 연결이 끊기면 성공 여부가 불명확할 수 있으므로 로그의 SHA와 원격 브랜치를 확인하세요. 프로세스를 강제 종료하거나 머신이 종료되면 정리 코드가 실행될 수 없습니다. 이 경우 `git worktree list`로 남은 `penguin-deploy-*` worktree를 확인해 정리하세요.

### 이미 푸시한 배포 보기

```sh
penguin deploy staging --watch
penguin deploy production --watch
# 현재 HEAD를 이미 push한 경우 그 커밋을 지정
penguin deploy production --watch --sha "$(git rev-parse HEAD)"
penguin deploy production --watch --branch master --context production-east
```

`--watch`는 Actions, Argo CD, workload 상태를 조회합니다. `git-target-branch`가 설정된 경우 같은 클론에서 마지막으로 Penguin이 푸시한 SHA를 우선합니다. 기록이 없으면 선택한 원격 브랜치의 HEAD를 사용합니다. `--branch`와 `--sha`로 추적 대상을 지정할 수 있습니다. 이전 커밋의 Actions 실행 조회는 가능하며 rollout은 현재 workload에 적용된 이미지를 확인합니다.

### 빌드와 롤아웃 판정

머지 배포는 대상 브랜치의 workflow 파일을 확인하고, `--watch`는 감시할 커밋의 파일을 확인합니다. `--workflow`, `--context`, `--app`으로 설정의 각 값을 덮어쓸 수 있습니다. `--watch --image-project`는 이미지 검사에 쓰는 프로젝트 이름을 지정합니다.

선택된 앱에 실제 workload가 최소 하나 있어야 합니다. 조회 중 Argo 상태 목록에서 일시적으로 빠진 workload도 감시합니다.

Rollout은 observed generation, replica 수, `Healthy`, `Completed`, stable/current Pod hash를 확인합니다. Deployment, StatefulSet, DaemonSet, Job도 지원합니다. `--watch`에서는 대상 이미지가 포함된 CronJob은 템플릿 반영 상태만 확인하며 별도 이미지를 쓰는 CronJob은 이미지 검증에서 제외합니다.

### Argo CD 조회 권한

로그인된 Argo CD 계정이나 관리자 비밀정보를 가져오는 대신, 기존 Kubernetes 인증으로 `argocd --core`가 가능한지 확인합니다. 권한 `0600`의 임시 kubeconfig에 namespace를 설정하고 별도 임시 Argo config를 사용합니다. 기존 설정은 변경하지 않고 종료 시 임시 파일을 삭제합니다.

core 모드가 없거나 지원되지 않으면 `kubectl get applications.argoproj.io`와 실제 workload 조회로 상태를 표시합니다. core 모드가 되더라도 실제 workload 준비 여부는 kubectl로 확인합니다. 정책 접근 거부는 다른 경로로 재시도하지 않고 종료합니다. sync, refresh, rollout promote 같은 클러스터 변경 명령은 실행하지 않습니다.

### 배포 옵션과 조작키

| 옵션 | 용도 |
| --- | --- |
| `--dry-run` | 원격 변경 없이 사전 점검합니다. |
| `--watch` | 이미 푸시한 커밋을 조회합니다. `--dry-run`과는 각각 실행합니다. |
| `--sha <전체 SHA>` | `--watch`에서 조회할 커밋의 40자리 전체 SHA를 지정합니다. |
| `--branch <브랜치>` | `--watch`에서 조회할 원격 브랜치를 지정합니다. |
| `--remote <이름>` | 로컬 Git remote 이름을 지정합니다. 기본값은 `origin`입니다. `doctor`에서도 쓸 수 있습니다. |
| `--workflow <파일명>` | 조회할 GitHub Actions workflow 파일 이름을 지정합니다. |
| `--context <이름>` | 대상 kubeconfig context를 지정합니다. 여러 개면 옵션을 반복합니다. |
| `--app <이름>` | Argo CD 앱의 정확한 이름을 지정합니다. 여러 개면 옵션을 반복합니다. |
| `--argo-namespace <이름>` | Argo CD Application namespace를 지정합니다. 기본값은 `argocd`입니다. |
| `--image-project <이름>` | `--watch`에서 이름 규칙의 프로젝트 이름을 지정합니다. |
| `--timeout <초>` | Actions와 롤아웃에 각각 적용할 대기 시간입니다. 기본값은 각각 1,800초입니다. |
| `--poll-interval <초>` | 상태 조회 간격입니다. 기본값은 5초입니다. |
| `--plain` | 전체 화면 대신 일반 텍스트로 출력합니다. 터미널이 아닌 출력에서도 자동으로 사용합니다. |

`↑`/ `↓`로 상태 표를 스크롤하고 `q`, `Esc`, `Ctrl-C`로 취소합니다. 이미 푸시된 커밋은 서버에 남으므로 `deploy <phase> --watch`로 다시 확인할 수 있습니다.

## Kubernetes 메모리 분석

```sh
penguin k8s memory
```

저장소 밖에서도 실행할 수 있는 전체 화면 TUI입니다. 로컬 `kubectl config view`의 **context(클러스터·인증 조합)** → Prometheus → namespace → Deployment/Rollout 순서로 선택합니다. 선택한 context를 모든 명령에 명시하므로 현재 kubeconfig context·namespace는 변경하지 않습니다.

Prometheus는 클러스터 전체 Service에서 이름·라벨이 `prometheus`를 나타내거나 9090 포트/`prometheus` 포트를 제공하는 후보를 찾고, Kubernetes Service proxy를 통한 `vector(1)` 쿼리로 실제 Query API를 검증합니다. 확인된 서비스가 하나면 자동 선택하고, 여러 개면 목록을 표시합니다. 발견되지 않거나 API 접근에 실패하면 이유를 표시하며 Prometheus 없는 분석으로 전환하지 않습니다. 사용자 지정 이름·라벨·포트와 별도 경로 prefix만 사용하는 Prometheus는 자동 탐색되지 않을 수 있습니다.

앱 목록에는 **현재 소유 Pod의 메모리 지표가 선택한 Prometheus에 존재하는 Deployment/Rollout만** 나옵니다. cAdvisor 컨테이너 메모리만 수집되는 앱도 대상이며, JVM 등 런타임 지표는 수집되는 항목만 표시합니다. workload UID → ReplicaSet 소유 관계 → Pod를 따라가므로 stable/canary Pod를 함께 확인하며, 같은 라벨의 무관한 Pod는 포함하지 않습니다. 0 replica 앱은 표시하지 않습니다.

앱 선택 후 기본 화면은 **요약**입니다. 위쪽 표에서 모든 Pod·컨테이너의 working set/limit, RSS와 기준 대비 RSS 증감을 비교하고, 아래에서는 선택 대상의 RSS·anonymous 증감, heap 사용/확보, GC live·Direct Buffer, Metaspace·Code Cache, NMT 확보량, 스레드·JVM CPU와 CPU request/limit을 함께 봅니다. NMT committed 증가 상위 영역과 진단 상태·기준 경과 시간도 표시합니다. 미수집은 `—`이며 NMT 확보량을 RSS나 누수량으로 간주하지 않습니다.

`1` 요약, `2` NMT 영역별 표(증가량 순), `3` 매핑 RSS 합계·상위 매핑, `4` 기존 전체 수치로 전환합니다. `Tab`/`Shift-Tab`은 요약·NMT·매핑 보기의 대상 컨테이너를 바꿉니다. 80×24에서 두 컨테이너 요약을 한 화면에 표시하며 작은 터미널은 스크롤로 확인합니다. 화면 보기·대상 선택은 수집 대상이나 dump 항목을 변경하지 않습니다. 원시 진단·긴 주소·JVM flags 등은 전체 보기에서 확인할 수 있습니다.

전체 보기와 진단에는 다음 정보가 포함됩니다.

- Pod·컨테이너별 request/limit, working set/limit 비율, RSS, usage, 파일 캐시, swap, OS 스레드·프로세스, 누적 OOM 지표, 재시작 횟수
- JVM heap/non-heap의 used/committed/max와 pool별 Metaspace·Class Space·Code Cache, direct/mapped buffer, Java 스레드 상태, JVM 인식 CPU, GC 지표
- `kubectl exec`로 읽은 Java PID(비 Java는 PID 1)의 `/proc` 메모리·스레드 통계, smaps_rollup, 해당 cgroup v1/v2의 메모리 통계
- 임시 JDK 컨테이너에서 조회한 실행 중 JVM flags, NMT 영역별 reserved/committed 및 최초 성공 수집 대비 증감, 이름별 스레드 개수
- `/proc/<Java PID>/smaps`의 매핑별 RSS/PSS/Anonymous/Private Dirty/Swap, 종류별 합계와 RSS 상위 매핑. 스택 전문이나 프로세스 환경변수는 출력·저장하지 않습니다.

기본 지표·exec·NMT·매핑 RSS는 조회 완료 후 5초 간격으로 갱신합니다. JVM flags·스레드 목록은 앱 최초 선택 또는 새 컨테이너 발견 시 실행하고 이후 `D`로 다시 조회합니다. 화면은 조회와 별개로 반응하며 종료·이전 화면 이동 시 로컬 kubectl 자식 프로세스를 취소합니다. Prometheus scrape 주기에 따라 화면의 값이 여러 번 같을 수 있습니다. 차트는 화면 진입 후 관측한 전체 컨테이너 working set 합계이며 미수집 컨테이너는 제외됩니다.

### 진단 옵션

| 옵션 | 용도 |
| --- | --- |
| `--dump` | 앱을 선택하는 시점부터 시계열을 기록합니다. |
| `--debug-image <이미지:태그>` | 이 실행의 임시 JDK 이미지를 지정합니다. `{major}` 치환과 기본 이미지는 [JVM 진단 설정](#prometheus와-jvm-진단)을 참고하세요. |
| `--no-debug-container` | 앱 컨테이너에서 지원하는 exec 진단과 Prometheus 조회만 사용합니다. |

기본 Java 진단은 선택한 컨테이너의 PID namespace를 대상으로 ephemeral JDK 컨테이너를 추가합니다. 이미지 pull에는 앱 Pod의 기존 imagePullSecrets를 사용합니다.

임시 컨테이너는 앱 Java 프로세스와 같은 effective UID/GID, `SYS_PTRACE` capability로 실행하며 privileged·hostPID는 사용하지 않습니다. 생성 전 Pod UID·resourceVersion·container ID, 조회 전후 Java PID·프로세스 시작 시각을 확인합니다. 같은 대상은 재사용하고 앱 재시작 시 기준값을 분리합니다. 화면을 나가거나 종료하면 디버그 컨테이너 자신의 stop 파일로 종료를 요청하며, 연결이 끊어져도 마지막 진단 후 약 5분이면 종료합니다. 종료된 ephemeral container 항목은 Kubernetes 특성상 Pod 교체까지 남습니다. 이미지 pull·RBAC 실패는 표시하고 같은 실패 때문에 매 갱신마다 새 컨테이너를 만들지 않습니다.

NMT summary만 켜져 있어도 영역별 총량·증감과 매핑별 RSS를 함께 볼 수 있습니다. NMT 주소 영역과 개별 매핑을 연결하려면 앱 JVM이 `-XX:NativeMemoryTracking=detail`로 시작돼 있어야 합니다. summary에서는 `nmt_detail_unavailable`로 표시하며 임의로 귀속하지 않습니다. detail에서도 한 매핑 전체가 단일 NMT reserved 영역에 포함될 때만 귀속하고, 경계가 겹치면 미식별로 남깁니다. `[heap]`은 OS의 native heap 매핑이며 Java Heap을 뜻하지 않습니다. 이름 기반 매핑 종류와 Anonymous 페이지 속성도 구분합니다. NMT·smaps는 순차 조회라 완전히 동시인 스냅샷은 아니며 수집 시작·종료 시각을 보존합니다.

| 키 | 동작 |
| --- | --- |
| `↑` / `↓`, `j` / `k` | 목록 선택 또는 상세 스크롤 |
| `Enter` | 선택 |
| `1` / `2` / `3` / `4` | 상세 화면의 요약 / NMT / 매핑 RSS / 전체 수치 |
| `Tab` / `Shift-Tab` | 요약·NMT·매핑 보기의 다음 / 이전 컨테이너 |
| `/` | 목록 검색 (`Enter` 검색 종료, `Esc` 검색 해제) |
| `r` | 즉시 다시 조회 (진행 중이면 중복 요청 생략) |
| `D` | 상세 화면에서 NMT·스레드까지 다시 진단 |
| `d` | 시계열 dump 기록 시작·중지 |
| `PgUp` / `PgDn`, `Home` / `End` | 상세 화면 스크롤 |
| `Esc` / `Backspace` | 이전 단계 |
| `q` / `Ctrl-C` | 종료 및 터미널 복구 |

지표가 없으면 `—`로 표시하며 0으로 간주하지 않습니다. 음수인 JVM max는 미정 값으로 표시합니다. 중복 scrape의 동일 pool은 중복 합산하지 않고, Pod cgroup·pause 컨테이너를 앱 컨테이너에 더하지 않습니다. container 라벨 없는 JVM 지표는 Pod 단위로 표시하며 여러 컨테이너 중 임의로 배정하지 않습니다. RSS와 JVM committed 차이는 측정 기준이 다른 값들의 비교이므로 네이티브 메모리 실측값이나 누수 판정으로 해석하지 마세요.

메모리 지표는 `namespace`/`pod`, `kubernetes_namespace`/`kubernetes_pod_name`(또는 `kubernetes_pod`), `k8s_namespace_name`/`k8s_pod_name` 라벨 조합을 지원합니다. 클러스터 라벨 값이 서로 다른 Pod 지표가 섞이면 분석을 중단합니다. 다른 라벨 구성이거나 Pod 식별 라벨이 없는 수집 방식은 지원하지 않습니다.

필요한 Kubernetes 권한은 namespaces·services 전체 목록, 대상 namespace의 deployments·rollouts(설치된 경우)·replicasets·pods 조회, `services/proxy` 조회와 `pods/exec`, 기본 임시 진단에는 `pods/ephemeralcontainers` patch 권한입니다. 클러스터 admission 정책도 해당 securityContext를 허용해야 합니다. 실행에는 `kubectl`, 대화형 터미널이 필요하며 Git/gh/argocd는 사용하지 않습니다. 앱에는 `sh`·`cat`, 진단 이미지에는 JDK의 jcmd·sh·coreutils가 필요합니다. 앱 이미지에 jcmd를 설치하지 않습니다. exec·attach 오류, NMT 비활성, smaps 미수집은 이유를 구분하고 Prometheus 결과는 계속 표시합니다. NMT는 JVM 시작 옵션이 필요하고 외부 네이티브 할당을 모두 추적하지는 않습니다. 도구가 NMT를 활성화하거나 앱을 재시작·재배포하지 않습니다.

기존 kubectl 인증과 네트워크·프록시 설정을 그대로 사용하며 다른 접속 경로로 우회하지 않습니다. 명시적인 정책 접근 거부가 발생하면 추가 조회를 중단합니다.

## Kubernetes 클러스터 건강성

```sh
penguin k8s health
penguin k8s health --app-memory-warning 75 --app-memory-critical 90 \
  --node-cpu-warning 80 --node-cpu-critical 95 \
  --node-memory-warning 80 --node-memory-critical 90
```

context와 Prometheus를 선택하면 **전체 namespace**의 Deployment, Rollout, StatefulSet, DaemonSet, Job과 소유 Pod를 함께 점검합니다. 미수집 앱과 limit 미설정 컨테이너도 목록에 남기며, 0 replica 앱·종료 Job은 현재 자원 소비와 구분해 `참고`로 표시합니다. 독립 Pod도 포함합니다. memory와 같은 Prometheus 자동 탐색과 Kubernetes 인증을 사용하고, 클러스터 전체에 exec를 실행하지 않습니다.

| 판정 대상 | 비율의 분자 / 분모 | 기본 경고 / 위험 |
| --- | --- | --- |
| 앱 메모리 | 컨테이너 working set의 최근 5분 평균 / 해당 컨테이너 memory limit | 80% / 90% |
| 노드 CPU | 노드 실제 사용 코어 수의 최근 5분 평균 / Node capacity CPU | 80% / 90% |
| 노드 메모리 | 노드 실제 사용 메모리의 최근 5분 평균 / Node allocatable memory | 80% / 90% |

임계값은 앱 메모리 `--app-memory-warning`·`--app-memory-critical`, 노드 CPU `--node-cpu-warning`·`--node-cpu-critical`, 노드 메모리 `--node-memory-warning`·`--node-memory-critical`로 바꿉니다. 각 쌍은 `0 < warning < critical <= 100`을 만족해야 합니다. 클러스터·Prometheus를 선택하고 대시보드가 열리면 기록을 시작하려면 `--dump`를 지정합니다. 임계값 이상이면 해당 상태로 판정합니다. 앱은 **가장 나쁜 컨테이너 상태**를 사용하므로 다른 컨테이너의 큰 limit이나 여러 replica의 합계에 문제가 가려지지 않습니다. 앱의 현재/평균 합계와 컨테이너별 WS·RSS·캐시·limit, 수집된 JVM heap/non-heap/direct 지표는 상세 창에 표시합니다. 선언한 request를 실제 CPU·메모리 사용량으로 간주하지 않습니다.

CPU 현재값은 `irate`로 계산한 최근 두 scrape 사이의 사용 코어 수이고, 5분 평균은 `rate(...[5m])`입니다. 메모리 평균은 `avg_over_time(...[5m])`이며, 5분 창에 존재하는 가용 샘플을 평균하므로 시작한 지 5분이 안 된 컨테이너는 더 짧은 관측 구간일 수 있습니다. 현재값의 순간적인 초과만으로 경고하지 않습니다. 노드가 `Ready!=True`이거나 `MemoryPressure`/`DiskPressure`/`PIDPressure=True`를 보고하는 경우에는 해당 명시적 상태를 즉시 위험으로 표시합니다.

노드 CPU는 kubelet → cAdvisor root → node exporter 순서로 수집된 지표를 찾습니다. 노드 메모리는 node exporter의 `MemTotal - MemAvailable` → kubelet working set → cAdvisor root working set 순서로 찾습니다. node exporter가 없더라도 cAdvisor root 지표가 수집되면 점검할 수 있습니다. 선택한 원천·물리 capacity·allocatable을 상세 창에 표시합니다. node exporter의 회수 가능 메모리 반영값과 working set은 정의가 다르므로 원천을 함께 확인하세요. node exporter CPU는 idle을 제외한 시간으로 계산합니다.

90초 넘게 갱신되지 않은 샘플, 지표 미수집, 매핑 불가, limit/용량 미설정은 **미확인**이며 정상으로 세지 않습니다. 데이터가 없는 값을 0으로 채우지 않고, 부분 수집 합계임을 표시합니다. 조회 실패 시 이전 화면을 유지하되 현재 건강성을 확인할 수 없다는 오류와 마지막 조회 경과 시간을 표시합니다. 서로 다른 클러스터의 지표가 섞인 Prometheus는 분석을 중단합니다.

`1` 이상 항목, `2` 전체 노드, `3` 전체 앱, `Tab` 탭 전환, `↑↓` 대상 선택, `/` 검색, `Enter` 상세 스크롤 전환, `PgUp/PgDn` 상세 이동, `r` 즉시 갱신, `Esc` 이전, `q` 종료를 지원합니다. 기본 갱신은 조회 완료 후 5초 간격입니다. 노드·Pod·ReplicaSet과 위 workload의 클러스터 전체 목록 권한, Prometheus Service 조회·proxy 권한이 필요합니다. workload 종류별 조회 실패는 부분 점검으로 표시합니다.

## 시계열 dump 기록과 CSV export

```sh
# 최초 저장소 설정: 파일, SQLite 또는 MySQL 선택
penguin dump config

# 대상을 선택한 순간부터 주기적으로 기록
penguin k8s memory --dump
penguin k8s health --dump

# 저장 기록을 TUI에서 선택하고 Enter로 현재 디렉터리에 CSV export
penguin dump

# ID를 아는 경우 직접 export (현재 디렉터리, 기존 파일 덮어쓰기 없음)
penguin dump export <dump-id>
```

`--dump` 없이 실행했어도 memory 상세 화면과 health 화면에서 `d`로 기록을 시작·중지할 수 있습니다. memory에서는 대문자 `D`로 추가 진단을 실행합니다. 설정이 없는 `--dump` 첫 실행은 저장소 설정을 먼저 안내합니다. TUI에서 설정 없이 `d`를 누르면 `penguin dump config` 안내가 나오므로 설정 후 다시 시작하세요. 다른 앱·클러스터로 이동하면 기존 기록을 마무리하고 새 대상을 별도 dump로 기록합니다. 기록을 켜 둔 상태에서는 다음 대상 선택 후 자동으로 이어서 새 기록을 만듭니다.

### 저장소 선택과 CSV 내보내기

| 저장소 | 경로 또는 준비 사항 |
| --- | --- |
| 파일 | `~/.penguin/dump/<dump-id>/`에 CSV와 메타데이터를 저장합니다. |
| SQLite | 기본 경로는 `~/.penguin/dump.sqlite3`입니다. 설정에서 경로를 선택하며 `sqlite3`가 필요합니다. |
| MySQL | 기존 DB의 host·port·database·user·password와 TLS 모드, 필요 시 CA 파일을 지정합니다. MySQL 8 계열 `mysql` CLI와 테이블 생성·조회·쓰기 권한이 필요합니다. |

설정 마법사는 현재 저장소를 `~/.penguin/config.json`에 저장합니다. `penguin dump`에서 `↑`·`↓` 또는 `j`·`k`로 선택하고, `/`로 ID·context·namespace·workload를 검색하고, `r`로 목록을 갱신합니다. `Enter`를 누르면 현재 디렉터리에 `penguin-<memory 또는 health>-<dump-id>.csv`를 내보냅니다. `q`, `Esc`, `Ctrl-C`로 종료합니다. 자동화에서는 대화형 목록 대신 `penguin dump export <dump-id>`를 실행합니다.

MySQL 비밀번호 입력은 가려지며, `0600` 권한의 dump 설정 파일에 저장됩니다. 사용하는 테이블은 `penguin_dump_sessions`, `penguin_dump_batches`, `penguin_memory_samples_v3`입니다. DB 명령에는 비밀번호 대신 권한 제한된 임시 client 설정 파일을 사용하고 종료 시 제거합니다. 기존 DB profile은 과거 기록을 export할 수 있도록 config에 유지합니다. 연결 정보를 변경한 저장소의 과거 기록은 해당 profile 정보를 직접 갱신해야 할 수 있습니다. DB 모드에서도 로컬 `~/.penguin/catalog/`에 기록 ID·대상·행 수 등 목록용 metadata를 보관하므로 저장소가 잠시 오프라인이어도 목록은 볼 수 있습니다. export에는 해당 DB 연결이 필요합니다. 새 memory 기록(v3)은 `penguin_memory_samples_v3`의 실제 숫자 컬럼과 native JSON으로 저장합니다. context·Prometheus처럼 세션 동안 고정된 정보는 session metadata에 한 번 저장합니다. 기존 v2는 `penguin_memory_samples`, health와 기존 v1 기록은 수집 블록 JSON 방식을 유지합니다. CSV export는 기록 버전에 맞는 컬럼 구조를 사용합니다.

새 memory dump(v3)는 **Tick당 Pod·컨테이너별 한 행**입니다. 같은 수집 주기의 Prometheus 조회와 exec 진단을 합친 뒤 한 번 기록합니다. 기존 v2 컬럼에 `mapping_rss_bytes`, `mapping_anonymous_bytes`, `mapping_file_rss_bytes`, `mapping_rss_delta_bytes`, `nmt_thread_committed_delta_bytes` 등 합계·증감 숫자 컬럼을 추가합니다. `mappings_json`에는 각 매핑의 주소 범위(정밀도를 보존하는 16진수 문자열), 권한, 종류, 파일 basename, RSS/PSS/anonymous/private dirty/swap, 확인된 NMT 영역을 담습니다. 전체 파일 경로는 보존하지 않습니다. 세션 최초 성공 수집을 기준으로 NMT·매핑을 각각 비교하고 `nmt_baseline_at_ms`·`mapping_baseline_at_ms`, Java PID·start ticks를 남깁니다. 미수집·NMT 비활성·detail 미지원은 상태 컬럼과 빈 셀로 구분합니다. JVM pool과 NMT 영역은 각각의 컬럼으로 나누고 중복 scrape는 이중 합산하지 않습니다.

매핑 JSON은 컨테이너당 수천 개 항목이 될 수 있어 dump 용량이 빠르게 늘어납니다. JSON 셀은 Excel의 셀 길이 제한을 넘을 수 있으므로 전체 매핑은 JSON/CSV 파서나 DB로 분석하세요. Python csv는 `csv.field_size_limit(16 * 1024 * 1024)`처럼 큰 필드 허용이 필요할 수 있습니다. 합계 숫자 컬럼은 그대로 스프레드시트에서 비교할 수 있습니다. 기존 v1/v2 dump는 변환하거나 수정하지 않고 기존 형식으로 export합니다.

예를 들어 한 컨테이너의 두 Tick은 다음과 같은 형태입니다(설명용 일부 컬럼).

```csv
captured_at_utc,pod,container,working_set_bytes,heap_used_bytes,metaspace_used_bytes,nmt_thread_committed_bytes
2026-11-16T03:00:00.000Z,web-abc,web,2800000000,500000000,220000000,45000000
2026-11-16T03:00:05.000Z,web-abc,web,2810000000,510000000,220000000,45000000
```

새 memory 기록의 `tick`이 같고 Pod·컨테이너가 다르면 같은 수집 주기의 서로 다른 대상입니다. 전체 refresh 종료 시 기록하므로 exec가 느리면 그 Tick의 기록 확정도 늦어집니다. 도중에 중지하면 확보된 값을 기록하고 `tick_interrupted` 상태를 남깁니다. JVM 지표에 container 라벨이 없을 때 한 컨테이너인 Pod는 `runtime_scope=pod_single_container`로 표시합니다. 여러 컨테이너라 귀속이 불명확하면 JVM 컬럼을 임의로 채우지 않고 `runtime_scope=ambiguous_pod_runtime` 및 별도 JSON으로 보존합니다. 고정 컬럼에 없는 세부 metric과 동적 스레드 그룹은 `extra_metrics_json`에 남습니다.

**health와 이미 저장한 기존 memory dump(v1)의 원본·export 형식은 변경하지 않습니다.** 이들은 기존처럼 시각·대상·metric·value마다 한 행이며, `context + pod + container_id + metric + labels` 기준으로 비교합니다. 메모리 pool은 labels의 `area`·`id`로 구분합니다. 기존 dump를 새 형식으로 자동 변환하거나 수정하지 않습니다.

memory는 heap/non-heap·Direct Buffer 등 Prometheus 숫자와 limit/request, 수집된 `/proc`·cgroup 숫자, NMT reserved/committed, JVM flags, 스레드 그룹 개수를 저장합니다. health는 전체 앱·노드의 원시 지표, 5분 평균, 용량/limit, 판정 및 임계값을 보존합니다. NMT·매핑 RSS는 매 갱신 수집하고 JVM flags·스레드 목록은 최초/추가 진단 시 수집합니다. 새 memory는 원래 진단 시각을 `proc_sample_at_ms`·`jcmd_sample_at_ms`, Prometheus 평가 시각을 `prometheus_evaluation_at_ms`로 구분합니다. 기존 형식은 `sample_at_ms`·`evaluation_at_ms`를 유지합니다. 평가 시각은 실제 scrape 시각과 다를 수 있으며, scrape 시각을 제공하는 `health_*_ts` 지표도 함께 보존합니다.

누락 값은 새 memory의 해당 metric 컬럼(기존 형식은 `value`)을 비워 두며 미정 JVM max(-1)도 정상 용량으로 해석하지 않습니다. 새 형식은 `metric_status_json`에 누락·오류 분류를 기록하고 행 전체의 `status`로 부분 수집 여부를 표시합니다. 기존 형식의 조회/exec 오류는 `collection_error` 행으로 기록합니다. 비밀번호·프로세스 환경변수·스택 전문·원본 전송 오류 문자열은 dump에 저장하지 않습니다. CSV 텍스트 필드의 수식 시작 문자는 스프레드시트에서 실행되지 않도록 보호합니다.

저장은 TUI와 별도 스레드에서 처리하며 종료할 때 남은 기록을 마무리합니다. 저장 오류나 큐 초과 시 기록을 중단하고 표시하며 다른 저장소로 자동 전환하지 않습니다. `penguin dump`의 `open`은 진행 중이거나 비정상 종료로 마무리되지 않은 기록, `partial`은 저장 중 오류가 있었던 기록입니다. 파일 export는 metadata가 가리키는 완전히 저장된 CSV 부분까지만 읽고, DB export는 조회 시작 시점에 확정된 블록까지만 내보냅니다. export 완료 전에는 최종 CSV 이름을 만들지 않습니다. 기록은 자동 삭제하지 않습니다.

테스트나 별도 기록 공간에는 `PENGUIN_CONFIG_DIR`로 설정 및 dump 디렉터리를 지정할 수 있습니다.

## 문제 해결

| 증상 | 확인할 항목 |
| --- | --- |
| `penguin`을 찾을 수 없음 | 링크를 설치한 디렉터리가 `PATH`에 있는지 확인합니다. zsh에서는 `rehash` 후 `type -a penguin`으로 실행 경로를 확인합니다. |
| phase를 찾을 수 없음 | 적용 중인 `settings.json`의 `phases[].phase`와 명령의 이름을 비교합니다. `--config`와 `PENGUIN_CONFIG_DIR` 우선순위도 확인합니다. |
| Actions 인증 또는 조회 실패 | `git remote -v`와 `github` 호스트 매핑을 확인하고, 실제 조회 호스트에서 `gh auth status --hostname <호스트>`를 실행합니다. |
| 해당 커밋의 Actions 실행이 안 보임 | 선택한 브랜치, 전체 SHA, workflow 파일 이름과 GitHub Actions의 `push` 실행을 비교합니다. |
| Argo CD 앱이 안 보임 | `kubectl config get-contexts -o name`으로 context를 확인하고, Application namespace와 `argocd-app` 또는 이름 규칙을 비교합니다. |
| Actions는 성공했지만 배포 완료가 안 됨 | Argo CD의 `Synced`·`Healthy`와 workload에 실제 적용된 이미지 태그 및 replica 상태를 확인합니다. |
| Prometheus가 안 보이거나 클러스터 혼입으로 중단 | Prometheus Service 목록·proxy 권한을 확인하고, 분석 대상 클러스터만 제공하는 Prometheus를 선택합니다. |
| JVM NMT·스레드 진단 실패 | 호환되는 JDK 이미지와 pull 권한, `pods/exec`·`pods/ephemeralcontainers` 권한, JVM의 NMT 설정을 확인합니다. |
| dump를 기록하거나 CSV로 내보낼 수 없음 | `penguin dump config`의 저장소 설정과 쓰기 권한을 확인합니다. DB 기록은 해당 프로필과 DB 연결이 필요합니다. |

## 개발과 문서 유지

모든 변경은 같은 작업에서 이 README에 반영합니다. 사용법·옵션·설정·기본값이 바뀌면 해당 절과 예제를 업데이트하고, 내부 구현이나 테스트가 바뀌면 검증 방법과 관련 동작을 기록합니다. 저장소에서 작업할 때는 [AGENTS.md](AGENTS.md)의 같은 기준을 따릅니다.

### 검증

```sh
cargo fmt --check
cargo clippy --locked --bin penguin -- -D warnings
cargo test --locked
cargo build --locked
python3 tests/integration.py
python3 tests/tui.py
python3 tests/memory.py
python3 tests/native.py
python3 tests/health.py
python3 tests/dump.py
python3 tests/install.py
```

통합 테스트는 로컬 bare Git 저장소에서 실제 merge/push를 수행하고 `gh`, `kubectl`, `argocd`만 fixture로 대체합니다. 실제 서비스에 배포하지 않습니다. 세 프로젝트×두 환경, 충돌, push 거부, 인증·클러스터 오류, 빌드 실패, 오래된 Healthy 이미지, dry-run, 브랜치 제한, 취소 시 worktree 정리를 검사합니다.

PTY 테스트는 실제 전체 화면 애니메이션, `q` 취소, 작은 터미널, 종료 후 화면·입력 모드 복구를 검사합니다.

명령 추가는 `src/main.rs`의 `Commands`, 진행 화면은 `src/ui.rs`, 배포 orchestration은 `src/deploy.rs`, Git·Actions·Kubernetes 처리는 각각 분리된 모듈에서 확장할 수 있습니다.

참고: [Argo CD core](https://argo-cd.readthedocs.io/en/stable/operator-manual/core/), [Ratatui rendering](https://ratatui.rs/concepts/rendering/).
