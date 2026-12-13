# {{name}}

Private Model Context Protocol server for `{{service}}`. Install the declared
dependencies with your package manager and run `npm run build`. Start explicitly
with `node dist/stdio.js` from this directory. The server communicates through
standard input and output and has no network listener.

The initial tool list is empty. Add each approved tool via `server.registerTool`
in `index.ts` and validate its inputs. Enforce the service's access rules in the
handler. The selected service is a label only until you supply its client.
Keep credentials outside the source and reserve stdout for protocol messages.

Run `npm test` to verify the list using an in-memory transport. Update the
expected tool names in `smoke.test.mjs` whenever you approve a tool.
