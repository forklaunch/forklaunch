import { sqlBaseProperties } from '@forklaunch/blueprint-core';
import { defineComplianceEntity, fp } from '@forklaunch/core/persistence';
import { OrganizationStatus } from '../../domain/enum/organizationStatus.enum';
import { User } from './user.entity';

export const Organization = defineComplianceEntity({
  name: 'Organization',
  properties: {
    ...sqlBaseProperties,
    name: fp.string().compliance('none'),
    // Better Auth organization slug; null for directory-created organizations.
    slug: fp.string().unique().nullable().compliance('none'),
    metadata: fp.json<Record<string, unknown>>().nullable().compliance('none'),
    users: () => fp.oneToMany(User).mappedBy('organization'),
    domain: fp.string().nullable().compliance('none'),
    // Served as `logo` on the auth API.
    logoUrl: fp.string().nullable().compliance('none'),
    // Not unique: every Better Auth organization starts on `free`.
    subscription: fp.string().default('free').compliance('none'),
    providerFields: fp.json().nullable().compliance('none'),
    status: fp
      .enum(() => OrganizationStatus)
      .default(OrganizationStatus.ACTIVE)
      .compliance('none')
  }
});
