---
'@forklaunch/core': minor
---

Retention can count from a date other than `createdAt`. `RetentionPolicy` takes an optional `from` naming a date property of the entity (`{ duration: RetentionDuration.days(30), action: 'delete', from: 'deletedAt' }`): `RetentionService` (and so the scheduled `enforce-retention` job) processes only rows where that property is set and older than the duration, so rows with a null `from` (an account that is still open) are never due. `from` is type-checked against the entity's properties and validated at boot (it must exist, be unclassified, and not be a relation). Policies without `from` keep counting from `createdAt` exactly as before.
