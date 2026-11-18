# penguin

Rust로 만든 개발 유틸리티 CLI입니다. `ratatui` 전체 화면에서 Git → GitHub Actions → Argo CD 배포 과정을 실시간으로 표시합니다. 터미널이 아닌 출력이나 `--plain`에서는 ANSI 제어 문자 없이 텍스트로 출력합니다.

```sh
cd /path/to/penguin  # 소스 저장소 경로
./install.sh
penguin demo
penguin k8s memory

# 프로젝트 저장소 안에서 실행
cd ~/git/evian
penguin doctor sandbox
penguin deploy sandbox
penguin deploy beta
```

`doctor`와 `deploy --dry-run`은 인증, workflow 존재 여부, 두 클러스터의 앱·workload 조회 권한을 검사합니다. 원격 브랜치를 변경하거나 sync를 실행하지 않습니다. 로컬 저장소에는 배포 중복 방지용 `.git/penguin-deploy-<환경>.lock` 파일이 생기며 OS 파일 잠금은 종료 시 해제됩니다.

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

기본적으로 선택한 Java 컨테이너의 PID namespace를 대상으로 ephemeral JDK 컨테이너를 추가합니다. `jvm_info`의 major 버전으로 이미지를 선택하며 기본 경로는 billing-manifests의 인증 도메인과 공개 이미지 proxy group을 조합한 `repo-secure.kakaocorp.com/docker-proxy-group/azul/zulu-openjdk:{major}-latest`입니다. Zulu 25.0.1 앱에는 같은 업데이트의 `25.0.1-25.30` 태그를 사용합니다. 앱 Pod의 기존 imagePullSecrets를 그대로 사용하며 Secret은 수정하지 않습니다. 이미지가 다르면 `--debug-image <호환-JDK-이미지>`로 지정할 수 있습니다. `--no-debug-container`는 기존 앱 컨테이너 exec만 사용합니다.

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

메모리 지표는 `namespace`/`pod`, `kubernetes_namespace`/`kubernetes_pod_name`(또는 `kubernetes_pod`), `k8s_namespace_name`/`k8s_pod_name` 라벨 조합을 지원합니다. 여러 `billing_cluster`의 같은 이름 Pod가 섞이면 분석을 중단합니다. 다른 라벨 구성이거나 Pod 식별 라벨이 없는 수집 방식은 지원하지 않습니다.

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

각 임계값은 위 CLI 옵션으로 변경할 수 있습니다 (`0 < warning < critical <= 100`). 임계값 이상이면 해당 상태로 판정합니다. 앱은 **가장 나쁜 컨테이너 상태**를 사용하므로 다른 컨테이너의 큰 limit이나 여러 replica의 합계에 문제가 가려지지 않습니다. 앱의 현재/평균 합계와 컨테이너별 WS·RSS·캐시·limit, 수집된 JVM heap/non-heap/direct 지표는 상세 창에 표시합니다. 선언한 request를 실제 CPU·메모리 사용량으로 간주하지 않습니다.

CPU 현재값은 `irate`로 계산한 최근 두 scrape 사이의 사용 코어 수이고, 5분 평균은 `rate(...[5m])`입니다. 메모리 평균은 `avg_over_time(...[5m])`이며, 5분 창에 존재하는 가용 샘플을 평균하므로 시작한 지 5분이 안 된 컨테이너는 더 짧은 관측 구간일 수 있습니다. 현재값의 순간적인 초과만으로 경고하지 않습니다. 노드가 `Ready!=True`이거나 `MemoryPressure`/`DiskPressure`/`PIDPressure=True`를 보고하는 경우에는 해당 명시적 상태를 즉시 위험으로 표시합니다.

노드 CPU는 kubelet → cAdvisor root → node exporter 순서로 수집된 지표를 찾습니다. 노드 메모리는 node exporter의 `MemTotal - MemAvailable` → kubelet working set → cAdvisor root working set 순서로 찾습니다. node exporter가 없더라도 cAdvisor root 지표가 수집되면 점검할 수 있습니다. 선택한 원천·물리 capacity·allocatable을 상세 창에 표시합니다. node exporter의 회수 가능 메모리 반영값과 working set은 정의가 다르므로 원천을 함께 확인하세요. node exporter CPU는 idle을 제외한 시간으로 계산합니다.

90초 넘게 갱신되지 않은 샘플, 지표 미수집, 매핑 불가, limit/용량 미설정은 **미확인**이며 정상으로 세지 않습니다. 데이터가 없는 값을 0으로 채우지 않고, 부분 수집 합계임을 표시합니다. 조회 실패 시 이전 화면을 유지하되 현재 건강성을 확인할 수 없다는 오류와 마지막 조회 경과 시간을 표시합니다. 서로 다른 `billing_cluster`/`cluster`의 지표가 섞인 Prometheus는 분석을 중단합니다.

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

