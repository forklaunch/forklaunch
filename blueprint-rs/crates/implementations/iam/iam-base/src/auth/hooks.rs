//! The contract's test-only hooks (section 14), compiled only with the
//! `conformance-hooks` feature and served only when
//! `IAM_CONFORMANCE_HOOKS_TOKEN` is set outside production. Every call needs
//! `x-conformance-token`; without hooks the routes are 404.
#![allow(clippy::result_large_err)]
use super::{
    Auth,
    handlers::{Handled, Reply, Req, error, validation},
    store::NewUser,
};
use axum::http::{Method, StatusCode};
use forklaunch_core::crypto;
use serde_json::json;

impl Auth {
    pub(crate) async fn conformance_hook(&self, req: &Req, route: &str) -> Handled {
        let Some(expected) = self.config.hooks_token.as_deref() else {
            return Ok(Reply::not_found());
        };
        let presented = req.header("x-conformance-token").unwrap_or("");
        if !crypto::ct_eq(presented.as_bytes(), expected.as_bytes()) {
            return Err(error(
                StatusCode::UNAUTHORIZED,
                "UNAUTHORIZED",
                "Unauthorized",
            ));
        }
        match (route, &req.method) {
            ("verify-email", &Method::POST) => {
                let email = req.req_str("email")?;
                let mut tx = self.store.tx().await?;
                if let Some(user) = self.store.user_by_email(&mut tx, &email).await? {
                    self.store.set_email_verified(&mut tx, &user.id).await?;
                }
                Self::commit(tx).await?;
                Ok(Reply::json(json!({"status": true})))
            }
            ("seed-user", &Method::POST) => {
                let email = req.req_str("email")?;
                let name = req.req_str("name")?;
                let first_name = req.req_str("firstName")?;
                let last_name = req.req_str("lastName")?;
                let verified = req.opt_bool("emailVerified")?.unwrap_or(false);
                let hash = req.req_str("passwordHash")?;
                let mut tx = self.store.tx().await?;
                let user = self
                    .store
                    .insert_user(
                        &mut tx,
                        &NewUser {
                            email: &email,
                            name: &name,
                            first_name: &first_name,
                            last_name: &last_name,
                            phone_number: None,
                            image: None,
                            email_verified: verified,
                        },
                    )
                    .await?
                    .ok_or_else(|| validation("seed-user: email already exists"))?;
                // Stored verbatim, in any accepted format.
                self.store.set_credential(&mut tx, &user.id, &hash).await?;
                Self::commit(tx).await?;
                Ok(Reply::json(json!({"userId": user.id})))
            }
            ("password-hash", &Method::GET) => {
                let email = req
                    .query("email")
                    .ok_or_else(|| validation("password-hash: email is required"))?;
                let mut tx = self.store.tx().await?;
                let hash = match self.store.user_by_email(&mut tx, email).await? {
                    Some(user) => self.store.credential(&mut tx, &user.id).await?,
                    None => None,
                };
                Self::commit(tx).await?;
                Ok(Reply::json(json!({"hash": hash})))
            }
            ("rotate-signing-key", &Method::POST) => {
                let kid = self.keys.rotate(&self.store).await?;
                Ok(Reply::json(json!({"kid": kid})))
            }
            _ => Ok(Reply::not_found()),
        }
    }
}
