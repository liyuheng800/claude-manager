//! Import the named Verge profile once. Refresh subsequently needs only its HTTPS
//! subscription URL. The URL, relay definitions and Webshare accounts live in Keychain.
#[cfg(target_os = "macos")]
mod catalog;

use cm_proto::ApiError;
use serde::Deserialize;
use serde_json::Value;
use tauri::{State, Webview};

use crate::link::DaemonLink;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum Action {
    List,
    Import {
        profile: String,
    },
    Refresh,
    ReplaceSubscription {
        name: String,
        url: String,
    },
    AddExit {
        name: String,
        port: u16,
        username: String,
        password: String,
    },
    Apply {
        relay: String,
        exit: String,
        id: Option<String>,
    },
}

#[tauri::command]
pub(crate) async fn subscription_chain(
    webview: Webview,
    link: State<'_, DaemonLink>,
    action: Action,
) -> Result<Value, ApiError> {
    super::daemon::check_started(&webview)?;
    #[cfg(target_os = "macos")]
    {
        use tauri::Manager;
        mac::run(&webview.app_handle().config().identifier, &link, action).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (action, link);
        Err(ApiError::invalid_request(
            "Clash Verge import requires macOS",
        ))
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::fs::File;
    use std::io::Read;
    use std::path::Path;
    use std::time::Duration;

    use reqwest::Url;
    use security_framework::passwords::{get_generic_password, set_generic_password};
    use serde_json::json;
    use zeroize::Zeroizing;

    use super::catalog::{self, Catalog};
    use super::*;

    const LIMIT: usize = 2 * 1024 * 1024;
    const ACCOUNT: &str = "subscription:clash-verge";
    static CHANGES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn read(path: &Path) -> catalog::Result<Zeroizing<Vec<u8>>> {
        let mut bytes = Zeroizing::new(Vec::new());
        File::open(path)
            .and_then(|f| f.take(LIMIT as u64 + 1).read_to_end(&mut bytes))
            .map_err(|_| "无法读取 Clash Verge 配置")?;
        if bytes.len() > LIMIT {
            return Err("配置文件太大");
        }
        Ok(bytes)
    }

    fn import(profile: &str) -> catalog::Result<Catalog> {
        let dir = cm_platform::user_home_dir()
            .map_err(|_| "无法定位用户目录")?
            .join("Library/Application Support/io.github.clash-verge-rev.clash-verge-rev");
        let index: Value = serde_yaml_ng::from_slice(&read(&dir.join("profiles.yaml"))?)
            .map_err(|_| "Clash Verge 配置索引无效")?;
        let mut matches = index["items"]
            .as_array()
            .ok_or("订阅索引缺失")?
            .iter()
            .filter(|p| p["name"] == profile && p["type"] == "remote");
        let entry = matches.next().ok_or("找不到该名称的远程订阅")?;
        if matches.next().is_some() {
            return Err("同名订阅不唯一");
        }
        let url = entry["url"]
            .as_str()
            .and_then(|s| Url::parse(s).ok())
            .filter(|u| u.scheme() == "https")
            .ok_or("订阅需要 HTTPS 地址")?;
        let file = entry["file"].as_str().ok_or("缺少订阅缓存")?;
        if Path::new(file).file_name().and_then(|s| s.to_str()) != Some(file) {
            return Err("订阅缓存路径无效");
        }
        let relays = catalog::relays(&read(&dir.join("profiles").join(file))?)?;
        let exits = catalog::exits(&read(&dir.join("clash-verge.yaml"))?)?;
        Ok(Catalog {
            url: url.into(),
            source: Some(profile.to_owned()),
            relays,
            exits,
        })
    }

    fn load(service: &str) -> catalog::Result<Option<Catalog>> {
        match get_generic_password(service, ACCOUNT) {
            Ok(bytes) => serde_json::from_slice(&Zeroizing::new(bytes))
                .map(Some)
                .map_err(|_| "订阅数据损坏"),
            Err(e) if e.code() == -25300 => Ok(None),
            Err(_) => Err("钥匙串读取失败"),
        }
    }

    fn save(service: &str, catalog: Catalog) -> catalog::Result<Value> {
        let bytes = Zeroizing::new(serde_json::to_vec(&catalog).map_err(|_| "无法编码订阅")?);
        set_generic_password(service, ACCOUNT, &bytes).map_err(|_| "无法保存订阅到钥匙串")?;
        Ok(catalog.summary())
    }

    fn label(value: &str) -> catalog::Result<&str> {
        let value = value.trim();
        if value.is_empty() || value.chars().count() > 80 || value.chars().any(char::is_control) {
            return Err("请填写 1 到 80 个字符的名称");
        }
        Ok(value)
    }

    async fn refresh(catalog: &mut Catalog) -> catalog::Result<()> {
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .user_agent("ClashMeta")
            .build()
            .map_err(|_| "无法创建订阅客户端")?;
        let mut response = client
            .get(&catalog.url)
            .send()
            .await
            .map_err(|_| "订阅下载失败")?;
        if !response.status().is_success() {
            return Err("订阅服务拒绝请求");
        }
        let mut buf = Zeroizing::new(Vec::new());
        while let Some(chunk) = response.chunk().await.map_err(|_| "订阅下载中断")? {
            if chunk.len() > LIMIT - buf.len() {
                return Err("订阅内容太大");
            }
            buf.extend_from_slice(&chunk);
        }
        catalog.relays = catalog::relays(&buf)?;
        Ok(())
    }

    pub(super) async fn run(
        service: &str,
        link: &DaemonLink,
        action: Action,
    ) -> Result<Value, ApiError> {
        let _guard = CHANGES.lock().await;
        let err = ApiError::invalid_request;
        if let Action::Import { profile } = action {
            return save(service, import(&profile).map_err(err)?).map_err(err);
        }
        let catalog = load(service).map_err(err)?;
        if matches!(action, Action::List) {
            return Ok(catalog.map_or(Value::Null, |c| c.summary()));
        }
        let mut catalog = catalog.ok_or_else(|| err("请先导入 Clash 订阅"))?;
        match action {
            Action::ReplaceSubscription { name, url } => {
                let name = label(&name).map_err(err)?;
                let url = Url::parse(url.trim())
                    .ok()
                    .filter(|u| u.scheme() == "https" && u.host().is_some())
                    .ok_or_else(|| err("请输入服务商提供的 HTTPS Clash 订阅地址"))?;
                catalog.url = url.into();
                catalog.source = Some(name.to_owned());
                refresh(&mut catalog).await.map_err(err)?;
                save(service, catalog).map_err(err)
            }
            Action::AddExit {
                name,
                port,
                username,
                password,
            } => {
                let name = label(&name).map_err(err)?;
                if catalog.exits.contains_key(name) {
                    return Err(err("出口名称已存在，请为新出口填写不同的名称"));
                }
                let exit = catalog::webshare(port, &username, &password).map_err(err)?;
                catalog.exits.insert(name.to_owned(), exit);
                save(service, catalog).map_err(err)
            }
            Action::Refresh => {
                refresh(&mut catalog).await.map_err(err)?;
                save(service, catalog).map_err(err)
            }
            Action::Apply { relay, exit, id } => {
                let spec = catalog.chain(&relay, &exit).map_err(err)?;
                let (method, params) = if let Some(id) = id {
                    (
                        "proxy.update",
                        json!({"id":id,"patch":{"link":spec.as_json()},"credentials":"keep"}),
                    )
                } else {
                    (
                        "proxy.create",
                        json!({"name":"订阅代理链","host":"","port":0,"credentials":null,"link":spec.as_json()}),
                    )
                };
                link.call(method, params).await
            }
            _ => Err(err("未知订阅操作")),
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        #[ignore = "reads a named local Verge profile and round-trips a disposable Keychain item"]
        fn imported_catalog_round_trip() {
            let profile =
                std::env::var("CM_TEST_CLASH_PROFILE").expect("set CM_TEST_CLASH_PROFILE");
            let c = import(&profile).expect("read profile");
            let relay_count = c.relays.len();
            let service = format!(
                "dev.zoe.claude-manager.subscription-test.{}",
                std::process::id()
            );
            let summary = save(&service, c).expect("save catalog");
            let result = load(&service);
            security_framework::passwords::delete_generic_password(&service, ACCOUNT)
                .expect("remove test item");
            let saved = result.expect("read catalog").expect("catalog exists");
            assert_eq!(saved.relays.len(), relay_count);
            let supported = summary["relays"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["supported"] == true)
                .count();
            assert!(supported > 0);
            println!(
                "{relay_count} nodes, {supported} convertible, {} exits",
                saved.exits.len()
            );
        }
    }
}
