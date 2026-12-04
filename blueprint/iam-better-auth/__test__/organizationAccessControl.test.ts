import { describe, expect, it } from 'vitest';
import {
  adminRole,
  editorRole,
  ownerRole,
  viewerRole
} from '../domain/utils/organizationAccessControl.util';

// Each role is checked with Better Auth's own authorize(), the call its
// organization plugin makes before inviting, updating or deleting.
const can = <R extends { authorize: (request: never) => { success: boolean } }>(
  role: R,
  request: Parameters<R['authorize']>[0]
) => role.authorize(request).success;

describe('organization roles', () => {
  it('lets an owner manage the organization, its members, teams and roles', () => {
    expect(can(ownerRole, { invitation: ['create', 'cancel'] })).toBe(true);
    expect(can(ownerRole, { organization: ['update', 'delete'] })).toBe(true);
    expect(can(ownerRole, { member: ['create', 'update', 'delete'] })).toBe(
      true
    );
    expect(can(ownerRole, { team: ['create', 'update', 'delete'] })).toBe(true);
    expect(can(ownerRole, { ac: ['create', 'read', 'update', 'delete'] })).toBe(
      true
    );
  });

  it('lets an admin invite and manage members, but not delete the organization', () => {
    expect(can(adminRole, { invitation: ['create'] })).toBe(true);
    expect(can(adminRole, { member: ['update'] })).toBe(true);
    expect(can(adminRole, { organization: ['delete'] })).toBe(false);
  });

  it('gives editors and viewers no organization management', () => {
    for (const role of [editorRole, viewerRole]) {
      expect(can(role, { invitation: ['create'] })).toBe(false);
      expect(can(role, { organization: ['update'] })).toBe(false);
      expect(can(role, { member: ['update'] })).toBe(false);
    }
  });

  it('keeps the platform permissions each role had', () => {
    expect(can(ownerRole, { platform: ['platform:read'] })).toBe(true);
    expect(can(viewerRole, { platform: ['platform:read'] })).toBe(true);
  });
});
