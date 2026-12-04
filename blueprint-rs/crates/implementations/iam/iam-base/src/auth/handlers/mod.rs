//! HTTP dispatch, request parsing, error envelopes and the JSON shapes of the
//! Better Auth API (contract sections 2-4 and 9).
// `Reply` is a whole HTTP response, the error type of every handler; boxing
// it would add an allocation per request for no benefit.
#![allow(clippy::result_large_err)]
mod core;
mod email;
mod org;
mod social;

use super::{
    Auth,
    cookies::CookieJar,
    store::{
        InvitationRow, MemberRow, OrgRow, RoleRow, SessionRow, TeamMemberRow, TeamRow, Tx, UserRow,
    },
    tokens,
};
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::Duration;
use forklaunch_core::domain::BlueprintError;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, sync::Arc};

const MAX_BODY: usize = 1024 * 1024;

pub fn router(auth: Arc<Auth>) -> axum::Router {
    axum::Router::new().fallback(move |request: Request| {
        let auth = Arc::clone(&auth);
        async move { dispatch(auth, request).await }
    })
}

// ---------------------------------------------------------------- request/reply

/// One parsed request. `path` is relative to the auth base path.
pub struct Req {
    pub method: Method,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HeaderMap,
    pub body: Map<String, Value>,
}

impl Req {
    pub fn cookie_header(&self) -> Option<&str> {
        self.headers
            .get(header::COOKIE)
            .and_then(|value| value.to_str().ok())
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// First `X-Forwarded-For` entry (the socket address is not visible to
    /// a nested router).
    pub fn ip(&self) -> Option<String> {
        self.header("x-forwarded-for")
            .and_then(|value| value.split(',').next())
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }

    pub fn user_agent(&self) -> Option<String> {
        self.header("user-agent").map(str::to_owned)
    }

    pub fn query(&self, name: &str) -> Option<&str> {
        self.query.get(name).map(String::as_str)
    }

    /// An optional string body field; another JSON type is a validation error.
    pub fn opt_str(&self, name: &str) -> Result<Option<String>, Reply> {
        match self.body.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(validation(&format!(
                "[body.{name}] Invalid input: expected string"
            ))),
        }
    }

    pub fn req_str(&self, name: &str) -> Result<String, Reply> {
        self.opt_str(name)?.ok_or_else(|| {
            validation(&format!(
                "[body.{name}] Invalid input: expected string, received undefined"
            ))
        })
    }

    pub fn opt_bool(&self, name: &str) -> Result<Option<bool>, Reply> {
        match self.body.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(*value)),
            Some(_) => Err(validation(&format!(
                "[body.{name}] Invalid input: expected boolean"
            ))),
        }
    }
}

pub enum Payload {
    Json(Value),
    Html(String),
    Text(String),
    Empty,
}

pub struct Reply {
    pub status: StatusCode,
    pub payload: Payload,
    pub headers: Vec<(HeaderName, String)>,
    pub cookies: Vec<String>,
}

impl Reply {
    pub fn json(value: Value) -> Self {
        Self {
            status: StatusCode::OK,
            payload: Payload::Json(value),
            headers: Vec::new(),
            cookies: Vec::new(),
        }
    }

    pub fn redirect(location: &str) -> Self {
        Self {
            status: StatusCode::FOUND,
            payload: Payload::Empty,
            headers: vec![(header::LOCATION, location.to_owned())],
            cookies: Vec::new(),
        }
    }

    pub fn not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            payload: Payload::Empty,
            headers: Vec::new(),
            cookies: Vec::new(),
        }
    }

    pub fn with_status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    pub fn cookie(mut self, line: String) -> Self {
        self.cookies.push(line);
        self
    }

    pub fn header(mut self, name: HeaderName, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

impl IntoResponse for Reply {
    fn into_response(self) -> Response {
        let (content_type, body) = match self.payload {
            Payload::Json(value) => ("application/json", Body::from(value.to_string())),
            Payload::Html(html) => ("text/html; charset=utf-8", Body::from(html)),
            Payload::Text(text) => ("text/plain; charset=utf-8", Body::from(text)),
            Payload::Empty => ("", Body::empty()),
        };
        let mut response = Response::new(body);
        *response.status_mut() = self.status;
        let headers = response.headers_mut();
        if !content_type.is_empty() {
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        }
        for (name, value) in self.headers {
            if let Ok(value) = HeaderValue::from_str(&value) {
                headers.append(name, value);
            }
        }
        for line in self.cookies {
            if let Ok(value) = HeaderValue::from_str(&line) {
                headers.append(header::SET_COOKIE, value);
            }
        }
        response
    }
}

/// `{"code","message"}` with a status.
pub fn error(status: StatusCode, code: &str, message: &str) -> Reply {
    Reply::json(json!({"code": code, "message": message})).with_status(status)
}

pub fn bad_request(code: &str, message: &str) -> Reply {
    error(StatusCode::BAD_REQUEST, code, message)
}

pub fn forbidden(code: &str, message: &str) -> Reply {
    error(StatusCode::FORBIDDEN, code, message)
}

pub fn unauthorized() -> Reply {
    error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "Unauthorized")
}

