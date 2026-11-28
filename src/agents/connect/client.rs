//! OpenCode V2's authentication API. The CLI discovers and pairs with the
//! same service as ACP; secrets travel only in HTTP bodies, never argv/files.
use std::{
    io::Read,
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::acp::Launch;

#[derive(Clone, Deserialize)]
pub struct Integration {
    pub id: String,
    pub name: String,
    pub methods: Vec<Value>,
    pub connections: Vec<Value>,
}

#[derive(Clone, Deserialize)]
pub struct Model {
    pub id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
    #[serde(rename = "providerID")]
    pub provider_id: String,
    pub name: String,
    pub enabled: bool,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
}

#[derive(Clone)]
pub struct Client {
    http: ureq::Agent,
    base: url::Url,
    authorization: String,
    directory: String,
}

impl Client {
    pub fn connect(launch: Launch) -> Result<Self, String> {
        let info = cli(&launch, "get", "/api/info")?;
        let base = info["urls"]
            .as_array()
            .and_then(|urls| urls.iter().filter_map(Value::as_str).find_map(|s| local_url(s).ok()))
            .ok_or("OpenCode didn't advertise a local HTTP endpoint")?;
        let http: ureq::Agent =
            ureq::Agent::config_builder().http_status_as_error(false).max_redirects(0).proxy(None).timeout_global(Some(Duration::from_secs(30))).build().into();
        let pair = cli(&launch, "post", "/api/pair")?;
        let code = pair["code"].as_str().ok_or("OpenCode didn't return a pairing code")?;
        let mut url = base.clone();
        url.path_segments_mut().map_err(|_| "Invalid OpenCode URL")?.extend(["auth", "connect", code]);
        let response = http.get(url.as_str()).header("accept", "application/json").call().map_err(|_| "Couldn't pair with OpenCode")?;
        let session = response_json(response)?;
        let token = session["token"].as_str().ok_or("OpenCode didn't return a pairing token")?;
        use base64::Engine as _;
        let authorization = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("opencode:{token}")));
        Ok(Self { http, base, authorization, directory: launch.cwd.to_string_lossy().into_owned() })
    }

    pub fn request(&self, method: &str, path: &str, body: Value) -> Result<Value, String> {
        let mut url = self.base.clone();
        url.set_path(path);
        url.query_pairs_mut().append_pair("location[directory]", &self.directory);
        let response = match method {
            "GET" => self.http.get(url.as_str()).header("authorization", &self.authorization).call(),
            "DELETE" => self.http.delete(url.as_str()).header("authorization", &self.authorization).call(),
            "PATCH" => {
                self.http.patch(url.as_str()).header("authorization", &self.authorization).header("content-type", "application/json").send(body.to_string())
            }
            _ => self.http.post(url.as_str()).header("authorization", &self.authorization).header("content-type", "application/json").send(body.to_string()),
        }
        .map_err(|_| "Couldn't reach OpenCode (connection failed or timed out)")?;
        response_json(response)
    }

    pub fn integrations(&self) -> Result<Vec<Integration>, String> {
        serde_json::from_value(self.catalog("/api/integration")?).map_err(|_| "Unexpected integration response; OpenCode V2 is required".into())
    }

    /// Location creation can return before plugins publish their catalogs.
    /// Resolve it first and tolerate briefly empty snapshots, rather than
    /// permanently presenting the first (not yet initialized) response.
    fn catalog(&self, path: &str) -> Result<Value, String> {
        self.request("GET", "/api/location", Value::Null)?;
        let started = Instant::now();
        loop {
            let mut response = self.request("GET", path, Value::Null)?;
            let data = response.get_mut("data").filter(|data| data.is_array()).ok_or("OpenCode returned an unexpected catalog response")?;
            if !data.as_array().unwrap().is_empty() || started.elapsed() >= Duration::from_secs(5) {
                return Ok(data.take());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    pub fn models(&self, integration: Option<&str>) -> Result<Vec<Model>, String> {
        let mut models: Vec<Model> = serde_json::from_value(self.catalog("/api/model")?).map_err(|_| "Unexpected OpenCode model response")?;
        models.retain(|m| m.enabled && m.kind.as_deref().is_none_or(|k| k == "chat"));
        if let Some(integration) = integration {
            let providers = self.request("GET", "/api/provider", Value::Null)?;
            let ids: Vec<&str> = providers["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| p["integrationID"].as_str().or(p["id"].as_str()) == Some(integration))
                .filter_map(|p| p["id"].as_str())
                .collect();
            models.retain(|m| ids.contains(&m.provider_id.as_str()));
        }
        models.sort_by_key(|m| (m.provider_id.clone(), m.name.to_lowercase()));
        Ok(models)
    }
}

/// One path segment, including custom provider IDs containing slashes.
pub fn segment(id: &str) -> String {
    percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn local_url(s: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(s).map_err(|_| "Invalid OpenCode URL")?;
    if url.scheme() != "http"
        || !matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
            && !matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback())
            && url.host_str() != Some("localhost")
    {
        return Err("Native provider connections currently require a local OpenCode service".into());
    }
    Ok(url)
}

fn response_json(response: ureq::http::Response<ureq::Body>) -> Result<Value, String> {
    let status = response.status().as_u16();
    // Never echo arbitrary server errors: authentication errors can include
    // submitted values, authorization codes or tokens.
    if !(200..300).contains(&status) {
        return Err(format!("OpenCode refused the request (HTTP {status}). Check the details and try again."));
    }
    if status == 204 {
        return Ok(Value::Null);
    }
    let text = response.into_body().with_config().limit(16 * 1024 * 1024).read_to_string().map_err(|_| "Couldn't read OpenCode's response")?;
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|_| "OpenCode returned an unexpected response".into())
}

fn cli(launch: &Launch, method: &str, path: &str) -> Result<Value, String> {
    // Do not accidentally pair with a different server from the ACP process.
    let mut globals = Vec::new();
    let mut args = launch.args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "acp" | "--print-logs" => {}
            "--server" | "--log-level" => {
                let value = args.next().ok_or("Missing OpenCode option value")?;
                if arg == "--server" {
                    local_url(value)?;
                }
                globals.push(arg.clone());
                globals.push(value.clone());
            }
            _ => return Err("This OpenCode launcher isn't supported by native /connect (use a local V2 service)".into()),
        }
    }
    let mut command = crate::process::command(&launch.program);
    command
        .current_dir(&launch.cwd)
        .envs(launch.env.iter().cloned())
        .args(globals)
        .args(["api", method, path])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn().map_err(|_| "Couldn't start the OpenCode CLI")?;
    let stdout = child.stdout.take().ok_or("Couldn't read the OpenCode CLI")?;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .name("opencode connect".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            let read = stdout.take(1024 * 1024 + 1).read_to_end(&mut bytes);
            let _ = send.send((read, bytes));
        })
        .is_err()
    {
        crate::process::kill_tree(&mut child);
        return Err("Couldn't read the OpenCode CLI".into());
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err("OpenCode discovery failed. Check that OpenCode V2 is installed and its service is available.".into()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                crate::process::kill_tree(&mut child);
                return Err("OpenCode discovery timed out or stopped".into());
            }
        }
    }
    let (read, bytes) = receive.recv_timeout(deadline.saturating_duration_since(Instant::now())).map_err(|_| "OpenCode discovery timed out")?;
    read.map_err(|_| "Couldn't read OpenCode discovery")?;
    serde_json::from_slice(&bytes).map_err(|_| "Unexpected OpenCode discovery response".into())
}

