import { sqlBaseProperties } from '@forklaunch/blueprint-core';
import {
  defineComplianceEntity,
  fp,
  RetentionDuration
} from '@forklaunch/core/persistence';
import { Organization } from './organization.entity';
import { Role } from './role.entity';

export const User = defineComplianceEntity({
  name: 'User',
  // Kept while the account is open; deleted 30 days after it is closed.
  // Close an account by setting `deletedAt` (deleting the row outright still
  // works). Rows with no `deletedAt` are never due, however old they are.
  // Counting from `deletedAt` needs @forklaunch/core >= 4.4.0.
  retention: {
    duration: RetentionDuration.days(30),
    action: 'delete',
    from: 'deletedAt'
  },
  properties: {
    ...sqlBaseProperties,
    email: fp.string().unique().compliance('none'),
    firstName: fp.string().compliance('none'),
    lastName: fp.string().compliance('none'),
    phoneNumber: fp.string().nullable().compliance('none'),
    organization: () => fp.manyToOne(Organization).nullable(),
    roles: () => fp.manyToMany(Role),
    subscription: fp.string().unique().nullable().compliance('none'),
    providerFields: fp.json<unknown>().nullable().compliance('none'),
    // When the account was closed; null while it is open.
    deletedAt: fp.datetime().nullable().compliance('none')
  }
});

// export type User = InferEntity<typeof user>;