pub fn validation(message: &str) -> Reply {
    bad_request("VALIDATION_ERROR", message)
}

impl From<BlueprintError> for Reply {
    fn from(_: BlueprintError) -> Self {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL_SERVER_ERROR",
            "Internal server error",
        )
    }
}

pub type Handled = Result<Reply, Reply>;

// ---------------------------------------------------------------- dispatch

async fn dispatch(auth: Arc<Auth>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path().to_owned();
    let path = if path.is_empty() {
        "/".to_owned()
    } else {
        path
    };
    let query: HashMap<String, String> = parts
        .uri
        .query()
        .map(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect()
        })
        .unwrap_or_default();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY).await else {
        return validation("Request body too large").into_response();
    };
    let body = if bytes.is_empty() {
        Map::new()
    } else {
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(map)) => map,
            Ok(_) | Err(_) if parts.method == Method::GET => Map::new(),
            Ok(_) | Err(_) => return validation("Invalid JSON body").into_response(),
        }
    };
    let req = Req {
        method: parts.method,
        path,
        query,
        headers: parts.headers,
        body,
    };
    if let Err(retry) = auth
        .rate
        .check(req.ip().as_deref().unwrap_or("unknown"), &req.path)
    {
        return Reply::json(json!({"message": "Too many requests. Please try again later."}))
            .with_status(StatusCode::TOO_MANY_REQUESTS)
            .header(HeaderName::from_static("x-retry-after"), retry.to_string())
            .into_response();
    }
    match auth.route(&req).await {
        Ok(reply) | Err(reply) => reply.into_response(),
    }
}

impl Auth {
    fn jar(&self) -> CookieJar {
        CookieJar {
            secure: self.config.secure(),
        }
    }

    fn secret(&self) -> &[u8] {
        self.config.secret.as_bytes()
    }

    async fn route(&self, req: &Req) -> Handled {
        if req.method == Method::POST && !req.path.starts_with("/callback/") {
            self.check_origin(req)?;
        }
        let path = req.path.as_str();
        let get = req.method == Method::GET;
        let post = req.method == Method::POST;
        match path {
            "/ok" if get => Ok(Reply::json(json!({"ok": true}))),
            "/error" if get => Ok(Self::error_page(req)),
            "/sign-up/email" if post => self.sign_up(req).await,
            "/sign-in/email" if post => self.sign_in(req).await,
            "/get-session" if get => self.get_session(req).await,
            "/get-session" if post => Err(error(
                StatusCode::METHOD_NOT_ALLOWED,
                "METHOD_NOT_ALLOWED_DEFER_SESSION_REQUIRED",
                "POST method requires deferSessionRefresh to be enabled in session config",
            )),
            "/sign-out" if post => self.sign_out(req).await,
            "/update-user" if post => self.update_user(req).await,
            "/change-password" if post => self.change_password(req).await,
            "/list-sessions" if get => self.list_sessions(req).await,
            "/revoke-session" if post => self.revoke_session(req).await,
            "/revoke-sessions" if post => self.revoke_sessions(req, false).await,
            "/revoke-other-sessions" if post => self.revoke_sessions(req, true).await,
            "/token" if get => self.token(req).await,
            "/jwks" if get => Ok(self.jwks().await),
            "/sign-in/social" if post => self.sign_in_social(req).await,
            "/callback/google" if get || post => self.callback_google(req).await,
            "/send-verification-email" if post => self.send_verification_email(req).await,
            "/verify-email" if get => self.verify_email(req).await,
            "/request-password-reset" if post => self.request_password_reset(req).await,
            "/reset-password" if post => self.reset_password(req).await,
            "/test-callback" if get => self.test_callback(req).await,
            "/oauth-redirect" if get => Ok(self.oauth_redirect(req)),
            _ if get && path.starts_with("/reset-password/") => {
                self.reset_password_link(req, &path["/reset-password/".len()..])
                    .await
            }
            _ if path.starts_with("/organization/") => {
                self.organization(req, &path["/organization/".len()..])
                    .await
            }
            #[cfg(feature = "conformance-hooks")]
            _ if path.starts_with("/__conformance/") => {
                self.conformance_hook(req, &path["/__conformance/".len()..])
                    .await
            }
            _ => Ok(Reply::not_found()),
        }
    }

