import { organizationRoleStatements } from './organizationRoleStatements.util';
import { PERMISSIONS, ROLES } from '@forklaunch/blueprint-core';
import { createAccessControl } from 'better-auth/plugins/access';
import {
  adminAc,
  defaultStatements,
  memberAc,
  ownerAc
} from 'better-auth/plugins/organization/access';

// Better Auth checks organization actions (invite, update the organization,
// change a member's role, teams, custom roles) against these statements. The
// roles carry Better Auth's own defaults for those actions plus ForkLaunch's
// `platform` permissions. Built from `platform` alone, an owner could not
// invite anyone or manage their own organization.
const statement = {
  ...defaultStatements,
  platform: [PERMISSIONS.PLATFORM_READ, PERMISSIONS.PLATFORM_WRITE]
} as const;

export const ac = createAccessControl(statement);

export const ownerRole = ac.newRole({
  ...ownerAc.statements,
  ...organizationRoleStatements.owner
});
export const adminRole = ac.newRole({
  ...adminAc.statements,
  ...organizationRoleStatements[ROLES.ADMIN]
});
export const editorRole = ac.newRole({
  ...memberAc.statements,
  ...organizationRoleStatements[ROLES.EDITOR]
});
export const viewerRole = ac.newRole({
  ...memberAc.statements,
  ...organizationRoleStatements[ROLES.VIEWER]
});
export const systemRole = ac.newRole({
  ...memberAc.statements,
  ...organizationRoleStatements[ROLES.SYSTEM]
});
