import { Agent, setGlobalDispatcher, type Dispatcher } from 'undici';

/** HTTP/1.1 only: HTTP/2 is not offered during the TLS handshake. */
export const HTTP1_ONLY_AGENT_OPTIONS = { allowH2: false } as const;

/**
 * Opt in to HTTP/1.1 for every outbound `fetch` this Node process makes.
 *
 * Node 26 bundles undici 8, whose default dispatcher offers HTTP/2 during the
 * TLS handshake (Node 24's undici 7 offered only HTTP/1.1). Global fetch to a
 * server that accepts HTTP/2 then runs over one long-lived, shared HTTP/2
 * session per origin. When the peer closes that session with an error, the
 * failure can surface as an 'error' event outside any request. With HTTP/1.1
 * a dropped connection fails exactly the one request on it, through that
 * request's promise.
 *
 * The framework already keeps the process alive for such connection errors
 * (see createProcessErrorHandlers); this is for services that would rather
 * not see them at all. Nothing calls it by default.
 *
 * Call once at startup, before anything fetches. Returns the dispatcher, so a
 * caller can close it on shutdown. On Bun, global fetch does not use undici's
 * dispatcher and this has no effect on it.
 *
 * @example
 * import { useHttp1ForOutboundFetch } from '@forklaunch/core/http';
 * useHttp1ForOutboundFetch();
 */
export function useHttp1ForOutboundFetch(
  set: (dispatcher: Dispatcher) => void = setGlobalDispatcher
): Dispatcher {
  const dispatcher = new Agent(HTTP1_ONLY_AGENT_OPTIONS);
  set(dispatcher);
  return dispatcher;
}