    // ------------------------------------------------------------ origins

    /// Contract section 2: every POST needs a trusted `Origin` (or `Referer`),
    /// and redirect targets in the body must be relative or trusted.
    fn check_origin(&self, req: &Req) -> Result<(), Reply> {
        let value = req
            .header("origin")
            .filter(|origin| !origin.is_empty())
            .or_else(|| req.header("referer"))
            .unwrap_or("");
        if value.is_empty() || value == "null" {
            return Err(forbidden(
                "MISSING_OR_NULL_ORIGIN",
                "Missing or null Origin",
            ));
        }
        if !self.is_trusted(value, false) {
            return Err(forbidden("INVALID_ORIGIN", "Invalid origin"));
        }
        let callback = match req.body.get("callbackURL") {
            Some(Value::String(url)) if !url.is_empty() => Some(url.clone()),
            Some(Value::String(_) | Value::Null) | None => {
                req.query("callbackURL").map(str::to_owned)
            }
            Some(_) => return Err(validation("Invalid callbackURL: expected a string")),
        };
        let checks = [
            (callback, "INVALID_CALLBACK_URL", "Invalid callbackURL"),
            (
                body_url(req, "redirectTo")?,
                "INVALID_REDIRECT_URL",
                "Invalid redirectURL",
            ),
            (
                body_url(req, "errorCallbackURL")?,
                "INVALID_ERROR_CALLBACK_URL",
                "Invalid errorCallbackURL",
            ),
            (
                body_url(req, "newUserCallbackURL")?,
                "INVALID_NEW_USER_CALLBACK_URL",
                "Invalid newUserCallbackURL",
            ),
        ];
        for (url, code, message) in checks {
            if let Some(url) = url
                && !url.is_empty()
                && !self.is_trusted(&url, true)
            {
                return Err(forbidden(code, message));
            }
        }
        Ok(())
    }

    /// Better Auth's `isTrustedOrigin`: an absolute URL whose origin is
    /// trusted, or (when allowed) a safe relative path.
    pub fn is_trusted(&self, url: &str, allow_relative: bool) -> bool {
        if allow_relative && url.starts_with('/') {
            return safe_relative_path(url);
        }
        url::Url::parse(url).is_ok_and(|parsed| {
            matches!(parsed.scheme(), "http" | "https")
                && self
                    .config
                    .trusted_origins
                    .iter()
                    .any(|origin| *origin == parsed.origin().ascii_serialization())
        })
    }

    // ------------------------------------------------------------ sessions

    /// The session named by the request's signed cookie. An expired session
    /// is deleted; `clear` then asks the caller to clear the cookie.
    pub(crate) async fn resolve_session(&self, req: &Req) -> Result<Resolved, Reply> {
        let Some(token) =
            self.jar()
                .read_signed(req.cookie_header(), "session_token", self.secret())
        else {
            return Ok(Resolved::default());
        };
        let mut tx = self.store.tx().await?;
        let Some(session) = self.store.session_by_token(&mut tx, &token).await? else {
            tx.commit().await.map_err(super::store::db_error)?;
            return Ok(Resolved {
                current: None,
                clear: true,
            });
        };
        if session.expires_at < tokens::now() {
            self.store.delete_session_by_token(&mut tx, &token).await?;
            tx.commit().await.map_err(super::store::db_error)?;
            return Ok(Resolved {
                current: None,
                clear: true,
            });
        }
        let user = self.store.user_by_id(&mut tx, &session.user_id).await?;
        tx.commit().await.map_err(super::store::db_error)?;
        Ok(Resolved {
            current: user.map(|user| (session, user)),
            clear: false,
        })
    }

