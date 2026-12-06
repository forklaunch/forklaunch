//! Core routes (contract sections 9.1, 9.2 and 9.8): sign-up, sign-in,
//! sessions, user update, password change, JWTs and the `ForkLaunch` popup routes.
use super::{
    Handled, Payload, Reply, Req, bad_request, check_password_length, error, session_json,
    user_json, valid_email, validation,
};
use crate::{
    auth::{Auth, cookies::encode_uri_component, email, store::NewUser, tokens},
    credentials,
};
use axum::http::{HeaderName, StatusCode, header};
use chrono::Duration;
use serde_json::{Value, json};
use std::fmt::Write as _;

const SET_AUTH_JWT: HeaderName = HeaderName::from_static("set-auth-jwt");

/// Runs PBKDF2 (and legacy verifiers) off the async executor.
pub async fn verify(password: String, hash: String) -> bool {
    tokio::task::spawn_blocking(move || credentials::verify_password(&password, &hash))
        .await
        .unwrap_or(false)
}

pub async fn hash(password: String) -> Result<String, Reply> {
    tokio::task::spawn_blocking(move || credentials::hash_password_canonical(&password))
        .await
        .map_err(|_| Reply::from(crate::auth::store::db_error("hash task")))?
        .map_err(Reply::from)
}

/// A canonical hash of a random password, verified against for unknown
/// emails so they cost the same PBKDF2 work.
fn dummy_hash() -> &'static str {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DUMMY.get_or_init(|| {
        credentials::hash_password_canonical(&tokens::uuid()).unwrap_or_else(|_| {
            "$pbkdf2-sha256$i=600000$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
                .to_owned()
        })
    })
}

impl Auth {
    pub(super) fn error_page(req: &Req) -> Reply {
        let code = req.query("error").unwrap_or("UNKNOWN");
        let escape = |text: &str| {
            text.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;")
        };
        let description = req.query("error_description").unwrap_or("");
        Reply {
            status: StatusCode::OK,
            payload: Payload::Html(format!(
                "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Sign-in error</title></head>\
                 <body><h1>Something went wrong</h1><p>Error code: <code>{}</code></p><p>{}</p></body></html>",
                escape(code),
                escape(description)
            )),
            headers: Vec::new(),
            cookies: Vec::new(),
        }
    }

