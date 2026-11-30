//! What a failed check or probe means for the user. Through the proxy engine, a failure
//! the engine reports is the node's, never a refusal of the destination.

use cm_instance::{ConnectError, ExitIpError, ProxyKind};
use cm_netstack::Stage;
use cm_proto::{ApiError, ErrorCode};

use crate::errors::Chain;

/// What a failed check means for the user.
pub(super) fn exit_ip_error(
    error: ExitIpError,
    kind: ProxyKind,
    label: &str,
    is_hidden: bool,
) -> ApiError {
    if is_hidden {
        tracing::info!(proxy = label, "a proxy check failed");
    } else {
        tracing::info!(proxy = label, error = %Chain(&error), "a proxy check failed");
    }
    let is_relay = kind.is_relay();
    match &error {
        ExitIpError::Proxy(failure) if is_relay => relay_connect_error(failure, label),
        ExitIpError::Proxy(failure) => connect_error(failure, label),
        // The engine accepts a connection before the node has said anything; when every
        // service's connection then broke, the node is what failed.
        ExitIpError::ServiceUnavailable(failures)
            if is_relay
                && failures
                    .0
                    .iter()
                    .all(|(_, failure)| matches!(failure, ExitIpError::Request(_))) =>
        {
            let is_timeout = failures.0.iter().all(|(_, failure)| {
                matches!(failure, ExitIpError::Request(request) if request.is_timeout())
            });
            let code = if is_timeout {
                ErrorCode::ProxyTimeout
            } else {
                ErrorCode::ProxyUnreachable
            };
            ApiError::new(code, error.to_string()).with_param("proxy", label)
        }
        // The proxy connected; only the services that tell the address failed through it.
        ExitIpError::ServiceUnavailable(failures) => {
            ApiError::new(ErrorCode::ExitIpUnavailable, error.to_string())
                .with_param("proxy", label)
                .with_param(
                    "detail",
                    crate::runtime::real::mapping::detail(&failures.to_string()),
                )
        }
        ExitIpError::Request(failure) if failure.is_timeout() => {
            ApiError::new(ErrorCode::ProxyTimeout, error.to_string()).with_param("proxy", label)
        }
        ExitIpError::Request(_) if is_relay => {
            ApiError::new(ErrorCode::ProxyUnreachable, error.to_string()).with_param("proxy", label)
        }
        // The proxy connected, but what came back through it was no answer.
        _ => ApiError::new(ErrorCode::ProxyRejected, error.to_string())
            .with_param("proxy", label)
            .with_param("reason", error.to_string()),
    }
}

/// What a failed SOCKS5 connection to a proxy server means for the user.
pub(crate) fn connect_error(error: &ConnectError, label: &str) -> ApiError {
    let code = match error {
        ConnectError::NoAcceptableMethod | ConnectError::AuthRejected => ErrorCode::ProxyAuthFailed,
        ConnectError::Timeout(_)
        | ConnectError::ProxyIo {
            stage: Stage::ConnectReply,
            ..
        } => ErrorCode::ProxyTimeout,
        ConnectError::ProxyIo { .. } => ErrorCode::ProxyUnreachable,
        ConnectError::Reply(_) | ConnectError::ProxyProtocol(_) => ErrorCode::ProxyRejected,
    };
    let mut api_error = ApiError::new(code, error.to_string()).with_param("proxy", label);
    if let ConnectError::Reply(rep) = error {
        api_error = api_error.with_param("reason", rep);
    }
    api_error
}

/// What a failed connection through the proxy engine means: the engine itself not
/// answering (or refusing its own credentials) is the engine's failure; anything it
/// reports about the connection is the node's.
pub(crate) fn relay_connect_error(error: &ConnectError, label: &str) -> ApiError {
    let code = match error {
        ConnectError::Timeout(Stage::ConnectReply) => ErrorCode::ProxyTimeout,
        ConnectError::Reply(_)
        | ConnectError::ProxyIo {
            stage: Stage::ConnectReply,
            ..
        } => ErrorCode::ProxyUnreachable,
        ConnectError::NoAcceptableMethod
        | ConnectError::AuthRejected
        | ConnectError::ProxyProtocol(_)
        | ConnectError::ProxyIo { .. }
        | ConnectError::Timeout(_) => ErrorCode::ProxyCoreFailed,
    };
    ApiError::new(code, error.to_string()).with_param("proxy", label)
}

/// A node that did not answer through the engine in time.
pub(crate) fn relay_timeout(label: &str) -> ApiError {
    ApiError::new(
        ErrorCode::ProxyTimeout,
        "the proxy did not answer through the proxy engine in time",
    )
    .with_param("proxy", label)
}
