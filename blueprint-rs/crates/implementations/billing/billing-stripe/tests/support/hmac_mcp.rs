//! MCP for routers whose tools call HMAC-signed routes.
//!
//! A route's credential reaches it only from the MCP request: a tool argument
//! named `authorization` is ignored. An HMAC signature covers one request (the
//! tool's own method, path and body), never the MCP request, so the endpoint's
//! default check cannot verify it and refuses every request; an application
//! that exposes HMAC routes as tools supplies its own check instead.
//!
//! This is that check for these tests. A request is admitted only when it
//! carries a well-formed HMAC `authorization` header. The route the tool calls
//! receives that same header and still verifies its key, signature, timestamp
//! and nonce, so a request that is admitted here is not yet authorized.
use forklaunch_axum::ForkLaunchRouter;
use forklaunch_core::{auth::request_hmac::HmacAuthorization, mcp::server::McpServerOptions};
use std::sync::Arc;

/// The router with its MCP endpoint mounted at `/mcp`, named after the service.
pub fn mount(router: ForkLaunchRouter) -> axum::Router {
    let (name, version) = router.registry().service().map_or_else(
        || ("forklaunch-service".to_owned(), "0.1.0".to_owned()),
        |service| (service.name.clone(), service.version.clone()),
    );
    let mut options = McpServerOptions::new(name, version);
    options.authenticate = Some(Arc::new(|parts: axum::http::request::Parts| {
        Box::pin(async move {
            parts
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| HmacAuthorization::parse(value).is_ok())
        })
    }));
    router.into_router_with_mcp(options).unwrap()
}
