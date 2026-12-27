/// HTTP RPC client for vtorrent-cli.
///
/// Makes blocking HTTP requests to the vtorrent-daemon RPC API.
use anyhow::{Context, Result};
use serde_json::Value;

/// A blocking HTTP client for the vTorrent RPC API.
pub struct RpcClient {
    base_url: String,
    api_key: Option<String>,
    client: reqwest::blocking::Client,
}

impl RpcClient {
    /// Create a new RPC client pointing at the given base URL.
    ///
    /// `api_key` is sent as the `X-API-Key` header on every request; the
    /// daemon rejects wallet/staking/DEX/claim/broadcast calls without it
    /// when `--rpc-api-key` is configured. Read from the
    /// `VTORRENT_RPC_API_KEY` environment variable by the CLI entry point.
    pub fn new(base_url: String, api_key: Option<String>) -> Self {
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("failed to build HTTP client");
        Self {
            base_url,
            api_key,
            client,
        }
    }

    fn auth(&self) -> Option<(&'static str, String)> {
        self.api_key.as_ref().map(|k| ("X-API-Key", k.clone()))
    }

    /// Make a GET request and return the JSON response.
    pub fn get(&self, path: &str) -> Result<Value> {
        let url = format!("{}{}", self.base_url, path);
        let mut request = self.client.get(&url);
        if let Some((name, value)) = self.auth() {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .with_context(|| format!("Failed to connect to RPC server at {}", self.base_url))?;

        let status = response.status();
        let body: Value = response
            .json()
            .with_context(|| "Failed to parse JSON response")?;

        if !status.is_success() {
            let err = body["error"]
                .as_str()
                .unwrap_or("unknown error")
                .to_string();
            return Err(anyhow::anyhow!("RPC error ({}): {}", status, err));
        }

        Ok(body)
    }

    /// Make a GET request and return the raw text response.
    pub fn get_text(&self, path: &str) -> Result<String> {
        let url = format!("{}{}", self.base_url, path);
        let mut request = self.client.get(&url);
        if let Some((name, value)) = self.auth() {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .with_context(|| format!("Failed to connect to RPC server at {}", self.base_url))?;

        let status = response.status();
        if !status.is_success() {
            return Err(anyhow::anyhow!("RPC error ({})", status));
        }

        let text = response
            .text()
            .with_context(|| "Failed to read response body")?;
        Ok(text)
    }

    /// Make a POST request with a JSON body and return the JSON response.
    pub fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let url = format!("{}{}", self.base_url, path);
        let mut request = self.client.post(&url).json(body);
        if path == "/api/v1/admin/rescan" {
            request = request.timeout(std::time::Duration::from_secs(3600));
        }
        if let Some((name, value)) = self.auth() {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .with_context(|| format!("Failed to connect to RPC server at {}", self.base_url))?;

        let status = response.status();
        let resp_body: Value = response
            .json()
            .with_context(|| "Failed to parse JSON response")?;

        // Any non-2xx is an error. In particular 403 must NOT be treated as
        // success: the daemon returns it for WalletLocked/Forbidden, so
        // swallowing it made `send`/`dex`/`staking` report success for
        // operations the server rejected.
        if !status.is_success() {
            let err = resp_body["message"]
                .as_str()
                .or_else(|| resp_body["error"].as_str())
                .unwrap_or("unknown error")
                .to_string();
            return Err(anyhow::anyhow!("RPC error ({}): {}", status, err));
        }

        Ok(resp_body)
    }

    /// Make a DELETE request and return the JSON response.
    pub fn delete(&self, path: &str) -> Result<Value> {
        let url = format!("{}{}", self.base_url, path);
        let mut request = self.client.delete(&url);
        if let Some((name, value)) = self.auth() {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .with_context(|| format!("Failed to connect to RPC server at {}", self.base_url))?;

        let status = response.status();
        if !status.is_success() {
            return Err(anyhow::anyhow!("RPC error ({})", status));
        }

        let body: Value = response
            .json()
            .unwrap_or(serde_json::json!({"success": true}));
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_client_creation() {
        let client = RpcClient::new("http://127.0.0.1:22525".to_string(), None);
        assert!(client.base_url.contains("22525"));
        assert!(client.api_key.is_none());
    }

    #[test]
    fn test_client_with_api_key() {
        let client = RpcClient::new(
            "http://127.0.0.1:22525".to_string(),
            Some("secret-key".to_string()),
        );
        let (name, value) = client.auth().expect("api key must be set");
        assert_eq!(name, "X-API-Key");
        assert_eq!(value, "secret-key");
    }

    #[test]
    fn test_client_without_api_key_has_no_auth() {
        let client = RpcClient::new("http://127.0.0.1:22525".to_string(), None);
        assert!(client.auth().is_none());
    }

    #[test]
    fn test_client_connection_refused() {
        // Port 19999 should not be running
        let client = RpcClient::new("http://127.0.0.1:19999".to_string(), None);
        let result = client.get("/api/v1/info");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("Failed to connect")
                || err.contains("Connection refused")
                || err.contains("error")
        );
    }
}
