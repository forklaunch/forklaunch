//! Organizations, members, invitations, teams and dynamic roles (contract
//! sections 8 and 9.4-9.7), following Better Auth's organization plugin.
use super::{
    Handled, Reply, Req, bad_request, forbidden, invitation_json, member_json, member_with_user,
    org_json, role_json, team_json, team_member_json, valid_email, validation,
};
use crate::auth::{
    Auth, access,
    store::{MemberRow, SessionRow, Tx, UserRow},
    tokens,
};
use chrono::Duration;
use serde_json::{Map, Value, json};

const MEMBERSHIP_LIMIT: usize = 100;
const INVITATION_LIMIT: usize = 100;

fn not_member() -> Reply {
    forbidden(
        "USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION",
        "User is not a member of the organization",
    )
}

fn no_active() -> Reply {
    bad_request("NO_ACTIVE_ORGANIZATION", "No active organization")
}

/// Organization status keeps the directory's values (contract section 10).
fn check_status(status: &str, field: &str) -> Result<(), Reply> {
    if matches!(status, "active" | "inactive") {
        Ok(())
    } else {
        Err(validation(&format!(
            "[{field}] Invalid option: expected one of \"active\"|\"inactive\""
        )))
    }
}

/// A role value: a string or an array of strings, stored comma-separated.
fn role_value(value: Option<&Value>) -> Result<String, Reply> {
    match value {
        Some(Value::String(role)) if !role.trim().is_empty() => Ok(role.trim().to_owned()),
        Some(Value::Array(roles)) if !roles.is_empty() => roles
            .iter()
            .map(|role| role.as_str().map(|role| role.trim().to_owned()))
            .collect::<Option<Vec<_>>>()
            .map(|roles| roles.join(","))
            .ok_or_else(|| validation("[body.role] Invalid input")),
        _ => Err(validation("[body.role] Invalid input: expected string")),
    }
}

impl Auth {
    pub(super) async fn organization(&self, req: &Req, route: &str) -> Handled {
        let get = req.method == axum::http::Method::GET;
        let (session, user) = self.require_session(req).await?;
        let mut tx = self.store.tx().await?;
        let reply = match (route, get) {
            ("create", false) => self.org_create(&mut tx, req, &session, &user).await,
            ("check-slug", false) => self.org_check_slug(&mut tx, req).await,
            ("list", true) => {
                let orgs = self.store.orgs_for_user(&mut tx, &user.id).await?;
                Ok(Reply::json(Value::Array(
                    orgs.iter().map(|org| org_json(org, false)).collect(),
                )))
            }
            ("set-active", false) => self.org_set_active(&mut tx, req, &session, &user).await,
            ("get-organization", true) => self.org_get(&mut tx, req, &session, &user, false).await,
            ("get-full-organization", true) => {
                self.org_get(&mut tx, req, &session, &user, true).await
            }
            ("update", false) => self.org_update(&mut tx, req, &session, &user).await,
            ("delete", false) => self.org_delete(&mut tx, req, &session, &user).await,
            ("leave", false) => self.org_leave(&mut tx, req, &session, &user).await,
            ("get-active-member", true) => self.active_member(&mut tx, &session, &user).await,
            ("get-active-member-role", true) => {
                self.active_member_role(&mut tx, req, &session, &user).await
            }
            ("list-members", true) => self.list_members(&mut tx, req, &session, &user).await,
            ("remove-member", false) => self.remove_member(&mut tx, req, &session, &user).await,
            ("update-member-role", false) => {
                self.update_member_role(&mut tx, req, &session, &user).await
            }
            ("has-permission", false) => self.has_permission(&mut tx, req, &session, &user).await,
            ("invite-member", false) => self.invite_member(&mut tx, req, &session, &user).await,
            ("list-invitations", true) => {
                self.list_invitations(&mut tx, req, &session, &user).await
            }
            ("list-user-invitations", true) => self.list_user_invitations(&mut tx, &user).await,
            ("get-invitation", true) => self.get_invitation(&mut tx, req, &user).await,
            ("accept-invitation", false) => {
                self.respond_invitation(&mut tx, req, &session, &user, true)
                    .await
            }
            ("reject-invitation", false) => {
                self.respond_invitation(&mut tx, req, &session, &user, false)
                    .await
            }
            ("cancel-invitation", false) => self.cancel_invitation(&mut tx, req, &user).await,
            ("create-team", false) => self.create_team(&mut tx, req, &session, &user).await,
            ("list-teams", true) => self.list_teams(&mut tx, req, &session, &user).await,
            ("update-team", false) => self.update_team(&mut tx, req, &session, &user).await,
            ("remove-team", false) => self.remove_team(&mut tx, req, &session, &user).await,
            ("set-active-team", false) => self.set_active_team(&mut tx, req, &session, &user).await,
            ("list-user-teams", true) => {
                let teams = self.store.teams_for_user(&mut tx, &user.id).await?;
                Ok(Reply::json(Value::Array(
                    teams.iter().map(team_json).collect(),
                )))
            }
            ("list-team-members", true) => {
                self.list_team_members(&mut tx, req, &session, &user).await
            }
            ("add-team-member", false) => {
                self.team_member_change(&mut tx, req, &session, &user, true)
                    .await
            }
            ("remove-team-member", false) => {
                self.team_member_change(&mut tx, req, &session, &user, false)
                    .await
            }
            ("create-role", false) => self.create_role(&mut tx, req, &session, &user).await,
            ("list-roles", true) => self.list_roles(&mut tx, req, &session, &user).await,
            ("get-role", true) => self.get_role(&mut tx, req, &session, &user).await,
            ("update-role", false) => self.update_role(&mut tx, req, &session, &user).await,
            ("delete-role", false) => self.delete_role(&mut tx, req, &session, &user).await,
            _ => Ok(Reply::not_found()),
        };
        // Errors roll back; successes commit.
        match reply {
            Ok(reply) => {
                Self::commit(tx).await?;
                Ok(reply)
            }
            Err(reply) => Err(reply),
        }
    }

    // ------------------------------------------------------------ helpers

