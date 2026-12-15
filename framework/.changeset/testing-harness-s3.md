---
'@forklaunch/testing': patch
---

The S3 test container works again, and tests reach it instead of AWS. It runs the Chainguard MinIO image generated docker-compose files use, pinned to the same digest (`minio/minio` can no longer be pulled, so every `needsS3` setup failed). It now waits for MinIO's readiness endpoint instead of sleeping two seconds. `setupTestEnvironment` sets `S3_URL`, which generated apps read, as well as `S3_ENDPOINT`; without it their S3 client fell back to real AWS S3. `S3_BUCKET` now names the bucket the harness created (`s3Bucket`), not always `test-bucket`.
