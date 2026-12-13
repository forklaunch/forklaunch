//! Opt-in TypeScript credential parsing and verified-session authorization.
pub mod basic;
pub mod hmac;
pub mod jwt;
pub mod session;
use crate::auth::Principal;
use crate::http::{ErrorKind, ErrorResponse};
use forklaunch_core::contract::AccessLevel;
use serde::{Deserialize, Serialize};

/// Preserves omitted versus explicitly empty rule sets from TypeScript configs.
/// The principal must already contain server-resolved grants. This does not
/// authenticate credentials, invoke surfacing callbacks, or validate sessions.
/// HMAC routes have no session and should not call this session authorizer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeScriptRbacPolicy {
    pub allowed_permissions: Option<Vec<String>>,
    pub forbidden_permissions: Option<Vec<String>>,
    pub allowed_roles: Option<Vec<String>>,
    pub forbidden_roles: Option<Vec<String>>,
    pub required_scope: Option<String>,
    #[serde(rename = "scopeHeirarchy", alias = "scopeHierarchy")]
    pub scope_hierarchy: Option<Vec<String>>,
    #[serde(default)]
    pub required_features: Vec<String>,
    #[serde(default)]
    pub require_active_subscription: bool,
}

impl TypeScriptRbacPolicy {
    /// Apply the TypeScript session rules. Check permissions and then roles
    /// when both are configured. Authenticated/internal access skips both.
    /// A required scope must match exactly, even without a hierarchy. A
    /// hierarchy additionally rejects surfaced scopes outside it.
    /// `None` access represents legacy contracts without an access declaration.
    ///
    /// # Errors
    /// Returns the matching 401/403 status and public middleware message.
    /// The caller chooses its HTTP error representation.
    pub fn authorize(
        &self,
        principal: &Principal,
        access: Option<AccessLevel>,
    ) -> Result<(), ErrorResponse> {
        if access == Some(AccessLevel::Public) {
            return Ok(());
        }
        if let Some(required) = &self.required_scope {
            self.check_scope(required, &principal.scopes)?;
        }
        let (check_permissions, check_roles) = self.grant_checks(access)?;
        if check_permissions
            && !granted(
                &principal.permissions,
                self.allowed_permissions.as_deref(),
                self.forbidden_permissions.as_deref(),
            )
        {
            return Err(denied("Invalid Authorization permissions."));
        }
        if check_roles
            && !granted(
                &principal.roles,
                self.allowed_roles.as_deref(),
                self.forbidden_roles.as_deref(),
            )
        {
            return Err(denied("Invalid Authorization roles."));
        }
        if self.require_active_subscription && !principal.active_subscription {
            return Err(denied("Active subscription required."));
        }
        if self
            .required_features
            .iter()
            .any(|feature| !principal.features.contains(feature))
        {
            return Err(denied("Required features not available."));
        }
        Ok(())
    }

    fn check_scope(&self, required: &str, scopes: &[String]) -> Result<(), ErrorResponse> {
        if !scopes.iter().any(|scope| scope == required)
            || self
                .scope_hierarchy
                .as_ref()
                .is_some_and(|hierarchy| scopes.iter().any(|scope| !hierarchy.contains(scope)))
        {
            return Err(denied("Invalid scope for operation."));
        }
        Ok(())
    }

    fn grant_checks(&self, access: Option<AccessLevel>) -> Result<(bool, bool), ErrorResponse> {
        if matches!(
            access,
            Some(AccessLevel::Authenticated | AccessLevel::Internal)
        ) {
            return Ok((false, false));
        }
        let permissions = configured(
            self.allowed_permissions.as_deref(),
            self.forbidden_permissions.as_deref(),
        );
        let roles = configured(
            self.allowed_roles.as_deref(),
            self.forbidden_roles.as_deref(),
        );
        if access == Some(AccessLevel::Protected)
            && !permissions
            && !roles
            && self.required_scope.is_none()
        {
            return Err(ErrorResponse::new(
                ErrorKind::Unauthorized,
                "Invalid Authorization method.",
            ));
        }
        Ok((permissions, roles))
    }
}

fn configured(allowed: Option<&[String]>, forbidden: Option<&[String]>) -> bool {
    allowed.is_some_and(|values| !values.is_empty())
        || forbidden.is_some_and(|values| !values.is_empty())
}
fn granted(grants: &[String], allowed: Option<&[String]>, forbidden: Option<&[String]>) -> bool {
    allowed.is_none_or(|values| values.iter().any(|value| grants.contains(value)))
        && forbidden.is_none_or(|values| !values.iter().any(|value| grants.contains(value)))
}
fn denied(message: &str) -> ErrorResponse {
    ErrorResponse::new(ErrorKind::Forbidden, message)
}

fn authorization_token<'a>(
    header: Option<&'a str>,
    token_prefix: &str,
) -> Result<&'a str, ErrorResponse> {
    let header = header.ok_or_else(|| {
        ErrorResponse::new(ErrorKind::Unauthorized, "Authorization token required.")
    })?;
    let mut parts = header.split(' ');
    let prefix = parts.next().unwrap_or_default();
    let token = parts.next().ok_or_else(invalid_token_format)?;
    if prefix.is_empty() || prefix != token_prefix {
        return Err(invalid_token_format());
    }
    Ok(token)
}

fn invalid_token_format() -> ErrorResponse {
    ErrorResponse::new(
        ErrorKind::Unauthorized,
        "Invalid Authorization token format.",
    )
}