    /// `organizationId` from the body (or query), else the active organization.
    fn org_id(req: &Req, session: &SessionRow, from_query: bool) -> Result<Option<String>, Reply> {
        let explicit = if from_query {
            req.query("organizationId").map(str::to_owned)
        } else {
            req.opt_str("organizationId")?
        };
        Ok(explicit
            .filter(|id| !id.is_empty())
            .or_else(|| session.active_organization_id.clone()))
    }

    /// The caller's membership in `org_id`, or `missing`.
    async fn membership(
        &self,
        tx: &mut Tx<'_>,
        org_id: &str,
        user: &UserRow,
        missing: fn() -> Reply,
    ) -> Result<MemberRow, Reply> {
        self.store
            .member(tx, org_id, &user.id)
            .await?
            .ok_or_else(missing)
    }

    /// The union of grants of a member's roles (built-in and custom).
    async fn grants(
        &self,
        tx: &mut Tx<'_>,
        org_id: &str,
        role: &str,
    ) -> Result<access::Grants, Reply> {
        let mut grants = access::Grants::new();
        let mut custom = None;
        for name in access::role_names(role) {
            let role_grants = if let Some(grants) = access::built_in(name) {
                grants
            } else {
                if custom.is_none() {
                    custom = Some(self.store.roles(tx, org_id).await?);
                }
                match custom
                    .as_ref()
                    .and_then(|roles| roles.iter().find(|row| row.role == name))
                {
                    Some(row) => access::grants_of(&row.permission.0),
                    None => std::collections::BTreeMap::default(),
                }
            };
            for (resource, actions) in role_grants {
                grants.entry(resource).or_default().extend(actions);
            }
        }
        Ok(grants)
    }

    async fn allowed(
        &self,
        tx: &mut Tx<'_>,
        member: &MemberRow,
        required: &[(&str, &str)],
    ) -> Result<bool, Reply> {
        let grants = self
            .grants(tx, &member.organization_id, &member.role)
            .await?;
        Ok(access::covers(&grants, required))
    }

    async fn require(
        &self,
        tx: &mut Tx<'_>,
        member: &MemberRow,
        required: &[(&str, &str)],
        code: &str,
        message: &str,
    ) -> Result<(), Reply> {
        if self.allowed(tx, member, required).await? {
            Ok(())
        } else {
            Err(forbidden(code, message))
        }
    }

    /// Whether every role name exists (built-in or custom in the org).
    async fn roles_exist(
        &self,
        tx: &mut Tx<'_>,
        org_id: &str,
        role: &str,
    ) -> Result<Option<String>, Reply> {
        let custom = self.store.roles(tx, org_id).await?;
        Ok(access::role_names(role)
            .into_iter()
            .find(|name| {
                access::built_in(name).is_none() && !custom.iter().any(|row| row.role == *name)
            })
            .map(str::to_owned))
    }

    async fn users_by_id(
        &self,
        tx: &mut Tx<'_>,
        members: &[MemberRow],
    ) -> Result<Vec<Value>, Reply> {
        let mut out = Vec::with_capacity(members.len());
        for member in members {
            let user = self.store.user_by_id(tx, &member.user_id).await?;
            out.push(member_with_user(member, user.as_ref()));
        }
        Ok(out)
    }

    // ------------------------------------------------------------ organizations

    async fn org_create(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let name = req.req_str("name")?;
        let slug = req.req_str("slug")?;
        let logo = req.opt_str("logo")?;
        let domain = req.opt_str("domain")?;
        let subscription = req
            .opt_str("subscription")?
            .unwrap_or_else(|| "free".to_owned());
        let status = req
            .opt_str("status")?
            .unwrap_or_else(|| "active".to_owned());
        check_status(&status, "body.status")?;
        let metadata = req
            .body
            .get("metadata")
            .filter(|value| !value.is_null())
            .cloned();
        let keep = req
            .opt_bool("keepCurrentActiveOrganization")?
            .unwrap_or(false);
        let exists = || bad_request("ORGANIZATION_ALREADY_EXISTS", "Organization already exists");
        if self.store.org_by_slug(tx, &slug).await?.is_some() {
            return Err(exists());
        }
        let org = self
            .store
            .insert_org(
                tx,
                &name,
                &slug,
                logo.as_deref(),
                metadata.as_ref(),
                domain.as_deref(),
                &subscription,
                &status,
            )
            .await?
            .ok_or_else(exists)?;
        let member = self
            .store
            .insert_member(tx, &org.id, &user.id, "owner")
            .await?;
        let team = self.store.insert_team(tx, &org.id, &org.name).await?;
        self.store.add_team_member(tx, &team.id, &user.id).await?;
        if !keep {
            self.store
                .set_active(tx, &session.id, Some(&org.id), Some(&team.id))
                .await?;
        }
        let mut body = org_json(&org, true);
        body["members"] = json!([member_json(&member)]);
        Ok(Reply::json(body))
    }

    async fn org_check_slug(&self, tx: &mut Tx<'_>, req: &Req) -> Handled {
        let slug = req.req_str("slug")?;
        if self.store.org_by_slug(tx, &slug).await?.is_some() {
            return Err(bad_request(
                "ORGANIZATION_SLUG_ALREADY_TAKEN",
                "Organization slug already taken",
            ));
        }
        Ok(Reply::json(json!({"status": true})))
    }

    async fn org_set_active(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let explicit_null = matches!(req.body.get("organizationId"), Some(Value::Null));
        let slug = req.opt_str("organizationSlug")?;
        let mut id = req.opt_str("organizationId")?;
        if id.is_none()
            && let Some(slug) = &slug
        {
            id = Some(
                self.store
                    .org_by_slug(tx, slug)
                    .await?
                    .ok_or_else(|| bad_request("ORGANIZATION_NOT_FOUND", "Organization not found"))?
                    .id,
            );
        }
        if explicit_null && slug.is_none() {
            self.store.set_active(tx, &session.id, None, None).await?;
            return Ok(Reply::json(Value::Null));
        }
        let Some(id) = id.or_else(|| session.active_organization_id.clone()) else {
            return Ok(Reply::json(Value::Null));
        };
        if self.store.member(tx, &id, &user.id).await?.is_none() {
            return Err(not_member());
        }
        let org = self
            .store
            .org_by_id(tx, &id)
            .await?
            .ok_or_else(|| bad_request("ORGANIZATION_NOT_FOUND", "Organization not found"))?;
        let team = session
            .active_organization_id
            .as_deref()
            .filter(|active| *active == id)
            .and(session.active_team_id.as_deref());
        self.store
            .set_active(tx, &session.id, Some(&org.id), team)
            .await?;
        Ok(Reply::json(org_json(&org, false)))
    }

