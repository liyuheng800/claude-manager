//! Only node labels leave the shell. Each selected chain goes through the daemon's
//! existing proxy.create/update path, including CoreSpec validation and Keychain storage.
use cm_proxy_link::{CoreSpec, ENTRY_TAG};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize, Serialize)]
pub(super) struct Catalog {
    pub(super) url: String,
    #[serde(default)]
    pub(super) source: Option<String>,
    pub(super) relays: BTreeMap<String, Value>,
    pub(super) exits: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct Document {
    proxies: Vec<Value>,
}

fn parse(bytes: &[u8]) -> Result<Vec<Value>> {
    serde_yaml_ng::from_slice::<Document>(bytes)
        .map(|d| d.proxies)
        .map_err(|_| "无法解析 Clash 节点列表")
}

pub(super) fn relays(bytes: &[u8]) -> Result<BTreeMap<String, Value>> {
    let mut list = BTreeMap::new();
    for node in parse(bytes)? {
        let name = text(&node, "name")?.to_owned();
        if list
            .insert(name, relay(&node).unwrap_or(Value::Null))
            .is_some()
        {
            return Err("订阅有重名节点，无法唯一选定中转");
        }
    }
    if list.is_empty() {
        return Err("订阅没有节点");
    }
    Ok(list)
}

fn text<'a>(node: &'a Value, key: &str) -> Result<&'a str> {
    node[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("节点字段缺失")
}

fn port(node: &Value) -> Result<u16> {
    node["port"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or("端口无效")
}

fn relay(n: &Value) -> Result<Value> {
    let keys = [
        "name",
        "type",
        "server",
        "port",
        "uuid",
        "udp",
        "tls",
        "skip-cert-verify",
        "flow",
        "client-fingerprint",
        "servername",
        "network",
        "ws-opts",
        "reality-opts",
    ];
    if !n
        .as_object()
        .is_some_and(|o| o.keys().all(|k| keys.contains(&k.as_str())))
        || text(n, "type")? != "vless"
        || n["tls"] != true
        || !matches!(n["skip-cert-verify"], Value::Null | Value::Bool(false))
    {
        return Err("暂不支持此中转");
    }
    let mut settings =
        json!({"serverName":text(n,"servername")?, "fingerprint":text(n,"client-fingerprint")?});
    let stream = match n["network"].as_str().unwrap_or("tcp") {
        "ws" if n["reality-opts"].is_null()
            && n["ws-opts"]
                .as_object()
                .is_some_and(|o| o.keys().all(|k| matches!(k.as_str(), "headers" | "path")))
            && n["ws-opts"]["headers"]
                .as_object()
                .is_some_and(|o| o.len() == 1) =>
        {
            json!({"network":"ws","security":"tls","tlsSettings":settings,"wsSettings":{"host":text(&n["ws-opts"]["headers"],"Host")?,"path":text(&n["ws-opts"],"path")?}})
        }
        "tcp"
            if n["ws-opts"].is_null()
                && n["reality-opts"].as_object().is_some_and(|o| {
                    o.keys()
                        .all(|k| matches!(k.as_str(), "public-key" | "short-id"))
                }) =>
        {
            settings["password"] = json!(text(&n["reality-opts"], "public-key")?);
            settings["shortId"] = json!(text(&n["reality-opts"], "short-id")?);
            json!({"network":"raw","security":"reality","realitySettings":settings})
        }
        _ => return Err("暂不支持此传输"),
    };
    Ok(
        json!({"tag":"proxy-1","protocol":"vless","settings":{"address":text(n,"server")?,"port":port(n)?,"id":text(n,"uuid")?,"encryption":"none","flow":n["flow"].as_str().unwrap_or("")},"streamSettings":stream}),
    )
}

pub(super) fn webshare(port: u16, user: &str, pass: &str) -> Result<Value> {
    if port == 0
        || [user, pass]
            .iter()
            .any(|s| s.is_empty() || s.len() > 255 || s.chars().any(char::is_control))
    {
        return Err("请检查 Webshare 的端口、用户名和密码");
    }
    Ok(
        json!({"tag":ENTRY_TAG,"protocol":"http","settings":{"address":"p.webshare.io","port":port,"user":user,"pass":pass},"streamSettings":{"sockopt":{"dialerProxy":"proxy-1"}}}),
    )
}

pub(super) fn exits(bytes: &[u8]) -> Result<BTreeMap<String, Value>> {
    let mut exits = BTreeMap::new();
    for n in parse(bytes)? {
        if n["type"] != "http"
            || n["server"] != "p.webshare.io"
            || !matches!(n["tls"], Value::Null | Value::Bool(false))
        {
            continue;
        }
        let exit = webshare(port(&n)?, text(&n, "username")?, text(&n, "password")?)?;
        if exits.insert(text(&n, "name")?.to_owned(), exit).is_some() {
            return Err("Webshare 出口名称重复");
        }
    }
    if exits.is_empty() {
        return Err("当前配置没有已认证的 Webshare HTTP 出口");
    }
    Ok(exits)
}

impl Catalog {
    pub(super) fn chain(&self, relay: &str, exit: &str) -> Result<CoreSpec> {
        let relay = self
            .relays
            .get(relay)
            .filter(|r| !r.is_null())
            .ok_or("请重新选择支持的中转节点")?;
        let exit = self.exits.get(exit).ok_or("请选择 Webshare 出口")?;
        CoreSpec::from_json(&json!({"outbounds":[exit,relay]}).to_string())
            .map_err(|_| "代理链无效或超过配置大小限制")
    }
    pub(super) fn summary(&self) -> Value {
        json!({"source":self.source,"relays":self.relays.iter().map(|(name,v)|json!({"name":name,"transport":v.pointer("/streamSettings/security"),"supported":self.exits.keys().any(|exit|self.chain(name,exit).is_ok())})).collect::<Vec<_>>(),"exits":self.exits.keys().collect::<Vec<_>>()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_or_ambiguous_relays_never_become_an_outbound() {
        let one = b"proxies: [{name: other, type: direct}]";
        assert!(relays(one).unwrap()["other"].is_null());
        assert!(relays(b"proxies: [{name: A}, {name: A}]").is_err());
        assert!(exits(one).is_err());
    }

    #[test]
    fn chain_dials_only_the_selected_relay_and_rechecks_size() {
        let mut c = Catalog {
            url: String::new(),
            source: None,
            relays: BTreeMap::from([(
                "selected".into(),
                json!({"tag":"proxy-1","protocol":"vless","settings":{"address":"relay.example","port":443},"streamSettings":{"network":"ws","security":"tls"}}),
            )]),
            exits: BTreeMap::from([(
                "exit".into(),
                json!({"tag":"proxy","protocol":"http","settings":{"address":"exit.example","port":80},"streamSettings":{"sockopt":{"dialerProxy":"proxy-1"}}}),
            )]),
        };
        let value = c.chain("selected", "exit").unwrap().value();
        assert_eq!(value["outbounds"].as_array().unwrap().len(), 2);
        assert_eq!(
            value["outbounds"][0]["streamSettings"]["sockopt"]["dialerProxy"],
            value["outbounds"][1]["tag"]
        );
        assert!(c.chain("removed", "exit").is_err());
        c.exits.get_mut("exit").unwrap()["settings"]["user"] =
            json!("x".repeat(cm_proxy_link::MAX_SPEC));
        assert!(c.chain("selected", "exit").is_err());
    }
}
