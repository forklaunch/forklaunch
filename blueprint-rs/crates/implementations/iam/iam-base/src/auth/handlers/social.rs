//! Google sign-in (contract section 9.3).
use super::{Handled, Reply, Req, error, validation, with_param};
use crate::auth::{
    Auth, google,
    store::{NewUser, Tx, UserRow},
    tokens,
};
use axum::http::StatusCode;
use serde_json::{Value, json};

impl Auth {
    pub(super) async fn sign_in_social(&self, req: &Req) -> Handled {
        let provider = req.req_str("provider")?;
        if req.body.contains_key("idToken") {
            // The ID-token variant is out of scope (section 9.3).
            return Err(error(
                StatusCode::UNAUTHORIZED,
                "INVALID_TOKEN",
                "Invalid token",
            ));
        }
        if provider != "google" || !self.google.enabled() {
            return Err(error(
                StatusCode::NOT_FOUND,
                "PROVIDER_NOT_FOUND",
                "Provider not found",
            ));
        }
        let scopes: Vec<String> = match req.body.get("scopes") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or_else(|| {
                    validation("[body.scopes] Invalid input: expected array of strings")
                })?,
            Some(_) => return Err(validation("[body.scopes] Invalid input: expected array")),
        };
        let login_hint = req.opt_str("loginHint")?;
        let state = tokens::oauth_state();
        let verifier = tokens::code_verifier();
        let record = json!({
            "callbackURL": req.opt_str("callbackURL")?.filter(|url| !url.is_empty()),
            "errorURL": req.opt_str("errorCallbackURL")?.filter(|url| !url.is_empty()),
            "newUserURL": req.opt_str("newUserCallbackURL")?.filter(|url| !url.is_empty()),
            "codeVerifier": verifier,
            "requestSignUp": req.opt_bool("requestSignUp")?.unwrap_or(false),
        });
        let redirect_uri = self.redirect_uri();
        let url = self
            .google
            .authorize_url(
                &redirect_uri,
                &state,
                &verifier,
                &scopes,
                login_hint.as_deref(),
            )
            .ok_or_else(|| {
                error(
                    StatusCode::NOT_FOUND,
                    "PROVIDER_NOT_FOUND",
                    "Provider not found",
                )
            })?;
        let mut tx = self.store.tx().await?;
        self.store.put_oauth_state(&mut tx, &state, &record).await?;
        Self::commit(tx).await?;
        Ok(Reply::json(json!({"url": url, "redirect": true}))
            .header(axum::http::header::LOCATION, url.clone())
            .cookie(self.jar().signed("state", &state, self.secret(), Some(300))))
    }

    fn redirect_uri(&self) -> String {
        format!("{}/callback/google", self.config.auth_base_url())
    }

    pub(super) async fn callback_google(&self, req: &Req) -> Handled {
        let field = |name: &str| {
            req.body
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| req.query(name).map(str::to_owned))
        };
        let default_error = format!("{}/error", self.config.auth_base_url());
        let Some(state) = field("state").filter(|state| !state.is_empty()) else {
            return Ok(Reply::redirect(&with_param(
                &default_error,
                "error",
                "state_not_found",
            )));
        };
        let mut tx = self.store.tx().await?;
        let record = self.store.take_oauth_state(&mut tx, &state).await?;
        Self::commit(tx).await?;
        let cookie_state = self
            .jar()
            .read_signed(req.cookie_header(), "state", self.secret());
        let Some(record) = record.filter(|_| cookie_state.as_deref() == Some(state.as_str()))
        else {
            return Ok(Reply::redirect(&with_param(
                &default_error,
                "error",
                "state_mismatch",
            )));
        };
        let text = |name: &str| record.get(name).and_then(Value::as_str).map(str::to_owned);
        let error_url = text("errorURL").unwrap_or(default_error);
        let fail = |code: &str| -> Handled {
            Ok(Reply::redirect(&with_param(&error_url, "error", code))
                .cookie(self.jar().clear("state")))
        };
        if let Some(provider_error) = field("error") {
            return fail(&provider_error);
        }
        let Some(code) = field("code") else {
            return fail("no_code");
        };
        let verifier = text("codeVerifier").unwrap_or_default();
        let Ok((profile, scope)) = self
            .google
            .exchange(&code, &verifier, &self.redirect_uri())
            .await
        else {
            return fail("invalid_code");
        };
        let mut tx = self.store.tx().await?;
        let (user, is_new) = match self
            .google_user(&mut tx, &profile, scope.as_deref())
            .await?
        {
            Ok(found) => found,
            Err(code) => return fail(code),
        };

        let session = self
            .store
            .insert_session(
                &mut tx,
                &user.id,
                false,
                req.ip().as_deref(),
                req.user_agent().as_deref(),
                None,
            )
            .await?;
        Self::commit(tx).await?;
        let target = if is_new { text("newUserURL") } else { None }
            .or_else(|| text("callbackURL"))
            .unwrap_or_else(|| self.config.issuer.clone());
        let target = if target.starts_with('/') {
            format!("{}{target}", self.config.issuer)
        } else {
            target
        };
        Ok(Reply::redirect(&target)
            .cookie(self.session_cookie(&session))
            .cookie(self.jar().clear("state")))
    }

    /// The user a verified Google profile signs in as: the linked account,
    /// else an existing account with the same email when Google and the
    /// account both say the email is verified (Better Auth's implicit
    /// linking), else a new user. `Err` carries the callback error code.
    async fn google_user(
        &self,
        tx: &mut Tx<'_>,
        profile: &google::GoogleProfile,
        scope: Option<&str>,
    ) -> Result<Result<(UserRow, bool), &'static str>, Reply> {
        if let Some(user_id) = self
            .store
            .identity_user(tx, google::ISSUER, &profile.sub)
            .await?
        {
            return Ok(self
                .store
                .user_by_id(tx, &user_id)
                .await?
                .map(|user| (user, false))
                .ok_or("unable_to_get_user_info"));
        }
        if let Some(existing) = self.store.user_by_email(tx, &profile.email).await? {
            if !(profile.email_verified && existing.email_verified) {
                return Ok(Err("account_not_linked"));
            }
            self.store
                .link_identity(
                    tx,
                    google::ISSUER,
                    &profile.sub,
                    &existing.id,
                    "google",
                    scope,
                )
                .await?;
            return Ok(Ok((existing, false)));
        }
        let name = profile.name.clone().unwrap_or_default();
        let new_user = NewUser {
            email: &profile.email,
            name: &name,
            first_name: profile.given_name.as_deref().unwrap_or(""),
            last_name: profile.family_name.as_deref().unwrap_or(""),
            phone_number: None,
            image: profile.picture.as_deref(),
            email_verified: profile.email_verified,
        };
        let Some(created) = self.store.insert_user(tx, &new_user).await? else {
            return Ok(Err("unable_to_create_user"));
        };
        self.store
            .link_identity(
                tx,
                google::ISSUER,
                &profile.sub,
                &created.id,
                "google",
                scope,
            )
            .await?;
        Ok(Ok((created, true)))
    }
}