    async fn org_get(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
        full: bool,
    ) -> Handled {
        let org = if let Some(slug) = req.query("organizationSlug") {
            self.store.org_by_slug(tx, slug).await?
        } else {
            let Some(id) = Self::org_id(req, session, true)? else {
                return Ok(Reply::json(Value::Null));
            };
            self.store.org_by_id(tx, &id).await?
        };
        let org =
            org.ok_or_else(|| bad_request("ORGANIZATION_NOT_FOUND", "Organization not found"))?;
        if self.store.member(tx, &org.id, &user.id).await?.is_none() {
            return Err(not_member());
        }
        let mut body = org_json(&org, false);
        if full {
            let mut members = self.store.members(tx, &org.id).await?;
            if let Some(limit) = req
                .query("membersLimit")
                .and_then(|limit| limit.parse::<usize>().ok())
            {
                members.truncate(limit);
            }
            body["members"] = Value::Array(self.users_by_id(tx, &members).await?);
            let invitations = self.store.invitations(tx, &org.id).await?;
            body["invitations"] = Value::Array(invitations.iter().map(invitation_json).collect());
            let teams = self.store.teams(tx, &org.id).await?;
            body["teams"] = Value::Array(teams.iter().map(team_json).collect());
        }
        Ok(Reply::json(body))
    }

    async fn org_update(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let Some(data) = req.body.get("data").and_then(Value::as_object) else {
            return Err(validation("[body.data] Invalid input: expected object"));
        };
        let org_id = Self::org_id(req, session, false)?.ok_or_else(no_active)?;
        let member = self.membership(tx, &org_id, user, not_member).await?;
        self.require(
            tx,
            &member,
            &[("organization", "update")],
            "YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_ORGANIZATION",
            "You are not allowed to update this organization",
        )
        .await?;
        if let Some(Value::String(slug)) = data.get("slug")
            && let Some(existing) = self.store.org_by_slug(tx, slug).await?
            && existing.id != org_id
        {
            return Err(bad_request(
                "ORGANIZATION_SLUG_ALREADY_TAKEN",
                "Organization slug already taken",
            ));
        }
        for (key, column) in [
            ("name", "name"),
            ("slug", "slug"),
            ("logo", "logo_url"),
            ("metadata", "metadata"),
            ("domain", "domain"),
            ("subscription", "subscription"),
            ("status", "status"),
        ] {
            if let Some(value) = data.get(key) {
                if key != "metadata" && !(value.is_string() || value.is_null()) {
                    return Err(validation(&format!(
                        "[body.data.{key}] Invalid input: expected string"
                    )));
                }
                if value.is_null() && matches!(key, "name" | "slug" | "subscription" | "status") {
                    continue;
                }
                if key == "status" {
                    check_status(value.as_str().unwrap_or_default(), "body.data.status")?;
                }
                self.store
                    .update_org(tx, &org_id, column, value.clone())
                    .await?;
            }
        }
        let org = self
            .store
            .org_by_id(tx, &org_id)
            .await?
            .ok_or_else(|| bad_request("ORGANIZATION_NOT_FOUND", "Organization not found"))?;
        Ok(Reply::json(org_json(&org, false)))
    }

    async fn org_delete(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let org_id = req.req_str("organizationId")?;
        let member = self.membership(tx, &org_id, user, not_member).await?;
        self.require(
            tx,
            &member,
            &[("organization", "delete")],
            "YOU_ARE_NOT_ALLOWED_TO_DELETE_THIS_ORGANIZATION",
            "You are not allowed to delete this organization",
        )
        .await?;
        let org = self
            .store
            .org_by_id(tx, &org_id)
            .await?
            .ok_or_else(|| bad_request("ORGANIZATION_NOT_FOUND", "Organization not found"))?;
        if session.active_organization_id.as_deref() == Some(org_id.as_str()) {
            self.store
                .set_active(tx, &session.id, None, session.active_team_id.as_deref())
                .await?;
        }
        self.store.delete_org(tx, &org_id).await?;
        Ok(Reply::json(org_json(&org, false)))
    }

    /// Whether removing `member` would leave the organization without an owner.
    async fn only_owner(&self, tx: &mut Tx<'_>, member: &MemberRow) -> Result<bool, Reply> {
        if !access::role_names(&member.role).contains(&"owner") {
            return Ok(false);
        }
        let owners = self
            .store
            .members(tx, &member.organization_id)
            .await?
            .into_iter()
            .filter(|other| access::role_names(&other.role).contains(&"owner"))
            .count();
        Ok(owners <= 1)
    }

    async fn org_leave(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let org_id = req.req_str("organizationId")?;
        let member = self
            .membership(tx, &org_id, user, || {
                bad_request("MEMBER_NOT_FOUND", "Member not found")
            })
            .await?;
        if self.only_owner(tx, &member).await? {
            return Err(bad_request(
                "YOU_CANNOT_LEAVE_THE_ORGANIZATION_AS_THE_ONLY_OWNER",
                "You cannot leave the organization as the only owner",
            ));
        }
        self.store.delete_member(tx, &member).await?;
        if session.active_organization_id.as_deref() == Some(org_id.as_str()) {
            self.store.set_active(tx, &session.id, None, None).await?;
        }
        Ok(Reply::json(member_with_user(&member, Some(user))))
    }