/// Cancels even if the modal was closed while the begin request was in flight.
pub struct Attempt {
    pub client: Arc<Client>,
    pub path: String,
    pub details: Value,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let (client, path) = (self.client.clone(), self.path.clone());
        let _ = std::thread::Builder::new().name("opencode cancel login".into()).spawn(move || {
            let _ = client.request("DELETE", &path, json!(null));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn mock(status: u16, reply: &'static str, inspect: impl FnOnce(String) + Send + 'static) -> Client {
        let mut inspect = Some(inspect);
        mock_sequence(vec![(status, reply)], move |_, request| inspect.take().unwrap()(request))
    }

    fn mock_sequence(replies: Vec<(u16, &'static str)>, mut inspect: impl FnMut(usize, String) + Send + 'static) -> Client {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = url::Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        std::thread::spawn(move || {
            for (i, (status, reply)) in replies.into_iter().enumerate() {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut bytes = Vec::new();
                loop {
                    let mut buf = [0; 4096];
                    let n = stream.read(&mut buf).unwrap();
                    assert_ne!(n, 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&bytes[..end]);
                        let len: usize = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().unwrap())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                inspect(i, String::from_utf8(bytes).unwrap());
                write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });
        Client {
            http: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .max_redirects(0)
                .proxy(None)
                .timeout_global(Some(Duration::from_secs(5)))
                .build()
                .into(),
            base,
            authorization: "Basic test-pairing-token".into(),
            directory: "/project with spaces".into(),
        }
    }

    #[test]
    fn cold_provider_catalog_is_not_mistaken_for_an_empty_search_result() {
        let client = mock_sequence(
            vec![(200, "{}"), (200, r#"{"data":[]}"#), (200, r#"{"data":[{"id":"openai","name":"OpenAI","methods":[{"type":"key"}],"connections":[]}]}"#)],
            |i, request| {
                assert!(request.starts_with(if i == 0 { "GET /api/location?" } else { "GET /api/integration?" }));
            },
        );
        let providers = client.integrations().unwrap();
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].id, "openai");
    }

    #[test]
    fn cold_model_catalog_waits_for_publication_too() {
        let client = mock_sequence(
            vec![
                (200, "{}"),
                (200, r#"{"data":[]}"#),
                (200, r#"{"data":[{"id":"provider/model","modelID":"model","providerID":"provider","name":"Model","enabled":true,"type":"chat"}]}"#),
            ],
            |i, request| {
                assert!(request.starts_with(if i == 0 { "GET /api/location?" } else { "GET /api/model?" }));
            },
        );
        assert_eq!(client.models(None).unwrap().len(), 1);
    }

    #[test]
    fn key_is_in_the_body_and_requests_use_the_project_location() {
        let client = mock(204, "", |request| {
            let (head, body) = request.split_once("\r\n\r\n").unwrap();
            assert!(head.starts_with("POST /api/integration/openai/connect/key?location"));
            assert!(head.contains("%2Fproject+with+spaces"));
            assert!(!head.contains("secret-test-key"));
            assert_eq!(serde_json::from_str::<Value>(body).unwrap()["key"], "secret-test-key");
        });
        assert_eq!(client.request("POST", "/api/integration/openai/connect/key", json!({"key": "secret-test-key"})).unwrap(), Value::Null);
    }

    #[test]
    fn errors_never_echo_authentication_values() {
        let client = mock(400, r#"{"message":"invalid secret-test-key"}"#, |_| {});
        let error = client.request("POST", "/api/integration/openai/connect/key", json!({"key": "secret-test-key"})).unwrap_err();
        assert!(error.contains("400"));
        assert!(!error.contains("secret-test-key"));
    }

    #[test]
    fn abandoning_an_oauth_attempt_cancels_it_on_the_server() {
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let client = Arc::new(mock(204, "", move |request| {
            assert!(request.starts_with("DELETE /api/integration/openai/connect/oauth/attempt?"));
            send.send(()).unwrap();
        }));
        drop(Attempt { client, path: "/api/integration/openai/connect/oauth/attempt".into(), details: json!({}) });
        receive.recv_timeout(Duration::from_secs(5)).expect("abandoned attempt wasn't cancelled");
    }

    #[test]
    #[ignore = "read-only smoke test against the installed local OpenCode V2 service"]
    fn native_provider_api_smoke() {
        let program = crate::lsp::servers::which("opencode").unwrap();
        let client = Client::connect(Launch { program, args: vec!["acp".into()], env: Vec::new(), cwd: std::env::current_dir().unwrap() }).unwrap();
        assert!(!client.integrations().unwrap().is_empty());
        client.models(None).unwrap();
    }

    #[test]
    #[ignore = "read-only cold-start smoke test against the installed local OpenCode V2 service"]
    fn native_provider_api_cold_start_smoke() {
        let directory =
            std::env::temp_dir().join(format!("kuana-connect-cold-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&directory).unwrap();
        let result = (|| -> Result<(), String> {
            let program = crate::lsp::servers::which("opencode").ok_or("OpenCode isn't installed")?;
            let client = Client::connect(Launch { program, args: vec!["acp".into()], env: Vec::new(), cwd: directory.clone() })?;
            let providers = client.integrations()?;
            assert!(!providers.is_empty(), "a fresh location must not leave /connect empty");
            println!("Cold-start integration catalog: {} providers", providers.len());
            Ok(())
        })();
        std::fs::remove_dir(&directory).unwrap();
        result.unwrap();
    }

    #[test]
    fn pairing_stays_on_loopback() {
        assert!(local_url("http://127.0.0.1:1234").is_ok());
        assert!(local_url("http://[::1]:1234").is_ok());
        for url in ["https://example.com", "http://10.0.0.2", "file:///tmp/socket"] {
            assert!(local_url(url).is_err());
        }
    }

    #[test]
    fn ids_are_single_path_segments() {
        assert_eq!(segment("custom/a?b#c"), "custom%2Fa%3Fb%23c");
    }
}
