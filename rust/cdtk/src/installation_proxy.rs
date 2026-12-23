//! com.apple.mobile.installation_proxy (RSD shim) client.

use crate::error::{Error, Result};
use crate::rsd::Rsd;
use crate::service::ServiceConn;

pub const IP_RSD_SERVICE: &str = "com.apple.mobile.installation_proxy.shim.remote";

pub struct InstallProxy {
    pub svc: ServiceConn,
}

fn pv_json(v: &plist::Value) -> serde_json::Value {
    crate::util::plist_to_json(v)
}

impl InstallProxy {
    pub async fn connect(rsd: &Rsd) -> Result<Self> {
        Ok(InstallProxy { svc: rsd.start_lockdown_service(IP_RSD_SERVICE).await? })
    }

    async fn send_cmd(&mut self, cmd: &str, options: plist::Dictionary) -> Result<()> {
        let mut req = plist::Dictionary::new();
        req.insert("Command".into(), plist::Value::String(cmd.into()));
        req.insert("ClientOptions".into(), plist::Value::Dictionary(options));
        self.svc.send_plist(&plist::Value::Dictionary(req)).await
    }

    async fn watch_completion(&mut self, _quiet: bool) -> Result<()> {
        loop {
            let resp = self.svc.recv_plist().await?;
            let Some(d) = resp.as_dictionary() else {
                return Err(Error("安装服务返回了空响应".into()));
            };
            if let Some(err) = d.get("Error").and_then(|v| v.as_string().map(|s| s.to_string())) {
                let desc = d
                    .get("ErrorDescription")
                    .and_then(|v| v.as_string().map(|s| s.to_string()))
                    .unwrap_or_default();
                return Err(Error(format!("{err}: {desc}")));
            }
            let status = d.get("Status").and_then(|v| v.as_string().map(|s| s.to_string()));
            if status.as_deref() == Some("Complete") {
                return Ok(());
            }
        }
    }

    pub async fn browse(&mut self, options: plist::Dictionary) -> Result<Vec<plist::Dictionary>> {
        self.send_cmd("Browse", options).await?;
        let mut result = Vec::new();
        loop {
            let resp = self.svc.recv_plist().await?;
            let Some(d) = resp.as_dictionary() else { break };
            if let Some(plist::Value::Array(arr)) = d.get("CurrentList") {
                for item in arr {
                    if let Some(id) = item.as_dictionary() {
                        result.push(id.clone());
                    }
                }
            }
            if d.get("Status").and_then(|v| v.as_string()) == Some("Complete") {
                break;
            }
            if d.is_empty() {
                break;
            }
        }
        Ok(result)
    }

    pub async fn lookup(&mut self, options: plist::Dictionary) -> Result<plist::Dictionary> {
        self.send_cmd("Lookup", options).await?;
        let resp = self.svc.recv_plist().await?;
        let Some(d) = resp.as_dictionary() else { return Ok(plist::Dictionary::new()) };
        if let Some(plist::Value::Dictionary(m)) = d.get("LookupResult") {
            return Ok(m.clone());
        }
        Ok(plist::Dictionary::new())
    }

    pub async fn get_apps(&mut self, application_type: &str, calculate_sizes: bool) -> Result<plist::Dictionary> {
        let mut opts = plist::Dictionary::new();
        opts.insert("ApplicationType".into(), plist::Value::String(application_type.into()));
        opts.insert("CalculateSizes".into(), plist::Value::Boolean(calculate_sizes));
        self.lookup(opts).await
    }

    pub async fn send_package(&mut self, cmd: &str, options: plist::Dictionary, package_path: &str) -> Result<()> {
        let mut req = plist::Dictionary::new();
        req.insert("Command".into(), plist::Value::String(cmd.into()));
        req.insert("ClientOptions".into(), plist::Value::Dictionary(options));
        req.insert("PackagePath".into(), plist::Value::String(package_path.into()));
        self.svc.send_plist(&plist::Value::Dictionary(req)).await?;
        self.watch_completion(false).await
    }

    pub async fn uninstall(&mut self, bundle_id: &str) -> Result<()> {
        let mut req = plist::Dictionary::new();
        req.insert("Command".into(), plist::Value::String("Uninstall".into()));
        req.insert("ApplicationIdentifier".into(), plist::Value::String(bundle_id.into()));
        req.insert("ClientOptions".into(), plist::Value::Dictionary(plist::Dictionary::new()));
        self.svc.send_plist(&plist::Value::Dictionary(req)).await?;
        self.watch_completion(false).await
    }
}

pub fn app_json(m: &plist::Dictionary) -> serde_json::Value {
    pv_json(&plist::Value::Dictionary(m.clone()))
}