    pub(super) async fn sign_up(&self, req: &Req) -> Handled {
        let name = req.req_str("name")?;
        let email = req.req_str("email")?;
        let password = req.req_str("password")?;
        let image = req.opt_str("image")?;
        let phone_number = req.opt_str("phoneNumber")?;
        let callback = req.opt_str("callbackURL")?;
        let remember = req.opt_bool("rememberMe")?.unwrap_or(true);
        let email = email.trim().to_lowercase();
        if !valid_email(&email) {
            return Err(validation("[body.email] Invalid email address"));
        }
        let first_name = req.opt_str("firstName")?;
        let last_name = req.opt_str("lastName")?;
        let (Some(first_name), Some(last_name)) = (first_name.as_ref(), last_name.as_ref()) else {
            let field = if first_name.is_none() {
                "firstName"
            } else {
                "lastName"
            };
            return Err(bad_request(
                "MISSING_FIELD",
                &format!("{field} is required"),
            ));
        };
        check_password_length(&password)?;
        let hash = hash(password).await?;
        let mut tx = self.store.tx().await?;
        if self.store.user_by_email(&mut tx, &email).await?.is_some() {
            return Err(error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "USER_ALREADY_EXISTS_USE_ANOTHER_EMAIL",
                "User already exists. Use another email.",
            ));
        }
        let user = self
            .store
            .insert_user(
                &mut tx,
                &NewUser {
                    email: &email,
                    name: &name,
                    first_name,
                    last_name,
                    phone_number: phone_number.as_deref(),
                    image: image.as_deref(),
                    email_verified: false,
                },
            )
            .await?
            .ok_or_else(|| {
                error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "USER_ALREADY_EXISTS_USE_ANOTHER_EMAIL",
                    "User already exists. Use another email.",
                )
            })?;
        self.store.set_credential(&mut tx, &user.id, &hash).await?;
        Self::commit(tx).await?;
        // Better Auth's sendOnSignUp: a failed send fails the sign-up (500);
        // the user row stays.
        if self.config.email.is_some() {
            self.send_verification(&user.email, &user.id, callback.as_deref())
                .await?;
        }
        let mut tx = self.store.tx().await?;
        let session = self
            .store
            .insert_session(
                &mut tx,
                &user.id,
                !remember,
                req.ip().as_deref(),
                req.user_agent().as_deref(),
                None,
            )
            .await?;
        Self::commit(tx).await?;
        let mut reply =
            Reply::json(json!({"token": session.token, "user": user_json(&user, true)}))
                .cookie(self.session_cookie(&session));
        if !remember {
            reply = reply.cookie(
                self.jar()
                    .signed("dont_remember", "true", self.secret(), None),
            );
        }
        Ok(reply)
    }

    pub(super) async fn sign_in(&self, req: &Req) -> Handled {
        let email = req.req_str("email")?;
        let password = req.req_str("password")?;
        let callback = req.opt_str("callbackURL")?;
        let remember = req.opt_bool("rememberMe")?.unwrap_or(true);
        let email = email.trim().to_lowercase();
        if !valid_email(&email) {
            return Err(validation("[body.email] Invalid email address"));
        }
        let invalid = || {
            error(
                StatusCode::UNAUTHORIZED,
                "INVALID_EMAIL_OR_PASSWORD",
                "Invalid email or password",
            )
        };
        let mut tx = self.store.tx().await?;
        let user = self.store.user_by_email(&mut tx, &email).await?;
        let stored = match &user {
            Some(user) => self.store.credential(&mut tx, &user.id).await?,
            None => None,
        };
        let valid = verify(
            password.clone(),
            stored.clone().unwrap_or_else(|| dummy_hash().to_owned()),
        )
        .await;
        let (Some(user), Some(stored), true) = (user, stored, valid) else {
            return Err(invalid());
        };
        // Section 7: replace any non-canonical hash before responding.
        if !credentials::is_canonical(&stored) {
            let fresh = hash(password).await?;
            self.store.set_credential(&mut tx, &user.id, &fresh).await?;
        }
        let session = self
            .store
            .insert_session(
                &mut tx,
                &user.id,
                !remember,
                req.ip().as_deref(),
                req.user_agent().as_deref(),
                None,
            )
            .await?;
        Self::commit(tx).await?;
        let mut body =
            json!({"redirect": false, "token": session.token, "user": user_json(&user, false)});
        if let Some(url) = callback.filter(|url| !url.is_empty()) {
            body["redirect"] = json!(true);
            body["url"] = json!(url);
        }
        let mut reply = Reply::json(body).cookie(self.session_cookie(&session));
        if !remember {
            reply = reply.cookie(
                self.jar()
                    .signed("dont_remember", "true", self.secret(), None),
            );
        }
        Ok(reply)
    }

    pub(super) async fn get_session(&self, req: &Req) -> Handled {
        let resolved = self.resolve_session(req).await?;
        let no_store = |reply: Reply| {
            reply
                .header(header::CACHE_CONTROL, "no-store")
                .header(header::PRAGMA, "no-cache")
        };
        let Some((mut session, user)) = resolved.current else {
            let mut reply = no_store(Reply::json(Value::Null));
            if resolved.clear {
                reply = reply.cookie(self.jar().clear("session_token"));
            }
            return Ok(reply);
        };
        let dont_remember = self
            .jar()
            .read_signed(req.cookie_header(), "dont_remember", self.secret())
            .is_some()
            || session.dont_remember;
        let disable_refresh = req.query("disableRefresh") == Some("true");
        let mut reply_cookie = None;
        if !dont_remember && !disable_refresh && Self::refresh_due(&session) {
            let now = tokens::now();
            let expires = now + Duration::days(1);
            let mut tx = self.store.tx().await?;
            self.store
                .refresh_session(&mut tx, &session.id, expires, now)
                .await?;
            Self::commit(tx).await?;
            session.expires_at = expires;
            session.updated_at = now;
            reply_cookie = Some(self.session_cookie(&session));
        }
        let jwt = self.session_jwt(&session, &user).await?;
        let mut reply = no_store(Reply::json(
            json!({"session": session_json(&session), "user": user_json(&user, false)}),
        ))
        .header(SET_AUTH_JWT, jwt)
        .header(header::ACCESS_CONTROL_EXPOSE_HEADERS, "set-auth-jwt");
        if let Some(cookie) = reply_cookie {
            reply = reply.cookie(cookie);
        }
        Ok(reply)
    }

    pub(super) async fn sign_out(&self, req: &Req) -> Handled {
        if let Some(token) =
            self.jar()
                .read_signed(req.cookie_header(), "session_token", self.secret())
        {
            let mut tx = self.store.tx().await?;
            self.store.delete_session_by_token(&mut tx, &token).await?;
            Self::commit(tx).await?;
        }
        Ok(Reply::json(json!({"success": true}))
            .cookie(self.jar().clear("session_token"))
            .cookie(self.jar().clear("session_data"))
            .cookie(self.jar().clear("dont_remember")))
    }

    pub(super) async fn update_user(&self, req: &Req) -> Handled {
        let (_, user) = self.require_session(req).await?;
        if req.body.contains_key("email") {
            return Err(bad_request(
                "EMAIL_CAN_NOT_BE_UPDATED",
                "Email can not be updated",
            ));
        }
        let mut fields: Vec<(&'static str, Option<String>)> = Vec::new();
        for (key, column) in [
            ("name", "name"),
            ("firstName", "first_name"),
            ("lastName", "last_name"),
        ] {
            if let Some(value) = req.opt_str(key)? {
                fields.push((column, Some(value)));
            }
        }
        for (key, column) in [("image", "image"), ("phoneNumber", "phone_number")] {
            if req.body.contains_key(key) {
                fields.push((column, req.opt_str(key)?));
            }
        }
        if fields.is_empty() {
            return Err(bad_request("NO_FIELDS_TO_UPDATE", "No fields to update"));
        }
        let mut tx = self.store.tx().await?;
        self.store.update_user(&mut tx, &user.id, &fields).await?;
        Self::commit(tx).await?;
        Ok(Reply::json(json!({"status": true})))
    }

    pub(super) async fn change_password(&self, req: &Req) -> Handled {
        let (session, user) = self.require_session(req).await?;
        let current = req.req_str("currentPassword")?;
        let new_password = req.req_str("newPassword")?;
        let revoke = req.opt_bool("revokeOtherSessions")?.unwrap_or(false);
        check_password_length(&new_password)?;
        let mut tx = self.store.tx().await?;
        let Some(stored) = self.store.credential(&mut tx, &user.id).await? else {
            return Err(bad_request(
                "CREDENTIAL_ACCOUNT_NOT_FOUND",
                "Credential account not found",
            ));
        };
        if !verify(current, stored).await {
            return Err(bad_request("INVALID_PASSWORD", "Invalid password"));
        }
        let fresh = hash(new_password).await?;
        self.store.set_credential(&mut tx, &user.id, &fresh).await?;
        let mut new_session = None;
        if revoke {
            self.store
                .delete_user_sessions(&mut tx, &user.id, None)
                .await?;
            new_session = Some(
                self.store
                    .insert_session(
                        &mut tx,
                        &user.id,
                        false,
                        req.ip().as_deref(),
                        req.user_agent().as_deref(),
                        session.active_organization_id.as_deref(),
                    )
                    .await?,
            );
        }
        Self::commit(tx).await?;
        let token = new_session.as_ref().map(|session| session.token.clone());
        let mut reply = Reply::json(json!({"token": token, "user": user_json(&user, false)}));
        if let Some(session) = &new_session {
            reply = reply.cookie(self.session_cookie(session));
        }
        Ok(reply)
    }

    pub(super) async fn list_sessions(&self, req: &Req) -> Handled {
        let (session, user) = self.require_session(req).await?;
        if session.created_at < tokens::now() - Duration::days(1) {
            return Err(error(
                StatusCode::FORBIDDEN,
                "SESSION_NOT_FRESH",
                "Session is not fresh",
            ));
        }
        let mut tx = self.store.tx().await?;
        let sessions = self.store.list_sessions(&mut tx, &user.id).await?;
        Self::commit(tx).await?;
        Ok(Reply::json(Value::Array(
            sessions.iter().map(session_json).collect(),
        )))
    }

    pub(super) async fn revoke_session(&self, req: &Req) -> Handled {
        let (_, user) = self.require_session(req).await?;
        let token = req.req_str("token")?;
        let mut tx = self.store.tx().await?;
        self.store
            .delete_user_session(&mut tx, &user.id, &token)
            .await?;
        Self::commit(tx).await?;
        Ok(Reply::json(json!({"status": true})))
    }

    pub(super) async fn revoke_sessions(&self, req: &Req, keep_current: bool) -> Handled {
        let (session, user) = self.require_session(req).await?;
        let mut tx = self.store.tx().await?;
        self.store
            .delete_user_sessions(
                &mut tx,
                &user.id,
                keep_current.then_some(session.token.as_str()),
            )
            .await?;
        Self::commit(tx).await?;
        Ok(Reply::json(json!({"status": true})))
    }

    pub(super) async fn token(&self, req: &Req) -> Handled {
        let (session, user) = self.require_session(req).await?;
        let jwt = self.session_jwt(&session, &user).await?;
        Ok(Reply::json(json!({"token": jwt})))
    }

    /// `GET /test-callback?callbackUrl=`: hands the JWT, session token and
    /// email to a trusted popup opener in the URL fragment.
    pub(super) async fn test_callback(&self, req: &Req) -> Handled {
        let text = |message: &str| Reply {
            status: StatusCode::BAD_REQUEST,
            payload: Payload::Text(message.to_owned()),
            headers: Vec::new(),
            cookies: Vec::new(),
        };
        let Some(callback) = req.query("callbackUrl").filter(|url| !url.is_empty()) else {
            return Err(text("Missing callbackUrl"));
        };
        let Some(mut callback) = self.trusted_callback(callback) else {
            return Err(text("Invalid callbackUrl"));
        };
        let resolved = self.resolve_session(req).await?;
        let (token, session_token, email) = match &resolved.current {
            Some((session, user)) => (
                self.session_jwt(session, user).await?,
                session.token.clone(),
                user.email.clone(),
            ),
            None => (String::new(), String::new(), "unknown".to_owned()),
        };
        let fragment = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("token", &token)
            .append_pair("sessionToken", &session_token)
            .append_pair("email", &email)
            .finish();
        callback.set_fragment(Some(&fragment));
        let clear = format!(
            "{}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax{}",
            self.jar().name("session_token"),
            if self.config.secure() { "; Secure" } else { "" },
        );
        Ok(Reply::redirect(callback.as_str()).cookie(clear))
    }

    /// `GET /oauth-redirect`: a page that starts social sign-in in a popup.
    pub(super) fn oauth_redirect(&self, req: &Req) -> Reply {
        let callback = req
            .query("callbackURL")
            .filter(|url| !url.is_empty())
            .and_then(|url| self.trusted_callback(url));
        let Some(callback) = callback else {
            return Reply {
                status: StatusCode::BAD_REQUEST,
                payload: Payload::Text("Invalid callbackURL".to_owned()),
                headers: Vec::new(),
                cookies: Vec::new(),
            };
        };
        let base = self.config.auth_base_url();
        let intermediate = format!(
            "{base}/test-callback?callbackUrl={}",
            encode_uri_component(callback.as_str())
        );
        let (endpoint, body) = if req.query("endpoint") == Some("sso") {
            (
                format!("{}/sign-in/sso", self.config.base_path),
                json!({"organizationId": req.query("organizationId"), "callbackURL": intermediate}),
            )
        } else {
            (
                format!("{}/sign-in/social", self.config.base_path),
                json!({"provider": req.query("provider"), "callbackURL": intermediate}),
            )
        };
        let html = format!(
            "<!DOCTYPE html><html><body><p>Redirecting…</p><script>\n    fetch({}, {{\n      method: 'POST',\n      headers: {{ 'Content-Type': 'application/json' }},\n      body: {},\n      credentials: 'include',\n    }})\n    .then(function(r) {{ return r.json(); }})\n    .then(function(data) {{\n      if (data.url) window.location.href = data.url;\n      else document.body.innerText = 'Error: ' + JSON.stringify(data);\n    }})\n    .catch(function(e) {{ document.body.innerText = 'Error: ' + e.message; }});\n  </script></body></html>",
            script_json(&json!(endpoint)),
            script_json(&json!(body.to_string()))
        );
        Reply {
            status: StatusCode::OK,
            payload: Payload::Html(html),
            headers: Vec::new(),
            cookies: Vec::new(),
        }
    }

    /// `iam-better-auth`'s `trustedCallbackUrl`: resolved against the base
    /// URL, http(s), no credentials, trusted origin.
    fn trusted_callback(&self, value: &str) -> Option<url::Url> {
        let base = url::Url::parse(&format!("{}/", self.config.issuer)).ok()?;
        let callback = base.join(value).ok()?;
        (matches!(callback.scheme(), "http" | "https")
            && callback.username().is_empty()
            && callback.password().is_none()
            && self.is_trusted(callback.as_str(), false))
        .then_some(callback)
    }

    /// Sends a verification email for `email` (the gateway must be present).
    pub(super) async fn send_verification(
        &self,
        email_address: &str,
        user_id: &str,
        callback: Option<&str>,
    ) -> Result<(), Reply> {
        let Some(client) = &self.config.email else {
            return Ok(());
        };
        let iat = chrono::Utc::now().timestamp();
        let token = tokens::hs256_sign(
            &json!({"email": email_address.to_lowercase(), "userId": user_id, "iat": iat, "exp": iat + 3600}),
            self.secret(),
        );
        let link = format!(
            "{}/verify-email?token={token}&callbackURL={}",
            self.config.auth_base_url(),
            encode_uri_component(callback.filter(|url| !url.is_empty()).unwrap_or("/"))
        );
        email::send(client, email_address, &email::Kind::Verification, &link)
            .await
            .map_err(|()| send_failed())
    }
}

pub fn send_failed() -> Reply {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "FAILED_TO_SEND_EMAIL",
        "Failed to send email",
    )
}

/// JSON safe to embed in a `<script>` element.
fn script_json(value: &Value) -> String {
    let mut out = String::new();
    for character in value.to_string().chars() {
        match character {
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", u32::from(character));
            }
            _ => out.push(character),
        }
    }
    out
}
