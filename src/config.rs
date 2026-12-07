use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::{
    collections::HashSet,
    fs::File,
    io::{BufReader, ErrorKind},
    path::{Path, PathBuf},
};
use url::Url;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub github: Github,
    pub rules: Rules,
    pub phases: Vec<Phase>,
    pub prometheus: Prometheus,
    pub jvm_debug: JvmDebug,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Github {
    pub git_base_url: Option<Url>,
    pub remote_host_aliases: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Phase {
    pub phase: String,
    pub git_target_branch: Option<String>,
    pub git_source_branch: Option<String>,
    pub argocd_app: Option<String>,
    pub clusters: Vec<Cluster>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Cluster {
    pub dc: Option<String>,
    pub kubectl_context: String,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Rules {
    pub workflow: String,
    pub argocd_apps: Vec<String>,
    pub image_names: Vec<String>,
    pub image_tag: String,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            workflow: "{phase}-docker-image.yml".into(),
            argocd_apps: vec!["{phase}-{project}".into(), "{phase}-{project}-*".into()],
            image_names: vec!["{project}".into(), "{project}-*".into()],
            image_tag: "{phase}-{short-sha}".into(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Prometheus {
    extra_cluster_labels: Vec<String>,
}

impl Prometheus {
    pub fn cluster_labels(self) -> Vec<String> {
        let mut labels = vec!["cluster".into()];
        for label in self.extra_cluster_labels {
            if !labels.contains(&label) {
                labels.push(label);
            }
        }
        labels
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JvmDebug {
    pub image: Option<String>,
}

pub fn config_dir() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("PENGUIN_CONFIG_DIR") {
        return Ok(std::env::current_dir()?.join(path));
    }
    Ok(
        PathBuf::from(std::env::var_os("HOME").context("HOME을 찾을 수 없습니다")?)
            .join(".penguin"),
    )
}

impl Settings {
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        let path = match explicit {
            Some(path) => path.to_path_buf(),
            None => config_dir()?.join("settings.json"),
        };
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if explicit.is_none() && error.kind() == ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("{} 열기 실패", path.display()))
            }
        };
        let settings: Self = serde_json::from_reader(BufReader::new(file))
            .with_context(|| format!("{} JSON 읽기 실패", path.display()))?;
        settings
            .validate()
            .with_context(|| format!("{} 설정 오류", path.display()))?;
        Ok(settings)
    }

    pub fn phase(&self, name: &str) -> Result<&Phase> {
        self.phases
            .iter()
            .find(|phase| phase.phase == name)
            .with_context(|| {
                let names = self
                    .phases
                    .iter()
                    .map(|phase| phase.phase.as_str())
                    .collect::<Vec<_>>();
                if names.is_empty() {
                    "settings.json에 phases를 설정하세요 (--config로 파일 지정 가능)".into()
                } else {
                    format!(
                        "설정에 phase {name}이 없습니다 · 사용 가능: {}",
                        names.join(", ")
                    )
                }
            })
    }

    fn validate(&self) -> Result<()> {
        if let Some(url) = &self.github.git_base_url {
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.path() != "/"
                || url.port().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                bail!("github.git_base_url에는 HTTP(S) 호스트 주소만 지정하세요");
            }
        } else if !self.github.remote_host_aliases.is_empty() {
            bail!("github.remote_host_aliases에는 git_base_url이 필요합니다");
        }
        for host in &self.github.remote_host_aliases {
            if !url::Host::parse(host)
                .is_ok_and(|parsed| parsed.to_string().eq_ignore_ascii_case(host))
            {
                bail!("github.remote_host_aliases에 올바른 호스트 이름을 지정하세요");
            }
        }
        let mut names = HashSet::new();
        for phase in &self.phases {
            if !identifier(&phase.phase) || !names.insert(&phase.phase) {
                bail!("잘못되었거나 중복된 phase 이름 {}", phase.phase);
            }
            if phase.git_source_branch.as_ref().is_some_and(|pattern| {
                pattern.is_empty() || pattern.chars().any(char::is_whitespace)
            }) || (phase.git_source_branch.is_some() && phase.git_target_branch.is_none())
            {
                bail!(
                    "{}의 git-source-branch에는 패턴과 git-target-branch가 필요합니다",
                    phase.phase
                );
            }
            if phase
                .argocd_app
                .as_ref()
                .is_some_and(|app| !identifier(app))
            {
                bail!(
                    "{}의 argocd-app에는 정확한 앱 이름을 지정하세요",
                    phase.phase
                );
            }
            let mut contexts = HashSet::new();
            for cluster in &phase.clusters {
                if cluster.kubectl_context.trim().is_empty()
                    || !contexts.insert(&cluster.kubectl_context)
                    || cluster.dc.as_ref().is_some_and(|dc| dc.trim().is_empty())
                {
                    bail!("{}에 잘못되었거나 중복된 클러스터가 있습니다", phase.phase);
                }
            }
        }
        let valid = |pattern: &str, allow_sha| {
            let rendered = render(pattern, "phase", "project");
            let rendered = if allow_sha {
                rendered.replace("{short-sha}", "sha")
            } else {
                rendered
            };
            !rendered.is_empty()
                && !rendered.contains(['{', '}'])
                && !rendered.chars().any(char::is_whitespace)
        };
        if !valid(&self.rules.workflow, false)
            || self.rules.argocd_apps.is_empty()
            || self.rules.image_names.is_empty()
            || self
                .rules
                .argocd_apps
                .iter()
                .chain(&self.rules.image_names)
                .any(|pattern| !valid(pattern, false))
            || !valid(&self.rules.image_tag, true)
            || self.rules.image_tag.matches("{short-sha}").count() != 1
        {
            bail!("rules에 올바른 이름 규칙을 지정하세요 · image-tag에는 {{short-sha}}가 한 번 필요합니다");
        }
        for label in &self.prometheus.extra_cluster_labels {
            let mut bytes = label.bytes();
            if !bytes
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                bail!("prometheus.extra_cluster_labels에 올바른 Prometheus 라벨 이름을 지정하세요");
            }
        }
        if self
            .jvm_debug
            .image
            .as_ref()
            .is_some_and(|image| image.trim().is_empty())
        {
            bail!("jvm_debug.image에 이미지 이름을 지정하세요");
        }
        Ok(())
    }
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

pub fn render(template: &str, phase: &str, project: &str) -> String {
    template
        .replace("{phase}", phase)
        .replace("{project}", project)
}

pub fn matches_pattern(pattern: &str, value: &str) -> bool {
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == value;
    };
    let Some((middle, suffix)) = rest.rsplit_once('*') else {
        return value
            .strip_prefix(prefix)
            .is_some_and(|value| value.ends_with(rest));
    };
    let Some(mut value) = value
        .strip_prefix(prefix)
        .and_then(|value| value.strip_suffix(suffix))
    else {
        return false;
    };
    for part in middle.split('*') {
        let Some(index) = value.find(part) else {
            return false;
        };
        value = &value[index + part.len()..];
    }
    true
}

impl Rules {
    pub fn project_from_app<'a>(&self, phase: &str, app: &'a str) -> Option<&'a str> {
        self.argocd_apps
            .iter()
            .filter(|pattern| !pattern.contains('*'))
            .find_map(|pattern| {
                let pattern = pattern.replace("{phase}", phase);
                let (prefix, suffix) = pattern.split_once("{project}")?;
                let project = app.strip_prefix(prefix)?.strip_suffix(suffix)?;
                identifier(project).then_some(project)
            })
    }
}
