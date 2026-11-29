---
'@forklaunch/infrastructure-s3': minor
---

Presigned upload and download links can be signed by a dedicated signing role (`presignRoleArn`, from `S3_PRESIGN_ROLE_ARN`) instead of the service's own credentials. The role may only read and write the bucket's objects, so a leaked link grants nothing else, and links used by a browser outside AWS no longer trip GuardDuty's credential-exfiltration finding. Sessions are cached and renewed before any link they signed could outlive them. When the role is unset, or cannot be assumed, links are signed as before (with a warning in the second case).