    async fn active_member(
        &self,
        tx: &mut Tx<'_>,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let org_id = session
            .active_organization_id
            .clone()
            .ok_or_else(no_active)?;
        let member = self
            .membership(tx, &org_id, user, || {
                bad_request("MEMBER_NOT_FOUND", "Member not found")
            })
            .await?;
        Ok(Reply::json(member_with_user(&member, Some(user))))
    }

    async fn active_member_role(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let org_id = Self::org_id(req, session, true)?.ok_or_else(no_active)?;
        let caller = self
            .membership(tx, &org_id, user, || {
                bad_request("MEMBER_NOT_FOUND", "Member not found")
            })
            .await?;
        let member = match req.query("userId").filter(|id| *id != user.id) {
            Some(other) => self
                .store
                .member(tx, &org_id, other)
                .await?
                .ok_or_else(|| bad_request("MEMBER_NOT_FOUND", "Member not found"))?,
            None => caller,
        };
        Ok(Reply::json(json!({"role": member.role})))
    }

    async fn list_members(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let org_id = match req.query("organizationSlug") {
            Some(slug) => Some(
                self.store
                    .org_by_slug(tx, slug)
                    .await?
                    .ok_or_else(|| bad_request("ORGANIZATION_NOT_FOUND", "Organization not found"))?
                    .id,
            ),
            None => Self::org_id(req, session, true)?,
        }
        .ok_or_else(no_active)?;
        self.membership(tx, &org_id, user, || {
            forbidden(
                "YOU_ARE_NOT_A_MEMBER_OF_THIS_ORGANIZATION",
                "You are not a member of this organization",
            )
        })
        .await?;
        let mut members = self.store.members(tx, &org_id).await?;
        if let (Some(field), Some(value)) = (req.query("filterField"), req.query("filterValue")) {
            let negate = req.query("filterOperator") == Some("ne");
            members.retain(|member| {
                let actual = match field {
                    "role" => member.role.as_str(),
                    "userId" => member.user_id.as_str(),
                    "id" => member.id.as_str(),
                    _ => return true,
                };
                (actual == value) != negate
            });
        }
        if req.query("sortDirection") == Some("desc") {
            members.reverse();
        }
        let total = members.len();
        let offset = req
            .query("offset")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let limit = req
            .query("limit")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(usize::MAX);
        let page: Vec<MemberRow> = members.into_iter().skip(offset).take(limit).collect();
        Ok(Reply::json(
            json!({"members": self.users_by_id(tx, &page).await?, "total": total}),
        ))
    }

    async fn remove_member(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let target = req.req_str("memberIdOrEmail")?;
        let org_id = Self::org_id(req, session, false)?.ok_or_else(no_active)?;
        let caller = self
            .membership(tx, &org_id, user, || {
                bad_request("MEMBER_NOT_FOUND", "Member not found")
            })
            .await?;
        self.require(
            tx,
            &caller,
            &[("member", "delete")],
            "YOU_ARE_NOT_ALLOWED_TO_DELETE_THIS_MEMBER",
            "You are not allowed to delete this member",
        )
        .await?;
        let member = if target.contains('@') {
            match self.store.user_by_email(tx, &target).await? {
                Some(found) => self.store.member(tx, &org_id, &found.id).await?,
                None => None,
            }
        } else {
            self.store
                .member_by_id(tx, &target)
                .await?
                .filter(|member| member.organization_id == org_id)
        };
        let member = member.ok_or_else(|| bad_request("MEMBER_NOT_FOUND", "Member not found"))?;
        let caller_is_owner = access::role_names(&caller.role).contains(&"owner");
        if access::role_names(&member.role).contains(&"owner") {
            if !caller_is_owner {
                return Err(forbidden(
                    "YOU_ARE_NOT_ALLOWED_TO_DELETE_THIS_MEMBER",
                    "You are not allowed to delete this member",
                ));
            }
            if self.only_owner(tx, &member).await? {
                return Err(bad_request(
                    "YOU_CANNOT_LEAVE_THE_ORGANIZATION_AS_THE_ONLY_OWNER",
                    "You cannot leave the organization as the only owner",
                ));
            }
        }
        self.store.delete_member(tx, &member).await?;
        self.store
            .clear_active_org_for_user(tx, &member.user_id, &org_id)
            .await?;
        let removed_user = self.store.user_by_id(tx, &member.user_id).await?;
        Ok(Reply::json(
            json!({"member": member_with_user(&member, removed_user.as_ref())}),
        ))
    }

    async fn update_member_role(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let member_id = req.req_str("memberId")?;
        let role = role_value(req.body.get("role"))?;
        let org_id = Self::org_id(req, session, false)?.ok_or_else(no_active)?;
        let denied = || {
            forbidden(
                "YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_MEMBER",
                "You are not allowed to update this member",
            )
        };
        let caller = self
            .membership(tx, &org_id, user, || {
                bad_request("MEMBER_NOT_FOUND", "Member not found")
            })
            .await?;
        if !self.allowed(tx, &caller, &[("member", "update")]).await? {
            return Err(denied());
        }
        let member = self
            .store
            .member_by_id(tx, &member_id)
            .await?
            .filter(|member| member.organization_id == org_id)
            .ok_or_else(|| bad_request("MEMBER_NOT_FOUND", "Member not found"))?;
        if let Some(missing) = self.roles_exist(tx, &org_id, &role).await? {
            return Err(bad_request(
                "ROLE_NOT_FOUND",
                &format!("ROLE_NOT_FOUND: {missing}"),
            ));
        }
        let caller_is_owner = access::role_names(&caller.role).contains(&"owner");
        let touches_owner = access::role_names(&member.role).contains(&"owner")
            || access::role_names(&role).contains(&"owner");
        if touches_owner && !caller_is_owner {
            return Err(denied());
        }
        if access::role_names(&member.role).contains(&"owner")
            && !access::role_names(&role).contains(&"owner")
            && self.only_owner(tx, &member).await?
        {
            return Err(bad_request(
                "YOU_CANNOT_LEAVE_THE_ORGANIZATION_WITHOUT_AN_OWNER",
                "You cannot leave the organization without an owner",
            ));
        }
        let updated = self
            .store
            .set_member_role(tx, &member.id, &role)
            .await?
            .ok_or_else(|| bad_request("MEMBER_NOT_FOUND", "Member not found"))?;
        Ok(Reply::json(member_json(&updated)))
    }