    /// A valid session or 401 `UNAUTHORIZED`.
    pub(crate) async fn require_session(&self, req: &Req) -> Result<(SessionRow, UserRow), Reply> {
        self.resolve_session(req)
            .await?
            .current
            .ok_or_else(unauthorized)
    }

    pub(crate) fn session_cookie(&self, session: &SessionRow) -> String {
        let max_age = (!session.dont_remember).then_some(86_400);
        self.jar()
            .signed("session_token", &session.token, self.secret(), max_age)
    }

    pub(crate) async fn session_jwt(
        &self,
        session: &SessionRow,
        user: &UserRow,
    ) -> Result<String, Reply> {
        let iat = chrono::Utc::now().timestamp();
        let claims = json!({
            "sub": user.id,
            "sessionId": session.id,
            "email": user.email,
            "activeOrganizationId": session.active_organization_id,
            "iat": iat,
            "exp": iat + 900,
            "iss": self.config.issuer,
            "aud": self.config.issuer,
        });
        Ok(self.keys.sign(&self.store, &claims).await?)
    }

    pub(crate) async fn jwks(&self) -> Reply {
        let mut keys = self.keys.jwks(&self.store).await;
        keys.extend(self.config.extra_jwks.iter().cloned());
        Reply::json(json!({"keys": keys})).header(header::CACHE_CONTROL, "public, max-age=300")
    }

    pub(crate) async fn commit(tx: Tx<'_>) -> Result<(), Reply> {
        tx.commit()
            .await
            .map_err(|error| Reply::from(super::store::db_error(error)))
    }

    #[must_use]
    pub(crate) fn refresh_due(session: &SessionRow) -> bool {
        // expiresAt - 24h + 1h <= now
        session.expires_at - Duration::hours(23) <= tokens::now()
    }
}

#[derive(Default)]
pub struct Resolved {
    pub current: Option<(SessionRow, UserRow)>,
    pub clear: bool,
}

fn body_url(req: &Req, name: &str) -> Result<Option<String>, Reply> {
    match req.body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(url)) => Ok(Some(url.clone())),
        Some(_) => Err(validation(&format!("Invalid {name}: expected a string"))),
    }
}

/// Better Auth's relative-path allowance:
/// `^/(?!/|\\|%2f|%5c)[\w\-.+/@]*(?:\?[\w\-.+/=&%@]*)?$`.
pub fn safe_relative_path(url: &str) -> bool {
    let Some(rest) = url.strip_prefix('/') else {
        return false;
    };
    let lower = rest.to_ascii_lowercase();
    if rest.starts_with('/')
        || rest.starts_with('\\')
        || lower.starts_with("%2f")
        || lower.starts_with("%5c")
    {
        return false;
    }
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    path.chars()
        .all(|c| word(c) || matches!(c, '-' | '.' | '+' | '/' | '@'))
        && query.is_none_or(|query| {
            query
                .chars()
                .all(|c| word(c) || matches!(c, '-' | '.' | '+' | '/' | '=' | '&' | '%' | '@'))
        })
}

