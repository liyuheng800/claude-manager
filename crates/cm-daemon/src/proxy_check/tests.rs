use std::io;
use std::num::NonZeroU16;
use std::sync::Arc;

use cm_instance::ConnectError;
use cm_instance::testing::{MockSocks, SocksReply};
use cm_model::{ProxyId, ProxyName};
use cm_netstack::{Rep, Stage};
use cm_platform::SecretStore;
use cm_proto::ErrorCode;
use jiff::Timestamp;
use url::Url;

use super::*;

fn services() -> (ExitIpService, GeolocationService) {
    let exit = ExitIpService {
        trace_url: Url::parse("http://trace.cm-test.invalid/").unwrap(),
        fallback_url: Url::parse("http://ip.cm-test.invalid/").unwrap(),
        second_fallback_url: Url::parse("http://checkip.cm-test.invalid/").unwrap(),
    };
    let geolocation = GeolocationService::with_endpoints(
        Url::parse("http://places.cm-test.invalid/").unwrap(),
        Url::parse("http://geo.cm-test.invalid/").unwrap(),
    )
    .unwrap();
    (exit, geolocation)
}

#[tokio::test]
async fn geoip_enriches_the_confirmed_exit_without_another_exit_check() {
    let socks = MockSocks::with_credentials("account", "private-password").await;
    socks.reply(
        "trace.cm-test.invalid",
        80,
        SocksReply::Http("ip=203.0.113.7\nloc=US\n".into()),
    );
    socks.reply("geo.cm-test.invalid", 80, SocksReply::Http(r#"{"success":true,"ip":"203.0.113.7","latitude":41.8781,"longitude":-87.6298,"city":"Chicago","region":"Illinois","country":"United States","country_code":"US","timezone":{"id":"America/Chicago"}}"#.into()));
    let (exit, geolocation) = services();
    let found = check(&socks.proxy(), &exit, &geolocation, "account proxy")
        .await
        .unwrap();
    assert_eq!(found.exit_ip, "203.0.113.7");
    assert_eq!(found.country.as_deref(), Some("US"));
    let location = found.location.unwrap();
    assert_eq!(location.city.as_deref(), Some("Chicago"));
    assert_eq!(location.timezone.as_deref(), Some("America/Chicago"));
    assert_eq!(location.country_code.as_deref(), Some("US"));
    assert_eq!(location.source, "geo.cm-test.invalid");
    let connects = socks.connects();
    assert_eq!(connects.len(), 3);
    assert_eq!(
        connects
            .iter()
            .filter(|connect| connect.host == "trace.cm-test.invalid")
            .count(),
        2
    );
    assert_eq!(
        connects
            .iter()
            .filter(|connect| connect.host == "geo.cm-test.invalid")
            .count(),
        1
    );
    assert!(connects.iter().all(|connect| connect.is_domain));
}

#[tokio::test]
async fn a_hidden_proxy_is_checked_and_located_through_its_stored_address() {
    let socks = MockSocks::with_credentials("hidden-user", "hidden-password").await;
    socks.reply(
        "trace.cm-test.invalid",
        80,
        SocksReply::Http("ip=203.0.113.7\nloc=JP\n".into()),
    );
    socks.reply("geo.cm-test.invalid", 80, SocksReply::Http(r#"{"success":true,"ip":"203.0.113.7","latitude":35.6,"longitude":139.7,"city":"Tokyo","region":"Tokyo","country":"Japan","country_code":"JP","timezone":{"id":"Asia/Tokyo"}}"#.into()));
    let id = ProxyId::generate();
    let row = crate::hidden_proxy::row(id, true, Timestamp::UNIX_EPOCH);
    let mut store = cm_store::Store::open_in_memory().unwrap();
    store.create_proxy(&row).unwrap();
    let records = cm_store::RestoreRecords {
        proxies: Vec::new(),
        instances: Vec::new(),
        folders: Vec::new(),
        port_forwards: Vec::new(),
        next_slot: store.next_slot().unwrap(),
        preferences: store.load_preferences().unwrap(),
        restored_at: Timestamp::UNIX_EPOCH,
    };
    let mut staged = store.stage_restore(&records).unwrap();
    staged.hide_proxy(id).unwrap();
    staged.commit().unwrap();
    let secrets: Arc<dyn SecretStore> = Arc::new(cm_platform::MemoryStore::new());
    let address = socks.address();
    let hidden = crate::hidden_proxy::HiddenProxy::new(
        &address.ip().to_string(),
        address.port(),
        Some(ProxyCredentials {
            username: "hidden-user".into(),
            password: "hidden-password".into(),
        }),
    )
    .unwrap();
    crate::hidden_proxy::write(secrets.as_ref(), id, &hidden).unwrap();

    let (proxy, upstream) =
        crate::proxy_upstream::load(&crate::store_handle::StoreHandle::new(store), &secrets, id)
            .await
            .unwrap();
    let crate::proxy_upstream::Upstream::Socks(config) = upstream else {
        panic!("a hidden SOCKS5 proxy is dialed directly");
    };
    assert_eq!(proxy.host.to_string(), cm_store::HIDDEN_PROXY_HOST);
    assert_eq!(
        (config.host.as_str(), config.port),
        (address.ip().to_string().as_str(), address.port())
    );
    let (exit, geolocation) = services();
    let found = check(&config, &exit, &geolocation, proxy.name.as_str())
        .await
        .unwrap();
    assert_eq!(found.country.as_deref(), Some("JP"));
    assert_eq!(found.location.unwrap().city.as_deref(), Some("Tokyo"));

    socks.reply("trace.cm-test.invalid", 80, SocksReply::Refuse(0x05));
    socks.reply("ip.cm-test.invalid", 80, SocksReply::Refuse(0x05));
    socks.reply("checkip.cm-test.invalid", 80, SocksReply::Refuse(0x05));
    let error = check_hidden(&config, &exit, &geolocation, proxy.name.as_str())
        .await
        .unwrap_err();
    let shown = format!("{error:?}");
    assert!(!shown.contains(&format!(":{}", address.port())), "{shown}");
    assert!(!shown.contains("hidden-user"), "{shown}");
    assert!(error.param("proxy").unwrap().starts_with("managed-"));
}

#[tokio::test]
async fn failed_or_wrong_ip_metadata_keeps_a_successful_proxy_check() {
    for body in [
        "not JSON",
        r#"{"success":false,"message":"rate limited"}"#,
        r#"{"success":true,"ip":"198.51.100.9","latitude":41.8781,"longitude":-87.6298,"country":"United States"}"#,
    ] {
        let socks = MockSocks::start().await;
        socks.reply(
            "trace.cm-test.invalid",
            80,
            SocksReply::Http("ip=203.0.113.7\nloc=US\n".into()),
        );
        socks.reply("geo.cm-test.invalid", 80, SocksReply::Http(body.into()));
        let (exit, geolocation) = services();
        let found = check(&socks.proxy(), &exit, &geolocation, "account proxy")
            .await
            .unwrap();
        assert_eq!(found.exit_ip, "203.0.113.7");
        assert_eq!(found.country.as_deref(), Some("US"));
        assert!(found.location.is_none());
        assert_eq!(socks.connects().len(), 3);
    }
}

#[tokio::test]
async fn a_geoip_connection_refusal_does_not_change_the_proxy_result() {
    let socks = MockSocks::start().await;
    socks.reply(
        "trace.cm-test.invalid",
        80,
        SocksReply::Http("ip=203.0.113.7\nloc=US\n".into()),
    );
    socks.reply("geo.cm-test.invalid", 80, SocksReply::Refuse(0x02));
    let (exit, geolocation) = services();
    let found = check(&socks.proxy(), &exit, &geolocation, "account proxy")
        .await
        .unwrap();
    assert_eq!(found.exit_ip, "203.0.113.7");
    assert_eq!(found.country.as_deref(), Some("US"));
    assert!(found.location.is_none());
    assert_eq!(socks.connects().len(), 3);
}

#[test]
fn connect_failures_name_the_cause() {
    let cases = [
        (ConnectError::AuthRejected, ErrorCode::ProxyAuthFailed),
        (ConnectError::NoAcceptableMethod, ErrorCode::ProxyAuthFailed),
        (
            ConnectError::Timeout(Stage::ProxyTcp),
            ErrorCode::ProxyTimeout,
        ),
        (
            ConnectError::ProxyIo {
                stage: Stage::ProxyTcp,
                source: io::Error::from(io::ErrorKind::ConnectionRefused),
            },
            ErrorCode::ProxyUnreachable,
        ),
        (
            ConnectError::ProxyIo {
                stage: Stage::ConnectReply,
                source: io::Error::from(io::ErrorKind::ConnectionReset),
            },
            ErrorCode::ProxyTimeout,
        ),
        (
            ConnectError::Reply(Rep::NotAllowed),
            ErrorCode::ProxyRejected,
        ),
        (
            ConnectError::ProxyProtocol("bad version"),
            ErrorCode::ProxyRejected,
        ),
    ];
    for (error, code) in cases {
        let api_error = connect_error(&error, "tokyo");
        assert_eq!(api_error.code, code, "{error:?}");
        assert_eq!(api_error.param("proxy"), Some("tokyo"));
    }
}

#[test]
fn configs_carry_credentials_without_showing_them() {
    let proxy = Proxy {
        id: ProxyId::generate(),
        name: ProxyName::parse("tokyo").unwrap(),
        host: Host::parse("::1").unwrap(),
        port: NonZeroU16::new(1080).unwrap(),
        has_credentials: true,
        protocol: cm_model::ProxyProtocol::Socks5,
        detail: None,
        created_at: Timestamp::UNIX_EPOCH,
        updated_at: Timestamp::UNIX_EPOCH,
    };
    let credentials = ProxyCredentials {
        username: "user".into(),
        password: "hunter2-secret".into(),
    };
    let config = config(&proxy, Some(&credentials));
    assert_eq!(config.host, "::1");
    assert_eq!(config.port, 1080);
    assert_eq!(
        config.auth.as_ref().unwrap().password.as_str(),
        "hunter2-secret"
    );
    assert!(!format!("{config:?}").contains("hunter2-secret"));
}

#[test]
fn failures_reported_by_the_proxy_engine_are_the_node_s() {
    let refused = || ConnectError::ProxyIo {
        stage: Stage::ProxyTcp,
        source: io::Error::from(io::ErrorKind::ConnectionRefused),
    };
    let cases = [
        (
            ConnectError::Reply(Rep::ConnectionRefused),
            ErrorCode::ProxyUnreachable,
        ),
        (
            ConnectError::Reply(Rep::GeneralFailure),
            ErrorCode::ProxyUnreachable,
        ),
        (
            ConnectError::Reply(Rep::NotAllowed),
            ErrorCode::ProxyUnreachable,
        ),
        (
            ConnectError::ProxyIo {
                stage: Stage::ConnectReply,
                source: io::Error::from(io::ErrorKind::UnexpectedEof),
            },
            ErrorCode::ProxyUnreachable,
        ),
        (
            ConnectError::Timeout(Stage::ConnectReply),
            ErrorCode::ProxyTimeout,
        ),
        // The engine itself not answering, or refusing its own credentials.
        (refused(), ErrorCode::ProxyCoreFailed),
        (ConnectError::AuthRejected, ErrorCode::ProxyCoreFailed),
        (
            ConnectError::Timeout(Stage::Handshake),
            ErrorCode::ProxyCoreFailed,
        ),
    ];
    for (error, code) in cases {
        let api_error = relay_connect_error(&error, "tokyo");
        assert_eq!(api_error.code, code, "{error:?}");
        assert_ne!(api_error.code, ErrorCode::ProxyRejected);
        assert_eq!(api_error.param("proxy"), Some("tokyo"));
    }
    assert_eq!(relay_timeout("tokyo").code, ErrorCode::ProxyTimeout);
}

#[tokio::test]
async fn a_check_through_the_engine_never_blames_the_destination() {
    let socks = MockSocks::start().await;
    for host in [
        "trace.cm-test.invalid",
        "ip.cm-test.invalid",
        "checkip.cm-test.invalid",
    ] {
        socks.reply(host, 80, SocksReply::Refuse(0x05));
    }
    let (exit, geolocation) = services();
    let endpoint = crate::proxy_core::Endpoint {
        config: socks.proxy(),
        kind: ProxyKind::Server,
        lease: None,
    };
    // A SOCKS5 server refusing the destination is the destination's doing…
    let error = check_through(&endpoint, &exit, &geolocation, "node")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::ProxyRejected);
    // …but the engine says the same when the node is down.
    let error = checked(
        &socks.proxy(),
        ProxyKind::Relay,
        &exit,
        &geolocation,
        "node",
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::ProxyUnreachable);
}