    async fn has_permission(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let permissions = req
            .body
            .get("permissions")
            .or_else(|| req.body.get("permission"))
            .ok_or_else(|| validation("[body.permissions] Invalid input: expected object"))?;
        let requested = access::requested(permissions)
            .ok_or_else(|| validation("[body.permissions] Invalid input: expected object"))?;
        let org_id = Self::org_id(req, session, false)?.ok_or_else(no_active)?;
        let Some(member) = self.store.member(tx, &org_id, &user.id).await? else {
            return Err(bad_request("MEMBER_NOT_FOUND", "Member not found"));
        };
        let pairs: Vec<(&str, &str)> = requested
            .iter()
            .map(|(resource, action)| (resource.as_str(), action.as_str()))
            .collect();
        let success = self.allowed(tx, &member, &pairs).await?;
        Ok(Reply::json(json!({"error": null, "success": success})))
    }

    // ------------------------------------------------------------ invitations

    async fn invite_member(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let email = req.req_str("email")?.trim().to_lowercase();
        if !valid_email(&email) {
            return Err(validation("[body.email] Invalid email address"));
        }
        let role = role_value(req.body.get("role"))?;
        let resend = req.opt_bool("resend")?.unwrap_or(false);
        let team_id = req.opt_str("teamId")?;
        let org_id = Self::org_id(req, session, false)?.ok_or_else(no_active)?;
        if self.store.org_by_id(tx, &org_id).await?.is_none() {
            return Err(bad_request(
                "ORGANIZATION_NOT_FOUND",
                "Organization not found",
            ));
        }
        self.check_inviter(tx, &org_id, user, &role).await?;
        if let Some(existing) = self.store.user_by_email(tx, &email).await?
            && self
                .store
                .member(tx, &org_id, &existing.id)
                .await?
                .is_some()
        {
            return Err(bad_request(
                "USER_IS_ALREADY_A_MEMBER_OF_THIS_ORGANIZATION",
                "User is already a member of this organization",
            ));
        }
        let now = tokens::now();
        let invitations = self.store.invitations(tx, &org_id).await?;
        let pending: Vec<_> = invitations
            .iter()
            .filter(|invitation| invitation.status == "pending" && invitation.expires_at > now)
            .collect();
        if let Some(existing) = pending.iter().find(|invitation| invitation.email == email) {
            if !resend {
                return Err(bad_request(
                    "USER_IS_ALREADY_INVITED_TO_THIS_ORGANIZATION",
                    "User is already invited to this organization",
                ));
            }
            let extended = self
                .store
                .extend_invitation(tx, &existing.id, now + Duration::hours(48))
                .await?
                .ok_or_else(|| bad_request("INVITATION_NOT_FOUND", "Invitation not found"))?;
            return Ok(Reply::json(invitation_json(&extended)));
        }
        if pending.len() >= INVITATION_LIMIT {
            return Err(forbidden(
                "INVITATION_LIMIT_REACHED",
                "Invitation limit reached",
            ));
        }
        if let Some(team_id) = &team_id
            && self
                .store
                .team(tx, team_id)
                .await?
                .is_none_or(|team| team.organization_id != org_id)
        {
            return Err(bad_request("TEAM_NOT_FOUND", "Team not found"));
        }
        let invitation = self
            .store
            .insert_invitation(
                tx,
                &org_id,
                &email,
                &role,
                &user.id,
                team_id.as_deref(),
                now + Duration::hours(48),
            )
            .await?;
        Ok(Reply::json(invitation_json(&invitation)))
    }

    /// The caller may invite to `org_id` with `role`: a member holding
    /// `invitation:create`, the role exists, and only owners invite owners.
    async fn check_inviter(
        &self,
        tx: &mut Tx<'_>,
        org_id: &str,
        user: &UserRow,
        role: &str,
    ) -> Result<(), Reply> {
        let inviter = self
            .membership(tx, org_id, user, || {
                bad_request("MEMBER_NOT_FOUND", "Member not found")
            })
            .await?;
        self.require(
            tx,
            &inviter,
            &[("invitation", "create")],
            "YOU_ARE_NOT_ALLOWED_TO_INVITE_USERS_TO_THIS_ORGANIZATION",
            "You are not allowed to invite users to this organization",
        )
        .await?;
        if let Some(missing) = self.roles_exist(tx, org_id, role).await? {
            return Err(bad_request(
                "ROLE_NOT_FOUND",
                &format!("ROLE_NOT_FOUND: {missing}"),
            ));
        }
        if access::role_names(role).contains(&"owner")
            && !access::role_names(&inviter.role).contains(&"owner")
        {
            return Err(forbidden(
                "YOU_ARE_NOT_ALLOWED_TO_INVITE_USER_WITH_THIS_ROLE",
                "You are not allowed to invite a user with this role",
            ));
        }
        Ok(())
    }

    async fn list_invitations(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let org_id = Self::org_id(req, session, true)?.ok_or_else(no_active)?;
        self.membership(tx, &org_id, user, || {
            forbidden(
                "YOU_ARE_NOT_A_MEMBER_OF_THIS_ORGANIZATION",
                "You are not a member of this organization",
            )
        })
        .await?;
        let invitations = self.store.invitations(tx, &org_id).await?;
        Ok(Reply::json(Value::Array(
            invitations.iter().map(invitation_json).collect(),
        )))
    }

    async fn list_user_invitations(&self, tx: &mut Tx<'_>, user: &UserRow) -> Handled {
        if !user.email_verified {
            return Err(forbidden(
                "EMAIL_VERIFICATION_REQUIRED_FOR_INVITATION",
                "Email verification required to view or list invitations for the session email",
            ));
        }
        let invitations = self
            .store
            .pending_invitations_for_email(tx, &user.email)
            .await?;
        let mut out = Vec::with_capacity(invitations.len());
        for invitation in &invitations {
            let mut value = invitation_json(invitation);
            if let Some(org) = self
                .store
                .org_by_id(tx, &invitation.organization_id)
                .await?
            {
                value["organizationName"] = json!(org.name);
            }
            out.push(value);
        }
        Ok(Reply::json(Value::Array(out)))
    }