/// Zod's email check (`z.email()`): no leading dot or `..`, a local part of
/// `[A-Za-z0-9_'+\-.]` ending in `[A-Za-z0-9_+-]`, and dotted domain labels
/// with an alphabetic TLD of two or more characters.
pub fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.rsplit_once('@') else {
        return false;
    };
    if local.is_empty() || local.starts_with('.') || email.contains("..") {
        return false;
    }
    if !local
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '\'' | '+' | '-' | '.'))
        || !local
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'))
    {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let (tld, rest) = labels.split_last().unwrap_or((&"", &[]));
    tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && rest.iter().all(|label| {
            label
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// Password length in UTF-16 code units, Better Auth's rule (8..=128).
pub fn check_password_length(password: &str) -> Result<(), Reply> {
    let length = password.encode_utf16().count();
    if length < 8 {
        return Err(bad_request("PASSWORD_TOO_SHORT", "Password too short"));
    }
    if length > 128 {
        return Err(bad_request("PASSWORD_TOO_LONG", "Password too long"));
    }
    Ok(())
}

// ---------------------------------------------------------------- JSON shapes

fn put_opt(map: &mut Map<String, Value>, key: &str, value: Option<&str>, omit_null: bool) {
    match value {
        Some(value) => {
            map.insert(key.to_owned(), Value::String(value.to_owned()));
        }
        None if !omit_null => {
            map.insert(key.to_owned(), Value::Null);
        }
        None => {}
    }
}

/// The user object; `omit_null` drops unset optional fields (sign-up).
pub fn user_json(user: &UserRow, omit_null: bool) -> Value {
    let mut map = Map::new();
    map.insert("id".into(), json!(user.id));
    map.insert("name".into(), json!(user.name));
    map.insert("email".into(), json!(user.email));
    map.insert("emailVerified".into(), json!(user.email_verified));
    put_opt(&mut map, "image", user.image.as_deref(), omit_null);
    map.insert("createdAt".into(), json!(tokens::iso(&user.created_at)));
    map.insert("updatedAt".into(), json!(tokens::iso(&user.updated_at)));
    map.insert("firstName".into(), json!(user.first_name));
    map.insert("lastName".into(), json!(user.last_name));
    put_opt(
        &mut map,
        "phoneNumber",
        user.phone_number.as_deref(),
        omit_null,
    );
    Value::Object(map)
}

pub fn session_json(session: &SessionRow) -> Value {
    json!({
        "id": session.id,
        "token": session.token,
        "userId": session.user_id,
        "expiresAt": tokens::iso(&session.expires_at),
        "createdAt": tokens::iso(&session.created_at),
        "updatedAt": tokens::iso(&session.updated_at),
        "ipAddress": session.ip_address,
        "userAgent": session.user_agent,
        "activeOrganizationId": session.active_organization_id,
        "activeTeamId": session.active_team_id,
    })
}

pub fn org_json(org: &OrgRow, omit_null: bool) -> Value {
    let mut map = Map::new();
    map.insert("id".into(), json!(org.id));
    map.insert("name".into(), json!(org.name));
    map.insert("slug".into(), json!(org.slug));
    put_opt(&mut map, "logo", org.logo.as_deref(), omit_null);
    match &org.metadata {
        Some(metadata) => {
            map.insert("metadata".into(), metadata.0.clone());
        }
        None if !omit_null => {
            map.insert("metadata".into(), Value::Null);
        }
        None => {}
    }
    map.insert("createdAt".into(), json!(tokens::iso(&org.created_at)));
    put_opt(&mut map, "domain", org.domain.as_deref(), omit_null);
    map.insert("subscription".into(), json!(org.subscription));
    map.insert("status".into(), json!(org.status));
    Value::Object(map)
}

pub fn member_json(member: &MemberRow) -> Value {
    json!({
        "id": member.id,
        "organizationId": member.organization_id,
        "userId": member.user_id,
        "role": member.role,
        "createdAt": tokens::iso(&member.created_at),
    })
}

pub fn member_with_user(member: &MemberRow, user: Option<&UserRow>) -> Value {
    let mut value = member_json(member);
    if let (Some(map), Some(user)) = (value.as_object_mut(), user) {
        map.insert(
            "user".into(),
            json!({"id": user.id, "name": user.name, "email": user.email, "image": user.image}),
        );
    }
    value
}

pub fn invitation_json(invitation: &InvitationRow) -> Value {
    json!({
        "id": invitation.id,
        "organizationId": invitation.organization_id,
        "email": invitation.email,
        "role": invitation.role,
        "teamId": invitation.team_id,
        "status": invitation.status,
        "inviterId": invitation.inviter_id,
        "expiresAt": tokens::iso(&invitation.expires_at),
        "createdAt": tokens::iso(&invitation.created_at),
    })
}

pub fn team_json(team: &TeamRow) -> Value {
    json!({
        "id": team.id,
        "name": team.name,
        "organizationId": team.organization_id,
        "createdAt": tokens::iso(&team.created_at),
        "updatedAt": tokens::iso(&team.updated_at),
    })
}

pub fn team_member_json(member: &TeamMemberRow) -> Value {
    json!({
        "id": member.id,
        "teamId": member.team_id,
        "userId": member.user_id,
        "createdAt": tokens::iso(&member.created_at),
    })
}

pub fn role_json(role: &RoleRow) -> Value {
    json!({
        "id": role.id,
        "organizationId": role.organization_id,
        "role": role.role,
        "permission": role.permission.0,
        "createdAt": tokens::iso(&role.created_at),
        "updatedAt": tokens::iso(&role.updated_at),
    })
}

/// `url` with `key=value` appended to its query, as Better Auth's redirects.
pub fn with_param(url: &str, key: &str, value: &str) -> String {
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}{key}={value}")
}
