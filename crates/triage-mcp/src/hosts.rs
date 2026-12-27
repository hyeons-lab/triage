use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use triaged::ipc::{REMOTE_RPC_PATH, WireRpcClient, WireRpcTransport};

const DEFAULT_CLIENT_ID: &str = "triage-mcp";
const BASE_RPC_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteHostConfig {
    pub url: String,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub token_env: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteHostSummary {
    pub name: String,
    pub url: String,
    pub client_id: String,
    pub has_token: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct HostsFile {
    #[serde(default)]
    hosts: BTreeMap<String, RemoteHostConfig>,
}

#[derive(Debug)]
struct DropSafeRuntime(Option<tokio::runtime::Runtime>);

impl DropSafeRuntime {
    fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.0
            .as_ref()
            .expect("runtime present while active")
            .block_on(future)
    }
}

impl Drop for DropSafeRuntime {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take() {
            if tokio::runtime::Handle::try_current().is_ok() {
                rt.shutdown_background();
            } else {
                drop(rt);
            }
        }
    }
}

#[derive(Debug, Clone)]
struct SharedHttpClient {
    client: reqwest::Client,
    runtime: Arc<DropSafeRuntime>,
}

/// Reusable Tokio runtime and HTTP client pool shared across remote host calls.
#[derive(Debug, Clone, Default)]
pub struct HttpRpcPool {
    inner: Arc<std::sync::Mutex<Option<SharedHttpClient>>>,
}

impl HttpRpcPool {
    fn shared(&self) -> Result<SharedHttpClient> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(shared) = guard.as_ref() {
            return Ok(shared.clone());
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .context("creating async HTTP runtime for remote Triage RPC")?;
        let client = reqwest::Client::builder()
            .build()
            .context("initializing HTTP client for remote Triage RPC")?;
        let shared = SharedHttpClient {
            client,
            runtime: Arc::new(DropSafeRuntime(Some(runtime))),
        };
        *guard = Some(shared.clone());
        Ok(shared)
    }
}

#[derive(Debug, Clone, Default)]
pub struct HostRegistry {
    hosts: BTreeMap<String, RemoteHostConfig>,
    http_pool: HttpRpcPool,
}

pub fn default_hosts_path() -> Option<PathBuf> {
    if let Ok(override_path) = std::env::var("TRIAGE_HOSTS_PATH") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("triage").join("hosts.toml"));
        }
    }
    let home = std::env::var("HOME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::env::var("USERPROFILE")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("triage")
            .join("hosts.toml"),
    )
}

impl HostRegistry {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("reading hosts config {}", path.display()));
            }
        };
        Self::parse(&raw).with_context(|| format!("parsing hosts config {}", path.display()))
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let file: HostsFile = toml::from_str(raw)?;
        for (name, host) in &file.hosts {
            if name.trim().is_empty() {
                bail!("host name cannot be blank");
            }
            let url = host.url.trim();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                bail!("host {name} url must start with http:// or https://");
            }
        }
        Ok(Self {
            hosts: file.hosts,
            http_pool: HttpRpcPool::default(),
        })
    }

    pub fn summaries(&self) -> Vec<RemoteHostSummary> {
        self.hosts
            .iter()
            .map(|(name, config)| RemoteHostSummary {
                name: name.clone(),
                url: sanitize_display_url(&config.url),
                client_id: resolved_client_id(config),
                has_token: resolve_token(config).is_some(),
                description: config.description.clone(),
            })
            .collect()
    }

    pub fn get(&self, name: &str) -> Option<&RemoteHostConfig> {
        self.hosts.get(name)
    }

    pub fn with_http_pool(mut self, pool: HttpRpcPool) -> Self {
        self.http_pool = pool;
        self
    }

    pub fn connect(&self, name: &str) -> Result<WireRpcClient<HttpRpcTransport>> {
        let config = self
            .get(name)
            .ok_or_else(|| anyhow!("unknown Triage host {name:?}"))?;
        let transport = HttpRpcTransport::with_pool(config, &self.http_pool)?;
        Ok(WireRpcClient::new(transport))
    }
}

fn resolved_client_id(config: &RemoteHostConfig) -> String {
    config
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_CLIENT_ID)
        .to_string()
}

fn resolve_token(config: &RemoteHostConfig) -> Option<String> {
    if let Some(env_name) = config
        .token_env
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        && let Ok(env_val) = std::env::var(env_name)
    {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    config
        .token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn sanitize_display_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(mut parsed) = reqwest::Url::parse(trimmed) {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.set_fragment(None);
        return parsed.as_str().trim_end_matches('/').to_string();
    }
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let stripped = if let Some((scheme, rest)) = without_query.split_once("://") {
        if let Some((userinfo, host_part)) = rest.split_once('@')
            && !userinfo.contains('/')
        {
            format!("{scheme}://{host_part}")
        } else {
            without_query.to_string()
        }
    } else {
        without_query.to_string()
    };
    stripped.trim_end_matches('/').to_string()
}

#[derive(Clone)]
pub struct HttpRpcTransport {
    rpc_url: String,
    display_rpc_url: String,
    client_id: String,
    token: Option<String>,
    client: reqwest::Client,
    runtime: Arc<DropSafeRuntime>,
}

impl HttpRpcTransport {
    pub fn with_pool(config: &RemoteHostConfig, pool: &HttpRpcPool) -> Result<Self> {
        let base = config.url.trim().trim_end_matches('/');
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            bail!("remote host URL must use http:// or https://");
        }
        let clean_base = sanitize_display_url(base);
        let shared = pool.shared()?;
        Ok(Self {
            rpc_url: format!("{base}{REMOTE_RPC_PATH}"),
            display_rpc_url: format!("{clean_base}{REMOTE_RPC_PATH}"),
            client_id: resolved_client_id(config),
            token: resolve_token(config),
            client: shared.client,
            runtime: shared.runtime,
        })
    }
}