    async fn get_invitation(&self, tx: &mut Tx<'_>, req: &Req, user: &UserRow) -> Handled {
        let id = req.query("id").ok_or_else(|| {
            validation("[query.id] Invalid input: expected string, received undefined")
        })?;
        let not_found = || bad_request("INVITATION_NOT_FOUND", "Invitation not found");
        let invitation = self
            .store
            .invitation(tx, id)
            .await?
            .filter(|invitation| {
                invitation.status == "pending" && invitation.expires_at > tokens::now()
            })
            .ok_or_else(not_found)?;
        if invitation.email != user.email {
            return Err(forbidden(
                "YOU_ARE_NOT_THE_RECIPIENT_OF_THE_INVITATION",
                "You are not the recipient of the invitation",
            ));
        }
        if !user.email_verified {
            return Err(forbidden(
                "EMAIL_VERIFICATION_REQUIRED_FOR_INVITATION",
                "Email verification required to view or list invitations for the session email",
            ));
        }
        let org = self
            .store
            .org_by_id(tx, &invitation.organization_id)
            .await?
            .ok_or_else(not_found)?;
        let inviter = self.store.user_by_id(tx, &invitation.inviter_id).await?;
        let mut value = invitation_json(&invitation);
        value["organizationName"] = json!(org.name);
        value["organizationSlug"] = json!(org.slug);
        value["inviterEmail"] = json!(inviter.map(|inviter| inviter.email));
        Ok(Reply::json(value))
    }

    async fn respond_invitation(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
        accept: bool,
    ) -> Handled {
        let id = req.req_str("invitationId")?;
        let invitation = self
            .store
            .invitation(tx, &id)
            .await?
            .filter(|invitation| {
                invitation.status == "pending" && invitation.expires_at > tokens::now()
            })
            .ok_or_else(|| bad_request("INVITATION_NOT_FOUND", "Invitation not found"))?;
        if invitation.email != user.email {
            return Err(forbidden(
                "YOU_ARE_NOT_THE_RECIPIENT_OF_THE_INVITATION",
                "You are not the recipient of the invitation",
            ));
        }
        if !user.email_verified {
            return Err(forbidden(
                "EMAIL_VERIFICATION_REQUIRED_BEFORE_ACCEPTING_OR_REJECTING_INVITATION",
                "Email verification required before accepting or rejecting invitation",
            ));
        }
        if !accept {
            let rejected = self
                .store
                .set_invitation_status(tx, &id, "rejected")
                .await?
                .ok_or_else(|| bad_request("INVITATION_NOT_FOUND", "Invitation not found"))?;
            return Ok(Reply::json(
                json!({"invitation": invitation_json(&rejected), "member": null}),
            ));
        }
        if self
            .store
            .members(tx, &invitation.organization_id)
            .await?
            .len()
            >= MEMBERSHIP_LIMIT
        {
            return Err(forbidden(
                "ORGANIZATION_MEMBERSHIP_LIMIT_REACHED",
                "Organization membership limit reached",
            ));
        }
        let member = match self
            .store
            .member(tx, &invitation.organization_id, &user.id)
            .await?
        {
            Some(member) => member,
            None => {
                self.store
                    .insert_member(tx, &invitation.organization_id, &user.id, &invitation.role)
                    .await?
            }
        };
        if let Some(team_id) = &invitation.team_id {
            self.store.add_team_member(tx, team_id, &user.id).await?;
        }
        let accepted = self
            .store
            .set_invitation_status(tx, &id, "accepted")
            .await?
            .ok_or_else(|| bad_request("INVITATION_NOT_FOUND", "Invitation not found"))?;
        self.store
            .set_active(
                tx,
                &session.id,
                Some(&invitation.organization_id),
                session.active_team_id.as_deref(),
            )
            .await?;
        Ok(Reply::json(
            json!({"invitation": invitation_json(&accepted), "member": member_json(&member)}),
        ))
    }

    async fn cancel_invitation(&self, tx: &mut Tx<'_>, req: &Req, user: &UserRow) -> Handled {
        let id = req.req_str("invitationId")?;
        let invitation = self
            .store
            .invitation(tx, &id)
            .await?
            .ok_or_else(|| bad_request("INVITATION_NOT_FOUND", "Invitation not found"))?;
        let member = self
            .membership(tx, &invitation.organization_id, user, || {
                bad_request("MEMBER_NOT_FOUND", "Member not found")
            })
            .await?;
        self.require(
            tx,
            &member,
            &[("invitation", "cancel")],
            "YOU_ARE_NOT_ALLOWED_TO_CANCEL_THIS_INVITATION",
            "You are not allowed to cancel this invitation",
        )
        .await?;
        let canceled = self
            .store
            .set_invitation_status(tx, &id, "canceled")
            .await?
            .ok_or_else(|| bad_request("INVITATION_NOT_FOUND", "Invitation not found"))?;
        Ok(Reply::json(invitation_json(&canceled)))
    }

    // ------------------------------------------------------------ teams

    async fn create_team(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let name = req.req_str("name")?;
        let org_id = Self::org_id(req, session, false)?.ok_or_else(no_active)?;
        let member = self
            .membership(tx, &org_id, user, || {
                forbidden(
                    "YOU_ARE_NOT_ALLOWED_TO_CREATE_TEAMS_IN_THIS_ORGANIZATION",
                    "You are not allowed to create teams in this organization",
                )
            })
            .await?;
        self.require(
            tx,
            &member,
            &[("team", "create")],
            "YOU_ARE_NOT_ALLOWED_TO_CREATE_TEAMS_IN_THIS_ORGANIZATION",
            "You are not allowed to create teams in this organization",
        )
        .await?;
        let team = self.store.insert_team(tx, &org_id, &name).await?;
        Ok(Reply::json(team_json(&team)))
    }