`--dump` 없이 실행했어도 memory 상세 화면과 health 화면에서 `d`로 기록을 시작·중지할 수 있습니다. memory의 기존 추가 진단 키는 **대문자 `D`**로 변경했습니다. 설정이 없는 `--dump` 첫 실행은 저장소 설정을 먼저 안내합니다. TUI에서 설정 없이 `d`를 누르면 `penguin dump config` 안내가 나오므로 설정 후 다시 시작하세요. 다른 앱·클러스터로 이동하면 기존 기록을 마무리하고 새 대상을 별도 dump로 기록합니다. 기록을 켜 둔 상태에서는 다음 대상 선택 후 자동으로 이어서 새 기록을 만듭니다.

설정은 `~/.penguin/config.json`에 저장하며 파일 권한은 `0600`입니다. 파일 저장은 `~/.penguin/dump/<dump-id>/data.csv`와 `meta.json`을 사용합니다. SQLite 기본 경로는 `~/.penguin/dump.sqlite3`이며 설정에서 변경할 수 있습니다. MySQL은 host/port/database/user/password와 TLS mode, 선택적으로 CA 파일을 입력받습니다. 기존 database에 `penguin_dump_sessions`, `penguin_dump_batches`, `penguin_memory_samples_v3` 테이블을 생성할 권한이 필요합니다. SQLite에는 `sqlite3`, MySQL에는 MySQL 8 계열 `mysql` CLI가 PATH에 있어야 합니다.

MySQL 비밀번호는 입력 중 표시하지 않고, `0600` config 파일에 저장합니다. DB 명령에는 비밀번호 대신 권한 제한된 임시 client 설정 파일을 사용하고 종료 시 제거합니다. 기존 DB profile은 과거 기록을 export할 수 있도록 config에 유지합니다. 연결 정보를 변경한 저장소의 과거 기록은 해당 profile 정보를 직접 갱신해야 할 수 있습니다. DB 모드에서도 로컬 `~/.penguin/catalog/`에 기록 ID·대상·행 수 등 목록용 metadata를 보관하므로 저장소가 잠시 오프라인이어도 목록은 볼 수 있습니다. export에는 해당 DB 연결이 필요합니다. 새 memory 기록(v3)은 `penguin_memory_samples_v3`의 실제 숫자 컬럼과 native JSON으로 저장합니다. context·Prometheus처럼 세션 동안 고정된 정보는 session metadata에 한 번 저장합니다. 기존 v2는 `penguin_memory_samples`, health와 기존 v1 기록은 수집 블록 JSON 방식을 유지합니다. CSV export는 기록 버전에 맞는 컬럼 구조를 사용합니다.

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

테스트나 별도 설정 공간에는 `PENGUIN_CONFIG_DIR` 환경변수로 `~/.penguin`을 대체할 수 있습니다. 기존 네트워크·프록시 설정은 변경하지 않습니다.

## 배포 동작

1. 현재 저장소의 브랜치가 `feature/*`인지 확인하고 HEAD 커밋을 고정합니다. 커밋된 HEAD만 배포하며, 스테이징·미커밋 변경과 미추적 파일은 배포에 포함하지 않고 그대로 보존합니다.
2. GitHub workflow와 HN/GS 클러스터의 앱·실제 workload 조회 권한을 먼저 확인합니다.
3. 최신 원격 `branch_sandbox` 또는 `branch_beta`를 fetch합니다. 저장소·환경별 파일 잠금으로 같은 환경의 중복 배포를 막습니다. sandbox와 beta는 서로 다른 터미널에서 동시에 배포할 수 있으며, 같은 저장소의 다른 worktree에서도 동일 환경의 잠금을 공유합니다.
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
python3 tests/memory.py
python3 tests/health.py
python3 tests/dump.py
python3 tests/install.py
```

통합 테스트는 로컬 bare Git 저장소에서 실제 merge/push를 수행하고 `gh`, `kubectl`, `argocd`만 fixture로 대체합니다. 실제 서비스에 배포하지 않습니다. 세 프로젝트×두 환경, 충돌, push 거부, 인증·클러스터 오류, 빌드 실패, 오래된 Healthy 이미지, dry-run, 브랜치 제한, 취소 시 worktree 정리를 검사합니다.

PTY 테스트는 실제 전체 화면 애니메이션, `q` 취소, 작은 터미널, 종료 후 화면·입력 모드 복구를 검사합니다.

명령 추가는 `src/main.rs`의 `Commands`, 진행 화면은 `src/ui.rs`, 배포 orchestration은 `src/deploy.rs`, Git·Actions·Kubernetes 처리는 각각 분리된 모듈에서 확장할 수 있습니다.

참고: [Argo CD core](https://argo-cd.readthedocs.io/en/stable/operator-manual/core/), [Ratatui rendering](https://ratatui.rs/concepts/rendering/).