impl WireRpcTransport for HttpRpcTransport {
    fn round_trip_json(&self, request_json: &[u8], extra_timeout: Duration) -> Result<Vec<u8>> {
        let timeout = BASE_RPC_TIMEOUT.saturating_add(extra_timeout);
        let url = self.rpc_url.clone();
        let display_url = self.display_rpc_url.clone();
        let body = request_json.to_vec();
        let client_id = self.client_id.clone();
        let token = self.token.clone();
        let client = self.client.clone();

        self.runtime.block_on(async move {
            let mut req = client
                .post(&url)
                .timeout(timeout)
                .header(CONTENT_TYPE, "application/json")
                .header("x-triage-client-id", client_id);
            if let Some(token) = token {
                req = req.header(AUTHORIZATION, format!("Bearer {token}"));
            }
            let response = req
                .body(body)
                .send()
                .await
                .map_err(reqwest::Error::without_url)
                .with_context(|| format!("sending remote RPC request to {display_url}"))?;
            let status = response.status();
            let bytes = response
                .bytes()
                .await
                .map_err(reqwest::Error::without_url)
                .with_context(|| format!("reading remote RPC response from {display_url}"))?;
            if !status.is_success() {
                if let Ok(err_json) = serde_json::from_slice::<serde_json::Value>(&bytes)
                    && let Some(msg) = err_json
                        .get("error")
                        .and_then(|err| err.get("message"))
                        .and_then(|msg| msg.as_str())
                {
                    bail!("remote host RPC error ({status}): {msg}");
                }
                bail!(
                    "remote host RPC error ({status}): {}",
                    String::from_utf8_lossy(&bytes)
                );
            }
            Ok(bytes.to_vec())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_registry_and_shared_pool_reuse_runtime_and_http_client() {
        let toml = r#"
            [hosts.gpu]
            url = "http://127.0.0.1:9999/"
        "#;
        let registry = HostRegistry::parse(toml).unwrap();
        let cfg = registry.get("gpu").unwrap();

        let first = HttpRpcTransport::with_pool(cfg, &registry.http_pool).unwrap();
        let second = HttpRpcTransport::with_pool(cfg, &registry.http_pool).unwrap();
        assert!(Arc::ptr_eq(&first.runtime, &second.runtime));

        let shared_pool = HttpRpcPool::default();
        let reloaded = HostRegistry::parse(toml).unwrap();
        let a = HttpRpcTransport::with_pool(reloaded.get("gpu").unwrap(), &shared_pool).unwrap();
        let b = HttpRpcTransport::with_pool(registry.get("gpu").unwrap(), &shared_pool).unwrap();
        assert!(Arc::ptr_eq(&a.runtime, &b.runtime));
    }

    #[test]
    fn summaries_and_transport_strip_userinfo_query_and_fragment_and_drop_safely_in_tokio() {
        let toml = r#"
            [hosts.secret]
            url = "https://user:s3cr3t@example.com:8443/?token=abc#frag"
        "#;
        let registry = HostRegistry::parse(toml).unwrap();
        let summaries = registry.summaries();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].url, "https://example.com:8443");

        let cfg = registry.get("secret").unwrap();
        let transport = HttpRpcTransport::with_pool(cfg, &registry.http_pool).unwrap();
        assert_eq!(transport.display_rpc_url, "https://example.com:8443/rpc");

        // Trigger a transport error against an unused loopback port with credentials in the URL
        // and confirm the full error chain never leaks userinfo or query/fragment tokens.
        let bad_toml = r#"
            [hosts.secret_err]
            url = "http://user:s3cr3t@127.0.0.1:1/?token=abc#frag"
        "#;
        let bad_registry = HostRegistry::parse(bad_toml).unwrap();
        let bad_cfg = bad_registry.get("secret_err").unwrap();
        let bad_transport = HttpRpcTransport::with_pool(bad_cfg, &bad_registry.http_pool).unwrap();
        let err = bad_transport
            .round_trip_json(b"{}", Duration::ZERO)
            .expect_err("closed port must fail");
        let rendered = format!("{err:#}");
        assert!(rendered.contains("http://127.0.0.1:1/rpc"), "{rendered}");
        assert!(!rendered.contains("s3cr3t"), "{rendered}");
        assert!(!rendered.contains("token=abc"), "{rendered}");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            drop(transport);
            drop(registry);
        });
    }
}