    async fn list_teams(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let org_id = Self::org_id(req, session, true)?.ok_or_else(no_active)?;
        self.membership(tx, &org_id, user, || {
            forbidden(
                "YOU_ARE_NOT_A_MEMBER_OF_THIS_ORGANIZATION",
                "You are not a member of this organization",
            )
        })
        .await?;
        let teams = self.store.teams(tx, &org_id).await?;
        Ok(Reply::json(Value::Array(
            teams.iter().map(team_json).collect(),
        )))
    }

    /// The team named by `teamId` and the caller's membership in its org.
    async fn team_and_member(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        user: &UserRow,
    ) -> Result<(crate::auth::store::TeamRow, MemberRow), Reply> {
        let team_id = req.req_str("teamId")?;
        let team = self
            .store
            .team(tx, &team_id)
            .await?
            .ok_or_else(|| bad_request("TEAM_NOT_FOUND", "Team not found"))?;
        if let Some(org_id) = req.opt_str("organizationId")?
            && org_id != team.organization_id
        {
            return Err(bad_request("TEAM_NOT_FOUND", "Team not found"));
        }
        let member = self
            .membership(tx, &team.organization_id, user, not_member)
            .await?;
        Ok((team, member))
    }

    async fn update_team(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        _session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let (team, member) = self.team_and_member(tx, req, user).await?;
        self.require(
            tx,
            &member,
            &[("team", "update")],
            "YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_TEAM",
            "You are not allowed to update this team",
        )
        .await?;
        let name = req
            .body
            .get("data")
            .and_then(|data| data.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let updated = match name {
            Some(name) => self
                .store
                .rename_team(tx, &team.id, &name)
                .await?
                .unwrap_or(team),
            None => team,
        };
        Ok(Reply::json(team_json(&updated)))
    }

    async fn remove_team(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        _session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let (team, member) = self.team_and_member(tx, req, user).await?;
        self.require(
            tx,
            &member,
            &[("team", "delete")],
            "YOU_ARE_NOT_ALLOWED_TO_DELETE_THIS_TEAM",
            "You are not allowed to delete this team",
        )
        .await?;
        if self.store.teams(tx, &team.organization_id).await?.len() <= 1 {
            return Err(bad_request(
                "UNABLE_TO_REMOVE_LAST_TEAM",
                "Unable to remove last team",
            ));
        }
        self.store.delete_team(tx, &team.id).await?;
        Ok(Reply::json(
            json!({"message": "Team removed successfully."}),
        ))
    }

    async fn set_active_team(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        if matches!(req.body.get("teamId"), None | Some(Value::Null)) {
            self.store
                .set_active(
                    tx,
                    &session.id,
                    session.active_organization_id.as_deref(),
                    None,
                )
                .await?;
            return Ok(Reply::json(Value::Null));
        }
        let team_id = req.req_str("teamId")?;
        let team = self
            .store
            .team(tx, &team_id)
            .await?
            .ok_or_else(|| bad_request("TEAM_NOT_FOUND", "Team not found"))?;
        if self
            .store
            .team_member(tx, &team.id, &user.id)
            .await?
            .is_none()
        {
            return Err(forbidden(
                "USER_IS_NOT_A_MEMBER_OF_THE_TEAM",
                "User is not a member of the team",
            ));
        }
        self.store
            .set_active(
                tx,
                &session.id,
                session.active_organization_id.as_deref(),
                Some(&team.id),
            )
            .await?;
        Ok(Reply::json(team_json(&team)))
    }

    async fn list_team_members(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let team_id = req
            .query("teamId")
            .map(str::to_owned)
            .or_else(|| session.active_team_id.clone())
            .ok_or_else(|| {
                bad_request(
                    "YOU_DO_NOT_HAVE_AN_ACTIVE_TEAM",
                    "You do not have an active team",
                )
            })?;
        if self
            .store
            .team_member(tx, &team_id, &user.id)
            .await?
            .is_none()
        {
            return Err(bad_request(
                "USER_IS_NOT_A_MEMBER_OF_THE_TEAM",
                "User is not a member of the team",
            ));
        }
        let members = self.store.team_members(tx, &team_id).await?;
        Ok(Reply::json(Value::Array(
            members.iter().map(team_member_json).collect(),
        )))
    }

    async fn team_member_change(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        _session: &SessionRow,
        user: &UserRow,
        add: bool,
    ) -> Handled {
        let target = req.req_str("userId")?;
        let (team, member) = self.team_and_member(tx, req, user).await?;
        let (code, message) = if add {
            (
                "YOU_ARE_NOT_ALLOWED_TO_CREATE_A_NEW_TEAM_MEMBER",
                "You are not allowed to create a new member",
            )
        } else {
            (
                "YOU_ARE_NOT_ALLOWED_TO_REMOVE_A_TEAM_MEMBER",
                "You are not allowed to remove a team member",
            )
        };
        self.require(tx, &member, &[("team", "update")], code, message)
            .await?;
        if self
            .store
            .member(tx, &team.organization_id, &target)
            .await?
            .is_none()
        {
            return Err(bad_request(
                "USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION",
                "User is not a member of the organization",
            ));
        }
        if add {
            let added = self.store.add_team_member(tx, &team.id, &target).await?;
            Ok(Reply::json(team_member_json(&added)))
        } else {
            self.store.remove_team_member(tx, &team.id, &target).await?;
            Ok(Reply::json(
                json!({"message": "Team member removed successfully."}),
            ))
        }
    }

    // ------------------------------------------------------------ dynamic roles

    async fn role_context(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
        from_query: bool,
    ) -> Result<MemberRow, Reply> {
        let org_id = Self::org_id(req, session, from_query)?.ok_or_else(no_active)?;
        self.membership(tx, &org_id, user, || {
            forbidden(
                "YOU_ARE_NOT_A_MEMBER_OF_THIS_ORGANIZATION",
                "You are not a member of this organization",
            )
        })
        .await
    }

    async fn create_role(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let role = req.req_str("role")?.trim().to_owned();
        let permission = req
            .body
            .get("permission")
            .filter(|value| value.is_object())
            .cloned()
            .ok_or_else(|| validation("[body.permission] Invalid input: expected object"))?;
        let member = self.role_context(tx, req, session, user, false).await?;
        self.require(
            tx,
            &member,
            &[("ac", "create")],
            "YOU_ARE_NOT_ALLOWED_TO_CREATE_A_ROLE",
            "You are not allowed to create a role",
        )
        .await?;
        if role.is_empty() || role.contains(',') {
            return Err(bad_request("INVALID_ROLE_NAME", "Role name is invalid"));
        }
        if access::built_in(&role).is_some() {
            return Err(bad_request(
                "ROLE_NAME_IS_ALREADY_TAKEN",
                "That role name is already taken",
            ));
        }
        if !access::valid_permission(&permission) {
            return Err(bad_request(
                "INVALID_RESOURCE",
                "The provided permission includes an invalid resource",
            ));
        }
        let row = self
            .store
            .insert_role(tx, &member.organization_id, &role, &permission)
            .await?
            .ok_or_else(|| {
                bad_request(
                    "ROLE_NAME_IS_ALREADY_TAKEN",
                    "That role name is already taken",
                )
            })?;
        Ok(Reply::json(
            json!({"success": true, "roleData": role_json(&row), "statements": permission}),
        ))
    }

    async fn list_roles(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let member = self.role_context(tx, req, session, user, true).await?;
        self.require(
            tx,
            &member,
            &[("ac", "read")],
            "YOU_ARE_NOT_ALLOWED_TO_LIST_A_ROLE",
            "You are not allowed to list a role",
        )
        .await?;
        let roles = self.store.roles(tx, &member.organization_id).await?;
        Ok(Reply::json(Value::Array(
            roles.iter().map(role_json).collect(),
        )))
    }

    async fn get_role(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let member = self.role_context(tx, req, session, user, true).await?;
        self.require(
            tx,
            &member,
            &[("ac", "read")],
            "YOU_ARE_NOT_ALLOWED_TO_READ_A_ROLE",
            "You are not allowed to read a role",
        )
        .await?;
        let row = self
            .store
            .role(
                tx,
                &member.organization_id,
                req.query("roleName"),
                req.query("roleId"),
            )
            .await?
            .ok_or_else(|| bad_request("ROLE_NOT_FOUND", "Role not found"))?;
        Ok(Reply::json(role_json(&row)))
    }

    fn role_selector(req: &Req) -> Result<(Option<String>, Option<String>), Reply> {
        let name = req.opt_str("roleName")?;
        let id = req.opt_str("roleId")?;
        if name.is_none() && id.is_none() {
            return Err(validation(
                "[body.roleName] Invalid input: expected string, received undefined",
            ));
        }
        Ok((name, id))
    }

    async fn update_role(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let (name, id) = Self::role_selector(req)?;
        let data = req
            .body
            .get("data")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_else(Map::new);
        let member = self.role_context(tx, req, session, user, false).await?;
        self.require(
            tx,
            &member,
            &[("ac", "update")],
            "YOU_ARE_NOT_ALLOWED_TO_UPDATE_A_ROLE",
            "You are not allowed to update a role",
        )
        .await?;
        let row = self
            .store
            .role(tx, &member.organization_id, name.as_deref(), id.as_deref())
            .await?
            .ok_or_else(|| bad_request("ROLE_NOT_FOUND", "Role not found"))?;
        let permission = match data.get("permission") {
            Some(permission) if access::valid_permission(permission) => permission.clone(),
            Some(_) => {
                return Err(bad_request(
                    "INVALID_RESOURCE",
                    "The provided permission includes an invalid resource",
                ));
            }
            None => row.permission.0.clone(),
        };
        let new_name = match data.get("roleName") {
            Some(Value::String(new_name)) if new_name != &row.role => {
                if access::built_in(new_name).is_some()
                    || self
                        .store
                        .role(tx, &member.organization_id, Some(new_name), None)
                        .await?
                        .is_some()
                {
                    return Err(bad_request(
                        "ROLE_NAME_IS_ALREADY_TAKEN",
                        "That role name is already taken",
                    ));
                }
                new_name.clone()
            }
            _ => row.role.clone(),
        };
        let updated = self
            .store
            .update_role(tx, &row.id, &new_name, &permission)
            .await?
            .ok_or_else(|| bad_request("ROLE_NOT_FOUND", "Role not found"))?;
        Ok(Reply::json(
            json!({"success": true, "roleData": role_json(&updated)}),
        ))
    }

    async fn delete_role(
        &self,
        tx: &mut Tx<'_>,
        req: &Req,
        session: &SessionRow,
        user: &UserRow,
    ) -> Handled {
        let (name, id) = Self::role_selector(req)?;
        if name
            .as_deref()
            .is_some_and(|name| access::built_in(name).is_some())
        {
            return Err(bad_request(
                "CANNOT_DELETE_A_PRE_DEFINED_ROLE",
                "Cannot delete a pre-defined role",
            ));
        }
        let member = self.role_context(tx, req, session, user, false).await?;
        self.require(
            tx,
            &member,
            &[("ac", "delete")],
            "YOU_ARE_NOT_ALLOWED_TO_DELETE_A_ROLE",
            "You are not allowed to delete a role",
        )
        .await?;
        let row = self
            .store
            .role(tx, &member.organization_id, name.as_deref(), id.as_deref())
            .await?
            .ok_or_else(|| bad_request("ROLE_NOT_FOUND", "Role not found"))?;
        let assigned = self
            .store
            .members(tx, &member.organization_id)
            .await?
            .iter()
            .any(|other| access::role_names(&other.role).contains(&row.role.as_str()));
        if assigned {
            return Err(bad_request(
                "ROLE_IS_ASSIGNED_TO_MEMBERS",
                "Cannot delete a role that is assigned to members. Please reassign the members to a different role first",
            ));
        }
        self.store.delete_role(tx, &row.id).await?;
        Ok(Reply::json(json!({"success": true})))
    }
}
