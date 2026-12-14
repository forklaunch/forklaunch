# {{name}}

Private TypeScript client for the `{{service}}` service. Install the declared
dependencies with your package manager and run `npm run build` in this directory.
Run `npm test` to check the client with a fake response. Use a runtime with
the Fetch API and pass an approved service address.

```ts
import { createClient } from './dist/index.js';

const client = createClient({ baseUrl: new URL('http://localhost:8000/') });
const { ok, status } = await client.health();
```

Only `health()` sends a request. Set `fetch` to an application-owned transport
for authentication or a test double. Extend `index.ts` with the business methods
you need. Use `fl sdk generate ts --service {{service}}` from the application
root for generated contract clients, which live outside this package.
