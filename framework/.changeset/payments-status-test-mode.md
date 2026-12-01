---
'@forklaunch/core': patch
---

`PaymentsStatus` gains an optional `testMode`: true when the platform runs the environment's payments in a Stripe sandbox. The gateway mock answers it (`MOCK_PAYMENTS_TEST_MODE=1` for true).
