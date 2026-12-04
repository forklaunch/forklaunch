//! Email verification and password reset (contract section 9.9).
use super::{
    Handled, Reply, Req, bad_request, check_password_length, core::hash, core::send_failed, error,
    forbidden, valid_email, validation, with_param,
};
use crate::auth::{
    Auth,
    cookies::encode_uri_component,
    email,
    tokens::{self, TokenError},
};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const RESET_MESSAGE: &str =
    "If this email exists in our system, check your email for the reset link";

impl Auth {
    pub(super) async fn send_verification_email(&self, req: &Req) -> Handled {
        let started = Instant::now();
        if self.config.email.is_none() {
            return Err(bad_request(
                "VERIFICATION_EMAIL_NOT_ENABLED",
                "Verification email isn't enabled",
            ));
        }
        let address = req.req_str("email")?.trim().to_lowercase();
        if !valid_email(&address) {
            return Err(validation("[body.email] Invalid email address"));
        }
        let callback = req.opt_str("callbackURL")?;
        let resolved = self.resolve_session(req).await?;
        if let Some((_, user)) = resolved.current {
            if user.email != address {
                return Err(bad_request("EMAIL_MISMATCH", "Email mismatch"));
            }
            if user.email_verified {
                return Err(bad_request(
                    "EMAIL_ALREADY_VERIFIED",
                    "Email is already verified",
                ));
            }
            self.send_verification(&user.email, &user.id, callback.as_deref())
                .await?;
            return Ok(Reply::json(json!({"status": true})));
        }
        // Without a session the answer never says whether the address exists.
        let mut tx = self.store.tx().await?;
        let user = self.store.user_by_email(&mut tx, &address).await?;
        Self::commit(tx).await?;
        let mut result = Ok(());
        if let Some(user) = user.filter(|user| !user.email_verified) {
            result = self
                .send_verification(&user.email, &user.id, callback.as_deref())
                .await;
        }
        let floor = Duration::from_millis(500);
        if let Some(left) = floor.checked_sub(started.elapsed()) {
            tokio::time::sleep(left).await;
        }
        result?;
        Ok(Reply::json(json!({"status": true})))
    }

    pub(super) async fn verify_email(&self, req: &Req) -> Handled {
        let callback = req.query("callbackURL").filter(|url| !url.is_empty());
        if let Some(callback) = callback
            && !self.is_trusted(callback, true)
        {
            return Err(forbidden("INVALID_CALLBACK_URL", "Invalid callbackURL"));
        }
        let fail = |code: &str, message: &str| match callback {
            Some(callback) => Reply::redirect(&with_param(callback, "error", code)),
            None => error(StatusCode::UNAUTHORIZED, code, message),
        };
        let Some(token) = req.query("token") else {
            return Err(fail("INVALID_TOKEN", "Invalid token"));
        };
        let claims = match tokens::hs256_verify(token, self.secret()) {
            Ok(claims) => claims,
            Err(TokenError::Expired) => return Err(fail("TOKEN_EXPIRED", "Token expired")),
            Err(TokenError::Invalid) => return Err(fail("INVALID_TOKEN", "Invalid token")),
        };
        let Some(address) = claims.get("email").and_then(Value::as_str) else {
            return Err(fail("INVALID_TOKEN", "Invalid token"));
        };
        let mut tx = self.store.tx().await?;
        let Some(user) = self.store.user_by_email(&mut tx, address).await? else {
            return Err(fail("USER_NOT_FOUND", "User not found"));
        };
        if !user.email_verified {
            self.store.set_email_verified(&mut tx, &user.id).await?;
        }
        Self::commit(tx).await?;
        Ok(match callback {
            Some(callback) => Reply::redirect(callback),
            None => Reply::json(json!({"status": true, "user": null})),
        })
    }

    pub(super) async fn request_password_reset(&self, req: &Req) -> Handled {
        let Some(client) = &self.config.email else {
            return Err(bad_request(
                "RESET_PASSWORD_DISABLED",
                "Reset password isn't enabled",
            ));
        };
        let address = req.req_str("email")?.trim().to_lowercase();
        if !valid_email(&address) {
            return Err(validation("[body.email] Invalid email address"));
        }
        let redirect = req.opt_str("redirectTo")?;
        let mut tx = self.store.tx().await?;
        let user = self.store.user_by_email(&mut tx, &address).await?;
        let mut token = None;
        if let Some(user) = &user {
            let value = tokens::reset_token();
            self.store
                .put_reset_token(&mut tx, &value, &user.id)
                .await?;
            token = Some(value);
        }
        Self::commit(tx).await?;
        if let (Some(user), Some(token)) = (user, token) {
            let link = format!(
                "{}/reset-password/{token}?callbackURL={}",
                self.config.auth_base_url(),
                match redirect.as_deref() {
                    Some(redirect) => encode_uri_component(redirect),
                    None => String::new(),
                }
            );
            email::send(client, &user.email, &email::Kind::Reset, &link)
                .await
                .map_err(|()| send_failed())?;
        }
        Ok(Reply::json(
            json!({"status": true, "message": RESET_MESSAGE}),
        ))
    }

    pub(super) async fn reset_password_link(&self, req: &Req, token: &str) -> Handled {
        let Some(callback) = req.query("callbackURL").filter(|url| !url.is_empty()) else {
            return Err(validation(
                "[query.callbackURL] Invalid input: expected string, received undefined",
            ));
        };
        if !self.is_trusted(callback, true) {
            return Err(forbidden("INVALID_CALLBACK_URL", "Invalid callbackURL"));
        }
        let mut tx = self.store.tx().await?;
        let live = !token.is_empty() && self.store.reset_token_live(&mut tx, token).await?;
        Self::commit(tx).await?;
        Ok(if live {
            Reply::redirect(&with_param(callback, "token", token))
        } else {
            Reply::redirect(&with_param(callback, "error", "INVALID_TOKEN"))
        })
    }

    pub(super) async fn reset_password(&self, req: &Req) -> Handled {
        let token = req
            .opt_str("token")?
            .or_else(|| req.query("token").map(str::to_owned))
            .filter(|token| !token.is_empty());
        let Some(token) = token else {
            return Err(bad_request("INVALID_TOKEN", "Invalid token"));
        };
        let password = req.req_str("newPassword")?;
        check_password_length(&password)?;
        let fresh = hash(password).await?;
        let mut tx = self.store.tx().await?;
        let Some(user_id) = self.store.consume_reset_token(&mut tx, &token).await? else {
            return Err(bad_request("INVALID_TOKEN", "Invalid token"));
        };
        if self.store.user_by_id(&mut tx, &user_id).await?.is_none() {
            return Err(bad_request("USER_NOT_FOUND", "User not found"));
        }
        self.store.set_credential(&mut tx, &user_id, &fresh).await?;
        Self::commit(tx).await?;
        Ok(Reply::json(json!({"status": true})))
    }
}
